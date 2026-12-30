//! Organizations + memberships + invites — multi-tenant team management
//! backed by manifest-declared entities.
//!
//! The framework's `/api/auth/orgs/*` surface reads + writes through
//! the app's DataStore using entity names from `ManifestAuthOrgConfig`.
//! Apps declare three entities in their schema (`Org`, `OrgMember`,
//! `OrgInvite` by default — names configurable) and add whatever extra
//! fields they need (logo, industry, billingEmail, etc.) without
//! touching the framework.
//!
//! ## Required entity shapes
//!
//! **Org**
//!   - `id: string` (auto)
//!   - `name: string`
//!   - `createdBy: string` (User id)
//!   - `createdAt: string` (ISO 8601)
//!
//! **OrgMember**
//!   - `id: string` (auto)
//!   - `orgId: string` (relation to Org)
//!   - `userId: string` (relation to User)
//!   - `role: string` (owner | admin | member | manifest-declared custom role)
//!   - `joinedAt: string` (ISO 8601)
//!
//! **OrgInvite**
//!   - `id: string` — `inv_<random>`
//!   - `orgId: string`
//!   - `email: string` (lowercased)
//!   - `role: string`
//!   - `invitedBy: string` (User id)
//!   - `tokenHash: string` (Argon2)
//!   - `tokenPrefix: string` (first 8 chars of plaintext, for display)
//!   - `createdAt: string`
//!   - `expiresAt: string`
//!   - `acceptedAt: string?` (null until consumed)
//!   - `acceptedByUserId: string?` (optional; written on accept when the
//!     entity declares it)
//!
//! Apps free to add any other fields. Reads return the full row;
//! writes set only the framework-managed fields.
//!
//! The runtime adds two entities of its own ([`framework_entities`]): the
//! role each former member had last, and when an identity provider last
//! confirmed a user's mirrored memberships.

use std::sync::Arc;

use pylon_http::{DataError, DataStore};
use pylon_kernel::{ManifestAuthOrgConfig, ManifestEntity, ManifestField, ManifestIndex};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Role within an organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgRole {
    /// Can do everything, including deleting the org and reassigning
    /// ownership. Multiple owners allowed (pass an existing owner's
    /// successor before they leave).
    Owner,
    /// Manage members + invites + most settings, but cannot delete
    /// the org or transfer ownership.
    Admin,
    /// Default role for invited members.
    Member,
    /// App-defined exact-match role. Custom roles deliberately receive no
    /// built-in member/admin capabilities.
    Custom(String),
}

impl OrgRole {
    /// Parse a built-in role. Use `OrgStore::parse_role` for request values so
    /// manifest-declared custom roles are included in validation.
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
    pub fn from_declared(s: &str, declared: &[String]) -> Option<Self> {
        Self::from_str(s).or_else(|| {
            declared
                .iter()
                .any(|role| role == s)
                .then(|| Self::Custom(s.to_string()))
        })
    }
    pub fn as_str(&self) -> &str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Custom(role) => role,
        }
    }
    pub fn can_manage_members(&self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }
    pub fn can_delete_org(&self) -> bool {
        matches!(self, Self::Owner)
    }
    pub fn can_transfer_ownership(&self) -> bool {
        matches!(self, Self::Owner)
    }
    /// Whether a member with this role may give someone `role`, by invite or
    /// by role change. Only an owner may make an owner.
    pub fn can_grant(&self, role: &OrgRole) -> bool {
        match role {
            Self::Owner => self.can_transfer_ownership(),
            _ => self.can_manage_members(),
        }
    }
}

impl Serialize for OrgRole {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for OrgRole {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let role = String::deserialize(deserializer)?;
        if let Some(builtin) = Self::from_str(&role) {
            return Ok(builtin);
        }
        if pylon_kernel::validate_org_roles(std::slice::from_ref(&role)).is_ok() {
            return Ok(Self::Custom(role));
        }
        Err(serde::de::Error::custom("invalid organization role slug"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub id: String,
    pub name: String,
    pub created_by: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Membership {
    pub org_id: String,
    pub user_id: String,
    pub role: OrgRole,
    pub joined_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub role: OrgRole,
    pub invited_by: String,
    pub token_hash: String,
    pub token_prefix: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub accepted_at: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct InviteWithToken {
    pub invite: Invite,
    /// Plaintext token — show in `accept_url`, never persist. Lost
    /// after this method returns.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptError {
    /// Token doesn't match any stored invite.
    NotFound,
    /// Invite is past `expires_at`.
    Expired,
    /// Invite was already redeemed.
    AlreadyAccepted,
    /// The accepting user's email doesn't match the invite's addressee.
    EmailMismatch,
    /// User is already a member of this org via a different path.
    AlreadyMember,
    /// The invite contains a role that is no longer declared by the app.
    InvalidRole,
    /// The person who sent the invite left the org, or their role may no
    /// longer grant the invited role.
    Withdrawn,
    /// The store refused a write; nothing was written. Holds the store's
    /// error code.
    Store(String),
}

impl AcceptError {
    /// The code the invite routes answer with.
    pub fn code(&self) -> &str {
        match self {
            Self::NotFound => "INVITE_NOT_FOUND",
            Self::Expired => "INVITE_EXPIRED",
            Self::AlreadyAccepted => "ALREADY_ACCEPTED",
            Self::EmailMismatch => "WRONG_EMAIL",
            Self::AlreadyMember => "ALREADY_MEMBER",
            Self::InvalidRole => "BAD_ROLE",
            Self::Withdrawn => "INVITE_WITHDRAWN",
            Self::Store(code) => code,
        }
    }
}

impl std::fmt::Display for AcceptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "invite not found",
            Self::Expired => "invite expired",
            Self::AlreadyAccepted => "invite already accepted",
            Self::EmailMismatch => "invite email doesn't match this account",
            Self::AlreadyMember => "user is already a member of this org",
            Self::InvalidRole => "invite role is not declared by this app",
            Self::Withdrawn => "the person who sent this invite can no longer invite to this role",
            Self::Store(_) => "the store could not accept the invite",
        })
    }
}

/// Why a role change, a removal or a new invite was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberChangeError {
    /// The actor does not manage members.
    Forbidden,
    /// Only an owner may make, change, remove or invite an owner.
    OwnerOnly,
    /// The org would have no owner left.
    LastOwner,
    /// The target is not a member, or the org does not exist.
    NotAMember,
    /// The org has [`MAX_PENDING_INVITES`] pending invites.
    TooManyInvites,
    /// The store refused a read or a write; nothing was written. Holds the
    /// store's error code.
    Store(String),
}

impl MemberChangeError {
    /// The code the member routes answer with.
    pub fn code(&self) -> &str {
        match self {
            Self::Forbidden | Self::OwnerOnly => "FORBIDDEN",
            Self::LastOwner => "LAST_OWNER",
            Self::NotAMember => "NOT_A_MEMBER",
            Self::TooManyInvites => "TOO_MANY_PENDING_INVITES",
            Self::Store(code) => code,
        }
    }
}

impl std::fmt::Display for MemberChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Forbidden => "Insufficient role",
            Self::OwnerOnly => "Only an owner can add, change or remove an owner",
            Self::LastOwner => "The org must have an owner. Make another member an owner first",
            Self::NotAMember => "Target user is not a member",
            Self::TooManyInvites => {
                "The org has 500 pending invites. Revoke some, or wait until they are accepted"
            }
            Self::Store(_) => "The store could not save the change",
        })
    }
}

impl From<DataError> for MemberChangeError {
    fn from(e: DataError) -> Self {
        tracing::warn!("[org] member change failed: {} {}", e.code, e.message);
        Self::Store(e.code)
    }
}

// ---------------------------------------------------------------------------
// OrgStore — DataStore-backed org/member/invite operations
// ---------------------------------------------------------------------------

/// All org / member / invite operations the framework's
/// `/api/auth/orgs/*` route handlers need, routed through the app's
/// DataStore.
///
/// Apps customize the underlying entities by adding fields in their
/// schema; the framework reads + writes only the fields documented in
/// the module header.
pub struct OrgStore {
    store: Arc<dyn DataStore>,
    cfg: ManifestAuthOrgConfig,
    declared_roles: Vec<String>,
}

impl OrgStore {
    pub fn new(store: Arc<dyn DataStore>, cfg: ManifestAuthOrgConfig) -> Self {
        let declared_roles = store.manifest().auth.org_roles.clone();
        Self {
            store,
            cfg,
            declared_roles,
        }
    }

    /// Validate a role supplied to an org-management endpoint.
    pub fn parse_role(&self, role: &str) -> Option<OrgRole> {
        OrgRole::from_declared(role, &self.declared_roles)
    }

    /// Human-readable allowlist for validation errors.
    pub fn allowed_roles(&self) -> Vec<&str> {
        let mut roles = vec!["owner", "admin", "member"];
        roles.extend(self.declared_roles.iter().map(String::as_str));
        roles
    }

    /// Whether the manifest carries one of the [`framework_entities`].
    fn has_entity(&self, name: &str) -> bool {
        self.store
            .manifest()
            .entities
            .iter()
            .any(|e| e.name == name)
    }

    /// Whether the invite entity declares `field`.
    #[cfg(not(target_arch = "wasm32"))]
    fn invite_declares(&self, field: &str) -> bool {
        self.store
            .manifest()
            .entities
            .iter()
            .find(|e| e.name == self.cfg.invite_entity)
            .is_some_and(|e| e.fields.iter().any(|f| f.name == field))
    }

    fn is_disabled(&self) -> bool {
        self.cfg.disabled
    }

    /// Whether the org surface is enabled in this app's manifest.
    /// Routes check this and 501 when disabled.
    pub fn enabled(&self) -> bool {
        !self.is_disabled()
    }

    // ----- Org -----

    /// Create an org. Creator becomes Owner via an OrgMember row.
    pub fn create(&self, name: &str, creator_id: &str) -> Option<Org> {
        if self.is_disabled() {
            return None;
        }
        let now = now_secs();
        let now_iso = now_iso();
        let payload = serde_json::json!({
            "name": name,
            "createdBy": creator_id,
            "createdAt": now_iso,
        });
        // The org and its Owner membership commit together.
        let mut id = String::new();
        let written = self.store.write_atomically(&mut |tx| {
            id = tx.insert(&self.cfg.entity, &payload)?;
            tx.insert(
                &self.cfg.member_entity,
                &serde_json::json!({
                    "orgId": id,
                    "userId": creator_id,
                    "role": OrgRole::Owner.as_str(),
                    "joinedAt": now_iso,
                }),
            )?;
            Ok(())
        });
        if let Err(e) = written {
            tracing::warn!("[org] create failed: {} {}", e.code, e.message);
            return None;
        }
        Some(Org {
            id,
            name: name.to_string(),
            created_by: creator_id.to_string(),
            created_at: now,
        })
    }

    /// The org's `slug` field, when the entity declares one.
    pub fn slug_of(&self, org_id: &str) -> Option<String> {
        self.field_of(org_id, "slug")
    }

    /// A non-empty string field on the org row.
    pub fn field_of(&self, org_id: &str, field: &str) -> Option<String> {
        if self.is_disabled() {
            return None;
        }
        let row = self
            .store
            .get_by_id(&self.cfg.entity, org_id)
            .ok()
            .flatten()?;
        row.get(field)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    }

    /// Federation config, when the app mirrors orgs from an upstream IdP.
    pub fn federation(&self) -> Option<&pylon_kernel::ManifestAuthOrgFederation> {
        self.cfg.federation.as_ref()
    }

    /// The app's custom org roles (beyond owner/admin/member), as read
    /// from the manifest at construction.
    pub fn declared_roles(&self) -> &[String] {
        &self.declared_roles
    }

    /// The local org that mirrors upstream org `external_id`, keyed by
    /// the configured external-id field.
    pub fn find_by_external_id(
        &self,
        field: &str,
        external_id: &str,
    ) -> Result<Option<Org>, DataError> {
        if self.is_disabled() {
            return Ok(None);
        }
        let row = self.store.lookup(&self.cfg.entity, field, external_id)?;
        Ok(row.as_ref().map(row_to_org))
    }

