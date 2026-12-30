use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use pylon_auth::AuthContext;
use pylon_kernel::{AppManifest, ManifestPolicy};

// ---------------------------------------------------------------------------
// Policy evaluation
// ---------------------------------------------------------------------------

/// Adapter the policy engine uses to evaluate `exists(...)` predicates.
///
/// `exists()` lets a policy assert that some related row is present
/// before allowing access — the canonical use case is multi-tenant
/// membership checks:
///
/// ```text
/// allowRead: "exists(OrgMember where orgId == data.orgId and userId == auth.userId)"
/// ```
///
/// Implementing this requires the engine to actually query a row store
/// — which lives in the runtime / router crates, outside `pylon-policy`.
/// We define a narrow trait here so the policy crate stays a leaf
/// dependency and the runtime can wire its `DataStore` into evaluation
/// without dragging the whole storage layer into this crate's tree.
///
/// `entity_exists` returns `true` iff at least one row of `entity`
/// matches every `(field_path, value)` pair. The path is a dotted
/// path resolved against the row (e.g. `["orgId"]`, `["nested", "id"]`).
/// Values are JSON literals or strings/nulls.
///
/// Implementations should bound the lookup at a single row (existence
/// only), and SHOULD support both top-level fields and one-level nested
/// paths. Multi-level nesting is YAGNI right now.
///
/// `Err` means the store could not answer. The rule is then denied as a
/// whole, also when the `exists(...)` is under a `!`.
pub use pylon_kernel::row_filter::ExistsOp;

pub trait PolicyDataResolver: Send + Sync {
    fn entity_exists(
        &self,
        entity: &str,
        conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
    ) -> Result<bool, LookupError>;
}

/// Why an `exists(...)` could not be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupError {
    pub message: String,
    /// The same question fails every time: the rule names an entity or a
    /// column that does not exist, or the database refuses the query.
    /// `false` for a failure that can pass if tried again.
    pub permanent: bool,
}

impl LookupError {
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: true,
        }
    }
}

impl From<String> for LookupError {
    fn from(message: String) -> Self {
        Self {
            message,
            permanent: false,
        }
    }
}

impl From<&str> for LookupError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

/// The policy name of a denial because an `exists(...)` could not be
/// answered. The caller may be allowed: the request can be tried again.
pub const LOOKUP_FAILED: &str = "_lookup_failed";

/// The policy name of a denial because an `exists(...)` can never be
/// answered (see [`LookupError::permanent`]). It is an ordinary denial:
/// another try has the same answer.
pub const LOOKUP_INVALID: &str = "_lookup_invalid";

thread_local! {
    /// Set only inside [`with_scoped_resolver`]: the resolver `exists(...)`
    /// uses on this thread in place of the engine's own.
    static SCOPED_RESOLVER: std::cell::Cell<Option<*const (dyn PolicyDataResolver + 'static)>> =
        const { std::cell::Cell::new(None) };
}

/// Run `f` with `exists(...)` in every policy check on this thread
/// answered by `resolver`. A write transaction uses it so a write rule's
/// `exists(...)` reads through the transaction: on SQLite the outer store
/// would take the write connection the transaction holds, and on
/// Postgres it would take a second pool connection and miss the
/// transaction's own writes. Nests; the previous resolver is restored on
/// return and on panic.
pub fn with_scoped_resolver<R>(resolver: &dyn PolicyDataResolver, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<*const (dyn PolicyDataResolver + 'static)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCOPED_RESOLVER.with(|cell| cell.set(self.0));
        }
    }
    // SAFETY: the pointer is only read by `PolicyEngine::resolver` on this
    // thread while `f` runs, and `Restore` removes it before `resolver`'s
    // borrow ends. The engine never keeps the reference past one check.
    let erased: *const (dyn PolicyDataResolver + 'static) =
        unsafe { std::mem::transmute(resolver as *const dyn PolicyDataResolver) };
    let _restore = Restore(SCOPED_RESOLVER.with(|cell| cell.replace(Some(erased))));
    f()
}

// ---------------------------------------------------------------------------
// Per-scan `exists(...)` memoization
// ---------------------------------------------------------------------------

thread_local! {
    /// Active only inside an [`ExistsMemo`] scope. `None` means "don't
    /// memoize" — every other evaluation path (a single row read, a write
    /// check) hits the store directly, exactly as before.
    static EXISTS_MEMO: std::cell::RefCell<Option<HashMap<String, bool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Memoize `exists(...)` results for the duration of one row scan.
///
/// Read policies are evaluated PER ROW, and a tenant gate is typically the
/// same question for every row of the scan — Revtrail's stat tables are gated
/// on
///
/// ```text
/// auth.tenantId == data.orgId && (
///   exists(StripeSubscription where referenceId == data.orgId and status == "active") || …
/// )
/// ```
///
/// which, over a full snapshot, asked the store the same three questions once
/// per row: thousands of identical subqueries per dashboard load, and the
/// dominant cost of the request.
///
/// Scoped rather than global on purpose. The cache lives on the stack of one
/// scan and is dropped with it, so a subscription that lapses is visible on
/// the very next request — a global or TTL cache would make an authorization
/// input stale for a window, which is not a trade worth making for a read
/// gate.
///
/// Keyed on the entity plus the fully-resolved condition values, so two rows
/// with different `orgId` do NOT share an answer. Correctness here is
/// load-bearing: a key that collapsed distinct tenants would leak rows.
pub struct ExistsMemo {
    previous: Option<Option<HashMap<String, bool>>>,
    // The guard must be dropped on the thread that owns the cache.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl ExistsMemo {
    /// Reuse the current scan cache. Only its owner restores the previous cache.
    pub fn scope() -> Self {
        let previous = EXISTS_MEMO.with(|memo| {
            let mut memo = memo.borrow_mut();
            if memo.is_some() {
                None
            } else {
                Some(memo.replace(HashMap::new()))
            }
        });
        Self {
            previous,
            _thread: std::marker::PhantomData,
        }
    }

    /// Start an independent read. Do not reuse answers from an enclosing read.
    pub fn fresh_scope() -> Self {
        let previous = EXISTS_MEMO.with(|memo| memo.borrow_mut().replace(HashMap::new()));
        Self {
            previous: Some(previous),
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for ExistsMemo {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            EXISTS_MEMO.with(|memo| *memo.borrow_mut() = previous);
        }
    }
}

/// Cache key for one `exists(entity, conditions)` question.
///
/// Conditions arrive in AST order, which is stable for a given compiled
/// expression, so no sorting is needed — and sorting would be wrong anyway if
/// it ever collapsed two different orderings that the store treats
/// differently.
fn exists_memo_key(
    entity: &str,
    conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
) -> String {
    let mut key = String::with_capacity(entity.len() + 16 * conditions.len());
    key.push_str(entity);
    for (path, op, value) in conditions {
        key.push('\u{1f}');
        key.push_str(&path.join("."));
        match op {
            ExistsOp::Eq => key.push('='),
            ExistsOp::Ne => key.push_str("!="),
        }
        // Serialized rather than Display'd so a string "1" and a number 1
        // can't collide into the same answer.
        key.push_str(&value.to_string());
    }
    key
}

/// `exists(...)` through the memo when one is active, straight to the store
/// otherwise.
fn resolve_exists(
    resolver: &dyn PolicyDataResolver,
    entity: &str,
    conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
) -> Result<bool, LookupError> {
    let key = EXISTS_MEMO.with(|m| {
        m.borrow()
            .as_ref()
            .map(|_| exists_memo_key(entity, conditions))
    });
    let Some(key) = key else {
        return resolver.entity_exists(entity, conditions);
    };
    if let Some(hit) = EXISTS_MEMO.with(|m| m.borrow().as_ref().and_then(|c| c.get(&key).copied()))
    {
        return Ok(hit);
    }
    // Resolved OUTSIDE the borrow: `entity_exists` reaches the row store,
    // which can re-enter policy evaluation, and holding the RefCell across
    // that would panic. A failed lookup is not kept: the next row asks again.
    let answer = resolver.entity_exists(entity, conditions)?;
    EXISTS_MEMO.with(|m| {
        if let Some(c) = m.borrow_mut().as_mut() {
            c.insert(key, answer);
        }
    });
    Ok(answer)
}

/// Result of a policy check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyResult {
    Allowed,
    Denied { policy_name: String, reason: String },
}

/// Kind of entity access being checked. Drives which `allow_*` expression
/// the engine pulls from each manifest policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityAction {
    Read,
    Insert,
    Update,
    Delete,
}

impl EntityAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

impl PolicyResult {
    pub fn is_allowed(&self) -> bool {
        matches!(self, PolicyResult::Allowed)
    }

    /// Whether the caller is allowed, or the denial of a rule that could
    /// not be answered this time. A read that skips, removes or hides a row
    /// uses this, so that a failed lookup is not taken for a denial.
    pub fn decided(self) -> Result<bool, PolicyResult> {
        if self.is_lookup_failure() {
            Err(self)
        } else {
            Ok(self.is_allowed())
        }
    }

    /// Denied because an `exists(...)` has no answer, now or at all.
    fn is_unanswered(&self) -> bool {
        matches!(
            self,
            PolicyResult::Denied { policy_name, .. }
                if policy_name == LOOKUP_FAILED || policy_name == LOOKUP_INVALID
        )
    }

    /// Denied because the store could not answer an `exists(...)`.
    pub fn is_lookup_failure(&self) -> bool {
        matches!(self, PolicyResult::Denied { policy_name, .. } if policy_name == LOOKUP_FAILED)
    }
}

/// A policy engine that evaluates manifest policies against auth context.
///
/// Policy `allow` expressions are evaluated with simple pattern matching:
/// - `"auth.userId != null"` — requires authenticated user
/// - `"auth.userId == data.authorId"` — requires user matches data field
/// - `"auth.userId == input.authorId"` — requires user matches input field
/// - `"true"` — always allowed
///
/// This is NOT a full expression evaluator. It handles the common patterns
/// from the manifest contract. Complex expressions are treated as denied
/// with a clear message.
pub struct PolicyEngine {
    /// Entity policies bucketed by entity name, built once at `from_manifest`.
    /// Every per-row read check (list / query / snapshot pull / delta pull /
    /// broadcast fanout) needs "the policies for THIS entity" — a flat `Vec`
    /// forced an O(P) scan + a fresh `Vec` allocation on every single row. The
    /// map makes it an O(1) lookup returning a borrowed slice: no scan, no
    /// per-row allocation. (Mirrors the AST cache rationale on `compiled`.)
    entity_policies_by_name: HashMap<String, Vec<ManifestPolicy>>,
    action_policies: Vec<ManifestPolicy>,
    /// Pre-parsed AST for every policy expression, keyed by the raw
    /// expression string. Populated once at `from_manifest`, so per-row
    /// evaluation (list / query / search / the up-to-50k-row snapshot pull)
    /// is a map lookup instead of re-tokenizing + re-parsing the same
    /// constant expression on every single row. `Err` holds a ready-to-
    /// surface parse-error reason so a malformed expression still denies
    /// exactly as the uncached path did.
    compiled: HashMap<String, Result<Arc<Ast>, String>>,
    /// Entity name → its `sync_scope` predicate, for entities that declare
    /// one. Replication-only: see [`PolicyEngine::check_sync_scope`].
    sync_scopes: HashMap<String, String>,
    /// Entity name → field name → declared field type (encrypted fields
    /// left out), for turning a scope
    /// into a row filter a store can run (see
    /// [`PolicyEngine::sync_scope_filter`]).
    field_types: HashMap<String, HashMap<String, String>>,
    /// Entity name → its CRDT counter fields. A write to one adds to the
    /// stored number.
    counter_fields: HashMap<String, Vec<String>>,
    /// Set by the runtime after the row store comes up. None during
    /// boot + in unit tests that don't need `exists(...)` evaluation.
    /// `OnceLock` so set-once semantics are enforced (engine is shared
    /// via Arc across worker threads and a second `set_resolver` call
    /// would silently win the race).
    resolver: OnceLock<Arc<dyn PolicyDataResolver + Send + Sync>>,
}

impl PolicyEngine {
    /// Build a policy engine from a manifest.
    pub fn from_manifest(manifest: &AppManifest) -> Self {
        let mut entity_policies_by_name: HashMap<String, Vec<ManifestPolicy>> = HashMap::new();
        let mut action_policies = Vec::new();

        let mut compiled: HashMap<String, Result<Arc<Ast>, String>> = HashMap::new();
        for policy in &manifest.policies {
            if let Some(entity) = policy.entity.as_deref() {
                entity_policies_by_name
                    .entry(entity.to_string())
                    .or_default()
                    .push(policy.clone());
            }
            if policy.action.is_some() {
                action_policies.push(policy.clone());
            }
            // Pre-parse every expression this policy can present (the base
            // `allow` + all the `allow_*` overrides) so per-row evaluation
            // never re-parses.
            for expr in [
                policy.allow.as_str(),
                policy.allow_read.as_deref().unwrap_or(""),
                policy.allow_insert.as_deref().unwrap_or(""),
                policy.allow_update.as_deref().unwrap_or(""),
                policy.allow_delete.as_deref().unwrap_or(""),
                policy.allow_write.as_deref().unwrap_or(""),
            ] {
                if !expr.is_empty() && !compiled.contains_key(expr) {
                    compiled.insert(expr.to_string(), compile_expr(expr).map(Arc::new));
                }
            }
        }

        // Replication scopes ride the same compile cache as policies — they
        // are evaluated per row on the snapshot/bootstrap path, which is the
        // hottest per-row loop in the system.
        let mut sync_scopes: HashMap<String, String> = HashMap::new();
        for entity in &manifest.entities {
            let Some(expr) = entity.sync_scope.as_deref() else {
                continue;
            };
            let expr = expr.trim();
            if expr.is_empty() {
                continue;
            }
            if !compiled.contains_key(expr) {
                compiled.insert(expr.to_string(), compile_expr(expr).map(Arc::new));
            }
            sync_scopes.insert(entity.name.clone(), expr.to_string());
        }

        let field_types = manifest
            .entities
            .iter()
            .map(|entity| {
                // Encrypted fields are stored as ciphertext: a store cannot
                // compare them, so they are left out.
                let fields = entity
                    .fields
                    .iter()
                    .filter(|f| !f.encrypted)
                    .map(|f| (f.name.clone(), f.field_type.clone()))
                    .chain(std::iter::once(("id".to_string(), "string".to_string())))
                    .collect();
                (entity.name.clone(), fields)
            })
            .collect();

        let counter_fields = manifest
            .entities
            .iter()
            .filter(|entity| entity.crdt)
            .map(|entity| {
                let counters = entity
                    .fields
                    .iter()
                    .filter(|f| f.crdt == Some(pylon_kernel::CrdtAnnotation::Counter))
                    .map(|f| f.name.clone())
                    .collect::<Vec<_>>();
                (entity.name.clone(), counters)
            })
            .filter(|(_, counters)| !counters.is_empty())
            .collect();

        Self {
            entity_policies_by_name,
            action_policies,
            compiled,
            sync_scopes,
            field_types,
            counter_fields,
            resolver: OnceLock::new(),
        }
    }

    /// Is this row inside the caller's replication scope for `entity_name`?
    ///
    /// `Allowed` when the entity declares no scope — the default stays
    /// "replicate everything the caller may read". This is layered ON TOP of
    /// the read policy by the sync paths, never instead of it: a scope is a
    /// bandwidth decision, so narrowing one can only ever remove rows from a
    /// replica, never add them.
    ///
    /// A row with no data (a delete tombstone carrying nothing to test)
    /// evaluates the predicate against `None`, exactly as the read policy
    /// does, so the two agree on how they treat an absent row.
    pub fn check_sync_scope(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        row: Option<&serde_json::Value>,
    ) -> PolicyResult {
        match self.sync_scopes.get(entity_name) {
            None => PolicyResult::Allowed,
            Some(expr) => self.eval_cached(expr, auth, row, None),
        }
    }

    /// Does `row` belong in this caller's replica: inside the sync scope,
    /// and readable? `Err` is the denial of a rule that could not be
    /// answered this time. The caller must then stop or start again: a
    /// client that is told nothing, or told of a delete, keeps wrong rows.
    pub fn in_replica(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        row: Option<&serde_json::Value>,
    ) -> Result<bool, PolicyResult> {
        let scope = self.check_sync_scope(entity_name, auth, row).decided();
        if scope == Ok(false) {
            return Ok(false);
        }
        let read = self.check_entity_read(entity_name, auth, row).decided()?;
        Ok(read && scope?)
    }

    /// Can an update of an `entity_name` row from `pre` to `post` change who
    /// sees it? True when a row field that the entity's read rules or sync
    /// scope read differs between the two, or a rule did not compile. When
    /// false, every caller's read and scope checks give the same result on
    /// both rows, so the sync paths never need `pre` to send a Delete to a
    /// caller who could see the row before the update and cannot after it.
    /// Why the sync relay cannot decide who sees `entity_name`'s changes as
    /// this server does; empty when it can. The relay has no database (so
    /// `exists(...)` cannot resolve, and a negated one would grant
    /// access), receives `encrypted` fields as ciphertext, and checks read
    /// rules but not sync scopes. A read rule that does not compile counts
    /// too.
    pub fn relay_limits(&self, entity_name: &str, encrypted: &[String]) -> Vec<String> {
        let mut limits = Vec::new();
        if self.sync_scopes.contains_key(entity_name) {
            limits.push(format!("{entity_name} has a sync scope"));
        }
        let mut paths = Vec::new();
        for policy in self.entity_policies_for(entity_name) {
            let expr = Self::expr_for(policy, EntityAction::Read);
            if expr.is_empty() {
                continue;
            }
            let Some(Ok(ast)) = self.compiled.get(expr) else {
                limits.push(format!("policy {} does not compile", policy.name));
                continue;
            };
            if ast_contains_exists(ast) {
                limits.push(format!("policy {} uses exists()", policy.name));
            }
            paths.clear();
            ast.row_paths(&mut paths);
            let mut fields: Vec<&str> = Vec::new();
            for path in &paths {
                match path.first() {
                    Some(field) if encrypted.contains(field) => fields.push(field),
                    // The whole row, encrypted fields included.
                    None if !encrypted.is_empty() => {
                        fields.extend(encrypted.iter().map(String::as_str))
                    }
                    _ => {}
                }
            }
            fields.sort_unstable();
            fields.dedup();
            for field in fields {
                limits.push(format!(
                    "policy {} reads the encrypted field {entity_name}.{field}",
                    policy.name
                ));
            }
        }
        limits
    }

    pub fn update_can_change_visibility(
        &self,
        entity_name: &str,
        pre: &serde_json::Value,
        post: &serde_json::Value,
    ) -> bool {
        let read_rules = self
            .entity_policies_for(entity_name)
            .iter()
            .map(|policy| Self::expr_for(policy, EntityAction::Read));
        let scope = self.sync_scopes.get(entity_name).map(String::as_str);
        let mut paths = Vec::new();
        for expr in read_rules.chain(scope) {
            if expr.is_empty() {
                continue;
            }
            let Some(Ok(ast)) = self.compiled.get(expr) else {
                return true;
            };
            paths.clear();
            ast.row_paths(&mut paths);
            if paths
                .iter()
                .any(|path| row_value_at(pre, path) != row_value_at(post, path))
            {
                return true;
            }
        }
        false
    }

    /// The caller's replication scope for `entity_name` as a filter a store
    /// can run in its scan: it keeps every row [`Self::check_sync_scope`]
    /// allows, and may keep more, so the caller still checks each row it
    /// reads. The parts that do not depend on the row (`auth`, roles,
    /// `exists` without `data`) are decided now. `None` when the entity
    /// declares no scope.
    pub fn sync_scope_filter(
        &self,
        entity_name: &str,
        auth: &AuthContext,
    ) -> Option<pylon_kernel::row_filter::RowFilter> {
        let expr = self.sync_scopes.get(entity_name)?;
        let Some(Ok(ast)) = self.compiled.get(expr.as_str()) else {
            // A scope that does not parse denies every row.
            return Some(pylon_kernel::row_filter::RowFilter::Nothing);
        };
        let env = EvalEnv {
            auth,
            data: None,
            input: None,
            resolver: self.resolver(),
            now_epoch: pylon_kernel::util::now_epoch_secs(),
            now: std::cell::OnceCell::new(),
            lookup_error: std::cell::RefCell::new(None),
        };
        let filter = ScopeFilter {
            env: &env,
            entity: entity_name,
            field_types: &self.field_types,
        };
        Some(filter.build(ast, true))
    }

    /// Does `entity_name` declare a replication scope at all? Lets a caller
    /// skip per-row evaluation entirely on the common unscoped path.
    pub fn has_sync_scope(&self, entity_name: &str) -> bool {
        self.sync_scopes.contains_key(entity_name)
    }

    /// True when `entity_name` declares a `sync_scope` whose evaluation
    /// depends on live DB state (`exists(...)`) or wall-clock time (`now` /
    /// `ago(...)`). Live delete fanout uses this so a delete is not suppressed
    /// when post-delete DB state or clock drift makes the scope evaluate false.
    pub fn sync_scope_is_dynamic(&self, entity_name: &str) -> bool {
        let Some(expr) = self.sync_scopes.get(entity_name) else {
            return false;
        };
        match self.compiled.get(expr.as_str()) {
            Some(Ok(ast)) => ast.uses_exists_or_clock(),
            _ => false,
        }
    }

    /// The caller's read policy for `entity_name` as a store-side
    /// [`pylon_kernel::row_filter::RowFilter`]: it keeps at least every row
    /// [`Self::check_entity_read`] allows, and may keep more, so callers still
    /// run `check_entity_read` per returned row.
    ///
    /// Returns:
    /// - `RowFilter::All` for an unscoped admin (`is_admin` with no active
    ///   tenant) or when the compiled read rules allow every row.
    /// - `RowFilter::Nothing` on default-deny (no policy or no read rule),
    ///   malformed expressions, or caller-only checks that evaluate false.
    /// - A narrowed `RowFilter` combining all read policies on the entity
    ///   with AND, matching [`Self::check_entity_read`].
    pub fn read_policy_filter(
        &self,
        entity_name: &str,
        auth: &AuthContext,
    ) -> pylon_kernel::row_filter::RowFilter {
        use pylon_kernel::row_filter::RowFilter;
        if auth.is_unscoped_admin() {
            return RowFilter::All;
        }
        let policies = self.entity_policies_for(entity_name);
        if policies.is_empty() {
            return RowFilter::Nothing;
        }
        let env = EvalEnv {
            auth,
            data: None,
            input: None,
            resolver: self.resolver(),
            now_epoch: pylon_kernel::util::now_epoch_secs(),
            now: std::cell::OnceCell::new(),
            lookup_error: std::cell::RefCell::new(None),
        };
        let scope_filter = ScopeFilter {
            env: &env,
            entity: entity_name,
            field_types: &self.field_types,
        };
        let mut any_rule = false;
        let mut combined = RowFilter::All;
        for policy in policies {
            let expr = Self::expr_for(policy, EntityAction::Read);
            if expr.is_empty() {
                continue;
            }
            any_rule = true;
            let Some(Ok(ast)) = self.compiled.get(expr) else {
                // Malformed or uncompiled expression denies every row.
                return RowFilter::Nothing;
            };
            combined = RowFilter::and(combined, scope_filter.build(ast, true));
            if combined == RowFilter::Nothing {
                return RowFilter::Nothing;
            }
        }
        if !any_rule {
            return RowFilter::Nothing;
        }
        combined
    }

    /// Combine [`Self::read_policy_filter`] and (when `include_sync_scope` is
    /// true) [`Self::sync_scope_filter`] into an optional store-side filter.
    /// Returns `None` when the combined filter is `RowFilter::All` (nothing to
    /// push down), or `Some(filter)` otherwise (including
    /// `Some(RowFilter::Nothing)` so callers can short-circuit to empty).
    pub fn effective_read_filter(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        include_sync_scope: bool,
    ) -> Option<pylon_kernel::row_filter::RowFilter> {
        use pylon_kernel::row_filter::RowFilter;
        let mut filter = self.read_policy_filter(entity_name, auth);
        if include_sync_scope {
            if let Some(scope) = self.sync_scope_filter(entity_name, auth) {
                filter = RowFilter::and(filter, scope);
            }
        }
        match filter {
            RowFilter::All => None,
            other => Some(other),
        }
    }

    /// The default-deny denial reason, with a casing hint when the name
    /// differs only by case from an entity that does have a policy.
    ///
    /// Entity names are case-sensitive, so `GET /api/entities/item` against a
    /// schema that declares `Item` lands on default-deny. The plain message
    /// then tells the caller to register a policy for "item", which is the
    /// wrong fix: the entity does not exist, and a policy for it never will
    /// help. Agents follow that instruction literally and get stuck. Naming
    /// the entity that does exist turns a dead end into a one-character fix.
    fn default_deny_reason(&self, entity_name: &str) -> String {
        if let Some(actual) = self
            .entity_policies_by_name
            .keys()
            .find(|known| known.eq_ignore_ascii_case(entity_name))
        {
            return format!(
                "No entity named \"{entity_name}\". Did you mean \"{actual}\"? Entity names are case-sensitive."
            );
        }
        format!(
            "No policy registered for entity \"{entity_name}\" — default-deny refuses access. Register a policy via policy({{entity: \"{entity_name}\", ...}}) or `policy({{entity: \"{entity_name}\", allow: \"true\"}})` for an intentionally-public entity."
        )
    }

    /// The policies registered for `entity_name` as a borrowed slice — O(1),
    /// no allocation. Empty slice when none are registered (the default-deny
    /// path keys off `is_empty()`).
    fn entity_policies_for(&self, entity_name: &str) -> &[ManifestPolicy] {
        self.entity_policies_by_name
            .get(entity_name)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Evaluate a policy expression using the pre-parsed AST cache. Falls
    /// back to parsing on the fly only if the expression was never
    /// registered (shouldn't happen — `from_manifest` compiles them all).
    fn eval_cached(
        &self,
        expr: &str,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
        input: Option<&serde_json::Value>,
    ) -> PolicyResult {
        match self.compiled.get(expr) {
            Some(Ok(ast)) => evaluate_ast(ast, auth, data, input, self.resolver()),
            Some(Err(reason)) => PolicyResult::Denied {
                policy_name: String::new(),
                reason: reason.clone(),
            },
            None => evaluate_allow_inner(expr, auth, data, input, self.resolver()),
        }
    }

    /// Wire a `PolicyDataResolver` into the engine so `exists(...)`
    /// predicates can hit the row store. Call once after the store
    /// has been constructed at runtime boot. Subsequent calls are
    /// silently no-op'd (OnceLock semantics) so a re-init in a hot-
    /// reload scenario doesn't tear down the existing resolver.
    pub fn set_resolver(&self, resolver: Arc<dyn PolicyDataResolver + Send + Sync>) {
        let _ = self.resolver.set(resolver);
    }

    fn resolver(&self) -> Option<&dyn PolicyDataResolver> {
        if let Some(scoped) = SCOPED_RESOLVER.with(|cell| cell.get()) {
            // SAFETY: see `with_scoped_resolver`; the pointer is live for
            // the whole scope, which encloses this check.
            return Some(unsafe { &*scoped });
        }
        self.resolver
            .get()
            .map(|a| a.as_ref() as &dyn PolicyDataResolver)
    }

    /// Which kind of entity access is being checked. Lets the engine pick
    /// the most specific `allow_*` expression from a manifest policy and
    /// fall back through the override chain when no specific rule is set.
    fn expr_for<'a>(policy: &'a ManifestPolicy, action: EntityAction) -> &'a str {
        // Resolution order (most specific first):
        //   read   → allow_read                      → allow
        //   insert → allow_insert → allow_write      → allow
        //   update → allow_update → allow_write      → allow
        //   delete → allow_delete → allow_write      → allow
        //
        // An empty string means "no expression provided" → falls through.
        let pick = |primary: &'a Option<String>, secondary: &'a Option<String>| -> &'a str {
            if let Some(s) = primary.as_deref() {
                if !s.is_empty() {
                    return s;
                }
            }
            if let Some(s) = secondary.as_deref() {
                if !s.is_empty() {
                    return s;
                }
            }
            policy.allow.as_str()
        };
        match action {
            EntityAction::Read => pick(&policy.allow_read, &None),
            EntityAction::Insert => pick(&policy.allow_insert, &policy.allow_write),
            EntityAction::Update => pick(&policy.allow_update, &policy.allow_write),
            EntityAction::Delete => pick(&policy.allow_delete, &policy.allow_write),
        }
    }

    fn check_entity(
        &self,
        entity_name: &str,
        action: EntityAction,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
    ) -> PolicyResult {
        // Admin bypasses all policies — EXCEPT a READ by an admin who has
        // selected a tenant. PYLON_ADMIN_TOKEN sessions, the user-row admin
        // field (`auth.user.adminField`), the PYLON_ADMIN_EMAILS allowlist,
        // and the Studio admin cookie all set is_admin so migrations /
        // Studio / ops scripts work without a wildcard policy.
        //
        // But an admin signed into the product UI with an org selected
        // (tenant_id set on the session) is operating *as* that tenant. If
        // the bypass also fired for their reads, every OTHER tenant's rows
        // would be served into their entity-API responses and streamed into
        // their browser sync replica — a cross-tenant data leak (an admin
        // of org A sees org B's recordings, invoices, viewers, …). The
        // row-level `auth.tenantId == data.orgId` predicate the app already
        // wrote is exactly the fence that should scope them, so for reads
        // with an active tenant we DON'T bypass — we evaluate the policy
        // like any tenant member. Admins with NO active tenant (operator
        // CLI, Studio's cross-tenant view) keep the full read bypass.
        //
        // Writes keep the unconditional bypass: they're tenant-stamped by
        // TenantScopePlugin and operator write tooling relies on it. The
        // cross-tenant *read* exposure is the boundary fixed here
        // (2026-06-04: admin-with-tenant sync/entity-API leak).
        let admin_read_scoped_to_tenant =
            matches!(action, EntityAction::Read) && auth.tenant_id().is_some();
        if auth.is_admin && !admin_read_scoped_to_tenant {
            return PolicyResult::Allowed;
        }

        let policies = self.entity_policies_for(entity_name);

        // Default-deny: an entity with NO policy is admin-only. The
        // alternative (default-allow) is the same Supabase RLS footgun
        // — devs ship with PII tables wide open because they forgot to
        // write a policy. Apps that genuinely want a public entity
        // declare `policy({entity: "X", allow: "true"})` explicitly.
        //
        // Framework tables (underscore-prefixed: `_Connection`,
        // `_CronLease`, …) are no exception. They used to bypass this
        // gate on the assumption that every route refused them, and the
        // query, lookup, aggregate and graph routes did not, so anyone
        // could list every user's `_Connection` rows. The framework reads
        // and writes these tables through the store, never this engine.
        if policies.is_empty() {
            return PolicyResult::Denied {
                policy_name: "_default_deny".into(),
                reason: self.default_deny_reason(entity_name),
            };
        }

        // Each policy on this entity acts as an additional gate. We
        // need at least ONE policy with an applicable allow expression
        // that evaluates true; an action with NO matching expression
        // anywhere defaults to deny (closes the second Supabase-style
        // hole where partial policies — `allowRead` only — silently
        // permitted writes).
        let mut any_rule_for_action = false;
        for policy in policies {
            let expr = Self::expr_for(policy, action);
            if expr.is_empty() {
                continue;
            }
            any_rule_for_action = true;
            match self.eval_cached(expr, auth, data, None) {
                failed if failed.is_unanswered() => return failed,
                PolicyResult::Denied { .. } => {
                    return PolicyResult::Denied {
                        policy_name: policy.name.clone(),
                        reason: format!(
                            "Policy \"{}\" denied ({}): {}",
                            policy.name,
                            action.as_str(),
                            expr
                        ),
                    };
                }
                PolicyResult::Allowed => {}
            }
        }

        if !any_rule_for_action {
            return PolicyResult::Denied {
                policy_name: "_default_deny".into(),
                reason: format!(
                    "Entity \"{entity_name}\" has policies but no rule covering action \"{}\" — default-deny refuses access. Add allow{} (or a wildcard `allow`) to one of the entity's policies.",
                    action.as_str(),
                    match action {
                        EntityAction::Read => "Read",
                        EntityAction::Insert => "Insert",
                        EntityAction::Update => "Update",
                        EntityAction::Delete => "Delete",
                    }
                ),
            };
        }

        PolicyResult::Allowed
    }

    /// Check if an entity read is allowed for the given auth context.
    /// `data` is the row being accessed (for field-level checks).
    pub fn check_entity_read(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
    ) -> PolicyResult {
        self.check_entity(entity_name, EntityAction::Read, auth, data)
    }

    /// Pre-check for bulk scans (cursor pagination, filtered queries)
    /// where the handler will apply per-row filtering downstream and
    /// only needs to know whether the policy hard-denies the whole
    /// entity for this caller.
    ///
    /// Semantics:
    ///   - Hard-deny (`allow: "false"`, default-deny for missing rule)
    ///     → Denied. Handler returns 403; row filtering is skipped.
    ///   - Data-independent expressions (e.g. `auth.userId != null`)
    ///     → evaluated normally with `data: None` — if false, Denied.
    ///   - Data-dependent expressions (anything referencing `data.X`)
    ///     → Allowed. Handler scans the entity and per-row filtering
    ///     drops rows the caller can't read. Without this special
    ///     case, the data-less evaluation would treat `data.X` as
    ///     Null, `auth.Y == Null` resolves to false, and EVERY tenant-
    ///     scoped read policy hard-denied the whole cursor — every
    ///     dashboard using `db.useQuery("TenantThing")` got 403 +
    ///     empty replica. The per-row filter inside the cursor
    ///     handler is the real security boundary; this pre-check
    ///     just lets us short-circuit when no policy could possibly
    ///     permit a row regardless of its contents.
    ///
    /// Admin bypasses the scan pre-check — EXCEPT an admin with an active
    /// tenant, who is scoped to that tenant on bulk reads (same boundary as
    /// `check_entity_read`). When scoped, a data-dependent tenant predicate
    /// (`auth.tenantId == data.orgId`) still defers to per-row filtering
    /// below, so the entity is scanned and the per-row read fence drops the
    /// foreign rows. Admins with no active tenant (operator / Studio) keep
    /// the bypass.
    pub fn check_entity_scan(&self, entity_name: &str, auth: &AuthContext) -> PolicyResult {
        if auth.is_admin && auth.tenant_id().is_none() {
            return PolicyResult::Allowed;
        }

        let policies = self.entity_policies_for(entity_name);

        // Default-deny mirrors check_entity (kept in sync with that
        // method's branch, framework tables included).
        if policies.is_empty() {
            return PolicyResult::Denied {
                policy_name: "_default_deny".into(),
                reason: self.default_deny_reason(entity_name),
            };
        }

        let mut any_rule_for_action = false;
        for policy in policies {
            let expr = Self::expr_for(policy, EntityAction::Read);
            if expr.is_empty() {
                continue;
            }
            any_rule_for_action = true;
            // Skip per-row predicates at scan-time. If the rule references a
            // row field (`data.` or its `existing.` alias), it's filterable —
            // the caller runs the full check per row. Otherwise evaluate now
            // and surface the result, so `allow: "false"` and missing-auth
            // gates (`auth.userId != null`) still 403 early. (A row-less `now`
            // gate has neither prefix and is correctly evaluated here.)
            if expr.contains("data.") || expr.contains("existing.") {
                continue;
            }
            match self.eval_cached(expr, auth, None, None) {
                failed if failed.is_unanswered() => return failed,
                PolicyResult::Denied { .. } => {
                    return PolicyResult::Denied {
                        policy_name: policy.name.clone(),
                        reason: format!("Policy \"{}\" denied (read scan): {}", policy.name, expr),
                    };
                }
                PolicyResult::Allowed => {}
            }
        }

        if !any_rule_for_action {
            return PolicyResult::Denied {
                policy_name: "_default_deny".into(),
                reason: format!(
                    "Entity \"{entity_name}\" has policies but no rule covering action \"read\" — default-deny refuses access. Add allowRead (or a wildcard `allow`) to one of the entity's policies."
                ),
            };
        }

        PolicyResult::Allowed
    }

    /// Aggregates require a read policy that does not depend on a row.
    pub fn check_entity_read_aggregate(&self, entity: &str, auth: &AuthContext) -> PolicyResult {
        if auth.is_admin && auth.tenant_id().is_none() {
            return PolicyResult::Allowed;
        }
        for policy in self.entity_policies_for(entity) {
            let expr = Self::expr_for(policy, EntityAction::Read);
            if expr.is_empty() {
                continue;
            }
            if !matches!(self.compiled.get(expr), Some(Ok(ast)) if !ast.uses_row()) {
                return PolicyResult::Denied {
                    policy_name: policy.name.clone(),
                    reason: "Search requires a row-independent read policy".into(),
                };
            }
        }
        self.check_entity_read(entity, auth, None)
    }

    /// True if the entity's READ policy can NEVER permit any row for ANY
    /// caller — an explicit deny (`allowRead: "false"` on every read rule).
    ///
    /// Unlike [`Self::check_entity_scan`], this does NOT bypass for admin.
    /// It answers a narrower question — "should this entity ever be BULK-
    /// replicated into a client snapshot?" — and the answer for an
    /// explicitly deny-all table is NO, even for an admin. Admins still read
    /// such a table via `/api/entities` or a server function (where the
    /// admin bypass applies); they just don't get the whole table streamed
    /// into their browser replica on every connect. This is what keeps a
    /// large append-only deny-all table (e.g. an audit log) out of the sync
    /// snapshot regardless of caller — without it, an admin session pulls
    /// the entire ever-growing table every snapshot, which (with the
    /// no-id-ceiling pager) never converges → a since=0 resync storm.
    pub fn is_read_statically_denied(&self, entity_name: &str) -> bool {
        let read_exprs: Vec<&str> = self
            .entity_policies_for(entity_name)
            .iter()
            .map(|p| Self::expr_for(p, EntityAction::Read))
            .filter(|e| !e.is_empty())
            .collect();
        // No read rule at all → default-deny, which is per-caller and admin
        // bypasses; that's not a deliberate "never sync" marker, so don't
        // exclude it here.
        if read_exprs.is_empty() {
            return false;
        }
        // Every read rule is a literal `false` → no caller, admin included,
        // can ever read a row, so it must never be bulk-snapshotted.
        read_exprs.iter().all(|e| e.trim() == "false")
    }

    /// Check if an entity write (insert/update/delete) is allowed.
    ///
    /// `data` is the incoming payload (for insert/update) or the existing row
    /// (for delete). Delegates to the specific insert/update/delete path
    /// when the caller knows the operation; kept as a generic entry point
    /// for legacy call sites that don't discriminate.
    pub fn check_entity_write(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
    ) -> PolicyResult {
        self.check_entity(entity_name, EntityAction::Insert, auth, data)
    }

    /// Check if an entity insert is allowed. `data` is the incoming row.
    pub fn check_entity_insert(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
    ) -> PolicyResult {
        self.check_entity(entity_name, EntityAction::Insert, auth, data)
    }

    /// Check if an entity update is allowed.
    ///
    /// `existing` is the stored row. `patch` is the set of columns the write
    /// changes (the PATCH body, the sync-push `data`, or the FK column a link
    /// sets). A counter field in it holds the amount to add.
    ///
    /// The update rule must hold for the row before the write AND for the
    /// row after it. This is how a Postgres RLS `USING` clause behaves when
    /// it also serves as the `WITH CHECK` clause.
    ///
    /// 1. The rule runs with `data.*` (and its alias `existing.*`) bound to
    ///    the stored row. This stops a caller from editing a row it can't
    ///    edit.
    /// 2. The rule runs again with both names bound to the stored row with
    ///    `patch` applied (see [`merge_update_row`]). This stops a caller
    ///    from moving a row it can edit out of its scope, for example
    ///    `{"orgId": "<other org>"}` under `auth.tenantId == data.orgId`.
    ///    An insert of the resulting row gets the same check.
    ///
    /// A state change the rule forbids for the new row (for example
    /// `data.status == "draft"` and an edit that publishes) is denied. Do
    /// that change in a server function.
    ///
    /// When `patch` is `None` only pass 1 runs.
    pub fn check_entity_update(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        existing: Option<&serde_json::Value>,
        patch: Option<&serde_json::Value>,
    ) -> PolicyResult {
        let counters = self
            .counter_fields
            .get(entity_name)
            .map_or(&[][..], Vec::as_slice);
        self.check_update(entity_name, auth, existing, patch, counters)
    }

    /// [`Self::check_entity_update`] for a CRDT merge. `columns` holds the
    /// values the changed columns have after the merge, a counter's total
    /// included.
    pub fn check_entity_merge(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        existing: Option<&serde_json::Value>,
        columns: &serde_json::Value,
    ) -> PolicyResult {
        self.check_update(entity_name, auth, existing, Some(columns), &[])
    }

    fn check_update(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        existing: Option<&serde_json::Value>,
        patch: Option<&serde_json::Value>,
        counters: &[String],
    ) -> PolicyResult {
        let before = self.check_entity(entity_name, EntityAction::Update, auth, existing);
        if !before.is_allowed() {
            return before;
        }
        let Some(patch) = patch else {
            return before;
        };
        let after = merge_update_row(existing, patch, counters);
        match self.check_entity(entity_name, EntityAction::Update, auth, Some(&after)) {
            PolicyResult::Allowed => PolicyResult::Allowed,
            PolicyResult::Denied {
                policy_name,
                reason,
            } => PolicyResult::Denied {
                policy_name,
                reason: format!("{reason} (checked against the row after the update)"),
            },
        }
    }

    /// Check if an entity delete is allowed. `data` is the row about to be
    /// removed so delete-gates can look at the row's author/tenant fields.
    pub fn check_entity_delete(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        data: Option<&serde_json::Value>,
    ) -> PolicyResult {
        self.check_entity(entity_name, EntityAction::Delete, auth, data)
    }

    /// Whether the update (or, with `delete`, the delete) rules refuse the
    /// caller for any row: a rule that does not read the row denies, or there
    /// is no rule. The answer says nothing about one row.
    pub fn write_denied_for_every_row(
        &self,
        entity_name: &str,
        auth: &AuthContext,
        delete: bool,
    ) -> bool {
        if auth.is_unscoped_admin() {
            return false;
        }
        let action = if delete {
            EntityAction::Delete
        } else {
            EntityAction::Update
        };
        let mut any_rule = false;
        for policy in self.entity_policies_for(entity_name) {
            let expr = Self::expr_for(policy, action);
            if expr.is_empty() {
                continue;
            }
            any_rule = true;
            let uses_row = matches!(self.compiled.get(expr), Some(Ok(ast)) if ast.uses_row());
            if !uses_row && !self.eval_cached(expr, auth, None, None).is_allowed() {
                return true;
            }
        }
        !any_rule
    }

    /// Check if an action execution is allowed.
    /// `input` is the action input data.
    pub fn check_action(
        &self,
        action_name: &str,
        auth: &AuthContext,
        input: Option<&serde_json::Value>,
    ) -> PolicyResult {
        if auth.is_admin {
            return PolicyResult::Allowed;
        }

        let policies: Vec<&ManifestPolicy> = self
            .action_policies
            .iter()
            .filter(|p| p.action.as_deref() == Some(action_name))
            .collect();

        if policies.is_empty() {
            return PolicyResult::Allowed;
        }

        for policy in &policies {
            match self.eval_cached(&policy.allow, auth, None, input) {
                failed if failed.is_unanswered() => return failed,
                PolicyResult::Denied { .. } => {
                    return PolicyResult::Denied {
                        policy_name: policy.name.clone(),
                        reason: format!("Policy \"{}\" denied: {}", policy.name, policy.allow),
                    };
                }
                PolicyResult::Allowed => {}
            }
        }

        PolicyResult::Allowed
    }
}

