use std::fmt;

// ---------------------------------------------------------------------------
// HttpMethod — platform-agnostic HTTP verb
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Options,
    Head,
}

impl HttpMethod {
    /// Parse an HTTP method string. Returns `None` for unrecognized methods.
    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "GET" | "get" => Some(Self::Get),
            "POST" | "post" => Some(Self::Post),
            "PUT" | "put" => Some(Self::Put),
            "PATCH" | "patch" => Some(Self::Patch),
            "DELETE" | "delete" => Some(Self::Delete),
            "OPTIONS" | "options" => Some(Self::Options),
            "HEAD" | "head" => Some(Self::Head),
            _ => None,
        }
    }

    /// Parse an HTTP method string, falling back to `Get` for unrecognized methods.
    /// Prefer `try_parse` to detect malformed inputs; this remains for compatibility.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        Self::try_parse(s).unwrap_or(Self::Get)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Options => "OPTIONS",
            Self::Head => "HEAD",
        }
    }

    /// True for methods that never have a request body.
    pub fn is_bodyless(&self) -> bool {
        matches!(self, Self::Get | Self::Head | Self::Options | Self::Delete)
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// DataError — platform-agnostic error from data operations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DataError {
    pub code: String,
    pub message: String,
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for DataError {}

// ---------------------------------------------------------------------------
// DataStore — platform-agnostic data access trait
// ---------------------------------------------------------------------------

/// An idempotent function call's stored outcome (see
/// [`DataStore::record_fn_call`]).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredCall {
    pub result: serde_json::Value,
    /// A hash of the call's arguments: a later call with the same key and
    /// other arguments is refused, not answered with this result.
    pub args_hash: String,
}

/// A row as stored before and after an update (see
/// [`DataStore::update_returning`]). Either is `None` when it could not be
/// read.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdatedRow {
    pub before: Option<serde_json::Value>,
    pub after: Option<serde_json::Value>,
}

/// One row's patch in [`DataStore::update_many`].
#[derive(Debug, Clone, PartialEq)]
pub struct RowUpdate {
    pub id: String,
    pub data: serde_json::Value,
}

/// Platform-agnostic data store trait.
///
/// Implemented by `Runtime` (SQLite, self-hosted) and `D1DataStore` (Workers).
/// All methods are synchronous to keep the trait `Send + Sync` and simple;
/// Workers adapters can use `block_on` or similar bridging.
pub trait DataStore: Send + Sync {
    fn manifest(&self) -> &pylon_kernel::AppManifest;

    /// Stored CRDT history can remain private after a schema field is removed.
    /// Where nothing can report an error, a failed check counts as private.
    fn has_private_crdt_history(&self, _entity: &str) -> Result<bool, DataError> {
        Ok(false)
    }

    /// Per-operation privilege signal from the caller. The function
    /// runner calls this before every db op with the CURRENT admin
    /// state, so a mid-call `ctx.auth.elevate({ admin: true })` reaches
    /// wrappers that captured their auth context at call entry (the
    /// plugin-chain wrapper does — without this, elevate affected the
    /// policy gate but the owner/tenant stamp plugins still saw the
    /// pre-elevation caller and rejected on-behalf-of writes). Default
    /// no-op: plain stores don't gate on auth.
    fn set_op_admin(&self, _admin: bool) {}

    /// Update only if all expected fields still match, in one database transaction.
    /// Auth routes use this to consume a backup code without concurrent reuse.
    /// Stores without this operation must fail closed.
    fn update_if_matches(
        &self,
        _entity: &str,
        _id: &str,
        _expected: &serde_json::Value,
        _data: &serde_json::Value,
    ) -> Result<bool, DataError> {
        Err(DataError {
            code: "ATOMIC_UPDATE_UNSUPPORTED".into(),
            message: "This store does not support atomic conditional updates".into(),
        })
    }

    /// Read a row and lock it until the write transaction ends, so no
    /// other transaction can change it in between. `None` when no row has
    /// `id`. Only a transaction store that can lock a row implements this;
    /// others fail closed.
    fn lock_row(&self, _entity: &str, _id: &str) -> Result<Option<serde_json::Value>, DataError> {
        Err(DataError {
            code: "ROW_LOCK_UNSUPPORTED".into(),
            message: "This store cannot lock a row".into(),
        })
    }

    fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, DataError>;

    fn get_by_id(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError>;

    fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, DataError>;

    fn list_after(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, DataError>;

    /// [`DataStore::list_after`], reading only rows that can pass `filter`
    /// (a scan's own row check comes after: the filter may keep rows that
    /// check drops, never the other way round). The default ignores the
    /// filter and reads every row; a store that can run it in its query
    /// overrides this.
    fn list_after_filtered(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
        _filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.list_after(entity, after, limit)
    }

    /// Rows in DESCENDING id order — newest first — starting strictly below
    /// `before` when given. The mirror of [`DataStore::list_after`].
    ///
    /// Exists for `sync_limit`. Every other scan here walks ids ASCENDING, so
    /// truncating one gave the replica the OLDEST rows; the cap is aimed at
    /// time-series tables, where the head is precisely what nobody wants.
    ///
    /// It takes a cursor rather than just a count because the cap means "at
    /// most N rows THIS CALLER can see", and visibility is decided per row by
    /// the read policy. A single fixed-size fetch would take the newest N rows
    /// across ALL tenants and then filter — so on a busy multi-tenant table a
    /// small cap could hand a quiet tenant nothing at all. Paging backwards
    /// lets the caller keep reading until it has N *visible* rows.
    ///
    /// `Ok(None)` means "this store can't scan backwards"; the caller falls
    /// back to the ascending path rather than failing. Default-implemented so
    /// the many test stubs implementing `DataStore` don't all have to care.
    fn list_last(
        &self,
        _entity: &str,
        _before: Option<&str>,
        _limit: usize,
    ) -> Result<Option<Vec<serde_json::Value>>, DataError> {
        Ok(None)
    }

    /// [`DataStore::list_last`], reading only rows that can pass `filter`,
    /// as [`DataStore::list_after_filtered`] does.
    fn list_last_filtered(
        &self,
        entity: &str,
        before: Option<&str>,
        limit: usize,
        _filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Option<Vec<serde_json::Value>>, DataError> {
        self.list_last(entity, before, limit)
    }

    fn update(&self, entity: &str, id: &str, data: &serde_json::Value) -> Result<bool, DataError>;

    /// Insert a row; returns its id and the row as stored (`None` when no
    /// row has the id after the insert). The default reads the row after the
    /// insert; a store that can return it from the insert itself overrides
    /// this.
    fn insert_returning(
        &self,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<(String, Option<serde_json::Value>), DataError> {
        let id = self.insert(entity, data)?;
        let row = self.get_by_id(entity, &id)?;
        Ok((id, row))
    }

    /// Update a row; returns the row as stored before and after the write,
    /// or `None` when no row has `id`. The default reads the row before and
    /// after the update; a store that can lock and read the row once and
    /// return it from the update itself overrides this.
    fn update_returning(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<Option<UpdatedRow>, DataError> {
        let before = self.get_by_id(entity, id)?;
        if !self.update(entity, id, data)? {
            return Ok(None);
        }
        let after = self.get_by_id(entity, id)?;
        Ok(Some(UpdatedRow { before, after }))
    }

    /// Delete a row; returns whether a row was deleted and the row as
    /// stored before the delete. The default reads the row, then deletes
    /// it; a store that can lock the row first overrides this, so a
    /// concurrent write cannot change the row in between.
    fn delete_returning(
        &self,
        entity: &str,
        id: &str,
    ) -> Result<(bool, Option<serde_json::Value>), DataError> {
        let before = self.get_by_id(entity, id)?;
        Ok((self.delete(entity, id)?, before))
    }

    /// Insert rows of one entity, in order; returns their ids. The
    /// default inserts them one at a time; a store that can write them in
    /// fewer statements overrides this.
    fn insert_many(
        &self,
        entity: &str,
        rows: &[serde_json::Value],
    ) -> Result<Vec<String>, DataError> {
        rows.iter().map(|row| self.insert(entity, row)).collect()
    }

    /// [`DataStore::insert_many`], returning each row as stored, as
    /// [`DataStore::insert_returning`] does.
    fn insert_many_returning(
        &self,
        entity: &str,
        rows: &[serde_json::Value],
    ) -> Result<Vec<(String, Option<serde_json::Value>)>, DataError> {
        rows.iter()
            .map(|row| self.insert_returning(entity, row))
            .collect()
    }

    /// Update rows of one entity, in order; returns, per row, whether it
    /// existed. The default updates them one at a time; a store that can
    /// write them in fewer statements overrides this.
    fn update_many(&self, entity: &str, rows: &[RowUpdate]) -> Result<Vec<bool>, DataError> {
        rows.iter()
            .map(|row| self.update(entity, &row.id, &row.data))
            .collect()
    }

    /// [`DataStore::update_many`], returning each row before and after,
    /// as [`DataStore::update_returning`] does.
    fn update_many_returning(
        &self,
        entity: &str,
        rows: &[RowUpdate],
    ) -> Result<Vec<Option<UpdatedRow>>, DataError> {
        rows.iter()
            .map(|row| self.update_returning(entity, &row.id, &row.data))
            .collect()
    }

    fn delete(&self, entity: &str, id: &str) -> Result<bool, DataError>;

    fn lookup(
        &self,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, DataError>;

    fn link(
        &self,
        entity: &str,
        id: &str,
        relation: &str,
        target_id: &str,
    ) -> Result<bool, DataError>;

    fn unlink(&self, entity: &str, id: &str, relation: &str) -> Result<bool, DataError>;

    /// Count every row that matches `filter`, in the database. `$order`,
    /// `$limit` and `$offset` are ignored, and the query row cap does not
    /// apply. No row is read into memory.
    fn count_matching(&self, _entity: &str, _filter: &serde_json::Value) -> Result<u64, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "count_matching() is not implemented by this backend".into(),
        })
    }

    /// Count the bounded rows returned by query_filtered with the same filter.
    fn count_filtered(&self, entity: &str, filter: &serde_json::Value) -> Result<usize, DataError> {
        self.query_filtered(entity, filter).map(|rows| rows.len())
    }

    /// [`DataStore::count_filtered`], pushing down an additional `RowFilter`
    /// predicate (e.g. compiled from `allowRead` / `syncScope` policies) into
    /// the storage query's `WHERE` clause.
    fn count_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        _row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<usize, DataError> {
        self.count_filtered(entity, filter)
    }

    /// Return whether at least one row matches `filter`, without decoding or
    /// decrypting row columns.
    fn exists_matching(&self, entity: &str, filter: &serde_json::Value) -> Result<bool, DataError> {
        let mut limited = filter.clone();
        if let Some(obj) = limited.as_object_mut() {
            obj.entry("$limit".to_string())
                .or_insert_with(|| serde_json::json!(1));
        }
        self.query_filtered(entity, &limited)
            .map(|rows| !rows.is_empty())
    }

    fn query_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, DataError>;

    /// [`DataStore::query_filtered`], pushing down an additional `RowFilter`
    /// predicate into the storage query's `WHERE` clause before `ORDER BY` /
    /// `LIMIT` / `OFFSET` so multi-tenant pagination never returns empty pages
    /// or scans other tenants' rows.
    ///
    /// Backends that do not override this fall back to [`DataStore::query_filtered`];
    /// callers still run per-row policy checks in Rust as defense-in-depth.
    fn query_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        _row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.query_filtered(entity, filter)
    }

    fn query_graph(&self, query: &serde_json::Value) -> Result<serde_json::Value, DataError>;

    /// Run an aggregation query.
    ///
    /// Spec shape (same vocabulary in the HTTP body):
    /// ```json
    /// {
    ///   "count": "*",
    ///   "sum": ["amount"],
    ///   "avg": ["price"],
    ///   "min": ["createdAt"],
    ///   "max": ["createdAt"],
    ///   "groupBy": ["status"],
    ///   "where": { ...standard filter... }
    /// }
    /// ```
    /// Returns `{rows: [{count, sum_amount, ...}]}`.
    /// Default implementation returns `NOT_SUPPORTED`; Runtime overrides it.
    fn aggregate(
        &self,
        _entity: &str,
        _spec: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "aggregate() is not implemented by this backend".into(),
        })
    }