    /// Create a local mirror of an upstream org. Unlike `create`, the
    /// creator is NOT seeded as owner: the membership comes from the
    /// claim, with the claim's role. `createdBy` records who triggered
    /// the mirror (the first federated user to log in).
    ///
    /// `slug` is `(slug_field, value)` when the federation config mirrors
    /// slugs.
    pub fn create_external(
        &self,
        name: &str,
        field: &str,
        external_id: &str,
        slug: Option<(&str, &str)>,
        creator_id: &str,
    ) -> Option<Org> {
        if self.is_disabled() {
            return None;
        }
        let now = now_secs();
        let mut payload = serde_json::json!({
            "name": name,
            field: external_id,
            "createdBy": creator_id,
            "createdAt": now_iso(),
        });
        if let Some((slug_field, value)) = slug {
            payload[slug_field] = serde_json::Value::String(value.to_string());
        }
        let id = match self.store.insert(&self.cfg.entity, &payload) {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("[org] federated create failed: {} {}", e.code, e.message);
                return None;
            }
        };
        Some(Org {
            id,
            name: name.to_string(),
            created_by: creator_id.to_string(),
            created_at: now,
        })
    }

    /// Whether org `org_id` mirrors an upstream org.
    pub fn is_mirrored(&self, org_id: &str) -> Result<bool, DataError> {
        let Some(fed) = self.federation() else {
            return Ok(false);
        };
        if self.is_disabled() {
            return Ok(false);
        }
        let row = self.store.get_by_id(&self.cfg.entity, org_id)?;
        Ok(row.is_some_and(|row| {
            row.get(&fed.external_id_field)
                .and_then(|v| v.as_str())
                .is_some_and(|v| !v.is_empty())
        }))
    }

    /// When the identity provider last confirmed `user_id`'s mirrored
    /// memberships (Unix seconds). `None` for a user it never confirmed.
    pub fn mirrored_at(&self, user_id: &str) -> Result<Option<u64>, DataError> {
        if self.is_disabled() || !self.has_entity(ORG_MIRROR_ENTITY) {
            return Ok(None);
        }
        Ok(self
            .mirror_row(user_id)?
            .map(|row| parse_unix_seconds(row.get("mirroredAt"))))
    }

    /// Store that the identity provider answered for `user_id`, before the
    /// answer is applied. Their mirrored memberships do not count until
    /// [`record_mirrored`](Self::record_mirrored). An earlier confirmation
    /// stays.
    pub fn record_unconfirmed(&self, user_id: &str) -> Result<(), DataError> {
        if self.is_disabled()
            || !self.has_entity(ORG_MIRROR_ENTITY)
            || self.mirror_row(user_id)?.is_some()
        {
            return Ok(());
        }
        let stamp = serde_json::json!({ "userId": user_id, "mirroredAt": 0 });
        match self.store.insert(ORG_MIRROR_ENTITY, &stamp) {
            Ok(_) => Ok(()),
            // Another request inserted the user's row first.
            Err(_) if self.mirror_row(user_id)?.is_some() => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Store that the identity provider confirmed `user_id`'s mirrored
    /// memberships now.
    pub fn record_mirrored(&self, user_id: &str) -> Result<(), DataError> {
        if self.is_disabled() || !self.has_entity(ORG_MIRROR_ENTITY) {
            return Ok(());
        }
        let stamp = serde_json::json!({ "userId": user_id, "mirroredAt": now_secs() });
        let update = |row: serde_json::Value| -> Result<(), DataError> {
            let id = row.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            self.store.update(ORG_MIRROR_ENTITY, id, &stamp).map(|_| ())
        };
        if let Some(row) = self.mirror_row(user_id)? {
            return update(row);
        }
        match self.store.insert(ORG_MIRROR_ENTITY, &stamp) {
            Ok(_) => Ok(()),
            // Another request inserted the user's row first.
            Err(e) => match self.mirror_row(user_id)? {
                Some(row) => update(row),
                None => Err(e),
            },
        }
    }

    fn mirror_row(&self, user_id: &str) -> Result<Option<serde_json::Value>, DataError> {
        Ok(self
            .store
            .query_filtered(ORG_MIRROR_ENTITY, &serde_json::json!({ "userId": user_id }))?
            .into_iter()
            .next())
    }

    /// The user's memberships in MIRRORED orgs only (rows with the
    /// external-id field set), with each org's external id.
    pub fn list_external_for_user(
        &self,
        field: &str,
        user_id: &str,
    ) -> Result<Vec<(Org, String, OrgRole)>, DataError> {
        if self.is_disabled() {
            return Ok(Vec::new());
        }
        let memberships = all_rows(
            self.store.as_ref(),
            &self.cfg.member_entity,
            serde_json::json!({ "userId": user_id }),
        )?;
        let mut out = Vec::new();
        for m in memberships {
            let Some(org_id) = m.get("orgId").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(role) = m
                .get("role")
                .and_then(|v| v.as_str())
                .and_then(|r| self.parse_role(r))
            else {
                continue;
            };
            let Some(row) = self.store.get_by_id(&self.cfg.entity, org_id)? else {
                continue;
            };
            let Some(ext) = row
                .get(field)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            out.push((row_to_org(&row), ext.to_string(), role));
        }
        Ok(out)
    }

    pub fn get(&self, org_id: &str) -> Option<Org> {
        self.try_get(org_id).ok().flatten()
    }

    fn try_get(&self, org_id: &str) -> Result<Option<Org>, DataError> {
        if self.is_disabled() {
            return Ok(None);
        }
        let row = self.store.get_by_id(&self.cfg.entity, org_id)?;
        Ok(row.as_ref().map(row_to_org))
    }

    /// Rename an org. Returns true when the row was updated. Org metadata is
    /// owned by the framework (the Org entity is policy-locked to no client
    /// writes), so renames go through here, not a sync mutation.
    pub fn rename(&self, org_id: &str, name: &str) -> bool {
        if self.is_disabled() {
            return false;
        }
        self.store
            .update(
                &self.cfg.entity,
                org_id,
                &serde_json::json!({ "name": name }),
            )
            .unwrap_or(false)
    }

    /// Write claim metadata onto a federated mirror: its name and, as
    /// `(slug_field, value)`, its slug. Returns true when the row was
    /// updated. Fails when the slug is still held by another local org
    /// (the field is unique); the next login retries.
    pub fn update_mirror(
        &self,
        org_id: &str,
        name: Option<&str>,
        slug: Option<(&str, &str)>,
    ) -> bool {
        if self.is_disabled() {
            return false;
        }
        let mut patch = serde_json::Map::new();
        if let Some(name) = name {
            patch.insert("name".into(), serde_json::Value::String(name.to_string()));
        }
        if let Some((slug_field, value)) = slug {
            patch.insert(
                slug_field.into(),
                serde_json::Value::String(value.to_string()),
            );
        }
        if patch.is_empty() {
            return false;
        }
        match self
            .store
            .update(&self.cfg.entity, org_id, &serde_json::Value::Object(patch))
        {
            Ok(updated) => updated,
            Err(e) => {
                tracing::warn!("[org] federated refresh failed: {} {}", e.code, e.message);
                false
            }
        }
    }

    /// Whether the org exists. `Err` when the store could not tell.
    pub fn exists(&self, org_id: &str) -> Result<bool, DataError> {
        Ok(self.store.get_by_id(&self.cfg.entity, org_id)?.is_some())
    }

    /// Delete an org on behalf of `actor`, who must be an owner, with its
    /// memberships, invites and the roles of its former members. Returns the
    /// users who were members. One transaction: on an error nothing is
    /// deleted.
    pub fn delete(&self, org_id: &str, actor: &str) -> Result<Vec<String>, MemberChangeError> {
        if self.is_disabled() {
            return Err(MemberChangeError::NotAMember);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            if self.role_in(tx, org_id, actor)? != Some(OrgRole::Owner) {
                return Err(MemberChangeError::OwnerOnly);
            }
            let members = self.delete_rows_of_org(tx, &self.cfg.member_entity, org_id)?;
            for entity in [self.cfg.invite_entity.as_str(), FORMER_MEMBER_ENTITY] {
                if self.has_entity(entity) {
                    self.delete_rows_of_org(tx, entity, org_id)?;
                }
            }
            if !tx.delete(&self.cfg.entity, org_id)? {
                return Err(MemberChangeError::NotAMember);
            }
            Ok(members
                .iter()
                .filter_map(|row| row.get("userId")?.as_str().map(String::from))
                .collect())
        })
    }

    /// Delete every row of `entity` that belongs to the org, and return the
    /// rows. In pages: one query returns at most `PYLON_QUERY_MAX_LIMIT` rows.
    fn delete_rows_of_org(
        &self,
        tx: &dyn DataStore,
        entity: &str,
        org_id: &str,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        let mut deleted = Vec::new();
        let mut after = String::new();
        loop {
            let page = tx.query_filtered(
                entity,
                &serde_json::json!({
                    "orgId": org_id,
                    "id": { "$gt": after },
                    "$order": { "id": "asc" },
                }),
            )?;
            let Some(last) = page.last().and_then(|row| row.get("id")?.as_str()) else {
                return Ok(deleted);
            };
            after = last.to_string();
            for row in &page {
                if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                    tx.delete(entity, id)?;
                }
            }
            deleted.extend(page);
        }
    }

    /// The orgs of the user, with their role in each. `Err` when they could
    /// not be read, which is not the same as none. An app that does not
    /// declare the org entities has none.
    pub fn list_for_user(&self, user_id: &str) -> Result<Vec<(Org, OrgRole)>, DataError> {
        if self.is_disabled() || !self.has_entity(&self.cfg.member_entity) {
            return Ok(Vec::new());
        }
        let memberships = all_rows(
            self.store.as_ref(),
            &self.cfg.member_entity,
            serde_json::json!({ "userId": user_id }),
        )?;
        let mut out = Vec::with_capacity(memberships.len());
        for m in memberships {
            let org_id = match m.get("orgId").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => continue,
            };
            let Some(role) = m
                .get("role")
                .and_then(|v| v.as_str())
                .and_then(|role| self.parse_role(role))
            else {
                continue;
            };
            if let Some(org) = self.try_get(&org_id)? {
                out.push((org, role));
            }
        }
        Ok(out)
    }

    // ----- Members -----

    pub fn list_members(&self, org_id: &str) -> Result<Vec<Membership>, DataError> {
        if self.is_disabled() || !self.has_entity(&self.cfg.member_entity) {
            return Ok(Vec::new());
        }
        let rows = all_rows(
            self.store.as_ref(),
            &self.cfg.member_entity,
            serde_json::json!({ "orgId": org_id }),
        )?;
        Ok(rows
            .iter()
            .filter_map(|row| row_to_membership(row, &self.declared_roles))
            .collect())
    }

    pub fn role_of(&self, org_id: &str, user_id: &str) -> Option<OrgRole> {
        if self.is_disabled() {
            return None;
        }
        self.find_member_row(org_id, user_id)
            .and_then(|m| m.get("role").and_then(|v| v.as_str()).map(String::from))
            .and_then(|s| self.parse_role(&s))
    }

    /// Change a member's role on behalf of `actor`. Returns the role they
    /// had.
    ///
    /// - The actor must manage members.
    /// - Making an owner, and changing an owner's role, need an owner.
    /// - The last owner keeps the role.
    ///
    /// The checks and the write are one transaction that holds the org row,
    /// so two owners cannot demote each other at once. Pending invites that
    /// the member's new role could not send are deleted with it, and so are
    /// invites to the member's own address.
    pub fn change_role(
        &self,
        org_id: &str,
        actor: &str,
        target: &str,
        role: &OrgRole,
    ) -> Result<String, MemberChangeError> {
        if self.is_disabled() {
            return Err(MemberChangeError::NotAMember);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            let actor_role = self.role_in(tx, org_id, actor)?;
            if !actor_role.as_ref().is_some_and(OrgRole::can_manage_members) {
                return Err(MemberChangeError::Forbidden);
            }
            let rows = self.member_rows_in(tx, org_id, target)?;
            if rows.is_empty() {
                return Err(MemberChangeError::NotAMember);
            }
            let is_owner = rows.iter().any(is_owner_row);
            if (is_owner || *role == OrgRole::Owner) && actor_role != Some(OrgRole::Owner) {
                return Err(MemberChangeError::OwnerOnly);
            }
            if is_owner && *role != OrgRole::Owner {
                self.require_other_owner(tx, org_id, target)?;
            }
            self.write_membership(tx, org_id, target, &rows, Some(role))?;
            let had = rows.first().and_then(|row| row.get("role")?.as_str());
            Ok(had.unwrap_or_default().to_string())
        })
    }

    /// Remove a member on behalf of `actor`. Returns false when the target
    /// was not a member.
    ///
    /// - A member may remove themselves. Anyone else must manage members.
    /// - Removing another owner needs an owner.
    /// - The last owner stays.
    ///
    /// Runs in one transaction, like [`change_role`](Self::change_role).
    /// Every pending invite the member sent, and every one to their address,
    /// is deleted with the membership. Their role is kept for
    /// [`join_by_sso`](Self::join_by_sso).
    pub fn remove_member(
        &self,
        org_id: &str,
        actor: &str,
        target: &str,
    ) -> Result<bool, MemberChangeError> {
        if self.is_disabled() {
            return Ok(false);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            let actor_role = self.role_in(tx, org_id, actor)?;
            let leaving = actor == target;
            if !leaving && !actor_role.as_ref().is_some_and(OrgRole::can_manage_members) {
                return Err(MemberChangeError::Forbidden);
            }
            let rows = self.member_rows_in(tx, org_id, target)?;
            if rows.iter().any(is_owner_row) {
                if !leaving && actor_role != Some(OrgRole::Owner) {
                    return Err(MemberChangeError::OwnerOnly);
                }
                self.require_other_owner(tx, org_id, target)?;
            }
            self.write_membership(tx, org_id, target, &rows, None)?;
            Ok(!rows.is_empty())
        })
    }

    /// Lock the org row, so that role changes, removals and invite accepts
    /// of one org run one at a time.
    fn lock_org(&self, tx: &dyn DataStore, org_id: &str) -> Result<(), MemberChangeError> {
        tx.lock_row(&self.cfg.entity, org_id)?
            .map(|_| ())
            .ok_or(MemberChangeError::NotAMember)
    }

    fn require_other_owner(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        user_id: &str,
    ) -> Result<(), MemberChangeError> {
        let owners = tx.query_filtered(
            &self.cfg.member_entity,
            &serde_json::json!({ "orgId": org_id, "role": OrgRole::Owner.as_str() }),
        )?;
        let other = owners
            .iter()
            .filter_map(|row| row.get("userId").and_then(|v| v.as_str()))
            .any(|id| id != user_id);
        other.then_some(()).ok_or(MemberChangeError::LastOwner)
    }

    /// Delete the pending invites `user_id` sent that `role` may not send
    /// (all of them when they left the org), and the pending invites to
    /// their own address, which could give back a role they no longer have.
    fn withdraw_invites(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        user_id: &str,
        role: Option<&OrgRole>,
    ) -> Result<(), MemberChangeError> {
        if !self.has_entity(&self.cfg.invite_entity) {
            return Ok(());
        }
        let manifest = tx.manifest();
        let user_entity = &manifest.auth.user.entity;
        let user = if manifest.entities.iter().any(|e| e.name == *user_entity) {
            tx.get_by_id(user_entity, user_id)?
        } else {
            None
        };
        let email = user.and_then(|user| user.get("email")?.as_str().map(str::to_lowercase));
        for invite in self.pending_in(tx, org_id, "invitedBy", user_id)? {
            if !role.is_some_and(|r| r.can_grant(&invite.role)) {
                tx.delete(&self.cfg.invite_entity, &invite.id)?;
            }
        }
        if let Some(email) = email {
            for invite in self.pending_in(tx, org_id, "email", &email)? {
                tx.delete(&self.cfg.invite_entity, &invite.id)?;
            }
        }
        Ok(())
    }

    /// Every invite of the org not yet accepted whose `field` is `value`.
    /// Read in pages: one query returns at most `PYLON_QUERY_MAX_LIMIT` rows.
    fn pending_in(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        field: &str,
        value: &str,
    ) -> Result<Vec<Invite>, DataError> {
        let rows = all_rows(
            tx,
            &self.cfg.invite_entity,
            serde_json::json!({ "orgId": org_id, field: value, "acceptedAt": null }),
        )?;
        // An invite to a role that is no longer declared cannot be accepted.
        Ok(rows
            .iter()
            .filter_map(|row| row_to_invite(row, &self.declared_roles))
            .collect())
    }

    /// Run `f` in one write transaction. An error from `f` rolls it back and
    /// is returned as is; `store_error` wraps a failure of the store itself.
    fn atomically<T, E>(
        &self,
        store_error: impl Fn(String) -> E,
        f: impl Fn(&dyn DataStore) -> Result<T, E>,
    ) -> Result<T, E> {
        // `None` until the transaction runs the closure: a store that fails
        // before then reports its own error, not a refusal.
        let mut outcome = None;
        let written = self.store.write_atomically(&mut |tx| {
            let result = f(tx);
            let kept = match result {
                Ok(_) => Ok(()),
                Err(_) => Err(DataError {
                    code: "ORG_CHANGE_REFUSED".into(),
                    message: "the org change was refused".into(),
                }),
            };
            outcome = Some(result);
            kept
        });
        match (written, outcome) {
            (Ok(()), Some(result)) => result,
            (Err(_), Some(Err(refused))) => Err(refused),
            (Ok(()), None) => Err(store_error("ORG_CHANGE_REFUSED".into())),
            (Err(e), _) => {
                tracing::warn!("[org] write failed: {} {}", e.code, e.message);
                Err(store_error(e.code))
            }
        }
    }

    /// Set the role the identity provider reports. Checks nobody's rights:
    /// for the federation mirror only. A request goes through
    /// [`change_role`](Self::change_role).
    pub(crate) fn mirror_role(
        &self,
        org_id: &str,
        user_id: &str,
        role: OrgRole,
    ) -> Result<bool, MemberChangeError> {
        self.mirror(org_id, user_id, Some(&role))
    }

    /// Remove a member the identity provider no longer reports. Checks
    /// nobody's rights: for the federation mirror only. A request goes
    /// through [`remove_member`](Self::remove_member).
    pub(crate) fn mirror_removal(
        &self,
        org_id: &str,
        user_id: &str,
    ) -> Result<bool, MemberChangeError> {
        self.mirror(org_id, user_id, None)
    }

    /// Give a member `role`, or remove them when it is `None`. Returns true
    /// when they were a member. Holds the org row, so the checks of
    /// `change_role` and `remove_member` never read a role that changes
    /// under them.
    fn mirror(
        &self,
        org_id: &str,
        user_id: &str,
        role: Option<&OrgRole>,
    ) -> Result<bool, MemberChangeError> {
        if self.is_disabled() {
            return Ok(false);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            let rows = self.member_rows_in(tx, org_id, user_id)?;
            self.write_membership(tx, org_id, user_id, &rows, role)?;
            Ok(!rows.is_empty())
        })
    }

    /// Give the member's `rows` a new role, or delete them when `role` is
    /// `None` and record the role they had. Withdraws the invites that end
    /// with the old role.
    fn write_membership(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        user_id: &str,
        rows: &[serde_json::Value],
        role: Option<&OrgRole>,
    ) -> Result<(), MemberChangeError> {
        if let (None, Some(row)) = (role, rows.first()) {
            let last = row.get("role").and_then(|v| v.as_str()).unwrap_or("");
            self.set_former_role(tx, org_id, user_id, Some(last))?;
        }
        for row in rows {
            let id = row_id(row)?;
            match role {
                Some(role) => tx.update(
                    &self.cfg.member_entity,
                    id,
                    &serde_json::json!({ "role": role.as_str() }),
                )?,
                None => tx.delete(&self.cfg.member_entity, id)?,
            };
        }
        self.withdraw_invites(tx, org_id, user_id, role)
    }

    /// Make the user a member with `role`. `Ok(false)` when they are one
    /// already; they keep their role. The check and the insert run while no
    /// other request changes the members of the org.
    pub fn add_member(
        &self,
        org_id: &str,
        user_id: &str,
        role: OrgRole,
    ) -> Result<bool, MemberChangeError> {
        if self.is_disabled() {
            return Ok(false);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            if self.role_in(tx, org_id, user_id)?.is_some() {
                return Ok(false);
            }
            tx.insert(
                &self.cfg.member_entity,
                &serde_json::json!({
                    "orgId": org_id,
                    "userId": user_id,
                    "role": role.as_str(),
                    "joinedAt": now_iso(),
                }),
            )?;
            self.set_former_role(tx, org_id, user_id, None)?;
            Ok(true)
        })
    }

    /// Join a user whom the org's own identity provider (OIDC or SAML)
    /// signed in, and return their role. A member keeps their role. A new
    /// member gets `default_role`. A former member gets no more than the
    /// role they had last: a manager who lowered it decided so. An invite, or
    /// a role change after they are back, gives them another role.
    pub fn join_by_sso(
        &self,
        org_id: &str,
        user_id: &str,
        default_role: OrgRole,
    ) -> Result<OrgRole, MemberChangeError> {
        if self.is_disabled() {
            return Ok(default_role);
        }
        self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            if let Some(role) = self.role_in(tx, org_id, user_id)? {
                return Ok(role);
            }
            let role = match self.former_row_in(tx, org_id, user_id)? {
                Some(row) => rejoin_role(
                    row.get("role")
                        .and_then(|v| v.as_str())
                        .and_then(|r| self.parse_role(r)),
                    default_role.clone(),
                ),
                None => default_role.clone(),
            };
            tx.insert(
                &self.cfg.member_entity,
                &serde_json::json!({
                    "orgId": org_id,
                    "userId": user_id,
                    "role": role.as_str(),
                    "joinedAt": now_iso(),
                }),
            )?;
            self.set_former_role(tx, org_id, user_id, None)?;
            Ok(role)
        })
    }

    fn former_row_in(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        user_id: &str,
    ) -> Result<Option<serde_json::Value>, DataError> {
        if !self.has_entity(FORMER_MEMBER_ENTITY) {
            return Ok(None);
        }
        Ok(tx
            .query_filtered(
                FORMER_MEMBER_ENTITY,
                &serde_json::json!({ "orgId": org_id, "userId": user_id }),
            )?
            .into_iter()
            .next())
    }

    /// Record the role a member had when they left, or forget it. The caller
    /// holds the org row.
    fn set_former_role(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        user_id: &str,
        role: Option<&str>,
    ) -> Result<(), DataError> {
        if !self.has_entity(FORMER_MEMBER_ENTITY) {
            return Ok(());
        }
        let existing = self.former_row_in(tx, org_id, user_id)?;
        let id = existing.as_ref().and_then(|row| row.get("id")?.as_str());
        match (id, role) {
            (Some(id), Some(role)) => tx
                .update(
                    FORMER_MEMBER_ENTITY,
                    id,
                    &serde_json::json!({ "role": role }),
                )
                .map(|_| ()),
            (Some(id), None) => tx.delete(FORMER_MEMBER_ENTITY, id).map(|_| ()),
            (None, Some(role)) => tx
                .insert(
                    FORMER_MEMBER_ENTITY,
                    &serde_json::json!({ "orgId": org_id, "userId": user_id, "role": role }),
                )
                .map(|_| ()),
            (None, None) => Ok(()),
        }
    }

    fn find_member_row(&self, org_id: &str, user_id: &str) -> Option<serde_json::Value> {
        self.member_row_in(self.store.as_ref(), org_id, user_id)
            .ok()
            .flatten()
    }

    fn member_row_in(
        &self,
        store: &dyn DataStore,
        org_id: &str,
        user_id: &str,
    ) -> Result<Option<serde_json::Value>, DataError> {
        Ok(self
            .member_rows_in(store, org_id, user_id)?
            .into_iter()
            .next())
    }

    fn member_rows_in(
        &self,
        store: &dyn DataStore,
        org_id: &str,
        user_id: &str,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        store.query_filtered(
            &self.cfg.member_entity,
            &serde_json::json!({ "orgId": org_id, "userId": user_id }),
        )
    }

    fn role_in(
        &self,
        store: &dyn DataStore,
        org_id: &str,
        user_id: &str,
    ) -> Result<Option<OrgRole>, DataError> {
        Ok(self
            .member_row_in(store, org_id, user_id)?
            .and_then(|row| self.parse_role(row.get("role")?.as_str()?)))
    }

    // ----- Invites -----
    //
    // create_invite + accept_invite need argon2-backed password
    // hashing (crate::password). argon2 doesn't cross-compile to
    // wasm32, so both methods are gated for the Workers target.
    // Workers-side org code that needs invitation flows would
    // need a WebCrypto-based replacement; the rest of OrgStore
    // (members, roles, list_invites, revoke_invite) stays
    // available on every target.

    /// Create an invite on behalf of `invited_by`, whose role must be
    /// allowed to grant `role`. It replaces a pending invite of the org to
    /// the same address: the link of the old one stops working. An org has
    /// at most [`MAX_PENDING_INVITES`] pending ones.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn create_invite(
        &self,
        org_id: &str,
        email: &str,
        role: OrgRole,
        invited_by: &str,
    ) -> Result<InviteWithToken, MemberChangeError> {
        if self.is_disabled() {
            return Err(MemberChangeError::Forbidden);
        }
        let email = email.to_lowercase();
        // The hash below costs CPU time: not for a caller who may not invite.
        require_grant(
            self.role_in(self.store.as_ref(), org_id, invited_by)?,
            &role,
        )?;
        let token = random_token(24);
        let token_hash = crate::password::hash_password(&token);
        let token_prefix: String = token.chars().take(8).collect();
        let created_at = now_secs();
        let expires_at = created_at + 7 * 24 * 60 * 60;
        let payload = serde_json::json!({
            "orgId": org_id,
            "email": email,
            "role": role.as_str(),
            "invitedBy": invited_by,
            "tokenHash": token_hash.clone(),
            "tokenPrefix": token_prefix.clone(),
            "createdAt": iso(created_at),
            "expiresAt": iso(expires_at),
        });
        let id = self.atomically(MemberChangeError::Store, |tx| {
            self.lock_org(tx, org_id)?;
            let inviter = self.role_in(tx, org_id, invited_by)?;
            require_grant(inviter.clone(), &role)?;
            for old in self.pending_in(tx, org_id, "email", &email)? {
                // Replacing an invite withdraws it, so it needs the same
                // right as sending it.
                if old.expires_at > created_at {
                    require_grant(inviter.clone(), &old.role)?;
                }
                tx.delete(&self.cfg.invite_entity, &old.id)?;
            }
            self.delete_expired_invites(tx, org_id, &payload["createdAt"])?;
            // An org can have more expired ones than the delete takes at once.
            let pending = tx.count_matching(
                &self.cfg.invite_entity,
                &serde_json::json!({
                    "orgId": org_id,
                    "acceptedAt": null,
                    "expiresAt": { "$gt": payload["createdAt"] },
                }),
            )?;
            if pending >= MAX_PENDING_INVITES {
                return Err(MemberChangeError::TooManyInvites);
            }
            Ok(tx.insert(&self.cfg.invite_entity, &payload)?)
        })?;
        Ok(InviteWithToken {
            invite: Invite {
                id,
                org_id: org_id.to_string(),
                email,
                role,
                invited_by: invited_by.to_string(),
                token_hash,
                token_prefix,
                created_at,
                expires_at,
                accepted_at: None,
            },
            token,
        })
    }

    /// Delete invites of the org that expired before they were accepted, at
    /// most one page of them.
    #[cfg(not(target_arch = "wasm32"))]
    fn delete_expired_invites(
        &self,
        tx: &dyn DataStore,
        org_id: &str,
        now: &serde_json::Value,
    ) -> Result<(), DataError> {
        let expired = tx.query_filtered(
            &self.cfg.invite_entity,
            &serde_json::json!({
                "orgId": org_id,
                "acceptedAt": null,
                "expiresAt": { "$lte": now },
            }),
        )?;
        for row in expired {
            if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                tx.delete(&self.cfg.invite_entity, id)?;
            }
        }
        Ok(())
    }

    /// Every invite of the org, accepted and expired ones too.
    pub fn list_invites(&self, org_id: &str) -> Result<Vec<Invite>, DataError> {
        self.invites_where(serde_json::json!({ "orgId": org_id }))
    }

    fn invites_where(&self, filter: serde_json::Value) -> Result<Vec<Invite>, DataError> {
        if self.is_disabled() || !self.has_entity(&self.cfg.invite_entity) {
            return Ok(Vec::new());
        }
        let rows = all_rows(self.store.as_ref(), &self.cfg.invite_entity, filter)?;
        Ok(rows
            .iter()
            .filter_map(|row| row_to_invite(row, &self.declared_roles))
            .collect())
    }

    /// Invites that can still be accepted: not accepted and not expired.
    /// Revoked invites are deleted, so they never appear.
    pub fn pending_invites(&self, org_id: &str) -> Result<Vec<Invite>, DataError> {
        self.invites_where(serde_json::json!({
            "orgId": org_id,
            "acceptedAt": null,
            "expiresAt": { "$gt": iso(now_secs()) },
        }))
    }

    /// Whether `invite_id` is an invite of the org.
    pub fn has_invite(&self, org_id: &str, invite_id: &str) -> Result<bool, DataError> {
        if self.is_disabled() || !self.has_entity(&self.cfg.invite_entity) {
            return Ok(false);
        }
        let row = self.store.get_by_id(&self.cfg.invite_entity, invite_id)?;
        Ok(row.is_some_and(|row| row["orgId"] == org_id))
    }

    pub fn revoke_invite(&self, invite_id: &str) -> bool {
        if self.is_disabled() {
            return false;
        }
        self.store
            .delete(&self.cfg.invite_entity, invite_id)
            .unwrap_or(false)
    }

    /// Accept an invite. Verifies the token (Argon2 hash compare),
    /// checks expiry + accepted-at, ensures the accepting user's email
    /// matches the invite, CAS-stamps `acceptedAt`, then inserts the
    /// membership row.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accept_invite(
        &self,
        token: &str,
        accepting_user_id: &str,
        accepting_email: &str,
    ) -> Result<Membership, AcceptError> {
        let row = self.invite_row_by_token(token)?;
        self.accept_row(&row, accepting_user_id, accepting_email)
    }

    /// The org and the invite that `token` stands for, when this user could
    /// accept it now. Changes nothing.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn preview_invite(
        &self,
        token: &str,
        user_id: &str,
        email: &str,
    ) -> Result<(Org, Invite), AcceptError> {
        let row = self.invite_row_by_token(token)?;
        let invite = self.acceptable_invite(self.store.as_ref(), &row, user_id, email)?;
        let org = self.get(&invite.org_id).ok_or(AcceptError::NotFound)?;
        Ok((org, invite))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn invite_row_by_token(&self, token: &str) -> Result<serde_json::Value, AcceptError> {
        if self.is_disabled() {
            return Err(AcceptError::NotFound);
        }
        // Narrow by token prefix (cheap query index) then Argon2-verify
        // candidates. Argon2 is non-deterministic so we can't look up
        // by hash directly.
        let prefix: String = token.chars().take(8).collect();
        let candidates = self
            .store
            .query_filtered(
                &self.cfg.invite_entity,
                &serde_json::json!({ "tokenPrefix": prefix }),
            )
            .map_err(|_| AcceptError::NotFound)?;
        for row in candidates {
            let Some(stored_hash) = row.get("tokenHash").and_then(|v| v.as_str()) else {
                continue;
            };
            if crate::password::verify_password(token, stored_hash) {
                return Ok(row);
            }
        }
        Err(AcceptError::NotFound)
    }

    /// Pending invites (not accepted, not expired) addressed to `email`,
    /// across every org.
    pub fn pending_invites_for_email(&self, email: &str) -> Vec<Invite> {
        self.invites_where(serde_json::json!({
            "email": email.to_lowercase(),
            "acceptedAt": null,
            "expiresAt": { "$gt": iso(now_secs()) },
        }))
        .unwrap_or_default()
    }

    /// Accept invite `invite_id` for a user whose email is verified. The
    /// caller must have proved `verified_email` (a magic code, an email
    /// verification code, or a provider's verified claim); the invite
    /// must be addressed to it. No token is needed.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accept_invite_by_id(
        &self,
        invite_id: &str,
        accepting_user_id: &str,
        verified_email: &str,
    ) -> Result<Membership, AcceptError> {
        if self.is_disabled() {
            return Err(AcceptError::NotFound);
        }
        let row = self
            .store
            .get_by_id(&self.cfg.invite_entity, invite_id)
            .ok()
            .flatten()
            .ok_or(AcceptError::NotFound)?;
        self.accept_row(&row, accepting_user_id, verified_email)
    }

    /// Accept every pending invite addressed to `verified_email`. Returns
    /// the memberships created; invites that fail (already a member, a
    /// concurrent accept) are skipped.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accept_pending_for_verified_email(
        &self,
        accepting_user_id: &str,
        verified_email: &str,
    ) -> Vec<Membership> {
        self.pending_invites_for_email(verified_email)
            .into_iter()
            .filter_map(|i| {
                self.accept_invite_by_id(&i.id, accepting_user_id, verified_email)
                    .ok()
            })
            .collect()
    }

    /// Shared accept step, in one write transaction: locks the org so its
    /// memberships change one at a time; locks the invite and checks that it
    /// is the row the caller matched, not accepted, not expired, and
    /// addressed to `accepting_email`; checks that the inviter may still
    /// grant the role and that the user is not a member; then stamps
    /// `acceptedAt` and inserts the membership.
    ///
    /// The org is locked first, as in `change_role` and `remove_member`, so
    /// the two cannot wait on each other.
    ///
    /// Of two concurrent accepts of one invite, on any machines, one
    /// writes and the other answers `AlreadyAccepted`.
    #[cfg(not(target_arch = "wasm32"))]
    fn accept_row(
        &self,
        row: &serde_json::Value,
        accepting_user_id: &str,
        accepting_email: &str,
    ) -> Result<Membership, AcceptError> {
        self.atomically(AcceptError::Store, |tx| {
            self.accept_in(tx, row, accepting_user_id, accepting_email)
        })
    }

    /// The invite in `row`, when `user_id` with the address `email` may accept
    /// it now.
    #[cfg(not(target_arch = "wasm32"))]
    fn acceptable_invite(
        &self,
        store: &dyn DataStore,
        row: &serde_json::Value,
        user_id: &str,
        email: &str,
    ) -> Result<Invite, AcceptError> {
        let invite = row_to_invite(row, &self.declared_roles).ok_or(AcceptError::InvalidRole)?;
        if invite.accepted_at.is_some() {
            return Err(AcceptError::AlreadyAccepted);
        }
        if invite.expires_at <= now_secs() {
            return Err(AcceptError::Expired);
        }
        if invite.email != email.to_lowercase() {
            return Err(AcceptError::EmailMismatch);
        }
        if self
            .member_row_in(store, &invite.org_id, user_id)
            .map_err(accept_store_error)?
            .is_some()
        {
            return Err(AcceptError::AlreadyMember);
        }
        // An invite with no inviter was written by the app's server code.
        if !invite.invited_by.is_empty() {
            let inviter = self
                .role_in(store, &invite.org_id, &invite.invited_by)
                .map_err(accept_store_error)?;
            if !inviter.is_some_and(|r| r.can_grant(&invite.role)) {
                return Err(AcceptError::Withdrawn);
            }
        }
        Ok(invite)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn accept_in(
        &self,
        store: &dyn DataStore,
        matched: &serde_json::Value,
        accepting_user_id: &str,
        accepting_email: &str,
    ) -> Result<Membership, AcceptError> {
        let store_error = accept_store_error;
        let invite_id = matched
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or(AcceptError::NotFound)?;
        let org_id = matched
            .get("orgId")
            .and_then(|v| v.as_str())
            .ok_or(AcceptError::NotFound)?;
        store
            .lock_row(&self.cfg.entity, org_id)
            .map_err(store_error)?
            .ok_or(AcceptError::NotFound)?;
        let row = store
            .lock_row(&self.cfg.invite_entity, invite_id)
            .map_err(store_error)?
            .ok_or(AcceptError::NotFound)?;
        // An accept by token matched the token against this hash. The org
        // must be the one locked above.
        if row.get("tokenHash") != matched.get("tokenHash")
            || row.get("orgId") != matched.get("orgId")
        {
            return Err(AcceptError::NotFound);
        }
        let invite = self.acceptable_invite(store, &row, accepting_user_id, accepting_email)?;
        let now = now_secs();
        let stamp = iso(now);
        let mut accept_patch = serde_json::json!({ "acceptedAt": stamp });
        if self.invite_declares("acceptedByUserId") {
            accept_patch["acceptedByUserId"] = accepting_user_id.into();
        }
        if !store
            .update(&self.cfg.invite_entity, &invite.id, &accept_patch)
            .map_err(store_error)?
        {
            return Err(AcceptError::NotFound);
        }
        store
            .insert(
                &self.cfg.member_entity,
                &serde_json::json!({
                    "orgId": invite.org_id,
                    "userId": accepting_user_id,
                    "role": invite.role.as_str(),
                    "joinedAt": stamp,
                }),
            )
            .map_err(store_error)?;
        self.set_former_role(store, &invite.org_id, accepting_user_id, None)
            .map_err(store_error)?;
        Ok(Membership {
            org_id: invite.org_id,
            user_id: accepting_user_id.to_string(),
            role: invite.role,
            joined_at: now,
        })
    }
}