/// Parse a comma-separated list of quoted strings (single or double quotes).
///
/// `"a", 'b,c', "d"` → `["a", "b,c", "d"]`. Respects quote boundaries so a
/// comma inside a quoted string is treated as part of the string, not a
/// separator. Used for `hasAnyRole` so role names containing commas aren't
/// silently split. Returns an error on unterminated strings or unquoted
/// tokens.
#[cfg(test)]
fn parse_quoted_string_list(s: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Skip whitespace and commas between items.
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            return Err(format!(
                "expected quoted string at byte {i}, got {:?}",
                quote as char
            ));
        }
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err("unterminated quoted string".into());
        }
        let piece = &s[start..i];
        out.push(piece.to_string());
        i += 1; // skip closing quote
    }
    Ok(out)
}

/// Evaluate an `allow` expression against auth context and data.
///
/// Supports the following grammar (informal):
/// ```text
///   expr    := or
///   or      := and ("||" and)*
///   and     := not ("&&" not)*
///   not     := "!" not | primary
///   primary := "true" | "false"
///            | "(" expr ")"
///            | call
///            | path (("==" | "!=") atom)?
///   atom    := "null" | "true" | "false" | string | path
///   call    := "auth.hasRole" "(" string ")"
///            | "auth.hasAnyRole" "(" string ("," string)* ")"
///   path    := IDENT ("." IDENT)*    // auth.userId, data.author.id, etc.
/// ```
/// Existing primitives (`auth.userId != null`, `auth.isAdmin`,
/// `auth.hasRole(...)`, `auth.hasAnyRole(...)`, `auth.userId == data.<path>`)
/// are special cases of the grammar; old schemas keep working unchanged.
/// Back-compat wrapper used by call sites that don't have a resolver.
/// New code should call `evaluate_allow_inner` directly.
#[cfg(test)]
fn evaluate_allow(
    expr: &str,
    auth: &AuthContext,
    data: Option<&serde_json::Value>,
    input: Option<&serde_json::Value>,
) -> PolicyResult {
    evaluate_allow_inner(expr, auth, data, input, None)
}

/// The row an update produces: `existing` with each top-level key of
/// `patch` written over it. This matches how every store applies an update
/// (one column per top-level key, `null` clears the column). A field named in
/// `counters` is a CRDT counter: the patch number is added to the stored one,
/// and `null` sets it to 0. A non-object `patch` is ignored, and a missing
/// `existing` row yields the patch alone.
pub fn merge_update_row(
    existing: Option<&serde_json::Value>,
    patch: &serde_json::Value,
    counters: &[String],
) -> serde_json::Value {
    let mut out = match existing {
        Some(serde_json::Value::Object(m)) => m.clone(),
        _ => serde_json::Map::new(),
    };
    if let serde_json::Value::Object(p) = patch {
        for (k, v) in p {
            // The row id never changes on update.
            if k == "id" && out.contains_key("id") {
                continue;
            }
            let value = if counters.contains(k) {
                add_to_counter(out.get(k), v)
            } else {
                v.clone()
            };
            out.insert(k.clone(), value);
        }
    }
    serde_json::Value::Object(out)
}

fn add_to_counter(
    stored: Option<&serde_json::Value>,
    delta: &serde_json::Value,
) -> serde_json::Value {
    if delta.is_null() {
        return 0.into();
    }
    let stored = stored.filter(|v| !v.is_null());
    if let Some(sum) = delta
        .as_i64()
        .zip(stored.map_or(Some(0), serde_json::Value::as_i64))
        .and_then(|(a, b)| a.checked_add(b))
    {
        return sum.into();
    }
    match (
        delta.as_f64(),
        stored.map_or(Some(0.0), serde_json::Value::as_f64),
    ) {
        (Some(a), Some(b)) => (a + b).into(),
        // The store refuses a value that is not a number.
        _ => delta.clone(),
    }
}

/// Evaluate a single policy expression against an explicit context —
/// the dry-run entry point behind `pylon policy test`. Same tokenizer,
/// parser, and evaluator as production enforcement, so an expression
/// that passes here behaves identically inside a deployed policy (the
/// one exception: the `existing(...)` resolver isn't wired, matching
/// how data-independent checks run). Parse errors surface as Denied
/// with the parser's reason, exactly as enforcement treats them.
pub fn evaluate_expression(
    expr: &str,
    auth: &AuthContext,
    data: Option<&serde_json::Value>,
    input: Option<&serde_json::Value>,
) -> PolicyResult {
    evaluate_allow_inner(expr, auth, data, input, None)
}