    /// Execute transactional operations. Each element is a JSON object with
    /// `op` ("insert"/"update"/"delete"), `entity`, and optionally `id`/`data`.
    ///
    /// Returns per-operation results. The implementation decides whether to
    /// use real SQL transactions (Runtime) or sequential execution (D1).
    fn transact(
        &self,
        ops: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError>;

    /// Acquire a transaction-scoped advisory lock on `key`.
    ///
    /// Used by application code to close TOCTOU windows around
    /// quota/uniqueness checks ("count then insert" patterns where two
    /// concurrent transactions both pass the count then both insert,
    /// blowing past the cap). When called from a mutation handler, the
    /// lock is held for the duration of the handler's transaction and
    /// released automatically on commit or rollback.
    ///
    /// Backend semantics:
    /// - Postgres: `SELECT pg_advisory_xact_lock(hash(key))`. Two
    ///   concurrent mutations holding the same key serialize.
    /// - SQLite: noop. SQLite already serializes writers via the
    ///   per-connection lock, so a "count + insert" inside a single
    ///   mutation transaction is already safe against parallel
    ///   handlers — the second handler waits for the first to commit
    ///   before seeing any rows. The trait method is a noop here so
    ///   application code can use the same primitive across both
    ///   backends without conditional logic.
    /// - D1 / Workers / read-only stores: returns NOT_SUPPORTED so
    ///   callers can fail loudly if they assumed the gate was on.
    ///
    /// `key` is hashed into a stable integer; pick a string that
    /// uniquely identifies the resource being gated (e.g.
    /// `format!("org_count:{user_id}")`).
    fn advisory_lock(&self, _key: &str) -> Result<(), DataError> {
        // Default noop. SQLite hits this path; PG overrides.
        Ok(())
    }

    /// Insert a runtime-owned durable job into the current transaction.
    ///
    /// This is an internal commit hook. Postgres mutation handlers use it so
    /// application writes and `ctx.scheduler.runAfter` become durable in one
    /// commit. Stores outside a held Postgres mutation transaction reject it.
    fn enqueue_internal_job(&self, _job: &serde_json::Value) -> Result<(), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "durable job insertion requires a Postgres mutation transaction".into(),
        })
    }

    /// Cancel a pending runtime-owned job inside the current transaction.
    /// Returns whether a pending (or retrying) job was cancelled. Postgres
    /// mutation handlers use it so `ctx.scheduler.cancel` commits or rolls
    /// back with the mutation and needs no second pool connection. Stores
    /// outside a held Postgres mutation transaction reject it.
    fn cancel_internal_job(&self, _id: &str) -> Result<bool, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "transactional job cancel requires a Postgres mutation transaction".into(),
        })
    }

    /// True when machine `machine` holds shard `shard` under `epoch`, read in
    /// the current transaction with the placement row share-locked, so no
    /// other machine takes the shard over until the transaction ends (see
    /// the runtime's shard directory). A shard's buffered entity writes
    /// check it first.
    fn check_shard_fence(
        &self,
        _shard: &str,
        _machine: &str,
        _epoch: i64,
    ) -> Result<bool, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "a shard fence needs a Postgres transaction".into(),
        })
    }

    /// Run `f` in one write transaction. The transaction commits when `f`
    /// returns `Ok` and rolls back when it returns `Err`. `f` gets a store
    /// bound to the transaction; call [`DataStore::log_changes`] on it as
    /// the last step.
    ///
    /// Stores with a durable change log implement it. The default returns
    /// NOT_SUPPORTED: the store has no transactions, and its change events
    /// are numbered in memory.
    fn in_transaction(
        &self,
        _f: &mut dyn FnMut(&dyn DataStore) -> Result<(), DataError>,
    ) -> Result<(), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "this store has no write transactions".into(),
        })
    }

    /// Run `f` with its writes in one write transaction. A store with a
    /// change log logs and broadcasts their changes, as for single writes.
    /// The default returns NOT_SUPPORTED without running `f`: the store has
    /// no transactions.
    fn write_atomically(
        &self,
        _f: &mut dyn FnMut(&dyn DataStore) -> Result<(), DataError>,
    ) -> Result<(), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "this store has no write transactions".into(),
        })
    }

    /// The change events of this transaction's entity writes so far, and
    /// clears them. Each write method of a transaction store records its
    /// event as it writes. An error means a write's event could not be
    /// built (a failed read after the write): the transaction must not
    /// commit, even when the caller handled the write's own error.
    fn take_changes(&self) -> Result<Vec<pylon_sync::ChangeEvent>, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "only a transaction store records change events".into(),
        })
    }

    /// Number `events` and write them to the durable change log in the
    /// current write transaction. Call it after the data writes and before
    /// the commit. A rollback discards the numbers with the log rows.
    fn log_changes(&self, _events: &mut [pylon_sync::ChangeEvent]) -> Result<(), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "the change log is written inside a write transaction".into(),
        })
    }

    /// The stored result of the idempotent call of `fn_name` with `key`,
    /// inside the current mutation transaction (see
    /// [`DataStore::record_fn_call`]). `None` when no such call committed.
    fn fn_call_result(&self, _fn_name: &str, _key: &str) -> Result<Option<StoredCall>, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "idempotent calls require a mutation transaction".into(),
        })
    }

    /// Record that the idempotent call of `fn_name` with `key` (and the
    /// arguments `call.args_hash` names) returned `call.result`, in the current mutation transaction: it commits or rolls
    /// back with the mutation's own writes. A second record of the same
    /// function and key fails (the pair is unique), so two concurrent calls
    /// cannot both commit.
    fn record_fn_call(
        &self,
        _fn_name: &str,
        _key: &str,
        _call: &StoredCall,
    ) -> Result<(), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "idempotent calls require a mutation transaction".into(),
        })
    }

    /// Run a faceted full-text search against a searchable entity. `query`
    /// is a JSON object with the keys defined by `SearchQuery` in
    /// `pylon_storage::search`; returns a JSON object shaped like
    /// `SearchResult` (`{ hits, facetCounts, total, tookMs }`).
    ///
    /// Default impl returns `NOT_SUPPORTED`; Runtime overrides it. The
    /// value is raw JSON (not a typed struct) so backends without a
    /// dependency on pylon-storage can still compile.
    fn search(
        &self,
        _entity: &str,
        _query: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "search() is not implemented by this backend".into(),
        })
    }

    /// Run an exact k-NN vector search over a `vector(dims)` field.
    /// `query` is a JSON object shaped like `VectorQuery` in
    /// `pylon_storage::vector` (`{ field, vector, limit?, metric?,
    /// filter? }`); returns JSON shaped like `VectorSearchResult`
    /// (`{ hits: [{id, score, doc}], tookMs }`), hits best-first.
    ///
    /// Same raw-JSON contract as `search()` — backends without a
    /// pylon-storage dependency compile against the default.
    fn vector_search(
        &self,
        _entity: &str,
        _query: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "vector_search() is not implemented by this backend".into(),
        })
    }

    /// Return the binary CRDT snapshot for a row, used by the router
    /// to ship a binary update over WebSocket after every successful
    /// write.
    ///
    /// Return value semantics:
    /// - `Ok(Some(bytes))` — entity is CRDT-mode and bytes are the
    ///   current Loro snapshot for the row.
    /// - `Ok(None)` — **either** the entity is `crdt: false` (LWW
    ///   opt-out) **or** this backend doesn't support CRDT mode at
    ///   all. Callers MUST treat both cases identically: skip the
    ///   binary broadcast and rely on the JSON change event for
    ///   client invalidation. The conflation is intentional — every
    ///   caller today does the same thing in both cases, and a
    ///   richer enum (NotCrdtMode / NotSupported) would be carried
    ///   through every layer for no behavioral payoff.
    /// - `Err(_)` — entity is CRDT-mode but the snapshot fetch
    ///   itself failed (schema lookup, sidecar read, decode). Log
    ///   and continue; the JSON change event already covers the
    ///   correctness path.
    ///
    /// Default impl returns `Ok(None)` so backends that don't support
    /// CRDT mode (e.g. the Workers D1 store at time of writing)
    /// compile without ceremony. Per the Ok(None) semantics above,
    /// this is correct behavior, not a stub.
    fn crdt_snapshot(&self, _entity: &str, _row_id: &str) -> Result<Option<Vec<u8>>, DataError> {
        Ok(None)
    }

    /// Return the row's current Loro version vector as opaque bytes
    /// (Loro's own `VersionVector::encode` format). Pylon's WS broadcast
    /// path uses this to remember "what state did all subscribers last
    /// receive?" so the next write can ship an incremental delta
    /// against that vector instead of a full snapshot.
    ///
    /// Default impl returns Ok(None) — the WS broadcast falls back to
    /// the snapshot path. Backends with real LoroDoc access override.
    fn crdt_vv(&self, _entity: &str, _row_id: &str) -> Result<Option<Vec<u8>>, DataError> {
        Ok(None)
    }

    /// Return the incremental Loro update bytes that advance a peer
    /// at version `since` to the row's current state. `since` is bytes
    /// previously returned from `crdt_vv` (or from a peer's own
    /// `oplog_vv().encode()`).
    ///
    /// Returns Ok(None) when:
    ///   - the entity isn't CRDT
    ///   - the row doesn't exist
    ///   - the backend doesn't support deltas (override required)
    ///
    /// The bytes are suitable for direct `LoroDoc::import(...)` on the
    /// receiving side and are typically MUCH smaller than a snapshot
    /// for incremental edits (a single-field update is ~50-150 bytes
    /// vs ~200-500 bytes for the compacted snapshot).
    fn crdt_update_since(
        &self,
        _entity: &str,
        _row_id: &str,
        _since: &[u8],
    ) -> Result<Option<Vec<u8>>, DataError> {
        Ok(None)
    }

    /// Apply a binary CRDT update from a client to the row's LoroDoc,
    /// project the new state into the SQLite materialized view, and
    /// return the post-merge snapshot bytes (so the caller can
    /// broadcast them to OTHER subscribed clients).
    ///
    /// `update` is opaque Loro bytes — either a snapshot or an
    /// incremental delta. Loro's import contract accepts both shapes,
    /// so the store doesn't need to know which the client sent.
    ///
    /// Errors:
    /// - `ENTITY_NOT_FOUND` — unknown entity in the manifest.
    /// - `NOT_SUPPORTED` — entity is `crdt: false` (LWW opt-out) or
    ///   the backend doesn't implement CRDT mode.
    /// - `CRDT_DECODE_FAILED` — bytes weren't a valid Loro update.
    /// - `CRDT_DOC_TOO_LARGE` — the document with its history is at the size
    ///   limit.
    /// - `CRDT_MISSING_EDITS` — the update builds on edits that the stored
    ///   document does not hold. Nothing of it is kept.
    /// - Storage failures from the underlying SQLite write.
    ///
    /// `authorize` receives the projected columns of the merged doc before
    /// anything commits. An `Err` from it aborts the write: the snapshot,
    /// the materialized row, and any cached doc state roll back, and the
    /// error is returned as-is. The router uses it to check the update
    /// policy against the post-merge row.
    ///
    /// Default impl returns `NOT_SUPPORTED` so backends without CRDT
    /// support compile cleanly.
    ///
    /// The merge is logged like any write (see
    /// [`DataStore::crdt_apply_update_logged`]).
    fn crdt_apply_update(
        &self,
        entity: &str,
        row_id: &str,
        update: &[u8],
        authorize: &dyn Fn(&serde_json::Value) -> Result<(), DataError>,
    ) -> Result<Vec<u8>, DataError> {
        self.crdt_apply_update_logged(entity, row_id, update, authorize, &|_| {})
            .map(|(snapshot, _)| snapshot)
    }

    /// [`DataStore::crdt_apply_update`], and in the same transaction one
    /// change-log Update event for the merged row, with the pre-merge row
    /// as `prev_data`. `prepare` runs on the event before it is numbered
    /// (`ChangeLog::prepare`). Returns the snapshot and the numbered event.
    fn crdt_apply_update_logged(
        &self,
        _entity: &str,
        _row_id: &str,
        _update: &[u8],
        _authorize: &dyn Fn(&serde_json::Value) -> Result<(), DataError>,
        _prepare: &dyn Fn(&mut [pylon_sync::ChangeEvent]),
    ) -> Result<(Vec<u8>, Vec<pylon_sync::ChangeEvent>), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "crdt_apply_update() is not implemented by this backend".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_method_roundtrip() {
        assert_eq!(HttpMethod::from_str("GET"), HttpMethod::Get);
        assert_eq!(HttpMethod::from_str("post"), HttpMethod::Post);
        assert_eq!(HttpMethod::from_str("DELETE"), HttpMethod::Delete);
        assert_eq!(HttpMethod::Get.as_str(), "GET");
    }

    #[test]
    fn data_error_display() {
        let e = DataError {
            code: "TEST".into(),
            message: "fail".into(),
        };
        assert_eq!(format!("{e}"), "[TEST] fail");
    }
}