/// The most invites of one org that wait to be accepted.
pub const MAX_PENDING_INVITES: u64 = 500;

/// Refuse an `inviter` whose role may not invite to `role`.
#[cfg(not(target_arch = "wasm32"))]
fn require_grant(inviter: Option<OrgRole>, role: &OrgRole) -> Result<(), MemberChangeError> {
    if inviter.is_some_and(|r| r.can_grant(role)) {
        return Ok(());
    }
    Err(match role {
        OrgRole::Owner => MemberChangeError::OwnerOnly,
        _ => MemberChangeError::Forbidden,
    })
}

/// The role of a former member who comes back through the org's identity
/// provider: `last`, or `default` when that is a lower built-in role. A role
/// the app no longer declares (`None`) counts as the lowest.
fn rejoin_role(last: Option<OrgRole>, default: OrgRole) -> OrgRole {
    let rank = |role: &OrgRole| match role {
        OrgRole::Owner => 3,
        OrgRole::Admin => 2,
        OrgRole::Member => 1,
        OrgRole::Custom(_) => 0,
    };
    match last {
        Some(last) if rank(&last) >= 2 && rank(&default) < rank(&last) => default,
        Some(last) => last,
        None if rank(&default) > 1 => OrgRole::Member,
        None => default,
    }
}