/// Dry-run an update rule the way enforcement runs it: once against the
/// stored row, then against the row after `patch` (see
/// [`PolicyEngine::check_entity_update`]). Both must pass.
pub fn evaluate_update_expression(
    expr: &str,
    auth: &AuthContext,
    existing: Option<&serde_json::Value>,
    patch: &serde_json::Value,
    input: Option<&serde_json::Value>,
) -> PolicyResult {
    let before = evaluate_allow_inner(expr, auth, existing, input, None);
    if !before.is_allowed() {
        return before;
    }
    let after = merge_update_row(existing, patch, &[]);
    match evaluate_allow_inner(expr, auth, Some(&after), input, None) {
        PolicyResult::Allowed => PolicyResult::Allowed,
        PolicyResult::Denied {
            policy_name,
            reason,
        } => PolicyResult::Denied {
            policy_name,
            reason: format!("{reason} (checked against the row after the update)"),
        },
    }
}

/// How far a row filter widens a bound read from the clock (`ago(...)`,
/// `now`). The filter is built once per page and the row check runs later
/// with a later `now`; the filter must not drop a row the check keeps.
const CLOCK_SLACK_SECS: i64 = 3600;

/// Builds a [`pylon_kernel::row_filter::RowFilter`] from a scope: see
/// [`PolicyEngine::sync_scope_filter`].
struct ScopeFilter<'a> {
    env: &'a EvalEnv<'a>,
    entity: &'a str,
    field_types: &'a HashMap<String, HashMap<String, String>>,
}

impl ScopeFilter<'_> {
    /// A filter for `ast`. With `keep_more` it keeps at least every row
    /// `ast` allows; without (under a `!`) it keeps at most those rows.
    /// What cannot be expressed becomes "every row" or "no row" to match.
    fn build(&self, ast: &Ast, keep_more: bool) -> pylon_kernel::row_filter::RowFilter {
        use pylon_kernel::row_filter::RowFilter;
        let unknown = || {
            if keep_more {
                RowFilter::All
            } else {
                RowFilter::Nothing
            }
        };
        if !ast.uses_row() {
            let result = self.env.eval(ast);
            // The row check decides when a lookup failed.
            if self.env.lookup_error.take().is_some() {
                return unknown();
            }
            return match result {
                EvalResult::True => RowFilter::All,
                EvalResult::False(_) => RowFilter::Nothing,
            };
        }
        match ast {
            Ast::Not(inner) => RowFilter::negate(self.build(inner, !keep_more)),
            Ast::And(l, r) => RowFilter::and(self.build(l, keep_more), self.build(r, keep_more)),
            Ast::Or(l, r) => RowFilter::or(self.build(l, keep_more), self.build(r, keep_more)),
            Ast::Eq(l, r) => self.compare(l, r, Ordering::Equal, false, keep_more),
            Ast::Neq(l, r) => {
                RowFilter::negate(self.compare(l, r, Ordering::Equal, false, !keep_more))
            }
            Ast::Lt(l, r) => self.compare(l, r, Ordering::Less, false, keep_more),
            Ast::Lte(l, r) => self.compare(l, r, Ordering::Less, true, keep_more),
            Ast::Gt(l, r) => self.compare(l, r, Ordering::Greater, false, keep_more),
            Ast::Gte(l, r) => self.compare(l, r, Ordering::Greater, true, keep_more),
            Ast::Exists { entity, conditions } => {
                self.exists(entity, conditions).unwrap_or_else(unknown)
            }
            _ => unknown(),
        }
    }

    /// The scanned entity's column `data.<name>`, with its field type.
    fn column<'b>(&self, ast: &'b Ast) -> Option<(&'b str, &str)> {
        let Ast::Path(parts) = ast else { return None };
        let [root, name] = parts.as_slice() else {
            return None;
        };
        if root != "data" && root != "existing" {
            return None;
        }
        let ty = self.field_types.get(self.entity)?.get(name)?;
        Some((name.as_str(), ty.as_str()))
    }

    /// `l <ord> r` (or-equal with `or_equal`), one side a column and the
    /// other a value known now.
    fn compare(
        &self,
        l: &Ast,
        r: &Ast,
        ord: Ordering,
        or_equal: bool,
        keep_more: bool,
    ) -> pylon_kernel::row_filter::RowFilter {
        use pylon_kernel::row_filter::{CompareAs, CompareOp, RowFilter};
        let unknown = if keep_more {
            RowFilter::All
        } else {
            RowFilter::Nothing
        };
        // Column on the left: `value <op> column` is `column <flipped op> value`.
        let (column, value_ast, ord) = match (self.column(l), self.column(r)) {
            (Some(c), None) if !r.uses_row() => (c, r, ord),
            (None, Some(c)) if !l.uses_row() => (c, l, ord.reverse()),
            _ => return unknown,
        };
        let (name, field_type) = column;
        let compare_as = match field_type {
            "string" | "richtext" => CompareAs::Text,
            t if t.starts_with("id(") => CompareAs::Text,
            "int" | "float" => CompareAs::Number,
            "bool" => CompareAs::Bool,
            "datetime" => CompareAs::Time,
            _ => return unknown,
        };
        let value = self.env.value_of(value_ast);
        // A caller without the `auth.*` value equals no row. Under a `!` the
        // evaluator still denies the empty column, so nothing is known here.
        if ord == Ordering::Equal && unset_auth_value(value_ast, &value, &Ast::Bool(true)) {
            return if keep_more {
                RowFilter::Nothing
            } else {
                RowFilter::IsNull(name.to_string())
            };
        }
        // The policy evaluator compares numbers as IEEE-754 `f64`, where
        // integers >= 2^53 lose exact precision (e.g. 2^53 + 1 rounds to
        // 2^53). SQLite/Postgres `int` columns store exact 64-bit integers,
        // so pushing down `|n| >= 2^53` on an `int` column could exclude a
        // row that `f64` equality allows. Leave those to the per-row check.
        const MAX_EXACT_F64_INT: f64 = 9_007_199_254_740_992.0;
        if ord == Ordering::Equal {
            // `values_eq`: null equals only null; a string equals the same
            // string; numbers compare by value; a bool equals the same bool.
            let value = match (compare_as, value) {
                (_, Value::Null) => return RowFilter::IsNull(name.to_string()),
                (CompareAs::Text, Value::Str(s)) => serde_json::Value::String(s),
                (CompareAs::Number, Value::Num(n)) => {
                    if field_type == "int" && n.abs() >= MAX_EXACT_F64_INT {
                        return unknown;
                    }
                    match serde_json::Number::from_f64(n) {
                        Some(n) => serde_json::Value::Number(n),
                        None => return unknown,
                    }
                }
                (CompareAs::Bool, Value::Bool(b)) => serde_json::Value::Bool(b),
                _ => return unknown,
            };
            return RowFilter::Compare {
                column: name.to_string(),
                op: CompareOp::Eq,
                value,
                compare_as,
            };
        }
        // `compare_values`: numbers by value, RFC 3339 strings by instant.
        let value = match (compare_as, value) {
            (CompareAs::Number, Value::Num(n)) => {
                if field_type == "int" && n.abs() >= MAX_EXACT_F64_INT {
                    return unknown;
                }
                match serde_json::Number::from_f64(n) {
                    Some(n) => serde_json::Value::Number(n),
                    None => return unknown,
                }
            }
            (CompareAs::Time, Value::Str(s)) => {
                let Ok(at) = chrono::DateTime::parse_from_rfc3339(&s) else {
                    return unknown;
                };
                // Widen the bound (narrow it under a `!`) so the row check
                // agrees: it reads a stored time to the millisecond, and
                // `ago(...)` and `now` move with the clock before it runs.
                let reads_clock = match value_ast {
                    Ast::Ago(_) => true,
                    Ast::Path(parts) => parts.len() == 1 && parts[0] == "now",
                    _ => false,
                };
                let slack = chrono::Duration::milliseconds(1)
                    + chrono::Duration::seconds(if reads_clock { CLOCK_SLACK_SECS } else { 0 });
                // A later bound keeps more rows of `<` and fewer of `>`.
                let later = (ord == Ordering::Less) == keep_more;
                let at = if later { at + slack } else { at - slack };
                serde_json::Value::String(at.to_rfc3339())
            }
            _ => return unknown,
        };
        let op = match (ord, or_equal) {
            (Ordering::Less, false) => CompareOp::Lt,
            (Ordering::Less, true) => CompareOp::Lte,
            (_, false) => CompareOp::Gt,
            (_, true) => CompareOp::Gte,
        };
        RowFilter::Compare {
            column: name.to_string(),
            op,
            value,
            compare_as,
        }
    }

    /// `exists(Entity where field == value [and ...])` with text fields
    /// whose values are known now or are text columns of the row. `None`
    /// when it cannot be expressed.
    fn exists(
        &self,
        entity: &str,
        conditions: &[(Vec<String>, ExistsOp, Ast)],
    ) -> Option<pylon_kernel::row_filter::RowFilter> {
        use pylon_kernel::row_filter::{ExistsValue, RowFilter};
        let is_text = |ty: &str| ty == "string" || ty.starts_with("id(");
        let target = self.field_types.get(entity)?;
        let mut out = Vec::with_capacity(conditions.len());
        for (path, op, rhs) in conditions {
            let [field] = path.as_slice() else {
                return None;
            };
            if !is_text(target.get(field)?) {
                return None;
            }
            let value = match self.column(rhs) {
                Some((name, ty)) if is_text(ty) => ExistsValue::Column(name.to_string()),
                Some(_) => return None,
                None if rhs.uses_row() => return None,
                None => match self.env.value_of(rhs) {
                    // Literal `!= null` falls back to exact `entity_exists`
                    // (RowFilter::Exists only carries non-null values). A
                    // non-literal null denies, matching `EvalEnv`.
                    Value::Null if *op == ExistsOp::Ne && matches!(rhs, Ast::Null) => return None,
                    Value::Null => return Some(RowFilter::Nothing),
                    Value::Str(s) => ExistsValue::Value(serde_json::Value::String(s)),
                    _ => return None,
                },
            };
            out.push((field.clone(), *op, value));
        }
        Some(RowFilter::Exists {
            entity: entity.to_string(),
            conditions: out,
        })
    }
}

/// Validate a policy expression's syntax without evaluating it. Returns `Err`
/// with the exact parse error message if the expression will fail to parse
/// at runtime.
pub fn validate_expression(expr: &str) -> Result<(), String> {
    compile_expr(expr).map(|_| ())
}

/// Tokenize + parse + at-end check an expression into an `Ast`. `Err` is a
/// ready-to-surface "Policy parse error" / "Trailing tokens" reason. Split
/// out from evaluation so the parsed AST can be cached once (see
/// `PolicyEngine.compiled`) rather than re-parsed on every row.
fn compile_expr(expr: &str) -> Result<Ast, String> {
    let tokens = tokenize(expr).map_err(|e| format!("Policy parse error: {e} (in {expr:?})"))?;
    let mut parser = Parser::new(&tokens);
    let ast = parser
        .parse_expr()
        .map_err(|e| format!("Policy parse error: {e} (in {expr:?})"))?;
    if !parser.at_end() {
        return Err(format!("Trailing tokens in expression: {expr:?}"));
    }
    Ok(ast)
}

/// A synced entity whose rows a reader may see or lose when rows of another
/// entity change: its read policy or sync scope uses
/// `exists(Source where ... field == auth.userId ...)`. An unshare (a
/// `DocumentAccess` row deleted) changes who may read a `Document` without
/// changing the document, so no change event of the document tells the
/// reader. The server uses these to tell the users named in a changed
/// source row to re-sync the dependent entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncDependency {
    /// The synced entity whose visibility depends on the source.
    pub dependent: String,
    /// Fields of the source row compared to `auth.userId`: the readers a
    /// change to that row can affect. Dotted for nested paths.
    pub user_fields: Vec<String>,
    /// Every source field the `exists()` conditions name. An update that
    /// changes none of them changes no one's access.
    pub condition_fields: Vec<String>,
}

impl SyncDependency {
    /// Whether a change from `prev` to `row` can change someone's access:
    /// always for an insert or a delete (`prev` or `row` missing), and for
    /// an update only when a condition field differs.
    pub fn affected_by(
        &self,
        row: Option<&serde_json::Value>,
        prev: Option<&serde_json::Value>,
    ) -> bool {
        let (Some(row), Some(prev)) = (row, prev) else {
            return true;
        };
        let at = |value: &serde_json::Value, field: &str| {
            field
                .split('.')
                .try_fold(value, |v, key| v.get(key))
                .cloned()
        };
        self.condition_fields
            .iter()
            .any(|field| at(row, field) != at(prev, field))
    }
}

/// For each source entity, the synced entities that depend on it through an
/// `exists()` in a read policy (`allowRead` or `allow`) or a sync scope.
/// Only `exists()` clauses tied to the reader (`field == auth.userId`) are
/// listed: a change to an uncorrelated source row names no reader, so its
/// effects arrive at the next reconnect or refocus. Expressions that do not
/// parse are skipped (the engine reports them).
pub fn sync_dependencies(manifest: &AppManifest) -> HashMap<String, Vec<SyncDependency>> {
    let mut out: HashMap<String, Vec<SyncDependency>> = HashMap::new();
    for entity in manifest.entities.iter().filter(|e| e.sync) {
        let mut exprs: Vec<&str> = Vec::new();
        for policy in manifest
            .policies
            .iter()
            .filter(|p| p.entity.as_deref() == Some(entity.name.as_str()))
        {
            // The engine's own choice of the read expression.
            let read = PolicyEngine::expr_for(policy, EntityAction::Read);
            if !read.is_empty() {
                exprs.push(read);
            }
        }
        if let Some(scope) = entity.sync_scope.as_deref() {
            exprs.push(scope);
        }
        for expr in exprs {
            let Ok(ast) = compile_expr(expr) else {
                continue;
            };
            let mut found = Vec::new();
            collect_user_exists(&ast, &mut found);
            for (source, user_fields, condition_fields) in found {
                let deps = out.entry(source).or_default();
                let dep = match deps.iter_mut().position(|d| d.dependent == entity.name) {
                    Some(i) => &mut deps[i],
                    None => {
                        deps.push(SyncDependency {
                            dependent: entity.name.clone(),
                            user_fields: Vec::new(),
                            condition_fields: Vec::new(),
                        });
                        deps.last_mut().expect("just pushed")
                    }
                };
                for f in user_fields {
                    if !dep.user_fields.contains(&f) {
                        dep.user_fields.push(f);
                    }
                }
                for f in condition_fields {
                    if !dep.condition_fields.contains(&f) {
                        dep.condition_fields.push(f);
                    }
                }
            }
        }
    }
    for deps in out.values_mut() {
        for dep in deps.iter_mut() {
            dep.user_fields.sort();
            dep.condition_fields.sort();
        }
        deps.sort_by(|a, b| a.dependent.cmp(&b.dependent));
    }
    out
}

/// Every `exists(Source where ...)` in `ast` with a condition
/// `field == auth.userId`, as (source, those fields, every condition field).
fn collect_user_exists(ast: &Ast, out: &mut Vec<(String, Vec<String>, Vec<String>)>) {
    match ast {
        Ast::Exists { entity, conditions } => {
            let fields: Vec<String> = conditions
                .iter()
                .filter(|(_, op, value)| {
                    *op == ExistsOp::Eq
                        && matches!(value, Ast::Path(path) if path.len() == 2 && path[0] == "auth" && path[1] == "userId")
                })
                .map(|(field, _, _)| field.join("."))
                .collect();
            if !fields.is_empty() {
                let all = conditions
                    .iter()
                    .map(|(field, _, _)| field.join("."))
                    .collect();
                out.push((entity.clone(), fields, all));
            }
        }
        Ast::Not(inner) => collect_user_exists(inner, out),
        Ast::And(l, r)
        | Ast::Or(l, r)
        | Ast::Eq(l, r)
        | Ast::Neq(l, r)
        | Ast::Lt(l, r)
        | Ast::Lte(l, r)
        | Ast::Gt(l, r)
        | Ast::Gte(l, r) => {
            collect_user_exists(l, out);
            collect_user_exists(r, out);
        }
        _ => {}
    }
}

/// Evaluate an already-parsed `Ast` against the auth/data/input context.
fn evaluate_ast(
    ast: &Ast,
    auth: &AuthContext,
    data: Option<&serde_json::Value>,
    input: Option<&serde_json::Value>,
    resolver: Option<&dyn PolicyDataResolver>,
) -> PolicyResult {
    let env = EvalEnv {
        auth,
        data,
        input,
        resolver,
        now_epoch: pylon_kernel::util::now_epoch_secs(),
        now: std::cell::OnceCell::new(),
        lookup_error: std::cell::RefCell::new(None),
    };
    let result = env.eval(ast);
    if let Some(e) = env.lookup_error.take() {
        let policy_name = if e.permanent {
            LOOKUP_INVALID
        } else {
            LOOKUP_FAILED
        };
        return PolicyResult::Denied {
            policy_name: policy_name.into(),
            reason: e.message,
        };
    }
    match result {
        EvalResult::True => PolicyResult::Allowed,
        EvalResult::False(reason) => PolicyResult::Denied {
            policy_name: String::new(),
            reason,
        },
    }
}

fn evaluate_allow_inner(
    expr: &str,
    auth: &AuthContext,
    data: Option<&serde_json::Value>,
    input: Option<&serde_json::Value>,
    resolver: Option<&dyn PolicyDataResolver>,
) -> PolicyResult {
    match compile_expr(expr) {
        Ok(ast) => evaluate_ast(&ast, auth, data, input, resolver),
        Err(reason) => PolicyResult::Denied {
            policy_name: String::new(),
            reason,
        },
    }
}

// ---------------------------------------------------------------------------
// Expression parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    True,
    False,
    Null,
    And, // &&
    Or,  // ||
    Not, // !
    Eq,  // ==
    Neq, // !=
    Lt,  // <
    Lte, // <=
    Gt,  // >
    Gte, // >=
    LParen,
    RParen,
    Comma,
    Ident(String),
    Str(String),
    /// Numeric literal lexeme (parsed to f64 when built into the AST).
    Num(String),
}

fn tokenize(src: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
            }
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
            }
            b'&' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    out.push(Token::And);
                    i += 2;
                } else {
                    return Err("single `&` — did you mean `&&`?".into());
                }
            }
            b'|' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    out.push(Token::Or);
                    i += 2;
                } else {
                    return Err("single `|` — did you mean `||`?".into());
                }
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Token::Eq);
                    i += 2;
                } else {
                    return Err("single `=` — did you mean `==`?".into());
                }
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Token::Neq);
                    i += 2;
                } else {
                    out.push(Token::Not);
                    i += 1;
                }
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Token::Lte);
                    i += 2;
                } else {
                    out.push(Token::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Token::Gte);
                    i += 2;
                } else {
                    out.push(Token::Gt);
                    i += 1;
                }
            }
            // Numeric literal: `[-]?digits[.digits]?`. A leading `-` is only
            // a number when a digit follows (there is no subtraction operator,
            // so a bare `-` stays an error). The lexeme is parsed to f64 at the
            // AST stage; storing it as a string keeps `Token` Eq-able.
            c if c.is_ascii_digit()
                || (c == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit()) =>
            {
                let start = i;
                if c == b'-' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                out.push(Token::Num(src[start..i].to_string()));
            }
            b'"' | b'\'' => {
                // Parse the literal as chars (not bytes) so multi-byte UTF-8
                // round-trips intact. Only a fixed escape set is honored;
                // unknown escapes error rather than silently dropping the
                // backslash.
                let quote = c as char;
                // Skip opening quote, then walk the rest of the string as
                // a char iterator. Build `unescaped` directly since escapes
                // are resolved inline.
                let rest = &src[i + 1..];
                let mut chars = rest.char_indices();
                let mut unescaped = String::new();
                let mut closed_at: Option<usize> = None;
                while let Some((rel, ch)) = chars.next() {
                    if ch == quote {
                        closed_at = Some(i + 1 + rel + ch.len_utf8());
                        break;
                    }
                    if ch == '\\' {
                        let (_rel2, esc) = chars
                            .next()
                            .ok_or_else(|| "unterminated string literal".to_string())?;
                        match esc {
                            '\\' => unescaped.push('\\'),
                            '"' => unescaped.push('"'),
                            '\'' => unescaped.push('\''),
                            'n' => unescaped.push('\n'),
                            'r' => unescaped.push('\r'),
                            't' => unescaped.push('\t'),
                            '0' => unescaped.push('\0'),
                            other => {
                                return Err(format!("unknown string escape `\\{other}`"));
                            }
                        }
                    } else {
                        unescaped.push(ch);
                    }
                }
                let close = closed_at.ok_or_else(|| "unterminated string literal".to_string())?;
                out.push(Token::Str(unescaped));
                i = close;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() {
                    let ch = bytes[i];
                    if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'.' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let word = &src[start..i];
                match word {
                    "true" => out.push(Token::True),
                    "false" => out.push(Token::False),
                    "null" => out.push(Token::Null),
                    _ => out.push(Token::Ident(word.to_string())),
                }
            }
            other => {
                return Err(format!("unexpected character {:?}", other as char));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum Ast {
    True,
    False,
    Not(Box<Ast>),
    And(Box<Ast>, Box<Ast>),
    Or(Box<Ast>, Box<Ast>),
    Eq(Box<Ast>, Box<Ast>),
    Neq(Box<Ast>, Box<Ast>),
    /// Ordering comparisons (`<`, `<=`, `>`, `>=`). Numeric when either side
    /// resolves to a number; chronological when both are RFC-3339 timestamps;
    /// lexicographic for other string pairs; false (deny-safe) for anything
    /// not orderable (null, mixed, booleans).
    Lt(Box<Ast>, Box<Ast>),
    Lte(Box<Ast>, Box<Ast>),
    Gt(Box<Ast>, Box<Ast>),
    Gte(Box<Ast>, Box<Ast>),
    /// `auth.hasRole("x")`
    HasRole(String),
    /// `auth.hasAnyRole("a", "b", ...)`
    HasAnyRole(Vec<String>),
    /// `exists(Entity where field (==|!=) path/literal [and ...])`
    ///
    /// Each condition compares a field on rows of `entity` against an
    /// expression resolved in the current `EvalEnv` (so `auth.userId`,
    /// `data.orgId`, etc. all work as RHS). True iff the policy data
    /// resolver finds at least one matching row.
    Exists {
        entity: String,
        conditions: Vec<(Vec<String>, ExistsOp, Ast)>,
    },
    /// A path like `auth.userId` or `data.author.id`.
    Path(Vec<String>),
    /// A string literal.
    Str(String),
    /// A numeric literal.
    Num(f64),
    /// `ago("30d")` — the instant that many seconds before `now`, as an
    /// ISO-8601 string. The duration is validated and converted to
    /// seconds at parse time; evaluation subtracts it from the same
    /// per-evaluation `now` instant every other `now` in the expression
    /// sees. This is what makes ROLLING time windows expressible
    /// (`data.createdAt >= ago("30d")`) — `now` alone can only compare
    /// against timestamps already stored in the row.
    Ago(i64),
    /// `len(data.title)` — the length of a string value in characters
    /// (Unicode code points), as a number. Anything that is not a
    /// string (a missing field, null) resolves to null, which every
    /// comparison treats as deny-safe false. Lets a policy cap a value
    /// per caller: `auth.isAdmin || len(data.bio) <= 280`.
    Len(Vec<String>),
    /// `null` literal.
    Null,
    /// Degenerate: bare `auth.isAdmin` etc. resolves to a boolean.
    Bool(bool),
}

impl Ast {
    fn uses_row(&self) -> bool {
        match self {
            Self::Path(path) | Self::Len(path) => path
                .first()
                .is_some_and(|root| root == "data" || root == "existing"),
            Self::Not(value) => value.uses_row(),
            Self::And(a, b)
            | Self::Or(a, b)
            | Self::Eq(a, b)
            | Self::Neq(a, b)
            | Self::Lt(a, b)
            | Self::Lte(a, b)
            | Self::Gt(a, b)
            | Self::Gte(a, b) => a.uses_row() || b.uses_row(),
            Self::Exists { conditions, .. } => {
                conditions.iter().any(|(_, _, value)| value.uses_row())
            }
            Self::True
            | Self::False
            | Self::HasRole(_)
            | Self::HasAnyRole(_)
            | Self::Str(_)
            | Self::Num(_)
            | Self::Ago(_)
            | Self::Null
            | Self::Bool(_) => false,
        }
    }

    fn uses_exists_or_clock(&self) -> bool {
        match self {
            Self::Exists { .. } | Self::Ago(_) => true,
            Self::Path(path) => path.len() == 1 && path[0] == "now",
            Self::Not(value) => value.uses_exists_or_clock(),
            Self::And(a, b)
            | Self::Or(a, b)
            | Self::Eq(a, b)
            | Self::Neq(a, b)
            | Self::Lt(a, b)
            | Self::Lte(a, b)
            | Self::Gt(a, b)
            | Self::Gte(a, b) => a.uses_exists_or_clock() || b.uses_exists_or_clock(),
            Self::True
            | Self::False
            | Self::HasRole(_)
            | Self::HasAnyRole(_)
            | Self::Len(_)
            | Self::Str(_)
            | Self::Num(_)
            | Self::Null
            | Self::Bool(_) => false,
        }
    }

    /// The row paths the expression reads: each `data.*` or `existing.*`
    /// path without its root. An empty path is the whole row.
    fn row_paths<'a>(&'a self, out: &mut Vec<&'a [String]>) {
        match self {
            Self::Path(path) | Self::Len(path) => {
                if path
                    .first()
                    .is_some_and(|root| root == "data" || root == "existing")
                {
                    out.push(&path[1..]);
                }
            }
            Self::Not(value) => value.row_paths(out),
            Self::And(a, b)
            | Self::Or(a, b)
            | Self::Eq(a, b)
            | Self::Neq(a, b)
            | Self::Lt(a, b)
            | Self::Lte(a, b)
            | Self::Gt(a, b)
            | Self::Gte(a, b) => {
                a.row_paths(out);
                b.row_paths(out);
            }
            Self::Exists { conditions, .. } => {
                for (_, _, value) in conditions {
                    value.row_paths(out);
                }
            }
            Self::True
            | Self::False
            | Self::HasRole(_)
            | Self::HasAnyRole(_)
            | Self::Str(_)
            | Self::Num(_)
            | Self::Ago(_)
            | Self::Null
            | Self::Bool(_) => {}
        }
    }
}

/// The value at `path` in `row`, or the deepest value the path reaches when
/// it runs into something that is not an object or array. Two rows with
/// equal values here give the policy path the same value, however the
/// evaluator resolves what lies below.
fn row_value_at<'a>(row: &'a serde_json::Value, path: &[String]) -> &'a serde_json::Value {
    let mut value = row;
    for key in path {
        let next = match value {
            serde_json::Value::Object(map) => map.get(key),
            serde_json::Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => return value,
        };
        match next {
            Some(next) => value = next,
            None => return &serde_json::Value::Null,
        }
    }
    value
}