// ---------------------------------------------------------------------------
// Entities the runtime adds
// ---------------------------------------------------------------------------

/// The last role of each user who left an org.
pub const FORMER_MEMBER_ENTITY: &str = "_OrgFormerMember";

/// When the identity provider last confirmed a user's mirrored memberships.
pub const ORG_MIRROR_ENTITY: &str = "_OrgMirror";

/// The entities the org surface keeps besides the app's own, for the runtime
/// to add to `manifest`. They have no policy, so no client can read them.
pub fn framework_entities(manifest: &pylon_kernel::AppManifest) -> Vec<ManifestEntity> {
    let org = &manifest.auth.org;
    if org.disabled
        || !manifest
            .entities
            .iter()
            .any(|e| e.name == org.member_entity)
    {
        return Vec::new();
    }
    let field = |name: &str, field_type: &str| ManifestField {
        name: name.into(),
        field_type: field_type.into(),
        server_only: true,
        ..Default::default()
    };
    let entity = |name: &str, fields: Vec<ManifestField>, key: &[&str]| ManifestEntity {
        name: name.into(),
        fields,
        indexes: vec![ManifestIndex {
            name: format!("{name}_key"),
            fields: key.iter().map(|k| k.to_string()).collect(),
            unique: true,
            where_clause: None,
        }],
        crdt: false,
        ..Default::default()
    };
    let mut entities = vec![entity(
        FORMER_MEMBER_ENTITY,
        vec![
            field("orgId", "string"),
            field("userId", "string"),
            field("role", "string"),
        ],
        &["orgId", "userId"],
    )];
    if org.federation.is_some() {
        entities.push(entity(
            ORG_MIRROR_ENTITY,
            vec![field("userId", "string"), field("mirroredAt", "int")],
            &["userId"],
        ));
    }
    entities.retain(|new| !manifest.entities.iter().any(|e| e.name == new.name));
    entities
}