/// Cap recursive descent so a pathological input like `((((...!x))))` can't
/// stack-overflow the server thread. 64 is far beyond any realistic policy —
/// a hand-authored expression rarely nests more than 3–4 levels.
const MAX_PARSE_DEPTH: usize = 64;

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let t = self.tokens.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    /// Enter one level of recursion, erroring if we exceed the cap.
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(format!(
                "policy expression nested deeper than {MAX_PARSE_DEPTH} levels"
            ));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn parse_expr(&mut self) -> Result<Ast, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Ast, String> {
        self.enter()?;
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.bump();
            let rhs = self.parse_and()?;
            lhs = Ast::Or(Box::new(lhs), Box::new(rhs));
        }
        self.leave();
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Ast, String> {
        let mut lhs = self.parse_comparison()?;
        while matches!(self.peek(), Some(Token::And)) {
            self.bump();
            let rhs = self.parse_comparison()?;
            lhs = Ast::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    /// Comparison binds LOOSER than `!`, so `!x == null` parses as
    /// `(!x) == null` — matching conventional precedence in languages like
    /// JS/Rust. Previously `parse_primary` ate `== null` greedily, causing
    /// `!x == null` to evaluate as `!(x == null)` which is almost never
    /// what a rule author intends.
    fn parse_comparison(&mut self) -> Result<Ast, String> {
        let lhs = self.parse_not()?;
        match self.peek() {
            Some(Token::Eq) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Eq(Box::new(lhs), Box::new(rhs)))
            }
            Some(Token::Neq) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Neq(Box::new(lhs), Box::new(rhs)))
            }
            Some(Token::Lt) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Lt(Box::new(lhs), Box::new(rhs)))
            }
            Some(Token::Lte) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Lte(Box::new(lhs), Box::new(rhs)))
            }
            Some(Token::Gt) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Gt(Box::new(lhs), Box::new(rhs)))
            }
            Some(Token::Gte) => {
                self.bump();
                let rhs = self.parse_atom()?;
                Ok(Ast::Gte(Box::new(lhs), Box::new(rhs)))
            }
            _ => Ok(lhs),
        }
    }

    fn parse_not(&mut self) -> Result<Ast, String> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.bump();
            self.enter()?;
            let inner = self.parse_not()?;
            self.leave();
            return Ok(Ast::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Ast, String> {
        match self.peek().cloned() {
            Some(Token::True) => {
                self.bump();
                Ok(Ast::True)
            }
            Some(Token::False) => {
                self.bump();
                Ok(Ast::False)
            }
            Some(Token::Null) => {
                self.bump();
                Ok(Ast::Null)
            }
            Some(Token::Str(s)) => {
                self.bump();
                Ok(Ast::Str(s))
            }
            Some(Token::Num(s)) => {
                self.bump();
                let n = s
                    .parse::<f64>()
                    .map_err(|_| format!("invalid numeric literal {s:?}"))?;
                Ok(Ast::Num(n))
            }
            Some(Token::LParen) => {
                self.bump();
                self.enter()?;
                let inner = self.parse_expr()?;
                self.leave();
                match self.peek() {
                    Some(Token::RParen) => {
                        self.bump();
                    }
                    _ => return Err("expected `)`".into()),
                }
                Ok(inner)
            }
            Some(Token::Ident(name)) => {
                self.bump();
                // Three cases: bare path, builtin function call
                // (`auth.hasRole(...)`), or the special `exists(...)`
                // form with its own internal grammar.
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.bump();
                    if name == "exists" {
                        return self.parse_exists_body();
                    }
                    if name == "len" {
                        return self.parse_len_body();
                    }
                    let args = self.parse_string_args()?;
                    match self.peek() {
                        Some(Token::RParen) => {
                            self.bump();
                        }
                        _ => return Err("expected `)` after function args".into()),
                    }
                    return self.build_call(&name, args);
                }
                // Comparison (==, !=) is handled by parse_comparison above —
                // intentionally NOT consumed here, so `!x == null` parses as
                // `(!x) == null` instead of `!(x == null)`.
                Ok(Ast::Path(split_path(&name)))
            }
            Some(other) => Err(format!("unexpected token {other:?}")),
            None => Err("unexpected end of expression".into()),
        }
    }

    /// The inside of `len(<path>)`; the caller consumed `len(`.
    fn parse_len_body(&mut self) -> Result<Ast, String> {
        let path = match self.peek().cloned() {
            Some(Token::Ident(path)) => {
                self.bump();
                path
            }
            _ => return Err("len takes one field path, e.g. len(data.title)".into()),
        };
        match self.peek() {
            Some(Token::RParen) => {
                self.bump();
                Ok(Ast::Len(split_path(&path)))
            }
            _ => Err("len takes one field path, e.g. len(data.title)".into()),
        }
    }

    fn parse_string_args(&mut self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        loop {
            match self.peek().cloned() {
                Some(Token::Str(s)) => {
                    self.bump();
                    out.push(s);
                }
                Some(Token::RParen) => break,
                Some(other) => {
                    return Err(format!("expected quoted string argument, got {other:?}"));
                }
                None => return Err("unexpected end inside function args".into()),
            }
            match self.peek() {
                Some(Token::Comma) => {
                    self.bump();
                }
                Some(Token::RParen) => break,
                _ => break,
            }
        }
        Ok(out)
    }

    fn build_call(&mut self, name: &str, args: Vec<String>) -> Result<Ast, String> {
        match name {
            "auth.hasRole" => {
                if args.len() != 1 {
                    return Err("auth.hasRole takes exactly one string argument".into());
                }
                Ok(Ast::HasRole(args.into_iter().next().unwrap()))
            }
            "auth.hasAnyRole" => {
                if args.is_empty() {
                    return Err("auth.hasAnyRole takes at least one argument".into());
                }
                Ok(Ast::HasAnyRole(args))
            }
            "ago" => {
                if args.len() != 1 {
                    return Err("ago takes exactly one duration argument, e.g. ago(\"30d\")".into());
                }
                let secs = parse_duration_secs(&args[0])?;
                Ok(Ast::Ago(secs))
            }
            other => Err(format!("unknown function \"{other}(...)\"")),
        }
    }

    /// Parse the inside of `exists(<entity> where <cond> [and <cond>]* )`.
    /// Caller has already consumed the `exists` ident and the opening
    /// `(`. We finish at the matching `)`.
    ///
    /// Grammar is intentionally narrower than the outer expression: only
    /// `==` comparisons, only `and` between them (no `or`, no `!`, no
    /// nested `exists`). That keeps the storage-side cost predictable
    /// (one indexed lookup with all clauses ANDed) and avoids the
    /// recursion-pit a full sub-expression would open up. Wider grammars
    /// can grow in once we see a real use case.
    fn parse_exists_body(&mut self) -> Result<Ast, String> {
        // <entity>
        let entity = match self.peek().cloned() {
            Some(Token::Ident(name)) => {
                self.bump();
                name
            }
            other => {
                return Err(format!("exists(): expected entity name, got {other:?}"));
            }
        };

        // `where`
        match self.peek().cloned() {
            Some(Token::Ident(kw)) if kw == "where" => {
                self.bump();
            }
            other => {
                return Err(format!(
                    "exists({entity} ...): expected `where`, got {other:?}"
                ));
            }
        }

        // One or more `<path> (==|!=) <expr>` clauses joined by `and`.
        let mut conditions: Vec<(Vec<String>, ExistsOp, Ast)> = Vec::new();
        loop {
            let path = match self.peek().cloned() {
                Some(Token::Ident(name)) => {
                    self.bump();
                    split_path(&name)
                }
                other => {
                    return Err(format!(
                        "exists({entity} where ...): expected field path, got {other:?}"
                    ));
                }
            };
            let op = match self.peek() {
                Some(Token::Eq) => {
                    self.bump();
                    ExistsOp::Eq
                }
                Some(Token::Neq) => {
                    self.bump();
                    ExistsOp::Ne
                }
                other => {
                    return Err(format!(
                        "exists({entity} where {path:?} ...): expected `==` or `!=`, got {other:?}"
                    ));
                }
            };
            // RHS uses the full atom grammar — strings, nulls, bare
            // paths into auth/data/input. We DON'T allow nested
            // `exists` here: a nested exists() would fire one
            // additional DB query per evaluation, and the codex
            // Wave-3 review (Wave-3 #2) found that the MAX_PARSE_DEPTH
            // cap of 64 multiplied by per-row evaluation in
            // check_entity_scan could land a malicious schema's
            // policy doing 64 * <page_size> DB roundtrips per scan.
            // Explicit reject here closes that amplifier.
            self.enter()?;
            let rhs = self.parse_or()?;
            self.leave();
            if ast_contains_exists(&rhs) {
                return Err(format!(
                    "exists({entity} where ...): nested exists() in RHS is not supported"
                ));
            }
            conditions.push((path, op, rhs));

            match self.peek().cloned() {
                Some(Token::And) => {
                    self.bump();
                    // Continue to next condition.
                }
                Some(Token::RParen) => {
                    self.bump();
                    break;
                }
                Some(Token::Ident(kw)) if kw == "and" => {
                    // Bare "and" ident — accept for ergonomic parity
                    // with `&&` (Yapless app.ts uses this form).
                    self.bump();
                }
                other => {
                    return Err(format!(
                        "exists({entity} where ...): expected `and` or `)`, got {other:?}"
                    ));
                }
            }
        }

        if conditions.is_empty() {
            return Err(format!(
                "exists({entity} where ...): at least one condition required"
            ));
        }

        Ok(Ast::Exists { entity, conditions })
    }

    fn parse_atom(&mut self) -> Result<Ast, String> {
        match self.peek().cloned() {
            Some(Token::Null) => {
                self.bump();
                Ok(Ast::Null)
            }
            Some(Token::True) => {
                self.bump();
                Ok(Ast::Bool(true))
            }
            Some(Token::False) => {
                self.bump();
                Ok(Ast::Bool(false))
            }
            Some(Token::Str(s)) => {
                self.bump();
                Ok(Ast::Str(s))
            }
            Some(Token::Num(s)) => {
                self.bump();
                let n = s
                    .parse::<f64>()
                    .map_err(|_| format!("invalid numeric literal {s:?}"))?;
                Ok(Ast::Num(n))
            }
            Some(Token::Ident(name)) => {
                self.bump();
                // Builtin calls are valid comparison operands too —
                // without this, `data.createdAt >= ago("30d")` parsed
                // `ago` as a bare path and left `("30d")` as trailing
                // tokens. `exists(...)` stays out: it has its own body
                // grammar and yields a boolean, not a comparable value.
                if matches!(self.peek(), Some(Token::LParen)) {
                    if name == "exists" {
                        return Err("exists(...) cannot be used as a comparison operand".into());
                    }
                    self.bump();
                    if name == "len" {
                        return self.parse_len_body();
                    }
                    let args = self.parse_string_args()?;
                    match self.peek() {
                        Some(Token::RParen) => {
                            self.bump();
                        }
                        _ => return Err("expected `)` after function args".into()),
                    }
                    return self.build_call(&name, args);
                }
                Ok(Ast::Path(split_path(&name)))
            }
            Some(other) => Err(format!("expected atom, got {other:?}")),
            None => Err("unexpected end of expression in atom".into()),
        }
    }
}

/// Parse a duration literal like `"30d"`, `"12h"`, `"90m"`, `"45s"`,
/// `"2w"` — or compound segments (`"1d12h"`) — into whole seconds.
/// Validated at policy PARSE time so a typo'd manifest fails at boot,
/// not silently at evaluation (where an error would have to become a
/// deny and read as a mystery 403).
fn parse_duration_secs(src: &str) -> Result<i64, String> {
    let bytes = src.as_bytes();
    if bytes.is_empty() {
        return Err("empty duration — expected e.g. \"30d\", \"12h\", \"90m\"".into());
    }
    let mut total: i64 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            return Err(format!(
                "invalid duration \"{src}\" — expected <number><unit> segments with unit one of s/m/h/d/w"
            ));
        }
        let n: i64 = src[start..i]
            .parse()
            .map_err(|_| format!("duration number out of range in \"{src}\""))?;
        let unit_secs: i64 = match bytes.get(i) {
            Some(b's') => 1,
            Some(b'm') => 60,
            Some(b'h') => 3600,
            Some(b'd') => 86_400,
            Some(b'w') => 604_800,
            _ => {
                return Err(format!(
                    "invalid duration \"{src}\" — unit must be one of s/m/h/d/w"
                ));
            }
        };
        i += 1;
        total = n
            .checked_mul(unit_secs)
            .and_then(|s| total.checked_add(s))
            .ok_or_else(|| format!("duration \"{src}\" overflows"))?;
    }
    Ok(total)
}

/// Walk an Ast and return true iff any node is `Ast::Exists`. Used
/// by `parse_exists_body` to reject nested `exists(...)` in the
/// RHS of a condition — otherwise a single policy could fan out to
/// MAX_PARSE_DEPTH × page_size DB queries (codex Wave-3 #2).
fn ast_contains_exists(ast: &Ast) -> bool {
    match ast {
        Ast::Exists { .. } => true,
        Ast::Not(inner) => ast_contains_exists(inner),
        Ast::And(l, r)
        | Ast::Or(l, r)
        | Ast::Eq(l, r)
        | Ast::Neq(l, r)
        | Ast::Lt(l, r)
        | Ast::Lte(l, r)
        | Ast::Gt(l, r)
        | Ast::Gte(l, r) => ast_contains_exists(l) || ast_contains_exists(r),
        Ast::True
        | Ast::False
        | Ast::HasRole(_)
        | Ast::HasAnyRole(_)
        | Ast::Path(_)
        | Ast::Str(_)
        | Ast::Num(_)
        | Ast::Ago(_)
        | Ast::Len(_)
        | Ast::Null
        | Ast::Bool(_) => false,
    }
}

fn split_path(s: &str) -> Vec<String> {
    s.split('.').map(|p| p.to_string()).collect()
}

struct EvalEnv<'a> {
    auth: &'a AuthContext,
    data: Option<&'a serde_json::Value>,
    input: Option<&'a serde_json::Value>,
    /// Set when the policy engine has been given a resolver so
    /// `exists(...)` can hit the row store. None for callers that
    /// don't supply one (most unit tests, scan-mode pre-checks);
    /// `Ast::Exists` then evaluates to Denied with a clear reason.
    resolver: Option<&'a dyn PolicyDataResolver>,
    /// Capture the clock at evaluation start. Format it only if the rule
    /// uses time. Every `now` and `ago` still uses the same instant.
    now_epoch: u64,
    now: std::cell::OnceCell<String>,
    /// Why an `exists(...)` could not be answered. The caller of
    /// [`EvalEnv::eval`] denies the rule when it is set, whatever `eval`
    /// returned.
    lookup_error: std::cell::RefCell<Option<LookupError>>,
}

#[derive(Debug)]
enum EvalResult {
    True,
    False(String),
}

#[derive(Debug, Clone)]
enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
}

impl<'a> EvalEnv<'a> {
    /// Keep a failure that can pass if tried again over one that cannot:
    /// with that lookup answered, the rule may not reach the other.
    fn lookup_failed(&self, e: LookupError) {
        let mut kept = self.lookup_error.borrow_mut();
        if kept.as_ref().map_or(true, |k| k.permanent) {
            *kept = Some(e);
        }
    }

    fn now(&self) -> &str {
        self.now
            .get_or_init(|| pylon_kernel::util::epoch_to_iso(self.now_epoch))
    }

    fn eval(&self, ast: &Ast) -> EvalResult {
        match ast {
            Ast::True => EvalResult::True,
            Ast::False => EvalResult::False("Expression is false".into()),
            Ast::Not(inner) => self.eval_not(inner),
            Ast::And(l, r) => match self.eval(l) {
                EvalResult::False(reason) => EvalResult::False(reason),
                EvalResult::True => self.eval(r),
            },
            Ast::Or(l, r) => match self.eval(l) {
                EvalResult::True => EvalResult::True,
                EvalResult::False(reason_l) => match self.eval(r) {
                    EvalResult::True => EvalResult::True,
                    EvalResult::False(reason_r) => {
                        EvalResult::False(format!("{reason_l}; and {reason_r}"))
                    }
                },
            },
            Ast::Eq(l, r) => self.eval_eq(l, r),
            Ast::Neq(l, r) => self.eval_neq(l, r),
            Ast::Lt(l, r) | Ast::Lte(l, r) | Ast::Gt(l, r) | Ast::Gte(l, r) => {
                let lv = self.value_of(l);
                let rv = self.value_of(r);
                // Not-orderable operands (null, mixed types, booleans) yield
                // `None` → the comparison is false. This is deny-safe: an
                // unresolvable `data.publishAt <= now` denies rather than
                // allows.
                let ord = compare_values(&lv, &rv);
                let pass = match ast {
                    Ast::Lt(..) => ord == Some(Ordering::Less),
                    Ast::Lte(..) => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
                    Ast::Gt(..) => ord == Some(Ordering::Greater),
                    Ast::Gte(..) => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
                    _ => unreachable!(),
                };
                if pass {
                    EvalResult::True
                } else {
                    EvalResult::False(format!("comparison {lv:?} vs {rv:?} did not hold"))
                }
            }
            Ast::HasRole(role) => {
                if self.auth.has_role(role) {
                    EvalResult::True
                } else {
                    EvalResult::False(format!("Missing required role \"{role}\""))
                }
            }
            Ast::HasAnyRole(roles) => {
                let refs: Vec<&str> = roles.iter().map(|s| s.as_str()).collect();
                if self.auth.has_any_role(&refs) {
                    EvalResult::True
                } else {
                    EvalResult::False(format!("Missing any of required roles: {refs:?}"))
                }
            }
            Ast::Exists { entity, conditions } => {
                let resolver = match self.resolver {
                    Some(r) => r,
                    None => {
                        let reason = format!(
                            "exists({entity} ...) not evaluable: no data resolver wired \
                             (this evaluation path doesn't have row-store access — \
                             call check_entity_*_with_resolver from the route handler)"
                        );
                        self.lookup_failed(LookupError::permanent(reason.clone()));
                        return EvalResult::False(reason);
                    }
                };
                // Resolve each RHS in the current env, package as
                // (path, op, json_value) triples, hand to the resolver.
                let mut packed: Vec<(Vec<String>, ExistsOp, serde_json::Value)> =
                    Vec::with_capacity(conditions.len());
                for (path, op, rhs_ast) in conditions {
                    let v = self.value_of(rhs_ast);
                    // Deny-safe null rule: a non-literal expression (e.g. an
                    // unset `auth.*` or missing `data.*` field) that resolves
                    // to null must NOT turn `field != <expr>` into `IS NOT NULL`.
                    // Only an explicit `field != null` literal tests non-null.
                    if matches!(v, Value::Null)
                        && !(*op == ExistsOp::Ne && matches!(rhs_ast, Ast::Null))
                    {
                        return EvalResult::False(format!("exists({entity} ...) null condition"));
                    }
                    let json = match v {
                        Value::Str(s) => serde_json::Value::String(s),
                        Value::Num(n) => serde_json::Number::from_f64(n)
                            .map(serde_json::Value::Number)
                            .unwrap_or(serde_json::Value::Null),
                        Value::Bool(b) => serde_json::Value::Bool(b),
                        Value::Null => serde_json::Value::Null,
                    };
                    packed.push((path.clone(), *op, json));
                }
                match resolve_exists(resolver, entity, &packed) {
                    Ok(true) => EvalResult::True,
                    Ok(false) => EvalResult::False(format!("exists({entity} ...) matched no rows")),
                    Err(e) => {
                        let reason =
                            format!("exists({entity} ...) could not be read: {}", e.message);
                        self.lookup_failed(LookupError {
                            message: reason.clone(),
                            permanent: e.permanent,
                        });
                        EvalResult::False(reason)
                    }
                }
            }
            Ast::Path(_)
            | Ast::Str(_)
            | Ast::Num(_)
            | Ast::Ago(_)
            | Ast::Len(_)
            | Ast::Null
            | Ast::Bool(_) => {
                // Bare value as boolean expression.
                match self.value_of(ast) {
                    Value::Bool(true) => EvalResult::True,
                    Value::Bool(false) => EvalResult::False("Expression evaluated to false".into()),
                    Value::Null => EvalResult::False("Expression evaluated to null".into()),
                    Value::Num(n) => {
                        // Nonzero is truthy (matches JS-ish intuition).
                        if n == 0.0 {
                            EvalResult::False("Zero".into())
                        } else {
                            EvalResult::True
                        }
                    }
                    Value::Str(s) => {
                        // Non-empty string is truthy (matches JS-ish intuition).
                        if s.is_empty() {
                            EvalResult::False("Empty string".into())
                        } else {
                            EvalResult::True
                        }
                    }
                }
            }
        }
    }

    fn eval_eq(&self, l: &Ast, r: &Ast) -> EvalResult {
        let lv = self.value_of(l);
        let rv = self.value_of(r);
        if unset_auth_value(l, &lv, r) || unset_auth_value(r, &rv, l) {
            EvalResult::False("the caller has no value to compare".into())
        } else if values_eq(&lv, &rv) {
            EvalResult::True
        } else {
            EvalResult::False(format!("{lv:?} != {rv:?}"))
        }
    }

    fn eval_neq(&self, l: &Ast, r: &Ast) -> EvalResult {
        let lv = self.value_of(l);
        let rv = self.value_of(r);
        if values_eq(&lv, &rv) {
            EvalResult::False(format!("{lv:?} == {rv:?}"))
        } else {
            EvalResult::True
        }
    }