// ---------------------------------------------------------------------------
// Row → struct helpers
// ---------------------------------------------------------------------------

fn row_id(row: &serde_json::Value) -> Result<&str, MemberChangeError> {
    row.get("id")
        .and_then(|v| v.as_str())
        .ok_or(MemberChangeError::NotAMember)
}

fn is_owner_row(row: &serde_json::Value) -> bool {
    row.get("role").and_then(|v| v.as_str()) == Some(OrgRole::Owner.as_str())
}

fn row_to_org(row: &serde_json::Value) -> Org {
    Org {
        id: row.get("id").and_then(|v| v.as_str()).unwrap_or("").into(),
        name: row
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        created_by: row
            .get("createdBy")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        created_at: parse_unix_seconds(row.get("createdAt")),
    }
}

fn row_to_membership(row: &serde_json::Value, declared_roles: &[String]) -> Option<Membership> {
    Some(Membership {
        org_id: row
            .get("orgId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        user_id: row
            .get("userId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        role: row
            .get("role")
            .and_then(|v| v.as_str())
            .and_then(|role| OrgRole::from_declared(role, declared_roles))?,
        joined_at: parse_unix_seconds(row.get("joinedAt")),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn accept_store_error(e: DataError) -> AcceptError {
    tracing::warn!("[org] invite accept failed: {} {}", e.code, e.message);
    AcceptError::Store(e.code)
}

/// Every row that matches `filter`, in the order of the ids. One query
/// returns a limited number of rows, so this reads page after page.
fn all_rows(
    store: &dyn DataStore,
    entity: &str,
    mut filter: serde_json::Value,
) -> Result<Vec<serde_json::Value>, DataError> {
    filter["$order"] = serde_json::json!({ "id": "asc" });
    let mut rows = Vec::new();
    let mut after = String::new();
    loop {
        filter["id"] = serde_json::json!({ "$gt": after });
        let page = store.query_filtered(entity, &filter)?;
        let Some(last) = page.last().and_then(|row| row.get("id")?.as_str()) else {
            return Ok(rows);
        };
        after = last.to_string();
        rows.extend(page);
    }
}

fn row_to_invite(row: &serde_json::Value, declared_roles: &[String]) -> Option<Invite> {
    Some(Invite {
        id: row.get("id").and_then(|v| v.as_str()).unwrap_or("").into(),
        org_id: row
            .get("orgId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        email: row
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        role: row
            .get("role")
            .and_then(|v| v.as_str())
            .and_then(|role| OrgRole::from_declared(role, declared_roles))?,
        invited_by: row
            .get("invitedBy")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        token_hash: row
            .get("tokenHash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        token_prefix: row
            .get("tokenPrefix")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        created_at: parse_unix_seconds(row.get("createdAt")),
        expires_at: parse_unix_seconds(row.get("expiresAt")),
        accepted_at: row
            .get("acceptedAt")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(parse_unix_seconds_str),
    })
}

fn parse_unix_seconds(v: Option<&serde_json::Value>) -> u64 {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => parse_unix_seconds_str(s),
        _ => 0,
    }
}

fn parse_unix_seconds_str(s: &str) -> u64 {
    // Accept either pure unix-seconds strings ("1735000000") or ISO 8601.
    if let Ok(n) = s.parse::<u64>() {
        return n;
    }
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.timestamp().max(0) as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Time + random utilities
// ---------------------------------------------------------------------------

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_iso() -> String {
    iso(now_secs())
}

fn iso(unix_seconds: u64) -> String {
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(unix_seconds as i64, 0)
        .unwrap_or_else(chrono::Utc::now);
    dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn random_token(n_bytes: usize) -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = vec![0u8; n_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Populate `auth.roles` with the caller's role in their active org.
///
/// `SessionStore::resolve` → `to_auth_context` only copies `user_id` +
/// `tenant_id`; it leaves `roles` empty for org members because the session
/// store has no view of the entity-backed membership table. That left
/// `auth.roles` permanently empty for every signed-in user, so any gate on it
/// — the client `Protect` / `InviteMembers` components, server-side policies
/// branching on "owner"/"admin"/"member" — was dead. The visible symptom: the
/// invite UI was hidden even from the org's own owner.
///
/// This runs once per request, after session resolution and admin promotion,
/// to fill that gap from the same `OrgMember` table the server already trusts
/// for enforcement. Conservative + idempotent:
///   - never overwrites a non-empty `roles` list (the admin-token context
///     carries `["admin"]`; JWT sessions carry their claim roles),
///   - skips API-key contexts (a scoped `pk.*` token must not pick up org
///     roles it wasn't minted with),
///   - only fills when there's an active tenant AND a membership row in it.
///
/// A signed-in user whose `is_admin` was lifted (`auth.user.adminField`,
/// `PYLON_ADMIN_EMAILS`) is still a member of their org and gets its role.
/// Until 0.22.80 this returned early for every admin context, so a platform
/// admin who owned an org carried `roles: []`: `<HasRole role="owner">` hid
/// the org's controls from its owner, and app code that read
/// `ctx.auth.roles` saw no role. `has_role` already answers true for an
/// admin, so the role adds no access; it only tells the truth.
pub fn enrich_active_org_role(orgs: &OrgStore, auth: &mut crate::AuthContext) {
    if !auth.roles.is_empty() || auth.is_api_key_auth() {
        return;
    }
    let (Some(tenant), Some(uid)) = (auth.tenant_id.clone(), auth.user_id.clone()) else {
        return;
    };
    if let Some(role) = orgs.role_of(&tenant, &uid) {
        auth.roles = vec![role.as_str().to_string()];
    }
}

// ---------------------------------------------------------------------------
// Tests — in-memory DataStore exercising the entity-backed OrgStore
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_http::{DataError, DataStore};
    use pylon_kernel::{AppManifest, MANIFEST_VERSION};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Tiny in-memory DataStore for org-flow tests. Implements just
    /// enough of the DataStore trait for OrgStore to round-trip.
    struct InMemStore {
        manifest: AppManifest,
        // entity -> (id -> row)
        rows: Mutex<HashMap<String, HashMap<String, serde_json::Value>>>,
        next_id: Mutex<u64>,
        tx: Mutex<()>,
        /// Fail the next transaction before it runs its closure, as a
        /// busy database or an exhausted pool does.
        fail_begin: std::sync::atomic::AtomicBool,
        /// Reads of this entity fail.
        unreadable: Mutex<Option<&'static str>>,
        /// How many rows one query returns at most.
        page: std::sync::atomic::AtomicUsize,
    }

    impl InMemStore {
        fn new() -> Arc<Self> {
            Self::with_roles(Vec::new())
        }

        fn with_roles(org_roles: Vec<String>) -> Arc<Self> {
            let mut manifest = AppManifest {
                manifest_version: MANIFEST_VERSION,
                name: "test".into(),
                version: "0".into(),
                ..Default::default()
            };
            manifest.auth.org_roles = org_roles;
            for name in [
                manifest.auth.user.entity.clone(),
                manifest.auth.org.member_entity.clone(),
                manifest.auth.org.invite_entity.clone(),
            ] {
                manifest.entities.push(pylon_kernel::ManifestEntity {
                    name,
                    ..Default::default()
                });
            }
            let framework = framework_entities(&manifest);
            manifest.entities.extend(framework);
            Arc::new(Self {
                manifest,
                rows: Mutex::new(HashMap::new()),
                next_id: Mutex::new(0),
                tx: Mutex::new(()),
                fail_begin: std::sync::atomic::AtomicBool::new(false),
                unreadable: Mutex::new(None),
                page: std::sync::atomic::AtomicUsize::new(usize::MAX),
            })
        }
    }

    impl DataStore for InMemStore {
        fn manifest(&self) -> &AppManifest {
            &self.manifest
        }
        fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, DataError> {
            let mut next = self.next_id.lock().unwrap();
            *next += 1;
            let id = format!("{}_{}", entity.to_lowercase(), *next);
            let mut row = data.clone();
            if let Some(o) = row.as_object_mut() {
                o.insert("id".into(), serde_json::Value::String(id.clone()));
            }
            self.rows
                .lock()
                .unwrap()
                .entry(entity.to_string())
                .or_default()
                .insert(id.clone(), row);
            Ok(id)
        }
        fn get_by_id(
            &self,
            entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, DataError> {
            self.readable(entity)?;
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(entity)
                .and_then(|m| m.get(id).cloned()))
        }
        fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, DataError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(entity)
                .map(|m| m.values().cloned().collect())
                .unwrap_or_default())
        }
        fn list_after(
            &self,
            entity: &str,
            _after: Option<&str>,
            _limit: usize,
        ) -> Result<Vec<serde_json::Value>, DataError> {
            self.list(entity)
        }
        fn update(
            &self,
            entity: &str,
            id: &str,
            data: &serde_json::Value,
        ) -> Result<bool, DataError> {
            let mut g = self.rows.lock().unwrap();
            let Some(m) = g.get_mut(entity) else {
                return Ok(false);
            };
            let Some(existing) = m.get_mut(id) else {
                return Ok(false);
            };
            if let (Some(ex_obj), Some(new_obj)) = (existing.as_object_mut(), data.as_object()) {
                for (k, v) in new_obj {
                    ex_obj.insert(k.clone(), v.clone());
                }
            }
            Ok(true)
        }
        /// One transaction at a time; a failed one restores the rows.
        fn write_atomically(
            &self,
            f: &mut dyn FnMut(&dyn DataStore) -> Result<(), DataError>,
        ) -> Result<(), DataError> {
            if self
                .fail_begin
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(DataError {
                    code: "SQLITE_BUSY".into(),
                    message: "database is locked".into(),
                });
            }
            let _tx = self.tx.lock().unwrap();
            let before = self.rows.lock().unwrap().clone();
            let result = f(self);
            if result.is_err() {
                *self.rows.lock().unwrap() = before;
            }
            result
        }
        fn lock_row(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError> {
            self.get_by_id(entity, id)
        }
        fn delete(&self, entity: &str, id: &str) -> Result<bool, DataError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get_mut(entity)
                .and_then(|m| m.remove(id))
                .is_some())
        }
        fn lookup(
            &self,
            _entity: &str,
            _field: &str,
            _value: &str,
        ) -> Result<Option<serde_json::Value>, DataError> {
            Ok(None)
        }
        fn link(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
            _target_id: &str,
        ) -> Result<bool, DataError> {
            Ok(true)
        }
        fn unlink(&self, _entity: &str, _id: &str, _relation: &str) -> Result<bool, DataError> {
            Ok(true)
        }
        fn count_matching(
            &self,
            entity: &str,
            filter: &serde_json::Value,
        ) -> Result<u64, DataError> {
            self.matching(entity, filter).map(|rows| rows.len() as u64)
        }
        fn query_filtered(
            &self,
            entity: &str,
            filter: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, DataError> {
            let mut rows = self.matching(entity, filter)?;
            rows.truncate(self.page.load(std::sync::atomic::Ordering::SeqCst));
            Ok(rows)
        }
        fn query_graph(&self, _query: &serde_json::Value) -> Result<serde_json::Value, DataError> {
            Ok(serde_json::json!({}))
        }
        fn transact(
            &self,
            _ops: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
            Ok((true, vec![]))
        }
    }

    impl InMemStore {
        fn readable(&self, entity: &str) -> Result<(), DataError> {
            match *self.unreadable.lock().unwrap() {
                Some(broken) if broken == entity => Err(DataError {
                    code: "PG_CONNECT_FAILED".into(),
                    message: "no connection".into(),
                }),
                _ => Ok(()),
            }
        }

        /// Equality, `$gt` and `$lte` on a string and an order by `id`, two
        /// rows at most when the filter asks for an order.
        fn matching(
            &self,
            entity: &str,
            filter: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, DataError> {
            self.readable(entity)?;
            let obj = filter.as_object();
            let matches = |row: &serde_json::Value, key: &str, want: &serde_json::Value| {
                if key == "$order" {
                    return true;
                }
                if let Some(low) = want.get("$gt") {
                    return row[key].as_str() > low.as_str();
                }
                if let Some(high) = want.get("$lte") {
                    return row[key].as_str() <= high.as_str();
                }
                // A missing field is null.
                row[key] == *want
            };
            let mut rows: Vec<_> = self
                .rows
                .lock()
                .unwrap()
                .get(entity)
                .map(|m| {
                    m.values()
                        .filter(|row| obj.is_none_or(|f| f.iter().all(|(k, v)| matches(row, k, v))))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if filter.get("$order").is_some() {
                rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                rows.truncate(2);
            }
            Ok(rows)
        }
    }

    fn store() -> OrgStore {
        OrgStore::new(InMemStore::new(), ManifestAuthOrgConfig::default())
    }

    fn store_with_roles(roles: &[&str]) -> OrgStore {
        OrgStore::new(
            InMemStore::with_roles(roles.iter().map(|role| role.to_string()).collect()),
            ManifestAuthOrgConfig::default(),
        )
    }

    #[test]
    fn create_org_seeds_owner_membership() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        assert_eq!(org.name, "Acme");
        assert_eq!(org.created_by, "u-alice");
        assert_eq!(s.role_of(&org.id, "u-alice"), Some(OrgRole::Owner));
    }

    #[test]
    fn delete_removes_every_row_of_the_org_only() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap().id;
        let other = s.create("Beta", "u-alice").unwrap().id;
        for user in ["u-bob", "u-carol", "u-dan", "u-eve"] {
            s.add_member(&org, user, OrgRole::Member).unwrap();
        }
        s.remove_member(&org, "u-alice", "u-eve").unwrap();
        for n in 0..3 {
            s.create_invite(&org, &format!("i{n}@x.com"), OrgRole::Member, "u-alice")
                .unwrap();
        }
        assert_eq!(
            s.delete(&org, "u-bob").unwrap_err(),
            MemberChangeError::OwnerOnly
        );
        assert_eq!(s.list_members(&org).unwrap().len(), 4);

        let mut members = s.delete(&org, "u-alice").unwrap();
        members.sort();
        assert_eq!(members, ["u-alice", "u-bob", "u-carol", "u-dan"]);
        assert!(!s.exists(&org).unwrap());
        for entity in ["OrgMember", "OrgInvite", FORMER_MEMBER_ENTITY] {
            let left = s.store.list(entity).unwrap();
            assert!(left.iter().all(|row| row["orgId"] != org), "{entity}");
        }
        assert_eq!(s.role_of(&other, "u-alice"), Some(OrgRole::Owner));
        assert_eq!(
            s.delete(&org, "u-alice").unwrap_err(),
            MemberChangeError::NotAMember
        );
    }

    #[test]
    fn a_second_invite_to_an_address_replaces_the_first() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap().id;
        let first = s
            .create_invite(&org, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        let second = s
            .create_invite(&org, "BOB@example.com", OrgRole::Admin, "u-alice")
            .unwrap();
        let pending = s.pending_invites(&org).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, second.invite.id);
        assert_eq!(
            s.accept_invite(&first.token, "u-bob", "bob@example.com")
                .unwrap_err(),
            AcceptError::NotFound
        );
        // An admin cannot replace an invite they could not send.
        s.add_member(&org, "u-adam", OrgRole::Admin).unwrap();
        s.create_invite(&org, "olga@example.com", OrgRole::Owner, "u-alice")
            .unwrap();
        assert_eq!(
            s.create_invite(&org, "olga@example.com", OrgRole::Member, "u-adam")
                .unwrap_err(),
            MemberChangeError::OwnerOnly
        );
    }

    #[test]
    fn an_org_has_a_limited_number_of_pending_invites() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap().id;
        let row = |email: String, expires: u64| {
            serde_json::json!({
                "orgId": org, "email": email, "role": "member",
                "invitedBy": "u-alice", "tokenHash": "h", "tokenPrefix": "p",
                "createdAt": iso(1), "expiresAt": iso(expires),
            })
        };
        for n in 0..MAX_PENDING_INVITES {
            let row = row(format!("p{n}@x.com"), now_secs() + 60);
            s.store.insert("OrgInvite", &row).unwrap();
        }
        let more = || s.create_invite(&org, "one@x.com", OrgRole::Member, "u-alice");
        assert_eq!(more().unwrap_err(), MemberChangeError::TooManyInvites);
        // A new invite to an address that has one needs no place.
        s.create_invite(&org, "p3@x.com", OrgRole::Member, "u-alice")
            .unwrap();
        // An expired one gives its place back.
        let id = s.pending_invites(&org).unwrap()[0].id.clone();
        s.store
            .update(
                "OrgInvite",
                &id,
                &serde_json::json!({ "expiresAt": iso(5) }),
            )
            .unwrap();
        more().unwrap();
        assert_eq!(
            s.list_invites(&org).unwrap().len(),
            MAX_PENDING_INVITES as usize
        );
    }

    /// One create deletes a page of expired invites. Those that are left
    /// take no place.
    #[test]
    fn expired_invites_never_block_a_new_one() {
        let db = InMemStore::new();
        let s = OrgStore::new(db.clone(), ManifestAuthOrgConfig::default());
        let org = s.create("Acme", "u-alice").unwrap().id;
        for n in 0..MAX_PENDING_INVITES + 20 {
            let row = serde_json::json!({
                "orgId": org, "email": format!("p{n}@x.com"), "role": "member",
                "invitedBy": "u-alice", "tokenHash": "h", "tokenPrefix": "p",
                "createdAt": iso(1), "expiresAt": iso(5),
            });
            db.insert("OrgInvite", &row).unwrap();
        }
        db.page.store(10, std::sync::atomic::Ordering::SeqCst);
        s.create_invite(&org, "one@x.com", OrgRole::Member, "u-alice")
            .unwrap();
    }

    /// The test store returns two rows per query.
    #[test]
    fn accepted_invites_never_hide_a_pending_one() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap().id;
        for n in 0..5 {
            let row = serde_json::json!({
                "orgId": org, "email": "bob@x.com", "role": "member",
                "invitedBy": "u-alice", "tokenHash": "h", "tokenPrefix": "p",
                "createdAt": iso(1), "expiresAt": iso(now_secs() + 60),
                "acceptedAt": if n < 4 { serde_json::json!(iso(2)) } else { serde_json::Value::Null },
            });
            s.store.insert("OrgInvite", &row).unwrap();
        }
        for user in ["u-1", "u-2", "u-3", "u-4"] {
            s.add_member(&org, user, OrgRole::Member).unwrap();
            s.create("Other", "u-1").unwrap();
        }
        assert_eq!(s.list_invites(&org).unwrap().len(), 5);
        assert_eq!(s.list_members(&org).unwrap().len(), 5);
        assert_eq!(s.list_for_user("u-1").unwrap().len(), 5);
        let pending = s.pending_invites(&org).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(s.pending_invites_for_email("Bob@x.com").len(), 1);
        assert!(s.has_invite(&org, &pending[0].id).unwrap());
        assert!(!s.has_invite("another", &pending[0].id).unwrap());
        assert!(s.revoke_invite(&pending[0].id));
        assert!(!s.has_invite(&org, &pending[0].id).unwrap());
    }

    #[test]
    fn a_list_that_cannot_be_read_is_an_error() {
        let db = InMemStore::new();
        let s = OrgStore::new(db.clone(), ManifestAuthOrgConfig::default());
        let org = s.create("Acme", "u-alice").unwrap().id;
        let failing = |entity: &'static str| {
            *db.unreadable.lock().unwrap() = Some(entity);
            [
                s.list_for_user("u-alice").is_err(),
                s.list_members(&org).is_err(),
                s.list_invites(&org).is_err(),
                s.pending_invites(&org).is_err(),
            ]
        };
        assert_eq!(failing("OrgMember"), [true, true, false, false]);
        assert_eq!(failing("Org"), [true, false, false, false]);
        assert_eq!(failing("OrgInvite"), [false, false, true, true]);
    }

    #[test]
    fn list_for_user_returns_owned_org() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        let list = s.list_for_user("u-alice").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0.id, org.id);
        assert_eq!(list[0].1, OrgRole::Owner);
    }

    #[test]
    fn rename_updates_the_org_name() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        assert!(s.rename(&org.id, "Acme Inc"));
        assert_eq!(s.get(&org.id).unwrap().name, "Acme Inc");
        // Unknown org → no row updated.
        assert!(!s.rename("org-nope", "Whatever"));
    }

    #[test]
    fn add_member_is_idempotent() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        assert_eq!(s.add_member(&org.id, "u-bob", OrgRole::Member), Ok(true));
        // Add again with a "lower" role — the existing role is preserved.
        s.mirror_role(&org.id, "u-bob", OrgRole::Admin).unwrap();
        assert_eq!(s.add_member(&org.id, "u-bob", OrgRole::Member), Ok(false));
        assert_eq!(s.role_of(&org.id, "u-bob"), Some(OrgRole::Admin));
    }

    #[test]
    fn mirror_role_updates_membership() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        s.add_member(&org.id, "u-bob", OrgRole::Member).unwrap();
        assert!(s.mirror_role(&org.id, "u-bob", OrgRole::Admin).unwrap());
        assert_eq!(s.role_of(&org.id, "u-bob"), Some(OrgRole::Admin));
    }

    #[test]
    fn custom_role_round_trips_without_builtin_permissions() {
        let s = store_with_roles(&["reviewer"]);
        let org = s.create("Acme", "u-alice").unwrap();
        let reviewer = s.parse_role("reviewer").unwrap();
        assert!(!reviewer.can_manage_members());
        assert!(!reviewer.can_delete_org());
        assert!(!reviewer.can_transfer_ownership());

        s.add_member(&org.id, "u-bob", OrgRole::Member).unwrap();
        assert!(s.mirror_role(&org.id, "u-bob", reviewer.clone()).unwrap());
        assert_eq!(s.role_of(&org.id, "u-bob"), Some(reviewer.clone()));

        let mut auth = crate::AuthContext::user("u-bob".into()).with_tenant(org.id);
        enrich_active_org_role(&s, &mut auth);
        assert_eq!(auth.roles, vec!["reviewer"]);
        assert!(auth.has_role("reviewer"));
        assert!(!auth.has_role("member"));
        assert!(!auth.has_role("admin"));
    }

    #[test]
    fn undeclared_role_is_rejected_instead_of_normalized() {
        let s = store_with_roles(&["reviewer"]);
        assert_eq!(s.parse_role("reviewer").unwrap().as_str(), "reviewer");
        assert!(s.parse_role("billing").is_none());
    }

    // Regression: `to_auth_context` leaves `roles` empty, so without this
    // enrichment every org member (the owner included) failed role gates like
    // `InviteMembers`' `roles.includes("owner"|"admin")` check — the invite UI
    // was hidden from the very person who just created the org.
    #[test]
    fn enrich_fills_active_org_role_for_owner_and_member() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        s.add_member(&org.id, "u-bob", OrgRole::Member).unwrap();

        let mut owner = crate::AuthContext::user("u-alice".into()).with_tenant(org.id.clone());
        enrich_active_org_role(&s, &mut owner);
        assert_eq!(owner.roles, vec!["owner".to_string()]);

        let mut member = crate::AuthContext::user("u-bob".into()).with_tenant(org.id.clone());
        enrich_active_org_role(&s, &mut member);
        assert_eq!(member.roles, vec!["member".to_string()]);
    }

    // A platform admin (`adminField` or PYLON_ADMIN_EMAILS lifts `is_admin`
    // on their own session) who owns an org is still its owner.
    #[test]
    fn enrich_gives_a_lifted_admin_their_org_role() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        s.add_member(&org.id, "u-bob", OrgRole::Member).unwrap();

        let mut owner = crate::AuthContext::user("u-alice".into()).with_tenant(org.id.clone());
        owner.is_admin = true;
        enrich_active_org_role(&s, &mut owner);
        assert!(owner.is_admin);
        assert_eq!(owner.roles, vec!["owner".to_string()]);

        let mut member = crate::AuthContext::user("u-bob".into()).with_tenant(org.id.clone());
        member.is_admin = true;
        enrich_active_org_role(&s, &mut member);
        assert_eq!(member.roles, vec!["member".to_string()]);
    }

    #[test]
    fn enrich_is_conservative() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();

        // No active tenant → nothing to resolve, roles stay empty.
        let mut no_tenant = crate::AuthContext::user("u-alice".into());
        enrich_active_org_role(&s, &mut no_tenant);
        assert!(no_tenant.roles.is_empty());

        // Active tenant but the caller isn't a member → no role granted.
        let mut stranger =
            crate::AuthContext::user("u-stranger".into()).with_tenant(org.id.clone());
        enrich_active_org_role(&s, &mut stranger);
        assert!(stranger.roles.is_empty());

        // Admin contexts already carry ["admin"] and must not be clobbered
        // with an org role (or skipped into emptiness).
        let mut admin = crate::AuthContext::admin().with_tenant(org.id.clone());
        enrich_active_org_role(&s, &mut admin);
        assert_eq!(admin.roles, vec!["admin".to_string()]);

        // A user lifted to admin who is not a member of the active org gets
        // no role from it.
        let mut lifted_stranger =
            crate::AuthContext::user("u-stranger".into()).with_tenant(org.id.clone());
        lifted_stranger.is_admin = true;
        enrich_active_org_role(&s, &mut lifted_stranger);
        assert!(lifted_stranger.roles.is_empty());

        // A scoped API-key context must not pick up org roles it wasn't
        // minted with, even for a real member user.
        let mut api_key = crate::AuthContext::from_api_key("u-alice".into(), "key_1".into(), None)
            .with_tenant(org.id.clone());
        enrich_active_org_role(&s, &mut api_key);
        assert!(api_key.roles.is_empty());
    }

    #[test]
    fn invite_round_trip_accept() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(&org.id, "Bob@Example.com", OrgRole::Admin, "u-alice")
            .unwrap();
        // Email is lowercased on store.
        assert_eq!(invited.invite.email, "bob@example.com");
        // Accept with the matching email creates the membership.
        let membership = s
            .accept_invite(&invited.token, "u-bob", "bob@example.com")
            .unwrap();
        assert_eq!(membership.role, OrgRole::Admin);
        assert_eq!(s.role_of(&org.id, "u-bob"), Some(OrgRole::Admin));
    }

    /// A transaction that fails before it starts reports the store's error,
    /// not a missing invite, and the invite stays open.
    #[test]
    fn a_store_failure_before_the_accept_starts_is_a_store_error() {
        let mem = InMemStore::new();
        let s = OrgStore::new(mem.clone(), ManifestAuthOrgConfig::default());
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        mem.fail_begin
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = s.accept_invite(&invited.token, "u-bob", "bob@example.com");
        assert!(
            matches!(&failed, Err(AcceptError::Store(code)) if code == "SQLITE_BUSY"),
            "{failed:?}"
        );
        assert_eq!(s.role_of(&org.id, "u-bob"), None);
        s.accept_invite(&invited.token, "u-bob", "bob@example.com")
            .unwrap();
    }

    #[test]
    fn concurrent_accepts_of_one_invite_create_one_membership() {
        let s = Arc::new(store());
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let s = Arc::clone(&s);
                let barrier = Arc::clone(&barrier);
                let id = invited.invite.id.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    s.accept_invite_by_id(&id, "u-bob", "bob@example.com")
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        let bob_rows = s
            .list_members(&org.id)
            .unwrap()
            .into_iter()
            .filter(|m| m.user_id == "u-bob")
            .count();
        assert_eq!(bob_rows, 1);
    }

    #[test]
    fn custom_role_invite_acceptance_preserves_role() {
        let s = store_with_roles(&["reviewer"]);
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(
                &org.id,
                "bob@example.com",
                s.parse_role("reviewer").unwrap(),
                "u-alice",
            )
            .unwrap();
        assert_eq!(invited.invite.role.as_str(), "reviewer");

        let membership = s
            .accept_invite(&invited.token, "u-bob", "bob@example.com")
            .unwrap();
        assert_eq!(membership.role.as_str(), "reviewer");
        assert_eq!(s.role_of(&org.id, "u-bob").unwrap().as_str(), "reviewer");
    }

    #[test]
    fn invite_accept_rejects_wrong_email() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        let err = s
            .accept_invite(&invited.token, "u-bob", "charlie@example.com")
            .unwrap_err();
        assert_eq!(err, AcceptError::EmailMismatch);
    }

    #[test]
    fn pending_invites_leave_out_accepted_ones() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        let bob = s
            .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        let _carol = s
            .create_invite(&org.id, "carol@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        assert_eq!(s.pending_invites(&org.id).unwrap().len(), 2);
        s.accept_invite(&bob.token, "u-bob", "bob@example.com")
            .unwrap();
        let pending: Vec<String> = s
            .pending_invites(&org.id)
            .unwrap()
            .into_iter()
            .map(|i| i.email)
            .collect();
        assert_eq!(pending, vec!["carol@example.com".to_string()]);
        // The full list still has the accepted row.
        assert_eq!(s.list_invites(&org.id).unwrap().len(), 2);
    }

    #[test]
    fn verified_email_accepts_pending_invites_without_a_token() {
        let s = store();
        let acme = s.create("Acme", "u-alice").unwrap();
        let beta = s.create("Beta", "u-alice").unwrap();
        s.create_invite(&acme.id, "Bob@Example.com", OrgRole::Admin, "u-alice")
            .unwrap();
        s.create_invite(&beta.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        s.create_invite(&beta.id, "carol@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        assert_eq!(s.pending_invites_for_email("BOB@example.com").len(), 2);

        let joined = s.accept_pending_for_verified_email("u-bob", "bob@example.com");
        assert_eq!(joined.len(), 2);
        assert_eq!(s.role_of(&acme.id, "u-bob"), Some(OrgRole::Admin));
        assert_eq!(s.role_of(&beta.id, "u-bob"), Some(OrgRole::Member));
        assert!(s.pending_invites_for_email("bob@example.com").is_empty());

        // By id: the email must match the invite.
        let carol = s.pending_invites_for_email("carol@example.com").remove(0);
        assert_eq!(
            s.accept_invite_by_id(&carol.id, "u-mallory", "mallory@example.com")
                .unwrap_err(),
            AcceptError::EmailMismatch
        );
        assert!(s
            .accept_invite_by_id(&carol.id, "u-carol", "carol@example.com")
            .is_ok());
    }

    #[test]
    fn invite_accept_single_use() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        let invited = s
            .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
            .unwrap();
        s.accept_invite(&invited.token, "u-bob", "bob@example.com")
            .unwrap();
        // Second accept of the same token is rejected.
        let err = s
            .accept_invite(&invited.token, "u-charlie", "bob@example.com")
            .unwrap_err();
        assert_eq!(err, AcceptError::AlreadyAccepted);
    }

    #[test]
    fn invite_unknown_token() {
        let s = store();
        let _ = s.create("Acme", "u-alice").unwrap();
        let err = s
            .accept_invite("not-a-real-token", "u-bob", "bob@example.com")
            .unwrap_err();
        assert_eq!(err, AcceptError::NotFound);
    }

    /// Alice owns the org; Olive is a second owner, Adam an admin and Mia a
    /// member.
    fn staffed() -> (Arc<InMemStore>, OrgStore, String) {
        let mem = InMemStore::new();
        let s = OrgStore::new(mem.clone(), ManifestAuthOrgConfig::default());
        let org = s.create("Acme", "u-alice").unwrap();
        s.add_member(&org.id, "u-olive", OrgRole::Owner).unwrap();
        s.add_member(&org.id, "u-adam", OrgRole::Admin).unwrap();
        s.add_member(&org.id, "u-mia", OrgRole::Member).unwrap();
        (mem, s, org.id)
    }

    #[test]
    fn only_an_owner_changes_or_removes_an_owner() {
        let (_, s, org) = staffed();
        for role in [OrgRole::Member, OrgRole::Admin, OrgRole::Owner] {
            assert_eq!(
                s.change_role(&org, "u-adam", "u-olive", &role),
                Err(MemberChangeError::OwnerOnly)
            );
        }
        assert_eq!(
            s.remove_member(&org, "u-adam", "u-olive"),
            Err(MemberChangeError::OwnerOnly)
        );
        assert_eq!(s.role_of(&org, "u-olive"), Some(OrgRole::Owner));
        // Nor does an admin make one.
        for target in ["u-adam", "u-mia"] {
            assert_eq!(
                s.change_role(&org, "u-adam", target, &OrgRole::Owner),
                Err(MemberChangeError::OwnerOnly)
            );
        }
        // An admin still manages everyone else.
        assert_eq!(
            s.change_role(&org, "u-adam", "u-mia", &OrgRole::Admin),
            Ok("member".into())
        );
        assert_eq!(s.remove_member(&org, "u-adam", "u-mia"), Ok(true));
        // An owner manages owners.
        assert_eq!(
            s.change_role(&org, "u-alice", "u-olive", &OrgRole::Member),
            Ok("owner".into())
        );
        assert_eq!(s.remove_member(&org, "u-alice", "u-olive"), Ok(true));
    }

    #[test]
    fn a_member_or_an_outsider_changes_nobody_but_can_leave() {
        let (_, s, org) = staffed();
        for actor in ["u-mia", "u-stranger"] {
            assert_eq!(
                s.change_role(&org, actor, "u-adam", &OrgRole::Member),
                Err(MemberChangeError::Forbidden)
            );
            assert_eq!(
                s.remove_member(&org, actor, "u-adam"),
                Err(MemberChangeError::Forbidden)
            );
        }
        assert_eq!(s.remove_member(&org, "u-mia", "u-mia"), Ok(true));
        assert_eq!(s.remove_member(&org, "u-mia", "u-mia"), Ok(false));
        assert_eq!(
            s.change_role(&org, "u-alice", "u-mia", &OrgRole::Admin),
            Err(MemberChangeError::NotAMember)
        );
    }

    #[test]
    fn the_last_owner_stays() {
        let (_, s, org) = staffed();
        assert_eq!(s.remove_member(&org, "u-olive", "u-olive"), Ok(true));
        assert_eq!(
            s.remove_member(&org, "u-alice", "u-alice"),
            Err(MemberChangeError::LastOwner)
        );
        assert_eq!(
            s.change_role(&org, "u-alice", "u-alice", &OrgRole::Admin),
            Err(MemberChangeError::LastOwner)
        );
        assert_eq!(s.role_of(&org, "u-alice"), Some(OrgRole::Owner));
    }

    #[test]
    fn two_owners_who_remove_each_other_at_once_leave_one() {
        let (_, s, org) = staffed();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for (actor, target) in [("u-alice", "u-olive"), ("u-olive", "u-alice")] {
                let (s, org, barrier) = (&s, &org, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    s.remove_member(org, actor, target)
                });
            }
        });
        let owners = s
            .list_members(&org)
            .unwrap()
            .into_iter()
            .filter(|m| m.role == OrgRole::Owner)
            .count();
        assert_eq!(owners, 1);
    }

    #[test]
    fn an_invite_needs_an_inviter_who_may_grant_its_role() {
        let (_, s, org) = staffed();
        let invite = |role, by| s.create_invite(&org, "x@example.com", role, by).map(|_| ());
        assert_eq!(
            invite(OrgRole::Owner, "u-adam"),
            Err(MemberChangeError::OwnerOnly)
        );
        assert_eq!(
            invite(OrgRole::Member, "u-mia"),
            Err(MemberChangeError::Forbidden)
        );
        assert_eq!(
            invite(OrgRole::Member, "u-stranger"),
            Err(MemberChangeError::Forbidden)
        );
        assert_eq!(invite(OrgRole::Admin, "u-adam"), Ok(()));
        assert_eq!(invite(OrgRole::Owner, "u-alice"), Ok(()));
    }

    #[test]
    fn a_removed_or_demoted_member_loses_the_invites_they_can_no_longer_send() {
        let (mem, s, org) = staffed();
        let user = mem
            .insert("User", &serde_json::json!({ "email": "Omar@Example.com" }))
            .unwrap();
        s.add_member(&org, &user, OrgRole::Owner).unwrap();
        let invite = |email: &str, role, by: &str| s.create_invite(&org, email, role, by).unwrap();
        // More invites than one page holds, some accepted.
        for i in 0..3 {
            let (email, by) = (format!("used{i}@example.com"), &user);
            let used = invite(&email, OrgRole::Member, by);
            s.accept_invite(&used.token, &format!("u-used{i}"), &email)
                .unwrap();
        }
        invite("new-owner@example.com", OrgRole::Owner, &user);
        invite("new-admin@example.com", OrgRole::Admin, &user);
        // An invite to the member's own address, sent by someone else.
        invite("omar@example.com", OrgRole::Admin, "u-alice");
        invite("other@example.com", OrgRole::Member, "u-alice");
        let pending = || {
            let mut emails: Vec<_> = s
                .pending_invites(&org)
                .unwrap()
                .into_iter()
                .map(|i| i.email)
                .collect();
            emails.sort();
            emails
        };

        s.change_role(&org, "u-alice", &user, &OrgRole::Admin)
            .unwrap();
        assert_eq!(pending(), ["new-admin@example.com", "other@example.com"]);
        s.remove_member(&org, "u-alice", &user).unwrap();
        assert_eq!(pending(), ["other@example.com"]);
        // The accepted invites stay as a record.
        assert_eq!(s.list_invites(&org).unwrap().len(), 4);
    }

    #[test]
    fn a_member_the_identity_provider_demotes_or_removes_loses_their_invites() {
        let (_, s, org) = staffed();
        s.create_invite(&org, "bob@example.com", OrgRole::Owner, "u-olive")
            .unwrap();
        s.create_invite(&org, "carol@example.com", OrgRole::Member, "u-olive")
            .unwrap();
        assert!(s.mirror_role(&org, "u-olive", OrgRole::Admin).unwrap());
        assert_eq!(s.pending_invites(&org).unwrap().len(), 1);
        assert!(s.mirror_removal(&org, "u-olive").unwrap());
        assert!(s.pending_invites(&org).unwrap().is_empty());
        assert!(!s.mirror_removal(&org, "u-olive").unwrap());
    }

    /// Server code can change member rows itself, so the accept checks the
    /// inviter too.
    #[test]
    fn an_invite_ends_with_its_senders_right_to_send_it() {
        let (mem, s, org) = staffed();
        let by_olive = s
            .create_invite(&org, "bob@example.com", OrgRole::Owner, "u-olive")
            .unwrap();
        let by_adam = s
            .create_invite(&org, "carol@example.com", OrgRole::Member, "u-adam")
            .unwrap();
        let row_of = |user: &str| s.find_member_row(&org, user).unwrap()["id"].clone();
        mem.update(
            "OrgMember",
            row_of("u-olive").as_str().unwrap(),
            &serde_json::json!({ "role": "admin" }),
        )
        .unwrap();
        mem.delete("OrgMember", row_of("u-adam").as_str().unwrap())
            .unwrap();
        assert_eq!(
            s.accept_invite(&by_olive.token, "u-bob", "bob@example.com"),
            Err(AcceptError::Withdrawn)
        );
        assert_eq!(
            s.accept_invite_by_id(&by_adam.invite.id, "u-carol", "carol@example.com"),
            Err(AcceptError::Withdrawn)
        );
        assert!(s
            .accept_pending_for_verified_email("u-carol", "carol@example.com")
            .is_empty());
        assert_eq!(s.role_of(&org, "u-bob"), None);
        assert_eq!(s.role_of(&org, "u-carol"), None);

        // Server code that invites on nobody's behalf leaves it empty.
        mem.update(
            "OrgInvite",
            &by_adam.invite.id,
            &serde_json::json!({ "invitedBy": "" }),
        )
        .unwrap();
        s.accept_invite(&by_adam.token, "u-carol", "carol@example.com")
            .unwrap();
    }

    #[test]
    fn a_former_member_comes_back_through_sso_with_their_last_role_at_most() {
        let s = store_with_roles(&["viewer"]);
        let viewer = OrgRole::Custom("viewer".into());
        let org = s.create("Acme", "u-alice").unwrap().id;
        let rejoin = |last: &OrgRole, default: &OrgRole| {
            assert_eq!(
                s.join_by_sso(&org, "u-bob", OrgRole::Admin),
                Ok(OrgRole::Admin)
            );
            s.change_role(&org, "u-alice", "u-bob", last).unwrap();
            // A member who signs in again keeps the role.
            assert_eq!(
                s.join_by_sso(&org, "u-bob", default.clone()),
                Ok(last.clone())
            );
            s.remove_member(&org, "u-bob", "u-bob").unwrap();
            let role = s.join_by_sso(&org, "u-bob", default.clone()).unwrap();
            assert_eq!(s.role_of(&org, "u-bob"), Some(role.clone()));
            // An invite from a manager clears the record.
            s.remove_member(&org, "u-alice", "u-bob").unwrap();
            let invite = s
                .create_invite(&org, "bob@example.com", OrgRole::Member, "u-alice")
                .unwrap();
            s.accept_invite(&invite.token, "u-bob", "bob@example.com")
                .unwrap();
            let id = s.find_member_row(&org, "u-bob").unwrap()["id"].clone();
            s.store.delete("OrgMember", id.as_str().unwrap()).unwrap();
            role
        };
        assert_eq!(rejoin(&OrgRole::Member, &OrgRole::Admin), OrgRole::Member);
        assert_eq!(rejoin(&viewer, &OrgRole::Member), viewer);
        assert_eq!(rejoin(&viewer, &OrgRole::Admin), viewer);
        assert_eq!(rejoin(&OrgRole::Member, &viewer), OrgRole::Member);
        assert_eq!(rejoin(&OrgRole::Admin, &OrgRole::Member), OrgRole::Member);
        assert_eq!(rejoin(&OrgRole::Admin, &viewer), viewer);
        assert_eq!(rejoin(&OrgRole::Owner, &OrgRole::Admin), OrgRole::Admin);
        // A role the app no longer declares.
        assert_eq!(rejoin_role(None, OrgRole::Admin), OrgRole::Member);
    }

    #[test]
    fn remove_member_clears_role() {
        let s = store();
        let org = s.create("Acme", "u-alice").unwrap();
        s.add_member(&org.id, "u-bob", OrgRole::Member).unwrap();
        assert_eq!(s.remove_member(&org.id, "u-alice", "u-bob"), Ok(true));
        assert_eq!(s.role_of(&org.id, "u-bob"), None);
    }

    #[test]
    fn a_federated_mirror_carries_and_refreshes_its_slug() {
        let s = store();
        let org = s
            .create_external(
                "Acme",
                "externalId",
                "ext-1",
                Some(("slug", "acme")),
                "u-alice",
            )
            .unwrap();
        assert_eq!(s.field_of(&org.id, "slug").as_deref(), Some("acme"));
        assert_eq!(s.slug_of(&org.id).as_deref(), Some("acme"));
        // No owner seeded: the membership comes from the claim.
        assert_eq!(s.role_of(&org.id, "u-alice"), None);

        assert!(s.update_mirror(&org.id, Some("Acme Inc"), Some(("slug", "acme-inc"))));
        assert_eq!(s.get(&org.id).unwrap().name, "Acme Inc");
        assert_eq!(s.slug_of(&org.id).as_deref(), Some("acme-inc"));

        assert!(
            !s.update_mirror(&org.id, None, None),
            "empty patch is not an update"
        );
    }

    #[test]
    fn disabled_config_short_circuits_every_op() {
        let store: Arc<dyn DataStore> = InMemStore::new();
        let s = OrgStore::new(
            Arc::clone(&store),
            ManifestAuthOrgConfig {
                disabled: true,
                ..Default::default()
            },
        );
        assert!(s.create("Acme", "u-alice").is_none());
        assert!(s.list_for_user("u-alice").unwrap().is_empty());
        assert!(s.list_members("doesnt-matter").unwrap().is_empty());
    }
}