    /// `!ast`. The `!` moves inward to the comparisons, because `!(a == b)` is
    /// `a != b`: an unset `auth.*` value satisfies neither (see
    /// [`unset_auth_value`]).
    fn eval_not(&self, ast: &Ast) -> EvalResult {
        match ast {
            Ast::Eq(l, r) => self.eval_neq(l, r),
            Ast::Neq(l, r) => self.eval_eq(l, r),
            Ast::Not(inner) => self.eval(inner),
            Ast::And(l, r) => match self.eval_not(l) {
                EvalResult::True => EvalResult::True,
                EvalResult::False(_) => self.eval_not(r),
            },
            Ast::Or(l, r) => match self.eval_not(l) {
                EvalResult::True => self.eval_not(r),
                denied => denied,
            },
            other => match self.eval(other) {
                EvalResult::True => EvalResult::False("Negated expression was true".into()),
                EvalResult::False(_) => EvalResult::True,
            },
        }
    }

    fn value_of(&self, ast: &Ast) -> Value {
        match ast {
            Ast::Null => Value::Null,
            Ast::Str(s) => Value::Str(s.clone()),
            Ast::Num(n) => Value::Num(*n),
            Ast::Bool(b) => Value::Bool(*b),
            // `now` minus the parsed offset, in the same second-precision
            // ISO-8601 shape `now` itself uses so chronological string
            // comparison stays consistent. An unparseable `now` (cannot
            // happen with the kernel formatter) resolves to Null, which
            // every comparison treats as deny-safe false.
            Ast::Ago(secs) => match chrono::DateTime::parse_from_rfc3339(self.now()) {
                Ok(t) => Value::Str(
                    (t - chrono::Duration::seconds(*secs))
                        .with_timezone(&chrono::Utc)
                        .format("%Y-%m-%dT%H:%M:%SZ")
                        .to_string(),
                ),
                Err(_) => Value::Null,
            },
            Ast::Path(parts) => self.resolve_path(parts),
            Ast::Len(parts) => match self.resolve_path(parts) {
                Value::Str(s) => Value::Num(s.chars().count() as f64),
                _ => Value::Null,
            },
            // Nested boolean ops evaluate to Bool.
            other => match self.eval(other) {
                EvalResult::True => Value::Bool(true),
                EvalResult::False(_) => Value::Bool(false),
            },
        }
    }

    fn resolve_path(&self, parts: &[String]) -> Value {
        if parts.is_empty() {
            return Value::Null;
        }
        match parts[0].as_str() {
            "auth" => self.resolve_auth(&parts[1..]),
            "data" => self.resolve_json(self.data, &parts[1..]),
            // `existing.*` is an alias for `data.*`: the row the rule is
            // checked against. On read/delete that is the stored row. On
            // update the rule runs twice, once on the stored row and once
            // on the row after the write (see
            // `PolicyEngine::check_entity_update`), and both names follow
            // it. On insert it is the incoming payload.
            "existing" => self.resolve_json(self.data, &parts[1..]),
            "input" => self.resolve_json(self.input, &parts[1..]),
            // `now` is the current UTC time as an ISO-8601 string, for time
            // windows. Only valid as a bare identifier (no sub-path).
            "now" if parts.len() == 1 => Value::Str(self.now().to_owned()),
            other => {
                // Unknown top-level — treat as null so policies fail closed
                // rather than authorizing based on unresolved identifiers.
                let _ = other;
                Value::Null
            }
        }
    }

    fn resolve_auth(&self, parts: &[String]) -> Value {
        // `auth.<field>` must name EXACTLY one field. Previously trailing
        // segments like `auth.isAdmin.foo` or `auth.userId.x.y` silently
        // resolved to the base field, over-broadening the allowed paths
        // and masking typos. Require len == 1.
        if parts.len() != 1 {
            return Value::Null;
        }
        match parts[0].as_str() {
            "userId" | "user_id" => match &self.auth.user_id {
                Some(s) => Value::Str(s.clone()),
                None => Value::Null,
            },
            "isAdmin" | "is_admin" => Value::Bool(self.auth.is_admin),
            "tenantId" | "tenant_id" => match &self.auth.tenant_id {
                Some(s) => Value::Str(s.clone()),
                None => Value::Null,
            },
            _ => Value::Null,
        }
    }

    fn resolve_json(&self, root: Option<&serde_json::Value>, parts: &[String]) -> Value {
        let mut cur = match root {
            Some(v) => v,
            None => return Value::Null,
        };
        for p in parts {
            cur = match cur.get(p) {
                Some(v) => v,
                None => return Value::Null,
            };
        }
        match cur {
            serde_json::Value::String(s) => Value::Str(s.clone()),
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Number(n) => match n.as_f64() {
                Some(f) => Value::Num(f),
                None => Value::Null,
            },
            _ => Value::Null,
        }
    }
}

/// Whether `side` is an `auth.*` value the caller does not have, compared to
/// something other than the literal `null`. A caller with no user or no
/// active org equals no row, not even a row whose owner or org is empty.
/// `auth.userId == null` still asks whether the caller is signed out.
fn unset_auth_value(side: &Ast, value: &Value, other: &Ast) -> bool {
    matches!(value, Value::Null)
        && matches!(side, Ast::Path(parts) if parts.first().is_some_and(|root| root == "auth"))
        && !matches!(other, Ast::Null)
}

fn values_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        // Numeric whenever EITHER side is a real number — so a numeric field
        // compares true to a quoted-number literal (`data.count == "3"`, the
        // pre-literals workaround) AND to a bare literal (`data.count == 3`).
        // String-vs-string stays exact (so `"0123" != "00123"`).
        (Value::Num(_), _) | (_, Value::Num(_)) => match (num_coerce(a), num_coerce(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        (Value::Str(x), Value::Str(y)) => x == y,
        // Mixed types (e.g. str vs bool, anything vs null) are never equal.
        _ => false,
    }
}

/// Coerce a value to f64 for numeric comparison: a real number, or a string
/// that parses cleanly as one. Bool/Null/non-numeric strings → `None`.
fn num_coerce(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Total, deny-safe ordering for `<`/`<=`/`>`/`>=`. Returns `None` when the
/// operands aren't meaningfully orderable (null, booleans, a number vs a
/// non-numeric string) — callers treat `None` as "comparison false", i.e.
/// deny. Numbers compare numerically (incl. numeric strings when the other
/// side is a number); two strings compare chronologically when both are valid
/// RFC-3339 timestamps, else lexicographically.
fn compare_values(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Num(_), _) | (_, Value::Num(_)) => num_coerce(a)?.partial_cmp(&num_coerce(b)?),
        (Value::Str(x), Value::Str(y)) => Some(
            match (
                chrono::DateTime::parse_from_rfc3339(x),
                chrono::DateTime::parse_from_rfc3339(y),
            ) {
                (Ok(dx), Ok(dy)) => dx.cmp(&dy),
                _ => x.as_str().cmp(y.as_str()),
            },
        ),
        // Null, bool, or mixed → not orderable.
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::ManifestPolicy;

    // -----------------------------------------------------------------------
    // New expression grammar: &&, ||, !, parens, nested paths
    // -----------------------------------------------------------------------

    fn alice_owns(post_author: &str) -> (AuthContext, serde_json::Value) {
        let auth = AuthContext::authenticated("alice".into());
        let data = serde_json::json!({ "authorId": post_author, "status": "draft" });
        (auth, data)
    }

    #[test]
    fn a_caller_without_a_user_or_org_matches_no_unowned_row() {
        let anon = AuthContext::anonymous();
        let unowned = serde_json::json!({ "userId": null, "orgId": null });
        let allowed = |expr: &str, auth: &AuthContext| {
            matches!(
                evaluate_allow(expr, auth, Some(&unowned), None),
                PolicyResult::Allowed
            )
        };
        let member = AuthContext::authenticated("u1".into());
        for expr in [
            "data.userId == auth.userId",
            "auth.userId == data.userId",
            "!(data.userId != auth.userId)",
            "data.userId != auth.userId",
            "!(data.userId == auth.userId)",
            "!(data.userId == auth.userId || auth.isAdmin)",
        ] {
            assert!(!allowed(expr, &anon), "{expr}");
        }
        // Signed in, with no active org.
        assert!(!allowed("data.orgId == auth.tenantId", &member));
        // A comparison that does not involve the caller keeps its meaning,
        // and so does the literal `null`.
        assert!(allowed("data.userId == data.orgId", &anon));
        assert!(allowed("data.userId == null", &anon));
        assert!(allowed("auth.userId == null", &anon));
        assert!(!allowed("auth.userId != null", &anon));

        let owned = serde_json::json!({ "userId": "u1" });
        assert!(matches!(
            evaluate_allow("data.userId == auth.userId", &member, Some(&owned), None),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn conjunction_needs_both_sides() {
        let (auth, data) = alice_owns("alice");
        let r = evaluate_allow(
            "auth.userId != null && auth.userId == data.authorId",
            &auth,
            Some(&data),
            None,
        );
        assert!(matches!(r, PolicyResult::Allowed));
    }

    #[test]
    fn conjunction_fails_when_either_fails() {
        let (auth, data) = alice_owns("bob"); // not alice
        let r = evaluate_allow(
            "auth.userId != null && auth.userId == data.authorId",
            &auth,
            Some(&data),
            None,
        );
        assert!(!r.is_allowed());
    }

    #[test]
    fn disjunction_allows_admin_or_owner() {
        // Non-admin authed user; data owner is alice; check passes via owner.
        let (auth, data) = alice_owns("alice");
        let r = evaluate_allow(
            "auth.isAdmin || auth.userId == data.authorId",
            &auth,
            Some(&data),
            None,
        );
        assert!(matches!(r, PolicyResult::Allowed));

        // Admin short-circuits even when not the owner.
        let admin = AuthContext::admin();
        let r2 = evaluate_allow(
            "auth.isAdmin || auth.userId == data.authorId",
            &admin,
            Some(&data),
            None,
        );
        assert!(matches!(r2, PolicyResult::Allowed));
    }

    #[test]
    fn negation_inverts_bool() {
        let auth = AuthContext::anonymous();
        let r = evaluate_allow("!auth.isAdmin", &auth, None, None);
        assert!(matches!(r, PolicyResult::Allowed));

        let admin = AuthContext::admin();
        let r2 = evaluate_allow("!auth.isAdmin", &admin, None, None);
        assert!(!r2.is_allowed());
    }

    #[test]
    fn parentheses_group_correctly() {
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "public": true });
        // Should evaluate as: admin OR (authed AND public)
        let expr = "auth.isAdmin || (auth.userId != null && data.public == true)";
        assert!(!evaluate_allow(expr, &auth, Some(&data), None).is_allowed());

        let authed = AuthContext::authenticated("alice".into());
        assert!(evaluate_allow(expr, &authed, Some(&data), None).is_allowed());
    }

    #[test]
    fn nested_data_path() {
        let auth = AuthContext::authenticated("alice".into());
        let data = serde_json::json!({ "author": { "id": "alice" } });
        assert!(
            evaluate_allow("auth.userId == data.author.id", &auth, Some(&data), None).is_allowed()
        );
    }

    #[test]
    fn null_comparison() {
        let auth = AuthContext::authenticated("alice".into());
        let data = serde_json::json!({ "deletedAt": null });
        assert!(evaluate_allow("data.deletedAt == null", &auth, Some(&data), None).is_allowed());
    }

    #[test]
    fn string_literal_equality() {
        let auth = AuthContext::authenticated("alice".into());
        let data = serde_json::json!({ "status": "published" });
        assert!(
            evaluate_allow("data.status == \"published\"", &auth, Some(&data), None).is_allowed()
        );
        assert!(!evaluate_allow("data.status == \"draft\"", &auth, Some(&data), None).is_allowed());
    }

    #[test]
    fn tenant_predicate() {
        let auth = AuthContext::authenticated("alice".into()).with_tenant("acme".into());
        let data = serde_json::json!({ "tenantId": "acme" });
        assert!(
            evaluate_allow("auth.tenantId == data.tenantId", &auth, Some(&data), None).is_allowed()
        );
        let data2 = serde_json::json!({ "tenantId": "other" });
        assert!(
            !evaluate_allow("auth.tenantId == data.tenantId", &auth, Some(&data2), None)
                .is_allowed()
        );
    }

    #[test]
    fn malformed_expression_denies_closed() {
        let auth = AuthContext::admin();
        let r = evaluate_allow("auth.userId == ", &auth, None, None);
        assert!(!r.is_allowed(), "parse error must fail closed");
    }

    #[test]
    fn unknown_identifier_resolves_to_null() {
        // Fail-closed: an unknown top-level identifier becomes null, so a
        // comparison against anything non-null is false.
        let auth = AuthContext::admin();
        let r = evaluate_allow("zzz.field == \"x\"", &auth, None, None);
        assert!(!r.is_allowed());
    }

    // -----------------------------------------------------------------------
    // Regression tests from the 2026 policy review.
    // -----------------------------------------------------------------------

    #[test]
    fn string_escape_n_is_newline() {
        // The scanner honors the standard escape set and preserves UTF-8:
        // `\n` stays a newline, not the letter `n`.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "note": "line1\nline2" });
        assert!(
            evaluate_allow("data.note == \"line1\\nline2\"", &auth, Some(&data), None).is_allowed()
        );
    }

    #[test]
    fn string_escape_unknown_is_error() {
        // An unknown escape like `\q` is a parse error that fails closed —
        // authors get loud feedback instead of a subtly-wrong rule.
        let auth = AuthContext::anonymous();
        let r = evaluate_allow("data.x == \"\\q\"", &auth, None, None);
        assert!(!r.is_allowed());
    }

    #[test]
    fn string_literal_preserves_utf8() {
        // Prior bug: `unescaped.push(b as char)` mangled `é` into garbage.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "name": "café" });
        assert!(evaluate_allow("data.name == \"café\"", &auth, Some(&data), None).is_allowed());
    }

    #[test]
    fn not_precedence_binds_tighter_than_eq() {
        // Prior bug: `!auth.isAdmin == false` parsed as `!(auth.isAdmin == false)`,
        // so an anonymous caller (whose isAdmin is false) would be DENIED
        // because !(false == false) == !(true) == false. With correct
        // precedence `(!auth.isAdmin) == false` is (!false) == false == true
        // only when isAdmin is true.
        let anon = AuthContext::anonymous();
        let admin = AuthContext::admin();
        // For anonymous: (!false) == false  ->  true == false -> false
        let r = evaluate_allow("!auth.isAdmin == false", &anon, None, None);
        assert!(!r.is_allowed(), "anon: (!false) == false should be false");
        // For admin: (!true) == false  ->  false == false -> true
        let r2 = evaluate_allow("!auth.isAdmin == false", &admin, None, None);
        assert!(r2.is_allowed(), "admin: (!true) == false should be true");
    }

    #[test]
    fn auth_path_rejects_extra_segments() {
        // Prior bug: `auth.isAdmin.foo` resolved as if it were `auth.isAdmin`
        // because `resolve_auth` only looked at the first segment. Now extra
        // segments return Null, which makes the comparison false.
        let admin = AuthContext::admin();
        let r = evaluate_allow("auth.isAdmin.foo == true", &admin, None, None);
        assert!(!r.is_allowed(), "extra segment must resolve to null");
        let r2 = evaluate_allow("auth.userId.x == \"anyone\"", &admin, None, None);
        assert!(!r2.is_allowed());
    }

    #[test]
    fn deep_nesting_rejected_not_panicking() {
        // Prior bug: no depth cap; 10_000 parens would stack-overflow.
        // Now the parser returns an error well before that, and
        // evaluate_allow converts it to Denied.
        let auth = AuthContext::anonymous();
        let expr = format!("{}true{}", "(".repeat(200), ")".repeat(200));
        let r = evaluate_allow(&expr, &auth, None, None);
        assert!(!r.is_allowed(), "deep nesting must deny closed, not panic");
    }

    #[test]
    fn moderate_nesting_still_parses() {
        // The cap must not break realistic expressions. 10 levels is fine.
        let auth = AuthContext::anonymous();
        let expr = format!("{}true{}", "(".repeat(10), ")".repeat(10));
        assert!(evaluate_allow(&expr, &auth, None, None).is_allowed());
    }

    #[test]
    fn parse_quoted_list_single_role() {
        assert_eq!(
            parse_quoted_string_list("\"admin\"").unwrap(),
            vec!["admin"]
        );
    }

    #[test]
    fn parse_quoted_list_two_roles() {
        assert_eq!(
            parse_quoted_string_list("'billing', 'admin'").unwrap(),
            vec!["billing", "admin"]
        );
    }

    #[test]
    fn custom_role_policy_checks_are_exact_and_deny_by_default() {
        let reviewer = AuthContext::user("u-reviewer".into()).with_roles(vec!["reviewer".into()]);
        assert!(evaluate_allow("auth.hasRole('reviewer')", &reviewer, None, None).is_allowed());
        assert!(!evaluate_allow("auth.hasRole('member')", &reviewer, None, None).is_allowed());
        assert!(!evaluate_allow("auth.hasRole('admin')", &reviewer, None, None).is_allowed());
        assert!(
            !evaluate_allow("auth.hasAnyRole('owner', 'admin')", &reviewer, None, None,)
                .is_allowed()
        );
    }

    #[test]
    fn parse_quoted_list_comma_inside_string_is_literal() {
        // This is the whole point of the fix.
        assert_eq!(
            parse_quoted_string_list("\"billing,admin\"").unwrap(),
            vec!["billing,admin"]
        );
    }

    #[test]
    fn parse_quoted_list_rejects_unquoted() {
        assert!(parse_quoted_string_list("admin").is_err());
    }

    #[test]
    fn parse_quoted_list_rejects_unterminated() {
        assert!(parse_quoted_string_list("\"unterminated").is_err());
    }

    // Synthesizes a manifest with the three policies these tests
    // exercise (one entity-read owner check, one authenticated-only
    // action, one input-owner action). Keeping it in-memory means the
    // tests don't break when the example app drops or restructures
    // its policies — the assertions describe a fixed policy shape,
    // and that shape lives here next to the assertions.
    fn test_manifest() -> AppManifest {
        let owner_read_todos = pylon_kernel::ManifestPolicy {
            name: "ownerReadTodos".into(),
            entity: Some("Todo".into()),
            allow_read: Some("auth.userId == data.authorId".into()),
            ..Default::default()
        };
        let authenticated_create = pylon_kernel::ManifestPolicy {
            name: "authenticatedCreate".into(),
            action: Some("createTodo".into()),
            allow: "auth.userId != null".into(),
            ..Default::default()
        };
        let owner_toggle = pylon_kernel::ManifestPolicy {
            name: "ownerToggle".into(),
            action: Some("toggleTodo".into()),
            allow: "auth.userId == input.authorId".into(),
            ..Default::default()
        };
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "todo-app".into(),
            version: "0.1.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![owner_read_todos, authenticated_create, owner_toggle],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    #[test]
    fn engine_from_manifest() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let entity_policy_count: usize =
            engine.entity_policies_by_name.values().map(Vec::len).sum();
        assert_eq!(entity_policy_count, 1); // ownerReadTodos
        assert_eq!(engine.action_policies.len(), 2); // authenticatedCreate, ownerToggle
    }

    #[test]
    fn wrong_case_entity_names_the_real_entity_instead_of_blaming_policies() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![ManifestPolicy {
                name: "item".into(),
                entity: Some("Item".into()),
                allow_read: Some("true".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let eng = PolicyEngine::from_manifest(&manifest);
        let anon = AuthContext::anonymous();

        // `item` is still denied — casing does not grant access.
        let denied = eng.check_entity_read("item", &anon, None);
        let reason = match &denied {
            PolicyResult::Denied { reason, .. } => reason.clone(),
            other => panic!("expected denial, got {other:?}"),
        };
        // ...but the message must name `Item`, not send the caller off to
        // write a policy for an entity that does not exist. An agent follows
        // that advice literally and never recovers.
        assert!(
            reason.contains("Item"),
            "denial should name the real entity: {reason}"
        );
        assert!(
            !reason.contains("Register a policy"),
            "a casing mistake must not be reported as a missing policy: {reason}"
        );

        // A genuinely unknown entity keeps the original default-deny guidance.
        let unknown = eng.check_entity_read("Widget", &anon, None);
        let unknown_reason = match &unknown {
            PolicyResult::Denied { reason, .. } => reason.clone(),
            other => panic!("expected denial, got {other:?}"),
        };
        assert!(
            unknown_reason.contains("Register a policy"),
            "unknown entities still get the default-deny guidance: {unknown_reason}"
        );

        // The correct casing is unaffected.
        assert!(eng.check_entity_read("Item", &anon, None).is_allowed());
    }

    #[test]
    fn cached_policy_eval_is_correct_and_cache_is_populated() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![
                ManifestPolicy {
                    name: "pub".into(),
                    entity: Some("Pub".into()),
                    allow_read: Some("true".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "own".into(),
                    entity: Some("Own".into()),
                    allow_read: Some("auth.userId == data.ownerId".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "broken".into(),
                    entity: Some("Broken".into()),
                    allow_read: Some("auth.userId ==".into()),
                    ..Default::default()
                },
            ],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let eng = PolicyEngine::from_manifest(&manifest);
        let u1 = AuthContext::authenticated("u1".into());
        let anon = AuthContext::anonymous();

        // Public read allowed via the cached AST.
        assert!(eng.check_entity_read("Pub", &anon, None).is_allowed());

        // Row-dependent ownership: the cached AST evaluates per row.
        let mine = serde_json::json!({ "ownerId": "u1" });
        let theirs = serde_json::json!({ "ownerId": "u2" });
        assert!(eng.check_entity_read("Own", &u1, Some(&mine)).is_allowed());
        assert!(!eng
            .check_entity_read("Own", &u1, Some(&theirs))
            .is_allowed());

        // A malformed expression still denies (cached Err path == uncached).
        assert!(!eng.check_entity_read("Broken", &u1, None).is_allowed());

        // The cache was populated at construction — every distinct expression
        // compiled once, so per-row eval is a lookup, never a re-parse.
        assert!(eng.compiled.contains_key("true"));
        assert!(eng.compiled.contains_key("auth.userId == data.ownerId"));
        assert!(eng.compiled.get("auth.userId ==").unwrap().is_err());
    }

    #[test]
    fn entity_policies_bucketed_by_name_and_every_policy_enforced() {
        // #350: the by-name index must bucket ALL policies for an entity
        // together, and the lookup must be exact. A second policy on the SAME
        // entity is an additional AND-gate — if it denies, the whole denies —
        // so this also proves the index didn't drop the 2nd policy.
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![
                ManifestPolicy {
                    name: "doc_open".into(),
                    entity: Some("Doc".into()),
                    allow_read: Some("true".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "doc_locked".into(),
                    entity: Some("Doc".into()), // 2nd gate on the SAME entity
                    allow_read: Some("false".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "other".into(),
                    entity: Some("Other".into()),
                    allow_read: Some("true".into()),
                    ..Default::default()
                },
            ],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let eng = PolicyEngine::from_manifest(&manifest);

        // Exact, bucketed lookup — no per-call scan/alloc.
        assert_eq!(eng.entity_policies_for("Doc").len(), 2);
        assert_eq!(eng.entity_policies_for("Other").len(), 1);
        assert!(eng.entity_policies_for("Missing").is_empty());

        // Both Doc gates run: doc_open allows, doc_locked denies → denied.
        // If the index had dropped the 2nd same-entity policy, this would
        // wrongly allow.
        let anon = AuthContext::anonymous();
        assert!(
            !eng.check_entity_read("Doc", &anon, None).is_allowed(),
            "a second same-entity policy must still gate the read"
        );
        assert!(eng.check_entity_read("Other", &anon, None).is_allowed());
    }

    #[test]
    fn no_policies_denies_access_default_deny() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        // User entity has no policies in the test manifest. Default-
        // deny refuses access for non-admin callers — the alternative
        // (default-allow) is the Supabase RLS footgun where a forgotten
        // policy ships PII publicly.
        let anon = AuthContext::anonymous();
        let result = engine.check_entity_read("User", &anon, None);
        assert!(
            !result.is_allowed(),
            "anonymous must be denied without a policy"
        );

        let user = AuthContext::authenticated("user-1".into());
        let result = engine.check_entity_read("User", &user, None);
        assert!(
            !result.is_allowed(),
            "authenticated user must also be denied without a policy"
        );

        // Admin still bypasses — needed for migrations + Studio.
        let admin = AuthContext::admin();
        let result = engine.check_entity_read("User", &admin, None);
        assert!(
            result.is_allowed(),
            "admin must bypass the default-deny gate"
        );
    }

    #[test]
    fn admin_with_active_tenant_is_scoped_on_reads() {
        // 2026-06-04 regression: an admin (PYLON_ADMIN_EMAILS / adminField)
        // who has selected a tenant in the product UI must NOT have other
        // tenants' rows served to them. Before the fix the blanket
        // `if is_admin { Allowed }` bypass leaked every tenant's rows into
        // the admin's entity-API responses AND their browser sync replica
        // (an owner of org A saw org B's recordings / renders / viewers).
        let recording_policy = ManifestPolicy {
            name: "recordingOrg".into(),
            entity: Some("Recording".into()),
            allow_read: Some("auth.tenantId == data.orgId".into()),
            ..Default::default()
        };
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "t".into(),
            version: "0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![recording_policy],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let engine = PolicyEngine::from_manifest(&manifest);

        let own = serde_json::json!({ "id": "r1", "orgId": "acme" });
        let foreign = serde_json::json!({ "id": "r2", "orgId": "other" });

        // Admin WITH an active tenant: scoped exactly like a member — its
        // own org's row is allowed, a foreign org's row is DENIED. This is
        // the leak being closed.
        let admin_scoped = AuthContext::admin().with_tenant("acme".into());
        assert!(
            engine
                .check_entity_read("Recording", &admin_scoped, Some(&own))
                .is_allowed(),
            "admin-with-tenant reads its OWN tenant's row"
        );
        assert!(
            !engine
                .check_entity_read("Recording", &admin_scoped, Some(&foreign))
                .is_allowed(),
            "admin-with-tenant must NOT read a FOREIGN tenant's row (cross-tenant leak)"
        );

        // Admin with NO active tenant (operator CLI / Studio's cross-tenant
        // view): full read bypass preserved — both rows visible.
        let admin_global = AuthContext::admin();
        assert!(engine
            .check_entity_read("Recording", &admin_global, Some(&own))
            .is_allowed());
        assert!(
            engine
                .check_entity_read("Recording", &admin_global, Some(&foreign))
                .is_allowed(),
            "admin with no selected tenant keeps the cross-tenant read bypass"
        );

        // Non-admin member: unchanged — own allowed, foreign denied.
        let member = AuthContext::authenticated("u1".into()).with_tenant("acme".into());
        assert!(engine
            .check_entity_read("Recording", &member, Some(&own))
            .is_allowed());
        assert!(!engine
            .check_entity_read("Recording", &member, Some(&foreign))
            .is_allowed());

        // Scan pre-check: admin-with-tenant must NOT short-circuit-allow
        // (which would skip the per-row fence). The data-dependent tenant
        // predicate defers to per-row filtering, so the scan still
        // proceeds (Allowed) and the per-row read fence above drops foreign
        // rows. Admin-global short-circuits as before.
        assert!(
            engine
                .check_entity_scan("Recording", &admin_scoped)
                .is_allowed(),
            "tenant predicate defers to per-row filtering, so the scan proceeds"
        );
        assert!(engine
            .check_entity_scan("Recording", &admin_global)
            .is_allowed());

        // Writes keep the unconditional admin bypass (writes are
        // tenant-stamped by TenantScopePlugin and operator tooling relies
        // on it). Only the cross-tenant READ exposure is the boundary fixed
        // here — assert the write bypass is intentionally preserved.
        assert!(
            engine
                .check_entity(
                    "Recording",
                    EntityAction::Update,
                    &admin_scoped,
                    Some(&foreign)
                )
                .is_allowed(),
            "admin write bypass is intentionally preserved (not the read-leak boundary)"
        );
    }

    #[test]
    fn underscore_entities_are_admin_only() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        // Framework tables have no policies, so default-deny applies: a
        // client reaches them only as an unscoped admin.
        for auth in [
            AuthContext::anonymous(),
            AuthContext::authenticated("u1".into()),
        ] {
            assert!(!engine
                .check_entity_read("_Connection", &auth, None)
                .is_allowed());
            assert!(!engine.check_entity_scan("_Connection", &auth).is_allowed());
            assert!(!engine
                .check_entity_read_aggregate("_Connection", &auth)
                .is_allowed());
        }
        assert!(engine
            .check_entity_read("_Connection", &AuthContext::admin(), None)
            .is_allowed());
    }

    #[test]
    fn missing_action_rule_defaults_to_deny() {
        // Build a manifest with a Todo policy that ONLY defines
        // allow_read — allow_insert/update/delete are all unset.
        // Pre-fix: writes were silently allowed. Post-fix: missing
        // rule = deny.
        let m = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "todo_read_only".into(),
                entity: Some("Todo".into()),
                allow_read: Some("auth.userId != null".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let engine = PolicyEngine::from_manifest(&m);
        let user = AuthContext::authenticated("user-1".into());

        // Read works (rule is present).
        let read = engine.check_entity_read("Todo", &user, None);
        assert!(read.is_allowed());

        // Insert/update/delete have no rule → deny.
        let insert = engine.check_entity_insert("Todo", &user, None);
        assert!(
            !insert.is_allowed(),
            "insert must be denied without an allow_insert rule"
        );
        let update = engine.check_entity_update("Todo", &user, None, None);
        assert!(
            !update.is_allowed(),
            "update must be denied without an allow_update rule"
        );
        let delete = engine.check_entity_delete("Todo", &user, None);
        assert!(
            !delete.is_allowed(),
            "delete must be denied without an allow_delete rule"
        );
    }

    #[test]
    fn wildcard_allow_opens_intentionally_public_entity() {
        // Apps that genuinely want a public table declare a policy
        // with `allow: "true"`. This is the explicit opt-in to the
        // pre-fix default behavior, scoped to one entity.
        let m = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "public_blog".into(),
                entity: Some("Post".into()),
                allow: "true".into(),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let engine = PolicyEngine::from_manifest(&m);
        let anon = AuthContext::anonymous();
        let result = engine.check_entity_read("Post", &anon, None);
        assert!(
            result.is_allowed(),
            "wildcard allow must permit anonymous reads"
        );
    }

    #[test]
    fn auth_required_denies_anonymous() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let auth = AuthContext::anonymous();
        let result = engine.check_action("createTodo", &auth, None);
        assert!(!result.is_allowed());
    }

    #[test]
    fn auth_required_allows_authenticated() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let auth = AuthContext::authenticated("user-1".into());
        let result = engine.check_action("createTodo", &auth, None);
        assert!(result.is_allowed());
    }

    #[test]
    fn owner_check_on_entity() {
        let engine = PolicyEngine::from_manifest(&test_manifest());

        // Owner access allowed.
        let auth = AuthContext::authenticated("user-1".into());
        let data = serde_json::json!({"authorId": "user-1"});
        let result = engine.check_entity_read("Todo", &auth, Some(&data));
        assert!(result.is_allowed());

        // Non-owner denied.
        let auth = AuthContext::authenticated("user-2".into());
        let result = engine.check_entity_read("Todo", &auth, Some(&data));
        assert!(!result.is_allowed());
    }

    #[test]
    fn owner_check_on_action_input() {
        let engine = PolicyEngine::from_manifest(&test_manifest());

        // toggleTodo requires auth.userId == input.authorId
        let auth = AuthContext::authenticated("user-1".into());
        let input = serde_json::json!({"authorId": "user-1", "todoId": "todo-1"});
        let result = engine.check_action("toggleTodo", &auth, Some(&input));
        assert!(result.is_allowed());

        let auth = AuthContext::authenticated("user-2".into());
        let result = engine.check_action("toggleTodo", &auth, Some(&input));
        assert!(!result.is_allowed());
    }

    #[test]
    fn true_expression_always_allows() {
        let result = evaluate_allow("true", &AuthContext::anonymous(), None, None);
        assert!(result.is_allowed());
    }

    #[test]
    fn false_expression_always_denies() {
        let result = evaluate_allow("false", &AuthContext::anonymous(), None, None);
        assert!(!result.is_allowed());
    }

    #[test]
    fn unknown_expression_denies() {
        let result = evaluate_allow(
            "some.complex.expression",
            &AuthContext::anonymous(),
            None,
            None,
        );
        assert!(!result.is_allowed());
    }

    // -- Admin bypass --

    #[test]
    fn admin_bypasses_entity_policy() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let admin = AuthContext::admin();
        let result = engine.check_entity_read("Todo", &admin, None);
        assert!(result.is_allowed());
    }

    #[test]
    fn admin_bypasses_action_policy() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let admin = AuthContext::admin();
        let result = engine.check_action("createTodo", &admin, None);
        assert!(result.is_allowed());
    }

    #[test]
    fn non_admin_still_denied() {
        let engine = PolicyEngine::from_manifest(&test_manifest());
        let anon = AuthContext::anonymous();
        let result = engine.check_action("createTodo", &anon, None);
        assert!(!result.is_allowed());
    }

    // -- Expression edge cases --

    #[test]
    fn data_field_check_without_data() {
        let result = evaluate_allow(
            "auth.userId == data.authorId",
            &AuthContext::authenticated("user-1".into()),
            None, // no data
            None,
        );
        assert!(!result.is_allowed());
    }

    #[test]
    fn input_field_check_without_input() {
        let result = evaluate_allow(
            "auth.userId == input.authorId",
            &AuthContext::authenticated("user-1".into()),
            None,
            None, // no input
        );
        assert!(!result.is_allowed());
    }

    #[test]
    fn data_field_user_mismatch() {
        let data = serde_json::json!({"authorId": "other-user"});
        let result = evaluate_allow(
            "auth.userId == data.authorId",
            &AuthContext::authenticated("user-1".into()),
            Some(&data),
            None,
        );
        assert!(!result.is_allowed());
    }

    #[test]
    fn input_field_user_mismatch() {
        let input = serde_json::json!({"authorId": "other-user"});
        let result = evaluate_allow(
            "auth.userId == input.authorId",
            &AuthContext::authenticated("user-1".into()),
            None,
            Some(&input),
        );
        assert!(!result.is_allowed());
    }

    #[test]
    fn data_field_anonymous_denied() {
        let data = serde_json::json!({"authorId": "user-1"});
        let result = evaluate_allow(
            "auth.userId == data.authorId",
            &AuthContext::anonymous(),
            Some(&data),
            None,
        );
        assert!(!result.is_allowed());
    }

    // -----------------------------------------------------------------------
    // exists() syntax — parser, evaluation, resolver wiring
    // -----------------------------------------------------------------------

    struct StubResolver {
        /// Captures each call so tests can assert on the conditions
        /// that were sent to the underlying store.
        calls: std::sync::Mutex<Vec<(String, Vec<(Vec<String>, ExistsOp, serde_json::Value)>)>>,
        verdict: bool,
    }

    impl StubResolver {
        fn new(verdict: bool) -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                verdict,
            }
        }
    }

    impl PolicyDataResolver for StubResolver {
        fn entity_exists(
            &self,
            entity: &str,
            conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
        ) -> Result<bool, LookupError> {
            self.calls
                .lock()
                .unwrap()
                .push((entity.to_string(), conditions.to_vec()));
            Ok(self.verdict)
        }
    }

    #[test]
    fn exists_parses_single_condition() {
        // Smoke test: parse error would surface as `Policy parse error: …`
        // in the Denied reason. Allowed/Denied is determined by the
        // stub resolver. With verdict=true the policy passes.
        let resolver = StubResolver::new(true);
        let r = evaluate_allow_inner(
            "exists(OrgMember where userId == auth.userId)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Allowed), "got {r:?}");

        let calls = resolver.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "OrgMember");
        assert_eq!(
            calls[0].1,
            vec![(
                vec!["userId".to_string()],
                ExistsOp::Eq,
                serde_json::Value::String("alice".into())
            )]
        );
    }

    #[test]
    fn exists_parses_multiple_conditions() {
        let resolver = StubResolver::new(true);
        let data = serde_json::json!({"orgId": "org-1"});
        let r = evaluate_allow_inner(
            "exists(OrgMember where orgId == data.orgId and userId == auth.userId)",
            &AuthContext::authenticated("alice".into()),
            Some(&data),
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Allowed), "got {r:?}");

        let calls = resolver.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let (entity, conditions) = &calls[0];
        assert_eq!(entity, "OrgMember");
        assert_eq!(conditions.len(), 2);
        assert_eq!(
            conditions[0],
            (
                vec!["orgId".to_string()],
                ExistsOp::Eq,
                serde_json::Value::String("org-1".into())
            )
        );
        assert_eq!(
            conditions[1],
            (
                vec!["userId".to_string()],
                ExistsOp::Eq,
                serde_json::Value::String("alice".into())
            )
        );
    }

    #[test]
    fn exists_parses_not_equal_conditions() {
        let resolver = StubResolver::new(true);
        let r = evaluate_allow_inner(
            "exists(User where id == auth.userId and role != \"viewer\" and isViewer != true)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Allowed), "got {r:?}");
        let calls = resolver.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            vec![
                (
                    vec!["id".to_string()],
                    ExistsOp::Eq,
                    serde_json::Value::String("alice".into()),
                ),
                (
                    vec!["role".to_string()],
                    ExistsOp::Ne,
                    serde_json::Value::String("viewer".into()),
                ),
                (
                    vec!["isViewer".to_string()],
                    ExistsOp::Ne,
                    serde_json::Value::Bool(true),
                ),
            ]
        );
    }

    #[test]
    fn exists_not_equal_null_literal_allowed_but_missing_path_denies() {
        let resolver = StubResolver::new(true);
        // Literal `!= null` passes through to resolver as (Ne, Null).
        let r = evaluate_allow_inner(
            "exists(User where id == auth.userId and role != null)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Allowed), "got {r:?}");
        assert_eq!(resolver.calls.lock().unwrap().len(), 1);

        // Missing path `data.missing` resolving to null MUST deny without calling resolver.
        let resolver2 = StubResolver::new(true);
        let r2 = evaluate_allow_inner(
            "exists(User where id == auth.userId and role != data.missing)",
            &AuthContext::authenticated("alice".into()),
            Some(&serde_json::json!({})),
            None,
            Some(&resolver2),
        );
        assert!(matches!(r2, PolicyResult::Denied { .. }), "got {r2:?}");
        assert_eq!(resolver2.calls.lock().unwrap().len(), 0);
    }

    #[test]
    fn exists_denies_when_resolver_says_no_match() {
        let resolver = StubResolver::new(false);
        let r = evaluate_allow_inner(
            "exists(OrgMember where userId == auth.userId)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Denied { .. }));
    }

    #[test]
    fn exists_without_resolver_denies_with_clear_reason() {
        // If a runtime forgets to wire a resolver but the policy
        // still uses `exists()`, we must NOT silently allow — fail
        // closed with a reason that points the operator at the
        // missing wire-up.
        let r = evaluate_allow_inner(
            "exists(OrgMember where userId == auth.userId)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            None,
        );
        match r {
            PolicyResult::Denied { reason, .. } => {
                assert!(
                    reason.contains("no data resolver wired"),
                    "unexpected reason: {reason}"
                );
            }
            _ => panic!("expected Denied, got {r:?}"),
        }
    }

    #[test]
    fn exists_composes_with_outer_and() {
        // The intended dashboard pattern: outer auth gate AND a
        // membership check. Both must pass. Outer grammar uses
        // `&&` (the bare keyword `and` is reserved for inside
        // `exists(...)`).
        let resolver = StubResolver::new(true);
        let r = evaluate_allow_inner(
            "auth.userId != null && exists(OrgMember where userId == auth.userId)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        assert!(matches!(r, PolicyResult::Allowed), "got {r:?}");
    }

    #[test]
    fn exists_rejects_empty_body() {
        let resolver = StubResolver::new(true);
        let r = evaluate_allow_inner(
            "exists(OrgMember where)",
            &AuthContext::authenticated("alice".into()),
            None,
            None,
            Some(&resolver),
        );
        // Parse error → Denied with a parse-error reason.
        match r {
            PolicyResult::Denied { reason, .. } => assert!(
                reason.contains("Policy parse error"),
                "unexpected reason: {reason}"
            ),
            _ => panic!("expected Denied, got {r:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Numeric literals + ordering comparisons (<, <=, >, >=)
    // -----------------------------------------------------------------------

    #[test]
    fn numeric_literal_equality() {
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "count": 3 });
        assert!(evaluate_allow("data.count == 3", &auth, Some(&data), None).is_allowed());
        assert!(!evaluate_allow("data.count == 4", &auth, Some(&data), None).is_allowed());
    }

    #[test]
    fn numeric_ordering_int_and_float() {
        let auth = AuthContext::anonymous();
        let hi = serde_json::json!({ "priority": 5, "score": 4.9 });
        let lo = serde_json::json!({ "priority": 2, "score": 4.1 });
        assert!(evaluate_allow("data.priority >= 3", &auth, Some(&hi), None).is_allowed());
        assert!(!evaluate_allow("data.priority >= 3", &auth, Some(&lo), None).is_allowed());
        assert!(evaluate_allow("data.priority < 3", &auth, Some(&lo), None).is_allowed());
        assert!(evaluate_allow("data.score > 4.5", &auth, Some(&hi), None).is_allowed());
        assert!(!evaluate_allow("data.score > 4.5", &auth, Some(&lo), None).is_allowed());
    }

    #[test]
    fn negative_numeric_literal() {
        let auth = AuthContext::anonymous();
        let neg = serde_json::json!({ "balance": -5 });
        let pos = serde_json::json!({ "balance": 10 });
        assert!(evaluate_allow("data.balance < 0", &auth, Some(&neg), None).is_allowed());
        assert!(!evaluate_allow("data.balance < 0", &auth, Some(&pos), None).is_allowed());
    }

    #[test]
    fn numeric_field_vs_quoted_number_is_backward_compatible() {
        // Before numeric literals existed, the only way to compare a number
        // field was against a quoted string. That must still work.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "count": 3 });
        assert!(evaluate_allow("data.count == \"3\"", &auth, Some(&data), None).is_allowed());
    }

    #[test]
    fn string_equality_stays_exact_not_numeric() {
        // Two strings must compare exactly — NOT be coerced to numbers — so
        // zero-padded ids/zips don't collide.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "zip": "0123" });
        assert!(!evaluate_allow("data.zip == \"00123\"", &auth, Some(&data), None).is_allowed());
        let exact = serde_json::json!({ "zip": "00123" });
        assert!(evaluate_allow("data.zip == \"00123\"", &auth, Some(&exact), None).is_allowed());
    }

    #[test]
    fn comparison_is_deny_safe_on_unorderable_operands() {
        let auth = AuthContext::anonymous();
        // Missing field → null → comparison false (deny).
        let empty = serde_json::json!({});
        assert!(!evaluate_allow("data.missing < 3", &auth, Some(&empty), None).is_allowed());
        // Boolean vs number → not orderable → deny.
        let flag = serde_json::json!({ "flag": true });
        assert!(!evaluate_allow("data.flag < 3", &auth, Some(&flag), None).is_allowed());
        // Number vs non-numeric string → deny.
        let name = serde_json::json!({ "name": "bob" });
        assert!(!evaluate_allow("data.name >= 3", &auth, Some(&name), None).is_allowed());
    }

    #[test]
    fn string_ordering_is_chronological_for_timestamps() {
        let auth = AuthContext::anonymous();
        let row = serde_json::json!({
            "start": "2020-01-01T00:00:00Z",
            "end": "2020-12-31T23:59:59Z",
        });
        assert!(evaluate_allow("data.start < data.end", &auth, Some(&row), None).is_allowed());
        assert!(!evaluate_allow("data.end < data.start", &auth, Some(&row), None).is_allowed());
    }

    #[test]
    fn fabricated_operators_still_rejected() {
        // `in`, `+`, `ends_with` were never real — they must still fail to
        // parse (→ Denied), not silently behave.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "a": "x", "b": "x", "email": "a@x.com" });
        assert!(!evaluate_allow("data.a in data.b", &auth, Some(&data), None).is_allowed());
        assert!(
            !evaluate_allow("data.email ends_with \"@x.com\"", &auth, Some(&data), None)
                .is_allowed()
        );
    }

    // -----------------------------------------------------------------------
    // `now` binding — time windows
    // -----------------------------------------------------------------------

    #[test]
    fn now_enables_publish_window() {
        let auth = AuthContext::anonymous();
        // Past publish time → readable; future → not yet.
        let published = serde_json::json!({ "publishAt": "2000-01-01T00:00:00.000Z" });
        let scheduled = serde_json::json!({ "publishAt": "2999-01-01T00:00:00.000Z" });
        assert!(
            evaluate_allow("data.publishAt <= now", &auth, Some(&published), None).is_allowed()
        );
        assert!(
            !evaluate_allow("data.publishAt <= now", &auth, Some(&scheduled), None).is_allowed()
        );
    }

    #[test]
    fn time_is_formatted_only_when_used_and_keeps_the_start_instant() {
        let auth = AuthContext::anonymous();
        let env = EvalEnv {
            auth: &auth,
            data: None,
            input: None,
            resolver: None,
            now_epoch: 946_684_800,
            now: std::cell::OnceCell::new(),
            lookup_error: std::cell::RefCell::new(None),
        };
        assert!(matches!(
            env.eval(&compile_expr("true || now == null").unwrap()),
            EvalResult::True
        ));
        assert!(env.now.get().is_none());
        assert!(matches!(
            env.eval(&compile_expr("now == '2000-01-01T00:00:00Z'").unwrap()),
            EvalResult::True
        ));
        assert!(matches!(
            env.eval(&compile_expr("ago('1s') == '1999-12-31T23:59:59Z'").unwrap()),
            EvalResult::True
        ));
        assert_eq!(env.now.get().unwrap(), "2000-01-01T00:00:00Z");
    }

    #[test]
    fn now_enables_expiry_window() {
        let auth = AuthContext::anonymous();
        let live = serde_json::json!({ "expiresAt": "2999-01-01T00:00:00.000Z" });
        let expired = serde_json::json!({ "expiresAt": "2000-01-01T00:00:00.000Z" });
        assert!(evaluate_allow("data.expiresAt > now", &auth, Some(&live), None).is_allowed());
        assert!(!evaluate_allow("data.expiresAt > now", &auth, Some(&expired), None).is_allowed());
    }

    // -----------------------------------------------------------------------
    // `len(...)` — string length in characters
    // -----------------------------------------------------------------------

    #[test]
    fn len_caps_a_string_per_caller() {
        let user = AuthContext::authenticated("u1".into());
        let admin = AuthContext::admin();
        let expr = "auth.isAdmin || len(data.bio) <= 5";
        let short = serde_json::json!({ "bio": "hello" });
        let long = serde_json::json!({ "bio": "hello!" });
        // Characters, not bytes: five emoji are twenty bytes.
        let emoji = serde_json::json!({ "bio": "😀😀😀😀😀" });
        assert!(evaluate_allow(expr, &user, Some(&short), None).is_allowed());
        assert!(evaluate_allow(expr, &user, Some(&emoji), None).is_allowed());
        assert!(!evaluate_allow(expr, &user, Some(&long), None).is_allowed());
        assert!(evaluate_allow(expr, &admin, Some(&long), None).is_allowed());
        // Not a string (missing, number): null, which no comparison allows.
        let missing = serde_json::json!({});
        let number = serde_json::json!({ "bio": 12 });
        assert!(!evaluate_allow("len(data.bio) <= 5", &user, Some(&missing), None).is_allowed());
        assert!(!evaluate_allow("len(data.bio) <= 5", &user, Some(&number), None).is_allowed());
        // Both operand positions and a bare `len(...) > 0` truthiness check.
        assert!(evaluate_allow("5 >= len(data.bio)", &user, Some(&short), None).is_allowed());
        assert!(evaluate_allow("len(data.bio)", &user, Some(&short), None).is_allowed());
        let empty = serde_json::json!({ "bio": "" });
        assert!(!evaluate_allow("len(data.bio)", &user, Some(&empty), None).is_allowed());
    }

    #[test]
    fn the_documented_optional_field_limit_allows_a_missing_value() {
        let user = AuthContext::authenticated("u1".into());
        let expr = "data.bio == null || len(data.bio) <= 5";
        for (row, allowed) in [
            (serde_json::json!({}), true),
            (serde_json::json!({ "bio": null }), true),
            (serde_json::json!({ "bio": "hello" }), true),
            (serde_json::json!({ "bio": "hello!" }), false),
        ] {
            assert_eq!(
                evaluate_allow(expr, &user, Some(&row), None).is_allowed(),
                allowed,
                "{row}"
            );
        }
    }

    #[test]
    fn len_needs_one_path() {
        let user = AuthContext::authenticated("u1".into());
        let data = serde_json::json!({ "bio": "x" });
        for bad in ["len(\"bio\") < 5", "len() < 5", "len(data.bio, data.x) < 5"] {
            assert!(
                !evaluate_allow(bad, &user, Some(&data), None).is_allowed(),
                "{bad} must not parse into an allow"
            );
        }
    }

    // -----------------------------------------------------------------------
    // `ago(...)` — ROLLING time windows (the sync-window primitive)
    // -----------------------------------------------------------------------

    #[test]
    fn ago_enables_rolling_window() {
        let auth = AuthContext::anonymous();
        let yesterday = (chrono::Utc::now() - chrono::Duration::days(1))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let recent = serde_json::json!({ "createdAt": yesterday });
        let ancient = serde_json::json!({ "createdAt": "2000-01-01T00:00:00Z" });
        let expr = "data.createdAt >= ago(\"30d\")";
        assert!(evaluate_allow(expr, &auth, Some(&recent), None).is_allowed());
        assert!(!evaluate_allow(expr, &auth, Some(&ancient), None).is_allowed());
        // Missing field → null vs timestamp is not orderable → deny-safe.
        let bare = serde_json::json!({});
        assert!(!evaluate_allow(expr, &auth, Some(&bare), None).is_allowed());
    }

    #[test]
    fn ago_duration_units_and_compound_segments() {
        assert_eq!(parse_duration_secs("45s").unwrap(), 45);
        assert_eq!(parse_duration_secs("90m").unwrap(), 5_400);
        assert_eq!(parse_duration_secs("12h").unwrap(), 43_200);
        assert_eq!(parse_duration_secs("30d").unwrap(), 2_592_000);
        assert_eq!(parse_duration_secs("2w").unwrap(), 1_209_600);
        assert_eq!(parse_duration_secs("1d12h").unwrap(), 129_600);
    }

    #[test]
    fn ago_invalid_durations_fail_closed_at_parse() {
        // Bad unit / shape errors at PARSE time so a typo'd manifest fails
        // loudly instead of silently denying at evaluation.
        assert!(parse_duration_secs("30x").is_err());
        assert!(parse_duration_secs("").is_err());
        assert!(parse_duration_secs("d30").is_err());
        // And an expression carrying one is denied, never allowed.
        let auth = AuthContext::anonymous();
        let data = serde_json::json!({ "createdAt": "2999-01-01T00:00:00Z" });
        assert!(
            !evaluate_allow("data.createdAt >= ago(\"30x\")", &auth, Some(&data), None)
                .is_allowed()
        );
        // Non-string argument is rejected by the arg grammar.
        assert!(
            !evaluate_allow("data.createdAt >= ago(30)", &auth, Some(&data), None).is_allowed()
        );
    }

    // -----------------------------------------------------------------------
    // `existing` binding — alias of the current row (fixes shipped templates)
    // -----------------------------------------------------------------------

    #[test]
    fn scan_defers_existing_and_now_read_policies_to_per_row() {
        // A read policy that references the row via `existing.*` (or a row-
        // dependent `now` comparison) must be treated as per-row filterable at
        // scan time — NOT evaluated with no row and hard-denying the whole
        // entity. Regression for the `existing` alias + comparison feature.
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![
                // Single owner clause: with NO row (data=None) this evaluates
                // FALSE (existing.ownerId → null), so without treating
                // `existing.` as per-row the scan would hard-deny the whole
                // entity. That's the regression this guards.
                ManifestPolicy {
                    name: "owner_read".into(),
                    entity: Some("Doc".into()),
                    allow_read: Some("existing.ownerId == auth.userId".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "window".into(),
                    entity: Some("Post".into()),
                    allow_read: Some("data.publishAt <= now".into()),
                    ..Default::default()
                },
            ],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let eng = PolicyEngine::from_manifest(&manifest);
        // Authenticated user: with NO row, `existing.ownerId == auth.userId`
        // would be `null == "u1"` → false → blanket deny without the fix.
        let u1 = AuthContext::authenticated("u1".into());
        // Both defer to per-row filtering → scan is Allowed, not a blanket 403.
        assert!(eng.check_entity_scan("Doc", &u1).is_allowed());
        assert!(eng.check_entity_scan("Post", &u1).is_allowed());
    }

    #[test]
    fn existing_aliases_current_row() {
        // The b2b/consumer templates gate update/delete with
        // `existing.ownerId == auth.userId`. The router passes the current row
        // as `data`, so `existing` must resolve to it (was null → deny-all).
        let alice = AuthContext::authenticated("alice".into());
        let row = serde_json::json!({ "ownerId": "alice", "userId": "alice" });
        assert!(
            evaluate_allow("existing.ownerId == auth.userId", &alice, Some(&row), None)
                .is_allowed()
        );
        assert!(
            evaluate_allow("auth.userId == existing.userId", &alice, Some(&row), None).is_allowed()
        );

        let bob_row = serde_json::json!({ "ownerId": "bob" });
        assert!(!evaluate_allow(
            "existing.ownerId == auth.userId",
            &alice,
            Some(&bob_row),
            None
        )
        .is_allowed());
    }
}

#[cfg(test)]
mod sync_scope_tests {
    //! Replication scope: bounds WHICH rows of a synced entity reach a
    //! client's replica, without touching what that client is allowed to read.
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestPolicy};

    fn manifest_with(scope: Option<&str>, read: &str) -> AppManifest {
        AppManifest {
            entities: vec![ManifestEntity {
                name: "Message".into(),
                sync: true,
                sync_scope: scope.map(str::to_string),
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "msg".into(),
                entity: Some("Message".into()),
                allow: read.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn row(room: &str) -> serde_json::Value {
        serde_json::json!({ "id": "m1", "roomId": room })
    }

    #[test]
    fn no_scope_replicates_everything_readable() {
        // The default must not change: an entity that declares no scope
        // replicates every row its read policy allows.
        let engine = PolicyEngine::from_manifest(&manifest_with(None, "true"));
        let auth = AuthContext::authenticated("alice".into());
        assert!(!engine.has_sync_scope("Message"));
        assert!(matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("other"))),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn a_scope_keeps_rows_inside_it_and_drops_the_rest() {
        let engine = PolicyEngine::from_manifest(&manifest_with(
            Some("data.roomId == auth.tenantId"),
            "true",
        ));
        let mut auth = AuthContext::authenticated("alice".into());
        auth.tenant_id = Some("room-1".into());

        assert!(matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("room-1"))),
            PolicyResult::Allowed
        ));
        assert!(!matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("room-2"))),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn a_scope_can_never_widen_what_a_caller_reads() {
        // The whole safety argument for scopes: they are a BANDWIDTH knob.
        // Callers layer scope on top of the read policy, so a permissive
        // scope over a denying policy still yields nothing. If this ever
        // inverts, a scope becomes an access-control bypass.
        let engine = PolicyEngine::from_manifest(&manifest_with(Some("true"), "false"));
        let auth = AuthContext::authenticated("alice".into());
        assert!(matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("room-1"))),
            PolicyResult::Allowed
        ));
        // …and the read policy, which the sync paths check as well, denies.
        assert!(!matches!(
            engine.check_entity_read("Message", &auth, Some(&row("room-1"))),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn a_malformed_scope_denies_rather_than_replicating_everything() {
        // Fail CLOSED. A scope that doesn't parse must not silently fall back
        // to "replicate the whole table" — that is the exact flood it exists
        // to prevent, and it would appear only in production volume.
        let engine = PolicyEngine::from_manifest(&manifest_with(Some("data.roomId =="), "true"));
        let auth = AuthContext::authenticated("alice".into());
        assert!(!matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("room-1"))),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn an_empty_scope_string_is_treated_as_no_scope() {
        // `sync: { limit: 5000 }` with no `where` emits an absent/blank
        // predicate. Blank must mean "unscoped", not "deny everything" —
        // otherwise a limit-only scope silently empties the replica.
        let engine = PolicyEngine::from_manifest(&manifest_with(Some("   "), "true"));
        let auth = AuthContext::authenticated("alice".into());
        assert!(!engine.has_sync_scope("Message"));
        assert!(matches!(
            engine.check_sync_scope("Message", &auth, Some(&row("x"))),
            PolicyResult::Allowed
        ));
    }

    #[test]
    fn an_unscoped_entity_is_unaffected_by_another_entitys_scope() {
        let mut m = manifest_with(Some("data.roomId == auth.tenantId"), "true");
        m.entities.push(ManifestEntity {
            name: "Room".into(),
            sync: true,
            ..Default::default()
        });
        let engine = PolicyEngine::from_manifest(&m);
        let auth = AuthContext::authenticated("alice".into());
        assert!(engine.has_sync_scope("Message"));
        assert!(!engine.has_sync_scope("Room"));
        assert!(matches!(
            engine.check_sync_scope("Room", &auth, Some(&row("anything"))),
            PolicyResult::Allowed
        ));
    }
}

#[cfg(test)]
mod exists_memo_tests {
    //! `exists(...)` memoization. The win is per-row scans; the risk is a key
    //! that collapses two tenants into one answer, so both are pinned here.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingResolver {
        calls: AtomicUsize,
        /// Which `referenceId` values have an active row.
        active: Vec<String>,
    }

    impl PolicyDataResolver for CountingResolver {
        fn entity_exists(
            &self,
            _entity: &str,
            conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
        ) -> Result<bool, LookupError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(conditions.iter().any(|(path, op, v)| {
                *op == ExistsOp::Eq
                    && path.join(".") == "referenceId"
                    && v.as_str()
                        .is_some_and(|s| self.active.contains(&s.to_string()))
            }))
        }
    }

    fn engine(resolver: Arc<CountingResolver>) -> PolicyEngine {
        let m = AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Stat".into(),
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "stat".into(),
                entity: Some("Stat".into()),
                allow: "exists(Sub where referenceId == data.orgId)".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = PolicyEngine::from_manifest(&m);
        e.set_resolver(resolver);
        e
    }

    fn row(org: &str) -> serde_json::Value {
        serde_json::json!({ "orgId": org })
    }

    #[test]
    fn a_scan_asks_the_store_once_instead_of_once_per_row() {
        // The Revtrail shape: one tenant gate, evaluated against every row of
        // a stat table. Without the memo this is one subquery per row.
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());

        let _memo = ExistsMemo::scope();
        for _ in 0..500 {
            assert!(matches!(
                engine.check_entity_read("Stat", &auth, Some(&row("org-1"))),
                PolicyResult::Allowed
            ));
        }
        assert_eq!(
            resolver.calls.load(Ordering::SeqCst),
            1,
            "500 rows should ask the store once"
        );
    }

    #[test]
    fn nested_scope_keeps_the_outer_cache_alive() {
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());
        let _outer = ExistsMemo::scope();
        let read = || engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
        assert!(read().is_allowed());
        {
            let _inner = ExistsMemo::scope();
            assert!(read().is_allowed());
        }
        assert!(read().is_allowed());
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn independent_read_does_not_reuse_an_enclosing_answer() {
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());
        let _outer = ExistsMemo::scope();
        let read = || engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
        assert!(read().is_allowed());
        {
            let _inner = ExistsMemo::fresh_scope();
            assert!(read().is_allowed());
            assert!(read().is_allowed());
        }
        assert!(read().is_allowed());
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn two_tenants_never_share_an_answer() {
        // The thing that would make this a security bug rather than an
        // optimization: org-2 has no subscription and must still be denied
        // while org-1's cached `true` is live.
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());

        let _memo = ExistsMemo::scope();
        assert!(matches!(
            engine.check_entity_read("Stat", &auth, Some(&row("org-1"))),
            PolicyResult::Allowed
        ));
        assert!(
            !matches!(
                engine.check_entity_read("Stat", &auth, Some(&row("org-2"))),
                PolicyResult::Allowed
            ),
            "a different tenant reused another tenant's cached answer"
        );
        // Two distinct questions, two store hits.
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn nothing_is_cached_outside_a_scope() {
        // Every other evaluation path — a single row read, a write check —
        // must behave exactly as before.
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());

        for _ in 0..3 {
            let _ = engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
        }
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn the_cache_does_not_outlive_its_scope() {
        // A subscription that lapses must be visible on the NEXT request, so
        // the map has to die with the guard.
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
            active: vec!["org-1".into()],
        });
        let engine = engine(Arc::clone(&resolver));
        let auth = AuthContext::authenticated("alice".into());

        {
            let _memo = ExistsMemo::scope();
            let _ = engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
            let _ = engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
        }
        {
            let _memo = ExistsMemo::scope();
            let _ = engine.check_entity_read("Stat", &auth, Some(&row("org-1")));
        }
        assert_eq!(
            resolver.calls.load(Ordering::SeqCst),
            2,
            "the second scope reused the first scope's cache"
        );
    }
}

#[cfg(test)]
mod update_policy_tests {
    //! Update rules hold before AND after the write. A caller who may edit
    //! a row must not be able to write it into a state the rule forbids
    //! (the cross-tenant move `{"orgId": "<other org>"}`).
    use super::*;
    use pylon_kernel::{AppManifest, ManifestPolicy};
    use serde_json::json;

    fn engine(allow_update: &str) -> PolicyEngine {
        PolicyEngine::from_manifest(&AppManifest {
            policies: vec![ManifestPolicy {
                name: "project".into(),
                entity: Some("Project".into()),
                allow_update: Some(allow_update.into()),
                allow_delete: Some(allow_update.into()),
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    fn member_of(org: &str) -> AuthContext {
        AuthContext::authenticated("alice".into()).with_tenant(org.into())
    }

    fn project(org: &str) -> serde_json::Value {
        json!({ "id": "p1", "orgId": org, "name": "Roadmap", "status": "draft", "ownerId": "alice" })
    }

    #[test]
    fn moving_a_row_to_another_tenant_is_denied() {
        let e = engine("auth.tenantId == data.orgId");
        let r = e.check_entity_update(
            "Project",
            &member_of("org-a"),
            Some(&project("org-a")),
            Some(&json!({ "orgId": "org-b" })),
        );
        assert!(!r.is_allowed(), "cross-tenant move must be denied: {r:?}");
    }

    #[test]
    fn same_tenant_update_is_allowed() {
        let e = engine("auth.tenantId == data.orgId");
        let auth = member_of("org-a");
        for patch in [
            json!({ "name": "Q3 roadmap" }),
            // Restating the current tenant is not a move.
            json!({ "orgId": "org-a", "name": "Q3" }),
        ] {
            assert!(
                e.check_entity_update("Project", &auth, Some(&project("org-a")), Some(&patch))
                    .is_allowed(),
                "patch {patch} must be allowed"
            );
        }
    }

    #[test]
    fn editing_a_foreign_row_is_denied_even_if_the_patch_moves_it_home() {
        let e = engine("auth.tenantId == data.orgId");
        let r = e.check_entity_update(
            "Project",
            &member_of("org-a"),
            Some(&project("org-b")),
            Some(&json!({ "orgId": "org-a" })),
        );
        assert!(!r.is_allowed(), "the stored row must pass too: {r:?}");
    }

    #[test]
    fn owner_rules_cannot_give_a_row_away() {
        let e = engine("auth.userId == data.ownerId");
        let alice = AuthContext::authenticated("alice".into());
        assert!(!e
            .check_entity_update(
                "Project",
                &alice,
                Some(&project("org-a")),
                Some(&json!({ "ownerId": "mallory" })),
            )
            .is_allowed());
        // Clearing the owner is a move out of scope too.
        assert!(!e
            .check_entity_update(
                "Project",
                &alice,
                Some(&project("org-a")),
                Some(&json!({ "ownerId": null })),
            )
            .is_allowed());
    }

    #[test]
    fn existing_alias_is_checked_after_the_write_too() {
        // `existing.*` is the documented alias for the row. Rules written
        // with it must fence the post-write row the same way `data.*` does.
        let e = engine("auth.tenantId == existing.orgId");
        let auth = member_of("org-a");
        assert!(!e
            .check_entity_update(
                "Project",
                &auth,
                Some(&project("org-a")),
                Some(&json!({ "orgId": "org-b" })),
            )
            .is_allowed());
        assert!(e
            .check_entity_update(
                "Project",
                &auth,
                Some(&project("org-a")),
                Some(&json!({ "name": "Q3" })),
            )
            .is_allowed());
    }

    #[test]
    fn data_status_rule_also_constrains_the_new_value() {
        // With `data.status`, the rule applies to the post-write row like
        // an insert would: the edit can't leave the allowed state.
        let e = engine("data.status == \"draft\"");
        let auth = AuthContext::authenticated("alice".into());
        assert!(!e
            .check_entity_update(
                "Project",
                &auth,
                Some(&project("org-a")),
                Some(&json!({ "status": "published" })),
            )
            .is_allowed());
    }

    #[test]
    fn allow_write_fallback_gets_the_same_two_pass_check() {
        let e = PolicyEngine::from_manifest(&AppManifest {
            policies: vec![ManifestPolicy {
                name: "project".into(),
                entity: Some("Project".into()),
                allow_write: Some("auth.tenantId == data.orgId".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert!(!e
            .check_entity_update(
                "Project",
                &member_of("org-a"),
                Some(&project("org-a")),
                Some(&json!({ "orgId": "org-b" })),
            )
            .is_allowed());
    }

    #[test]
    fn delete_checks_the_stored_row() {
        let e = engine("auth.tenantId == data.orgId");
        assert!(e
            .check_entity_delete("Project", &member_of("org-a"), Some(&project("org-a")))
            .is_allowed());
        assert!(!e
            .check_entity_delete("Project", &member_of("org-a"), Some(&project("org-b")))
            .is_allowed());
    }

    #[test]
    fn admin_still_bypasses_update_rules() {
        let e = engine("auth.tenantId == data.orgId");
        assert!(e
            .check_entity_update(
                "Project",
                &AuthContext::admin(),
                Some(&project("org-a")),
                Some(&json!({ "orgId": "org-b" })),
            )
            .is_allowed());
    }

    #[test]
    fn an_update_rule_sees_the_new_value_of_a_counter() {
        let manifest = AppManifest {
            entities: serde_json::from_value(json!([{
                "name": "Item", "indexes": [], "crdt": true,
                "fields": [{ "name": "stock", "type": "int", "optional": false, "unique": false, "crdt": "counter" }],
            }]))
            .unwrap(),
            policies: vec![ManifestPolicy {
                name: "limit".into(),
                entity: Some("Item".into()),
                allow: "data.stock <= 10 && data.stock >= 0".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let engine = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("u1".into());
        let row = serde_json::json!({ "id": "i1", "stock": 9 });
        let update = |value: serde_json::Value| {
            engine
                .check_entity_update(
                    "Item",
                    &auth,
                    Some(&row),
                    Some(&serde_json::json!({ "stock": value })),
                )
                .is_allowed()
        };
        assert!(update(1.into()));
        assert!(!update(2.into()));
        assert!(update((-9).into()));
        assert!(!update((-10).into()));
        assert!(update(serde_json::Value::Null));

        let merge = |total: i64| {
            engine
                .check_entity_merge(
                    "Item",
                    &auth,
                    Some(&row),
                    &serde_json::json!({ "stock": total }),
                )
                .is_allowed()
        };
        assert!(merge(10));
        assert!(!merge(11));
        assert!(!merge(-1));
    }

    #[test]
    fn a_lookup_that_can_never_be_answered_is_an_ordinary_denial() {
        /// `Down` is out of reach, `Gone` does not exist, all else matches.
        struct Partial;
        impl PolicyDataResolver for Partial {
            fn entity_exists(
                &self,
                entity: &str,
                _: &[(Vec<String>, ExistsOp, serde_json::Value)],
            ) -> Result<bool, LookupError> {
                match entity {
                    "Down" => Err("the connection closed".into()),
                    "Gone" => Err(LookupError::permanent("unknown entity")),
                    _ => Ok(true),
                }
            }
        }
        let engine = |read: &str, scope: Option<&str>| {
            let engine = PolicyEngine::from_manifest(&AppManifest {
                entities: vec![pylon_kernel::ManifestEntity {
                    name: "Doc".into(),
                    sync_scope: scope.map(Into::into),
                    ..Default::default()
                }],
                policies: vec![ManifestPolicy {
                    name: "p".into(),
                    entity: Some("Doc".into()),
                    allow: read.into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
            engine.set_resolver(std::sync::Arc::new(Partial));
            engine
        };
        let auth = AuthContext::authenticated("u1".into());
        let row = serde_json::json!({ "id": "d1" });
        let down = "exists(Down where id == auth.userId)";
        let gone = "exists(Gone where id == auth.userId)";
        for (read, scope, expected) in [
            ("true", None, Some(true)),
            (gone, None, Some(false)),
            ("!exists(Gone where id == auth.userId)", None, Some(false)),
            (down, None, None),
            // With `Down` answered, the rule would not ask about `Gone`.
            (
                "exists(Down where id == auth.userId) || exists(Gone where id == auth.userId)",
                None,
                None,
            ),
            ("true", Some(down), None),
            ("false", Some(down), Some(false)),
            (down, Some("false"), Some(false)),
        ] {
            let got = engine(read, scope).in_replica("Doc", &auth, Some(&row));
            assert_eq!(got.ok(), expected, "{read} {scope:?}");
        }
        assert!(engine(down, None)
            .check_entity_scan("Doc", &auth)
            .is_lookup_failure());
        let invalid = engine(gone, None).check_entity_scan("Doc", &auth);
        assert!(!invalid.is_lookup_failure() && !invalid.is_allowed());
    }

    #[test]
    fn a_failed_lookup_denies_a_rule_that_negates_it() {
        struct Broken;
        impl PolicyDataResolver for Broken {
            fn entity_exists(
                &self,
                _: &str,
                _: &[(Vec<String>, ExistsOp, serde_json::Value)],
            ) -> Result<bool, LookupError> {
                Err("the connection closed".into())
            }
        }
        for expr in [
            "!exists(Ban where userId == auth.userId)",
            "!exists(Ban where userId == auth.userId) || data.open == true",
        ] {
            let engine = PolicyEngine::from_manifest(&AppManifest {
                policies: vec![ManifestPolicy {
                    name: "p".into(),
                    entity: Some("Doc".into()),
                    allow: expr.into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
            engine.set_resolver(std::sync::Arc::new(Broken));
            let auth = AuthContext::authenticated("u1".into());
            let row = serde_json::json!({ "id": "d1", "open": true });
            let _memo = ExistsMemo::scope();
            for _ in 0..2 {
                let result = engine.check_entity_read("Doc", &auth, Some(&row));
                assert!(result.is_lookup_failure(), "{expr}: {result:?}");
            }
        }
    }

    #[test]
    fn merge_update_row_writes_top_level_keys_and_keeps_the_id() {
        let merged = merge_update_row(
            Some(&project("org-a")),
            &json!({ "orgId": "org-b", "name": null, "id": "p2" }),
            &[],
        );
        assert_eq!(merged["orgId"], "org-b");
        assert_eq!(merged["name"], serde_json::Value::Null);
        assert_eq!(merged["id"], "p1");
        assert_eq!(merged["status"], "draft");
    }
}

#[cfg(test)]
mod aggregate_read_tests {
    #[test]
    fn detects_row_access_in_policy_expressions() {
        for (expr, uses_row) in [
            ("data.private != true", true),
            ("existing.private != true", true),
            ("len(data.title) != 3", true),
            ("auth.userId != null || data.private == false", true),
            ("!(data.private == false)", true),
            ("exists(Note where owner == data.owner)", true),
            ("auth.userId != null", false),
            ("auth.userId == \"data.private\"", false),
            ("exists(Note where owner == auth.userId)", false),
        ] {
            assert_eq!(
                super::compile_expr(expr).unwrap().uses_row(),
                uses_row,
                "{expr}"
            );
        }
    }
}

#[cfg(test)]
mod sync_dependency_tests {
    use super::*;
    use pylon_kernel::{ManifestEntity, ManifestPolicy};

    fn entity(name: &str, sync: bool, scope: Option<&str>) -> ManifestEntity {
        ManifestEntity {
            name: name.into(),
            sync,
            sync_scope: scope.map(str::to_string),
            ..Default::default()
        }
    }

    fn read_policy(entity: &str, read: &str) -> ManifestPolicy {
        ManifestPolicy {
            name: format!("{entity}_read"),
            entity: Some(entity.into()),
            allow_read: Some(read.into()),
            ..Default::default()
        }
    }

    fn dep_of(dependent: &str, user_fields: &[&str], condition_fields: &[&str]) -> SyncDependency {
        SyncDependency {
            dependent: dependent.into(),
            user_fields: user_fields.iter().map(|f| f.to_string()).collect(),
            condition_fields: condition_fields.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn lists_exists_clauses_tied_to_the_reader() {
        let manifest = AppManifest {
            entities: vec![
                entity("Document", true, Some("exists(OrgMember where orgId == data.orgId and userId == auth.userId)")),
                entity("Folder", true, None),
                entity("Secret", false, None),
                entity("Org", true, None),
            ],
            policies: vec![
                read_policy(
                    "Document",
                    "data.ownerId == auth.userId || exists(DocumentAccess where documentId == data.id and userId == auth.userId) || exists(FolderMember where folderId == data.folderId and userId == auth.userId and role == \"editor\")",
                ),
                read_policy("Folder", "!exists(FolderBan where folderId == data.id and memberId == auth.userId)"),
                // Not synced: no live replica to keep current.
                read_policy("Secret", "exists(SecretGrant where secretId == data.id and userId == auth.userId)"),
                // Not tied to the reader: no one to tell.
                read_policy("Org", "exists(Plan where orgId == data.id and tier == \"pro\")"),
            ],
            ..Default::default()
        };
        let deps = sync_dependencies(&manifest);
        let dep = |source: &str| deps.get(source).cloned().unwrap_or_default();
        assert_eq!(
            dep("DocumentAccess"),
            vec![dep_of("Document", &["userId"], &["documentId", "userId"])]
        );
        assert_eq!(
            dep("FolderMember"),
            vec![dep_of(
                "Document",
                &["userId"],
                &["folderId", "role", "userId"]
            )]
        );
        // From the sync scope.
        assert_eq!(
            dep("OrgMember"),
            vec![dep_of("Document", &["userId"], &["orgId", "userId"])]
        );
        // Inside a negation, with its own field name.
        assert_eq!(
            dep("FolderBan"),
            vec![dep_of("Folder", &["memberId"], &["folderId", "memberId"])]
        );
        assert!(!deps.contains_key("SecretGrant"));
        assert!(!deps.contains_key("Plan"));
    }

    #[test]
    fn merges_fields_and_skips_expressions_that_do_not_parse() {
        let manifest = AppManifest {
            entities: vec![entity("Note", true, None)],
            policies: vec![
                read_policy(
                    "Note",
                    "exists(Share where noteId == data.id and userId == auth.userId)",
                ),
                read_policy(
                    "Note",
                    "exists(Share where noteId == data.id and grantedBy == auth.userId)",
                ),
                read_policy("Note", "exists(Share where"),
            ],
            ..Default::default()
        };
        let deps = sync_dependencies(&manifest);
        assert_eq!(
            deps["Share"],
            vec![dep_of(
                "Note",
                &["grantedBy", "userId"],
                &["grantedBy", "noteId", "userId"]
            )]
        );
    }

    /// An empty `allowRead` falls back to `allow`, as the engine reads it.
    #[test]
    fn an_empty_allow_read_uses_allow() {
        let manifest = AppManifest {
            entities: vec![entity("Note", true, None)],
            policies: vec![ManifestPolicy {
                name: "note".into(),
                entity: Some("Note".into()),
                allow: "exists(Share where noteId == data.id and userId == auth.userId)".into(),
                allow_read: Some(String::new()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(sync_dependencies(&manifest).contains_key("Share"));
    }

    #[test]
    fn only_a_change_to_a_condition_field_affects_access() {
        let dep = dep_of("Document", &["userId"], &["documentId", "role", "userId"]);
        let before = serde_json::json!({ "documentId": "d1", "userId": "u1", "role": "viewer", "seenAt": "1" });
        let seen = serde_json::json!({ "documentId": "d1", "userId": "u1", "role": "viewer", "seenAt": "2" });
        let promoted = serde_json::json!({ "documentId": "d1", "userId": "u1", "role": "editor", "seenAt": "1" });
        assert!(!dep.affected_by(Some(&seen), Some(&before)));
        assert!(dep.affected_by(Some(&promoted), Some(&before)));
        // An insert or a delete always can.
        assert!(dep.affected_by(Some(&before), None));
        assert!(dep.affected_by(None, Some(&before)));
    }

    // -----------------------------------------------------------------------
    // sync_scope_filter: the store-side filter keeps every row the scope does
    // -----------------------------------------------------------------------

    mod scope_filter {
        use super::*;
        use pylon_kernel::row_filter::{CompareAs, CompareOp, ExistsValue, RowFilter};
        use pylon_kernel::{ManifestEntity, ManifestField};

        /// Members: (userId, teamId).
        struct Members(Vec<(&'static str, &'static str)>);
        impl PolicyDataResolver for Members {
            fn entity_exists(
                &self,
                entity: &str,
                conditions: &[(Vec<String>, ExistsOp, serde_json::Value)],
            ) -> Result<bool, LookupError> {
                assert_eq!(entity, "Member");
                if conditions
                    .iter()
                    .any(|(_, op, v)| *op == ExistsOp::Eq && v.is_null())
                {
                    return Ok(false);
                }
                Ok(self.0.iter().any(|(user, team)| {
                    conditions.iter().all(|(path, op, value)| {
                        let eq = match path[0].as_str() {
                            "userId" => value == user,
                            "teamId" => value == team,
                            "role" => value == "lead" && *user == "lead",
                            _ => false,
                        };
                        match op {
                            ExistsOp::Eq => eq,
                            ExistsOp::Ne => !eq,
                        }
                    })
                }))
            }
        }

        fn field(name: &str, field_type: &str) -> ManifestField {
            ManifestField {
                name: name.into(),
                field_type: field_type.into(),
                optional: true,
                ..Default::default()
            }
        }

        const SCOPE: &str = "(exists(Member where userId == auth.userId and role == \"lead\") \
            && (data.seenAt >= ago(\"30d\") || data.stage == \"won\")) \
            || data.ownerId == auth.userId \
            || (exists(Member where userId == auth.userId and teamId == data.teamId) \
                && !(data.visits > 3) && data.secret != \"x\" && data.archived != true) \
            || data.lostAt <= ago(\"90d\")";

        fn engine() -> PolicyEngine {
            let manifest = AppManifest {
                entities: vec![
                    ManifestEntity {
                        name: "Lead".into(),
                        fields: vec![
                            field("ownerId", "id(User)"),
                            field("teamId", "string"),
                            field("stage", "string"),
                            field("seenAt", "datetime"),
                            field("lostAt", "datetime"),
                            field("visits", "int"),
                            field("archived", "bool"),
                            ManifestField {
                                encrypted: true,
                                ..field("secret", "string")
                            },
                        ],
                        sync_scope: Some(SCOPE.into()),
                        ..Default::default()
                    },
                    ManifestEntity {
                        name: "Member".into(),
                        fields: vec![
                            field("userId", "id(User)"),
                            field("teamId", "string"),
                            field("role", "string"),
                        ],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            let engine = PolicyEngine::from_manifest(&manifest);
            engine.set_resolver(Arc::new(Members(vec![
                ("u1", "t1"),
                ("u2", "t2"),
                ("lead", "t1"),
            ])));
            engine
        }

        /// The filter on one row, as a store would run it.
        fn keeps(filter: &RowFilter, row: &serde_json::Value, members: &Members) -> bool {
            let text = |column: &str| row.get(column).and_then(|v| v.as_str());
            match filter {
                RowFilter::All => true,
                RowFilter::Nothing => false,
                RowFilter::And(parts) => parts.iter().all(|p| keeps(p, row, members)),
                RowFilter::Or(parts) => parts.iter().any(|p| keeps(p, row, members)),
                RowFilter::Not(inner) => !keeps(inner, row, members),
                RowFilter::IsNull(column) => row.get(column).is_none_or(|v| v.is_null()),
                RowFilter::Compare {
                    column,
                    op,
                    value,
                    compare_as,
                } => {
                    let Some(stored) = row.get(column).filter(|v| !v.is_null()) else {
                        return false;
                    };
                    let ord = match compare_as {
                        CompareAs::Text => stored
                            .as_str()
                            .unwrap()
                            .partial_cmp(value.as_str().unwrap()),
                        CompareAs::Number => stored
                            .as_f64()
                            .unwrap()
                            .partial_cmp(&value.as_f64().unwrap()),
                        CompareAs::Bool => stored
                            .as_bool()
                            .unwrap()
                            .partial_cmp(&value.as_bool().unwrap()),
                        CompareAs::Time => {
                            let at = |v: &serde_json::Value| {
                                chrono::DateTime::parse_from_rfc3339(v.as_str().unwrap()).unwrap()
                            };
                            at(stored).partial_cmp(&at(value))
                        }
                    }
                    .unwrap();
                    match op {
                        CompareOp::Eq => ord == Ordering::Equal,
                        CompareOp::Lt => ord == Ordering::Less,
                        CompareOp::Lte => ord != Ordering::Greater,
                        CompareOp::Gt => ord == Ordering::Greater,
                        CompareOp::Gte => ord != Ordering::Less,
                    }
                }
                RowFilter::Exists { entity, conditions } => {
                    let mut packed = Vec::new();
                    for (field, op, value) in conditions {
                        let value = match value {
                            ExistsValue::Value(v) => v.clone(),
                            ExistsValue::Column(c) => match text(c) {
                                Some(s) => serde_json::Value::String(s.into()),
                                None => return false,
                            },
                        };
                        packed.push((vec![field.clone()], *op, value));
                    }
                    members.entity_exists(entity, &packed).unwrap()
                }
            }
        }

        fn rows() -> Vec<serde_json::Value> {
            let now = chrono::Utc::now();
            let at = |days: i64| (now - chrono::Duration::days(days)).to_rfc3339();
            let mut rows = Vec::new();
            for (i, owner) in [None, Some("u1"), Some("u2"), Some("lead")]
                .iter()
                .enumerate()
            {
                for team in [None, Some("t1"), Some("t2"), Some("t3")] {
                    for stage in [None, Some("won"), Some("new")] {
                        for days in [None, Some(1), Some(29), Some(31), Some(89), Some(91)] {
                            for visits in [None, Some(1), Some(3), Some(4)] {
                                for archived in [None, Some(true), Some(false)] {
                                    rows.push(serde_json::json!({
                                        "id": format!("r{}", rows.len()),
                                        "ownerId": owner,
                                        "teamId": team,
                                        "stage": stage,
                                        "seenAt": days.map(at),
                                        "lostAt": days.map(|d| at(d + i as i64)),
                                        "visits": visits,
                                        "archived": archived,
                                        "secret": if i % 2 == 0 { "x" } else { "y" },
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            rows
        }

        #[test]
        fn the_filter_keeps_every_row_the_scope_keeps() {
            let engine = engine();
            let members = Members(vec![("u1", "t1"), ("u2", "t2"), ("lead", "t1")]);
            let rows = rows();
            for user in ["u1", "u2", "lead", "stranger"] {
                let auth = AuthContext::authenticated(user.into());
                let filter = engine.sync_scope_filter("Lead", &auth).expect("scoped");
                assert_ne!(filter, RowFilter::All, "{user}: nothing was pushed down");
                let mut kept_by_scope = 0;
                let mut dropped_by_filter = 0;
                for row in &rows {
                    let scope = engine
                        .check_sync_scope("Lead", &auth, Some(row))
                        .is_allowed();
                    let kept = keeps(&filter, row, &members);
                    assert!(
                        !scope || kept,
                        "{user}: the filter drops a row the scope keeps: {row}\n{filter:#?}"
                    );
                    kept_by_scope += scope as usize;
                    dropped_by_filter += !kept as usize;
                }
                assert!(kept_by_scope > 0, "{user}");
                assert!(dropped_by_filter > 0, "{user}: the filter keeps every row");
            }
        }

        #[test]
        fn caller_values_are_decided_before_the_store_runs_the_filter() {
            let engine = engine();
            // Not a lead: the lead branch is gone; the team branch remains,
            // with the encrypted field left to the row check.
            let filter = engine
                .sync_scope_filter("Lead", &AuthContext::authenticated("u1".into()))
                .unwrap();
            let rendered = format!("{filter:?}");
            assert!(!rendered.contains("\"won\""), "{rendered}");
            assert!(rendered.contains("ownerId"), "{rendered}");
            assert!(!rendered.contains("secret"), "{rendered}");
            assert!(rendered.contains("Column(\"teamId\")"), "{rendered}");

            // No user: `auth.userId` is null, so the team `exists` and
            // `data.ownerId == auth.userId` keep nothing, not even a row
            // with no owner.
            let guest = AuthContext::anonymous();
            let filter = engine.sync_scope_filter("Lead", &guest).unwrap();
            let rendered = format!("{filter:?}");
            assert!(!rendered.contains("ownerId"), "{rendered}");
            assert!(!rendered.contains("Exists"), "{rendered}");

            // No scope: no filter.
            assert!(engine.sync_scope_filter("Member", &guest).is_none());
        }

        #[test]
        fn read_policy_filter_mirrors_check_entity_read_and_combines_policies() {
            use serde_json::json;
            let mut secret = field("secret", "string");
            secret.encrypted = true;
            let manifest = AppManifest {
                entities: vec![
                    ManifestEntity {
                        name: "Invoice".into(),
                        fields: vec![
                            field("orgId", "string"),
                            field("ownerId", "string"),
                            field("archived", "bool"),
                            secret,
                        ],
                        sync: true,
                        sync_scope: Some("data.archived == false".into()),
                        ..Default::default()
                    },
                    ManifestEntity {
                        name: "Private".into(),
                        fields: vec![field("orgId", "string")],
                        ..Default::default()
                    },
                    ManifestEntity {
                        name: "WriteOnly".into(),
                        fields: vec![field("orgId", "string")],
                        ..Default::default()
                    },
                ],
                policies: vec![
                    ManifestPolicy {
                        name: "tenant".into(),
                        entity: Some("Invoice".into()),
                        allow_read: Some("auth.tenantId == data.orgId".into()),
                        ..Default::default()
                    },
                    ManifestPolicy {
                        name: "owner_or_admin".into(),
                        entity: Some("Invoice".into()),
                        allow_read: Some(
                            "auth.hasRole(\"admin\") || auth.userId == data.ownerId".into(),
                        ),
                        ..Default::default()
                    },
                    ManifestPolicy {
                        name: "write_only".into(),
                        entity: Some("WriteOnly".into()),
                        allow_insert: Some("true".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            let engine = PolicyEngine::from_manifest(&manifest);

            // Default-deny (no policies or no read rule) -> RowFilter::Nothing.
            let member = AuthContext {
                user_id: Some("u1".into()),
                tenant_id: Some("org-a".into()),
                roles: vec!["member".into()],
                ..AuthContext::anonymous()
            };
            assert_eq!(
                engine.read_policy_filter("Private", &member),
                RowFilter::Nothing
            );
            assert_eq!(
                engine.read_policy_filter("WriteOnly", &member),
                RowFilter::Nothing
            );

            // Multiple read policies on Invoice are ANDed together for a regular member.
            let member_filter = engine.read_policy_filter("Invoice", &member);
            assert_eq!(
                member_filter,
                RowFilter::and(
                    RowFilter::Compare {
                        column: "orgId".into(),
                        op: CompareOp::Eq,
                        value: json!("org-a"),
                        compare_as: CompareAs::Text,
                    },
                    RowFilter::Compare {
                        column: "ownerId".into(),
                        op: CompareOp::Eq,
                        value: json!("u1"),
                        compare_as: CompareAs::Text,
                    },
                )
            );

            // Effective filter with sync_scope ANDs `archived == false` on top.
            let combined = engine
                .effective_read_filter("Invoice", &member, true)
                .expect("narrowed filter");
            let members = Members(vec![]);
            for org in ["org-a", "org-b"] {
                for owner in ["u1", "u2"] {
                    for archived in [false, true] {
                        let row = json!({
                            "orgId": org,
                            "ownerId": owner,
                            "archived": archived,
                        });
                        let allowed = matches!(
                            engine.check_entity_read("Invoice", &member, Some(&row)),
                            PolicyResult::Allowed
                        ) && matches!(
                            engine.check_sync_scope("Invoice", &member, Some(&row)),
                            PolicyResult::Allowed
                        );
                        let kept = keeps(&combined, &row, &members);
                        assert_eq!(kept, allowed, "row={row}");
                    }
                }
            }

            // Unscoped admin bypasses read_policy_filter (All -> None when !include_sync_scope),
            // but STILL gets sync_scope when include_sync_scope is true.
            let unscoped_admin = AuthContext::admin();
            assert_eq!(
                engine.read_policy_filter("Invoice", &unscoped_admin),
                RowFilter::All
            );
            assert!(engine
                .effective_read_filter("Invoice", &unscoped_admin, false)
                .is_none());
            assert_eq!(
                engine.effective_read_filter("Invoice", &unscoped_admin, true),
                Some(RowFilter::Compare {
                    column: "archived".into(),
                    op: CompareOp::Eq,
                    value: json!(false),
                    compare_as: CompareAs::Bool,
                })
            );

            // Admin WITH active tenant is scoped to that tenant (NOT RowFilter::All).
            let scoped_admin = AuthContext {
                is_admin: true,
                user_id: Some("admin-1".into()),
                tenant_id: Some("org-b".into()),
                roles: vec!["admin".into()],
                ..AuthContext::anonymous()
            };
            assert_eq!(
                engine.read_policy_filter("Invoice", &scoped_admin),
                RowFilter::Compare {
                    column: "orgId".into(),
                    op: CompareOp::Eq,
                    value: json!("org-b"),
                    compare_as: CompareAs::Text,
                }
            );
        }

        #[test]
        fn large_int_comparisons_skip_pushdown_to_preserve_f64_parity() {
            use serde_json::json;
            let manifest = AppManifest {
                entities: vec![ManifestEntity {
                    name: "Counter".into(),
                    fields: vec![field("count", "int")],
                    ..Default::default()
                }],
                policies: vec![ManifestPolicy {
                    name: "large".into(),
                    entity: Some("Counter".into()),
                    // 2^53: 9007199254740993i64 rounds to this in f64, so
                    // SQL integer comparison would miss that allowed row.
                    allow_read: Some("data.count == 9007199254740992".into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let engine = PolicyEngine::from_manifest(&manifest);
            let auth = AuthContext::authenticated("u1".into());
            assert_eq!(engine.read_policy_filter("Counter", &auth), RowFilter::All);
            assert!(engine
                .effective_read_filter("Counter", &auth, false)
                .is_none());

            // Safe integers (< 2^53) still push down.
            let safe_manifest = AppManifest {
                entities: vec![ManifestEntity {
                    name: "Counter".into(),
                    fields: vec![field("count", "int")],
                    ..Default::default()
                }],
                policies: vec![ManifestPolicy {
                    name: "safe".into(),
                    entity: Some("Counter".into()),
                    allow_read: Some("data.count == 42".into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let safe_engine = PolicyEngine::from_manifest(&safe_manifest);
            assert_eq!(
                safe_engine.read_policy_filter("Counter", &auth),
                RowFilter::Compare {
                    column: "count".into(),
                    op: CompareOp::Eq,
                    value: json!(42.0),
                    compare_as: CompareAs::Number,
                }
            );
        }
    }
}

#[cfg(test)]
mod visibility_change_tests {
    //! Which updates can change who sees a row: the change log keeps the
    //! pre-update row only for these.
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestPolicy};
    use serde_json::json;

    fn engine(read: &str, scope: Option<&str>) -> PolicyEngine {
        PolicyEngine::from_manifest(&AppManifest {
            entities: vec![ManifestEntity {
                name: "Draft".into(),
                sync: true,
                sync_scope: scope.map(str::to_string),
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "drafts".into(),
                entity: Some("Draft".into()),
                allow_read: Some(read.into()),
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    #[test]
    fn only_a_change_to_a_field_the_read_rule_reads_counts() {
        let e = engine("auth.tenantId == data.orgId", None);
        let pre = json!({ "orgId": "a", "plan": { "scenes": 1 } });
        assert!(!e.update_can_change_visibility(
            "Draft",
            &pre,
            &json!({ "orgId": "a", "plan": { "scenes": 2 } })
        ));
        assert!(e.update_can_change_visibility(
            "Draft",
            &pre,
            &json!({ "orgId": "b", "plan": { "scenes": 1 } })
        ));
        // A field that appears or disappears changes the value the rule reads.
        assert!(e.update_can_change_visibility("Draft", &pre, &json!({ "plan": { "scenes": 1 } })));
    }

    #[test]
    fn existing_nested_paths_and_the_sync_scope_count() {
        let e = engine(
            "existing.owner.id == auth.userId",
            Some("data.archived == false"),
        );
        let pre = json!({ "owner": { "id": "u1" }, "archived": false, "title": "x" });
        assert!(!e.update_can_change_visibility(
            "Draft",
            &pre,
            &json!({ "owner": { "id": "u1" }, "archived": false, "title": "y" })
        ));
        assert!(e.update_can_change_visibility(
            "Draft",
            &pre,
            &json!({ "owner": { "id": "u2" }, "archived": false, "title": "x" })
        ));
        assert!(e.update_can_change_visibility(
            "Draft",
            &pre,
            &json!({ "owner": { "id": "u1" }, "archived": true, "title": "x" })
        ));
    }

    #[test]
    fn a_path_through_a_non_object_compares_what_it_reaches() {
        let e = engine("data.meta.orgId == auth.tenantId", None);
        assert!(e.update_can_change_visibility(
            "Draft",
            &json!({ "meta": "{\"orgId\":\"a\"}" }),
            &json!({ "meta": "{\"orgId\":\"b\"}" })
        ));
        assert!(!e.update_can_change_visibility(
            "Draft",
            &json!({ "meta": "same" }),
            &json!({ "meta": "same" })
        ));
    }

    #[test]
    fn row_independent_missing_and_broken_rules() {
        let pre = json!({ "orgId": "a" });
        let post = json!({ "orgId": "b" });
        assert!(
            !engine("auth.userId != null", None).update_can_change_visibility("Draft", &pre, &post)
        );
        // No policy: only admins read it, whatever the row holds.
        assert!(!engine("true", None).update_can_change_visibility("Other", &pre, &post));
        // A rule that does not compile might read anything.
        assert!(engine("data.orgId ==", None).update_can_change_visibility("Draft", &pre, &pre));
        // A row field inside exists(...).
        assert!(engine("exists(Member where org == data.orgId)", None)
            .update_can_change_visibility("Draft", &pre, &post));
    }
}

#[cfg(test)]
mod relay_limit_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestPolicy};

    fn limits(read: &str, scope: Option<&str>) -> Vec<String> {
        let manifest = AppManifest {
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                sync: true,
                sync_scope: scope.map(str::to_string),
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "docs".into(),
                entity: Some("Doc".into()),
                allow: read.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        PolicyEngine::from_manifest(&manifest).relay_limits("Doc", &["ownerId".to_string()])
    }

    #[test]
    fn rules_the_relay_evaluates_as_the_server_have_no_limits() {
        assert!(limits("auth.userId == data.authorId", None).is_empty());
        assert!(limits("auth.userId != null", None).is_empty());
    }

    #[test]
    fn rules_the_relay_cannot_evaluate_are_named() {
        assert_eq!(
            limits("auth.userId != data.ownerId", None),
            ["policy docs reads the encrypted field Doc.ownerId"]
        );
        assert_eq!(
            limits("!exists(Ban where userId == auth.userId)", None),
            ["policy docs uses exists()"]
        );
        assert_eq!(
            limits("exists(Member where org == data.ownerId)", None),
            [
                "policy docs uses exists()",
                "policy docs reads the encrypted field Doc.ownerId"
            ]
        );
        assert_eq!(
            limits("true", Some("data.roomId == auth.tenantId")),
            ["Doc has a sync scope"]
        );
        assert_eq!(
            limits("data.ownerId ==", None),
            ["policy docs does not compile"]
        );
    }
}
