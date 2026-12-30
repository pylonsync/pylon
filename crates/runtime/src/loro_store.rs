//! Server-side per-row LoroDoc cache with snapshot persistence.
//!
//! For CRDT-backed entities (`crdt: true` in the manifest, the default),
//! every row corresponds to one [`LoroDoc`]. This store owns those docs
//! in memory, hydrates them on demand from a sidecar SQLite table,
//! write-throughs every commit, and projects the doc state into the JSON
//! shape Pylon's existing storage layer expects.
//!
//! # Persistence shape
//!
//! Single sidecar table:
//!
//! ```sql
//! CREATE TABLE _pylon_crdt_snapshots (
//!     entity     TEXT NOT NULL,
//!     row_id     TEXT NOT NULL,
//!     snapshot   BLOB NOT NULL,
//!     updated_at TEXT NOT NULL,
//!     PRIMARY KEY (entity, row_id)
//! );
//! ```
//!
//! A row's stored state is its snapshot plus an update log
//! (`_pylon_crdt_updates`): a commit appends only the ops it added (a Loro
//! update since the stored version vector, kept on the snapshot row), and
//! once the log passes [`MAX_LOG_UPDATES`] entries or the snapshot's size
//! (at least [`MIN_LOG_BYTES`]) the next commit writes a new snapshot and
//! clears the log, in the same transaction. Loading applies the snapshot
//! and then the log in order. A one-character edit to a long document
//! writes tens of bytes, not the whole document.
//!
//! # In-memory cache
//!
//! Active rows live in a `HashMap<(entity, row_id), Arc<Mutex<LoroDoc>>>`.
//! First access for a row hydrates the doc from the sidecar (or creates
//! a fresh one). Subsequent accesses reuse the in-memory doc — required
//! both for correctness (Loro's CRDT identity is per-doc-instance) and
//! perf (snapshot decode is ~100µs per row).
//!
//! No eviction yet. Working sets up to ~100K active rows are fine on
//! commodity hardware (~5-50 MB). For larger working sets a follow-up
//! adds LRU eviction with snapshot reload on next access.
//!
//! # Bandwidth: incremental deltas after the first broadcast
//!
//! The first CRDT-mode write to a row ships the full snapshot (so
//! existing + freshly-subscribed clients agree on a baseline). Every
//! subsequent write computes an incremental delta from the last
//! broadcast's Loro VV and ships THAT. Loro's import is idempotent
//! so a client that just received the snapshot can also apply the
//! next delta cleanly (the ops already in their snapshot are no-ops
//! on import).
//!
//! Shape:
//!
//! | Workload                           | Snapshot/row | Delta/write   |
//! |------------------------------------|--------------|---------------|
//! | Chat message append                | ~200 B       | ~80 B         |
//! | Boring CRUD field change           | ~500 B       | ~120 B        |
//! | Whiteboard one-stroke add          | ~30 KB       | ~150 B        |
//! | Document one-char insert           | ~80 KB       | ~60 B         |
//!
//! `LoroStore::current_vv_bytes` + `LoroStore::update_since_bytes`
//! are the helpers the broadcast path uses; the router's
//! `broadcast_change_with_crdt` owns the per-row "last VV" map.

use std::sync::{Arc, Mutex};

use pylon_crdt::{
    apply_patch, apply_update as crdt_apply_update, encode_snapshot, encode_update_since,
    loro::{LoroDoc, VersionVector},
    project_doc_to_json, CrdtField,
};
use rusqlite::{params, Connection};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Sidecar table
// ---------------------------------------------------------------------------

/// SQL to create the snapshot sidecar. Idempotent. Called by Runtime
/// constructor for any database where CRDT mode could be in use (always,
/// since `crdt: true` is the default).
pub const CREATE_SIDECAR_SQL: &str = "
CREATE TABLE IF NOT EXISTS _pylon_crdt_snapshots (
    entity     TEXT NOT NULL,
    row_id     TEXT NOT NULL,
    snapshot   BLOB NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (entity, row_id)
)
";

/// The per-row update log. `seq` counts up from 1 after each snapshot.
pub const CREATE_UPDATE_LOG_SQL: &str = "
CREATE TABLE IF NOT EXISTS _pylon_crdt_updates (
    entity TEXT NOT NULL,
    row_id TEXT NOT NULL,
    seq    INTEGER NOT NULL,
    delta  BLOB NOT NULL,
    PRIMARY KEY (entity, row_id, seq)
)
";

/// Log entries a row keeps before the next commit writes a new snapshot.
pub(crate) const MAX_LOG_UPDATES: i64 = 100;

/// Log bytes a row keeps before the next commit writes a new snapshot: the
/// snapshot's own size, and at least this much.
pub(crate) const MIN_LOG_BYTES: i64 = 64 * 1024;

const MAX_DOC_BYTES_ENV: &str = "PYLON_CRDT_MAX_DOC_BYTES";

/// The most bytes of a document's snapshot (with its edit history) that
/// client edits can reach. Server writes have no limit.
fn max_doc_bytes() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var(MAX_DOC_BYTES_ENV)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(16 * 1024 * 1024)
    })
}

/// Refuse a client's edits that `doc` now holds when they make it larger than
/// `limit`. An edit only adds to a document's history, so a document over the
/// limit takes none.
fn check_doc_size(
    stored: Option<&StoredHead>,
    update_len: usize,
    limit: usize,
    entity: &str,
    row_id: &str,
    doc: &LoroDoc,
) -> Result<(), LoroStoreError> {
    let (snapshot, log) = stored.map_or((0, 0), |h| {
        (h.snapshot_len.max(0) as usize, h.log_bytes.max(0) as usize)
    });
    let before = snapshot + log;
    let after = before + update_len;
    if before <= limit / 2 && after > limit / 2 {
        tracing::warn!(
            entity,
            row_id,
            bytes = after,
            limit,
            "[crdt] the document is over half of its size limit ({MAX_DOC_BYTES_ENV})"
        );
    }
    // The sum is an upper bound: a snapshot packs the log. Encode one only
    // when the bound does not settle it.
    if after <= limit || (snapshot <= limit && encode_snapshot(doc).len() <= limit) {
        return Ok(());
    }
    Err(LoroStoreError::TooLarge(limit))
}

/// What the sidecar holds for a row beside its snapshot and log bytes.
#[derive(Debug, Clone)]
pub(crate) struct StoredHead {
    pub snapshot_len: i64,
    pub log_count: i64,
    pub log_bytes: i64,
    /// The version of the snapshot plus the log. None for a snapshot
    /// written before the log existed.
    pub vv: Option<VersionVector>,
}

impl StoredHead {
    pub(crate) fn from_columns(
        snapshot_len: i64,
        log_count: i64,
        log_bytes: i64,
        vv: Option<Vec<u8>>,
    ) -> Self {
        Self {
            snapshot_len,
            log_count,
            log_bytes,
            vv: vv.and_then(|bytes| VersionVector::decode(&bytes).ok()),
        }
    }
}

/// How a commit stores a row's doc.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Persist {
    /// The doc has no op the store lacks.
    Unchanged,
    /// Write a new snapshot and clear the log.
    Snapshot,
    /// Append these ops (a Loro update) to the log.
    Append(Vec<u8>),
}

/// How to store `doc` over what is stored (`head`). `doc` holds every op
/// the store holds: the SQLite store's cached doc, or the Postgres store's
/// doc read or checked under the row's lock.
pub(crate) fn plan_persist(head: Option<&StoredHead>, doc: &LoroDoc) -> Persist {
    let Some(head) = head else {
        return Persist::Snapshot;
    };
    let Some(stored) = head.vv.as_ref() else {
        // Written before the log: start one from a fresh snapshot.
        return Persist::Snapshot;
    };
    if stored.includes_vv(&doc.oplog_vv()) {
        return Persist::Unchanged;
    }
    let delta = encode_update_since(doc, stored);
    let bytes = head.log_bytes + delta.len() as i64;
    if head.log_count + 1 > MAX_LOG_UPDATES || bytes > head.snapshot_len.max(MIN_LOG_BYTES) {
        Persist::Snapshot
    } else {
        Persist::Append(delta)
    }
}

/// A doc from a stored snapshot (or none) and its log, in order.
pub(crate) fn doc_from_stored(
    snapshot: Option<&[u8]>,
    log: &[Vec<u8>],
    peers: &Peers,
) -> Result<LoroDoc, LoroStoreError> {
    let doc = doc_from_snapshot(snapshot, peers)?;
    for delta in log {
        crdt_apply_update(&doc, delta)?;
    }
    Ok(doc)
}

/// Which snapshots a prune batch removes for one entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneScope {
    /// Snapshots whose row no longer exists in the entity table.
    Orphans,
    /// Every snapshot of the entity: it is no longer CRDT-backed, or no
    /// longer in the manifest.
    All,
}

/// Delete up to `batch` snapshots of `entity` in `scope`, with the rows'
/// server-side records; returns how many. Callers loop until it returns 0,
/// taking the write lock per batch.
pub fn prune_batch(
    conn: &Connection,
    entity: &str,
    scope: PruneScope,
    batch: usize,
) -> Result<usize, LoroStoreError> {
    let sql = match scope {
        PruneScope::Orphans => format!(
            "SELECT s.row_id FROM _pylon_crdt_snapshots s
             WHERE s.entity = ?1
               AND NOT EXISTS (SELECT 1 FROM {} t WHERE t.\"id\" = s.row_id)
             LIMIT ?2",
            quote_sqlite_ident(entity)
        ),
        PruneScope::All => {
            "SELECT row_id FROM _pylon_crdt_snapshots WHERE entity = ?1 LIMIT ?2".to_string()
        }
    };
    let err =
        |e: rusqlite::Error| LoroStoreError::Storage(format!("prune snapshots of {entity}: {e}"));
    let row_ids: Vec<String> = conn
        .prepare(&sql)
        .map_err(err)?
        .query_map(params![entity, batch as i64], |r| r.get(0))
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    let tx = conn.unchecked_transaction().map_err(err)?;
    for row_id in &row_ids {
        for table in std::iter::once("_pylon_crdt_snapshots").chain(ROW_SIDE_TABLES) {
            tx.prepare_cached(&format!(
                "DELETE FROM {table} WHERE entity = ?1 AND row_id = ?2"
            ))
            .and_then(|mut stmt| stmt.execute(params![entity, row_id]))
            .map_err(|e| LoroStoreError::Storage(format!("prune {table} of {entity}: {e}")))?;
        }
    }
    tx.commit().map_err(err)?;
    Ok(row_ids.len())
}

/// Entities that have at least one snapshot.
pub fn snapshot_entities(conn: &Connection) -> Result<Vec<String>, LoroStoreError> {
    let mut stmt = conn
        .prepare("SELECT DISTINCT entity FROM _pylon_crdt_snapshots")
        .map_err(|e| LoroStoreError::Storage(format!("list snapshot entities: {e}")))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| LoroStoreError::Storage(format!("list snapshot entities: {e}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| LoroStoreError::Storage(format!("list snapshot entities: {e}")))
}

fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Create the sidecar table. Safe to call repeatedly.
pub fn ensure_sidecar(conn: &Connection) -> Result<(), LoroStoreError> {
    conn.execute(CREATE_SIDECAR_SQL, [])
        .map(|_| ())
        .map_err(|e| LoroStoreError::Storage(format!("create sidecar: {e}")))?;
    conn.execute(CREATE_UPDATE_LOG_SQL, [])
        .map(|_| ())
        .map_err(|e| LoroStoreError::Storage(format!("create the update log: {e}")))?;
    // The log's bookkeeping on the snapshot row; added to a sidecar from
    // before the log.
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('_pylon_crdt_snapshots')")
        .and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| LoroStoreError::Storage(format!("read sidecar columns: {e}")))?;
    for (column, ddl) in [
        ("log_count", "log_count INTEGER NOT NULL DEFAULT 0"),
        ("log_bytes", "log_bytes INTEGER NOT NULL DEFAULT 0"),
        ("vv", "vv BLOB"),
    ] {
        if !columns.iter().any(|c| c == column) {
            conn.execute(
                &format!("ALTER TABLE _pylon_crdt_snapshots ADD COLUMN {ddl}"),
                [],
            )
            .map_err(|e| LoroStoreError::Storage(format!("add sidecar column {column}: {e}")))?;
        }
    }
    // The peers of each row's synthetic ops (see `as_synthetic`), kept
    // beside the snapshot: server-side state, which a client's update
    // cannot change.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS _pylon_crdt_synthetic (
            entity TEXT NOT NULL,
            row_id TEXT NOT NULL,
            peer INTEGER NOT NULL,
            PRIMARY KEY (entity, row_id, peer)
        )",
        [],
    )
    .map(|_| ())
    .map_err(|e| LoroStoreError::Storage(format!("create the synthetic peer table: {e}")))?;
    // Tables an earlier build of the container merge used; no release
    // shipped them.
    for table in ["_pylon_crdt_written", "_pylon_crdt_merged"] {
        conn.execute(&format!("DROP TABLE IF EXISTS {table}"), [])
            .map_err(|e| LoroStoreError::Storage(format!("drop {table}: {e}")))?;
    }
    // Per text, list, or tree field: the server's last whole write of it
    // (`pylon_crdt::merge::BaseWrite`, JSON).
    conn.execute(
        "CREATE TABLE IF NOT EXISTS _pylon_crdt_base (
            entity TEXT NOT NULL,
            row_id TEXT NOT NULL,
            field TEXT NOT NULL,
            base TEXT NOT NULL,
            PRIMARY KEY (entity, row_id, field)
        )",
        [],
    )
    .map(|_| ())
    .map_err(|e| LoroStoreError::Storage(format!("create the base write table: {e}")))?;
    // Per container merged into the one holding its field's key: its links
    // into that one (`pylon_crdt::merge::Links`, JSON).
    conn.execute(
        "CREATE TABLE IF NOT EXISTS _pylon_crdt_links (
            entity TEXT NOT NULL,
            row_id TEXT NOT NULL,
            source TEXT NOT NULL,
            links TEXT NOT NULL,
            PRIMARY KEY (entity, row_id, source)
        )",
        [],
    )
    .map(|_| ())
    .map_err(|e| LoroStoreError::Storage(format!("create the link table: {e}")))
}

/// The server-side tables kept per CRDT row beside its snapshot.
pub(crate) const ROW_SIDE_TABLES: [&str; 4] = [
    "_pylon_crdt_updates",
    "_pylon_crdt_synthetic",
    "_pylon_crdt_base",
    "_pylon_crdt_links",
];

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum LoroStoreError {
    /// Patch contained a value that didn't match the field's CRDT shape
    /// (e.g. number on a Bool field). Schema/caller mismatch.
    Apply(String),
    /// Storage layer error — sidecar create / read / write failed.
    Storage(String),
    /// A failed database call that has its own code, such as one that can
    /// pass if tried again.
    Database { code: String, message: String },
    /// Loro decode error — corrupted snapshot in the sidecar, or a peer
    /// sent an invalid binary update. The owning code should surface this
    /// to the client (for remote updates) or fail loud (for stored snapshots).
    Decode(String),
    /// A peer's update builds on edits the stored doc does not hold.
    MissingEdits,
    /// A client's edits would grow the document past the limit, in bytes.
    TooLarge(usize),
}

impl LoroStoreError {
    /// The error code of a refused or failed client push.
    pub fn push_code(&self) -> &str {
        match self {
            Self::Decode(_) => "CRDT_DECODE_FAILED",
            Self::MissingEdits => "CRDT_MISSING_EDITS",
            Self::TooLarge(_) => "CRDT_DOC_TOO_LARGE",
            Self::Apply(_) | Self::Storage(_) => "CRDT_APPLY_FAILED",
            Self::Database { code, .. } => code,
        }
    }

    /// The error code of a failed read or write of a row's document: the
    /// database's own, else `default`.
    pub(crate) fn code_or(&self, default: &str) -> String {
        match self {
            Self::Database { code, .. } => code.clone(),
            _ => default.into(),
        }
    }
}

impl From<pylon_crdt::UpdateError> for LoroStoreError {
    fn from(e: pylon_crdt::UpdateError) -> Self {
        match e {
            pylon_crdt::UpdateError::Decode(m) => Self::Decode(m),
            pylon_crdt::UpdateError::MissingEdits => Self::MissingEdits,
        }
    }
}

impl std::fmt::Display for LoroStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Apply(m) => write!(f, "apply: {m}"),
            Self::Storage(m) => write!(f, "storage: {m}"),
            Self::Database { message, .. } => write!(f, "storage: {message}"),
            Self::Decode(m) => write!(f, "decode: {m}"),
            Self::MissingEdits => pylon_crdt::UpdateError::MissingEdits.fmt(f),
            Self::TooLarge(limit) => write!(
                f,
                "The document with its edit history is at the limit of {limit} bytes ({MAX_DOC_BYTES_ENV}), so it takes no more edits."
            ),
        }
    }
}

impl std::error::Error for LoroStoreError {}

/// Lift a `DataError` into a `LoroStoreError` so closures
/// passed to `PostgresDataStore::with_client` can return
/// `LoroStoreError` directly. The `with_client` bound requires
/// `E: From<DataError>` so the lock-poisoning case can fan out into
/// the caller's error type.
impl From<pylon_http::DataError> for LoroStoreError {
    fn from(e: pylon_http::DataError) -> Self {
        LoroStoreError::Database {
            code: e.code,
            message: e.message,
        }
    }
}

/// The error of a failed SQLite statement on the documents.
fn sql_err(what: impl std::fmt::Display, e: rusqlite::Error) -> LoroStoreError {
    let message = format!("{what}: {e}");
    match crate::sqlite_write_code(&e, "") {
        "" => LoroStoreError::Storage(message),
        code => LoroStoreError::Database {
            code: code.into(),
            message,
        },
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// A random peer id (Loro reserves `u64::MAX`).
fn fresh_peer() -> u64 {
    loop {
        let peer: u64 = rand::random();
        if peer != u64::MAX {
            return peer;
        }
    }
}

/// Run `write` as a synthetic write (a doc created or brought in line from
/// its row, or a merge after a client's update) under `peer`, then go back
/// to the doc's own peer. The caller records `peer` in
/// `_pylon_crdt_synthetic`.
fn as_synthetic(
    doc: &LoroDoc,
    peer: u64,
    write: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let own = doc.peer_id();
    doc.set_peer_id(peer)
        .map_err(|e| format!("set a synthetic peer: {e}"))?;
    let written = write();
    doc.commit();
    let reset = doc.set_peer_id(own);
    written?;
    reset.map_err(|e| format!("reset the peer: {e}"))
}

/// A process's CRDT peers: one for the server's own writes, one for its
/// synthetic writes (see [`as_synthetic`]). Random per process (and per
/// cache clear), so op ids stay unique after a database is restored from a
/// backup; one per process, so a row's version vector does not grow with
/// every write.
pub(crate) struct Peers {
    server: std::sync::atomic::AtomicU64,
    synthetic: std::sync::atomic::AtomicU64,
}

impl Peers {
    pub(crate) fn new() -> Self {
        Self {
            server: std::sync::atomic::AtomicU64::new(fresh_peer()),
            synthetic: std::sync::atomic::AtomicU64::new(fresh_peer()),
        }
    }

    pub(crate) fn server(&self) -> u64 {
        self.server.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn synthetic(&self) -> u64 {
        self.synthetic.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// New peers, as a new process takes.
    pub(crate) fn renew(&self) {
        self.server
            .store(fresh_peer(), std::sync::atomic::Ordering::Relaxed);
        self.synthetic
            .store(fresh_peer(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// A doc decoded from a stored snapshot (or empty), writing as the
/// process's server peer.
pub(crate) fn doc_from_snapshot(
    snapshot: Option<&[u8]>,
    peers: &Peers,
) -> Result<LoroDoc, LoroStoreError> {
    let doc = LoroDoc::new();
    if let Some(bytes) = snapshot {
        crdt_apply_update(&doc, bytes)?;
    }
    doc.set_peer_id(peers.server())
        .map_err(|e| LoroStoreError::Apply(format!("set the server peer: {e}")))?;
    Ok(doc)
}

/// Which of `fields` the doc holds (a key in its root map).
pub(crate) fn held_keys(doc: &LoroDoc, fields: &[CrdtField]) -> Vec<String> {
    let map = pylon_crdt::root_map(doc);
    fields
        .iter()
        .filter(|f| map.get(&f.name).is_some())
        .map(|f| f.name.clone())
        .collect()
}

/// Where a backend keeps each CRDT row's server-side records, beside its
/// snapshot and in the same transaction: the peers of its synthetic ops
/// (`_pylon_crdt_synthetic`), the server's last whole write of each text,
/// list, or tree field (`_pylon_crdt_base`), and the links of containers
/// merged into the one holding their key (`_pylon_crdt_links`). A client's
/// update cannot change them.
pub(crate) trait SideRecords {
    fn synthetic_peers(
        &mut self,
        entity: &str,
        row_id: &str,
    ) -> Result<std::collections::HashSet<u64>, LoroStoreError>;
    fn record_synthetic(
        &mut self,
        entity: &str,
        row_id: &str,
        peer: u64,
    ) -> Result<(), LoroStoreError>;
    /// A row's records in a (key, JSON) table: `_pylon_crdt_base` by field,
    /// `_pylon_crdt_links` by source.
    fn read_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
    ) -> Result<Vec<(String, String)>, LoroStoreError>;
    fn write_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
        key: &str,
        json: &str,
    ) -> Result<(), LoroStoreError>;
    fn delete_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
        key: &str,
    ) -> Result<(), LoroStoreError>;
}

/// The side tables keyed by a string and holding JSON.
#[derive(Clone, Copy)]
pub(crate) enum SideTable {
    /// `_pylon_crdt_base`: field → `pylon_crdt::merge::BaseWrite`.
    Base,
    /// `_pylon_crdt_links`: source → `pylon_crdt::merge::Links`.
    Links,
}

impl SideTable {
    /// Table, key column, value column.
    pub(crate) fn columns(self) -> (&'static str, &'static str, &'static str) {
        match self {
            SideTable::Base => ("_pylon_crdt_base", "field", "base"),
            SideTable::Links => ("_pylon_crdt_links", "source", "links"),
        }
    }
}

/// A row's decoded records in `table`. One that no longer decodes is
/// skipped: the merge then starts over for it.
fn read_side<T: serde::de::DeserializeOwned>(
    side: &mut dyn SideRecords,
    table: SideTable,
    entity: &str,
    row_id: &str,
) -> Result<std::collections::HashMap<String, T>, LoroStoreError> {
    Ok(side
        .read_json(table, entity, row_id)?
        .into_iter()
        .filter_map(|(key, json)| Some((key, serde_json::from_str(&json).ok()?)))
        .collect())
}

/// Record the server's whole write of `written` (text, list, and tree
/// fields): `peer`'s ops from `start` to now.
#[allow(clippy::too_many_arguments)]
fn record_bases(
    side: &mut dyn SideRecords,
    doc: &LoroDoc,
    entity: &str,
    row_id: &str,
    fields: &[CrdtField],
    written: &[&str],
    peer: u64,
    start: i32,
) -> Result<(), LoroStoreError> {
    let end = doc.oplog_vv().get(&peer).copied().unwrap_or(0);
    for f in fields.iter().filter(|f| written.contains(&f.name.as_str())) {
        let Some(base) = pylon_crdt::merge::base_write(doc, f, peer, start, end) else {
            continue;
        };
        let base = serde_json::to_string(&base)
            .map_err(|e| LoroStoreError::Storage(format!("encode a base write: {e}")))?;
        side.write_json(SideTable::Base, entity, row_id, &f.name, &base)?;
    }
    Ok(())
}

/// A server write: apply `patch` to `doc` and record it as the server's
/// whole write of the text, list, and tree fields it sets.
pub(crate) fn patch_doc(
    side: &mut dyn SideRecords,
    doc: &LoroDoc,
    entity: &str,
    row_id: &str,
    fields: &[CrdtField],
    patch: &Value,
) -> Result<(), LoroStoreError> {
    let peer = doc.peer_id();
    let start = doc.oplog_vv().get(&peer).copied().unwrap_or(0);
    apply_patch(doc, fields, patch).map_err(LoroStoreError::Apply)?;
    let written: Vec<&str> = patch
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, _)| k.as_str())
        .collect();
    record_bases(side, doc, entity, row_id, fields, &written, peer, start)
}

/// Apply `values` to `doc` as one synthetic write (a doc created or brought
/// in line from its row: seed, reconcile, fill), one field at a time, and
/// record it as the server's write of those fields. Returns the fields the
/// doc could not take, with why.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seed_doc(
    side: &mut dyn SideRecords,
    doc: &LoroDoc,
    peers: &Peers,
    entity: &str,
    row_id: &str,
    fields: &[CrdtField],
    values: Vec<(String, Value)>,
) -> Result<Vec<(String, String)>, LoroStoreError> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let tried = values.len();
    let mut failed = Vec::new();
    let mut written = Vec::new();
    let peer = peers.synthetic();
    let start = doc.oplog_vv().get(&peer).copied().unwrap_or(0);
    as_synthetic(doc, peer, || {
        for (name, value) in values {
            let patch = serde_json::json!({ name.clone(): value });
            match apply_patch(doc, fields, &patch) {
                Ok(()) => written.push(name),
                Err(e) => failed.push((name, e)),
            }
        }
        Ok(())
    })
    .map_err(LoroStoreError::Apply)?;
    if failed.len() < tried {
        side.record_synthetic(entity, row_id, peer)?;
    }
    let written: Vec<&str> = written.iter().map(String::as_str).collect();
    record_bases(side, doc, entity, row_id, fields, &written, peer, start)?;
    Ok(failed)
}

/// Import a client's update into `doc`. Then, as one synthetic write:
///
/// - A register the update wrote whose winning op is synthetic takes the
///   update's value again: the client had not seen that op.
/// - Per text, list, tree, or counter field, the other containers the
///   update changed, and the one the key moved from, are merged into the
///   one holding the key (`pylon_crdt::merge`).
///
/// An update that adds no ops (a push sent again) changes nothing. Returns
/// the projection before the import and the fields the update changed
/// (deletes included), none when it added no ops. `stored` is what the
/// store holds for the row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_client_update(
    side: &mut dyn SideRecords,
    doc: &LoroDoc,
    stored: Option<&StoredHead>,
    peers: &Peers,
    entity: &str,
    row_id: &str,
    fields: &[CrdtField],
    update: &[u8],
) -> Result<(Value, Option<Vec<String>>), LoroStoreError> {
    let synthetic = side.synthetic_peers(entity, row_id)?;
    let before = project_doc_to_json(doc, fields);
    let held_before = doc.oplog_vv();
    let prior = pylon_crdt::merge::holders(doc, fields);
    crdt_apply_update(doc, update)?;
    if doc.oplog_vv() == held_before {
        return Ok((before, None));
    }
    check_doc_size(stored, update.len(), max_doc_bytes(), entity, row_id, doc)?;
    let imported = pylon_crdt::merge::read_import(doc, fields, &held_before);
    let projected = project_doc_to_json(doc, fields);
    let map = pylon_crdt::root_map(doc);
    let null = Value::Null;
    let registers: Vec<(&String, &Value)> = imported
        .registers
        .iter()
        .filter(|(name, wanted)| {
            !crate::same_json_value(projected.get(name.as_str()).unwrap_or(&null), wanted)
                && map
                    .get_last_editor(name)
                    .is_some_and(|p| synthetic.contains(&p))
        })
        .collect();
    let merging = pylon_crdt::merge::has_sources(doc, fields, &imported, &prior);
    let (bases, mut links) = if merging {
        (
            read_side(side, SideTable::Base, entity, row_id)?,
            read_side(side, SideTable::Links, entity, row_id)?,
        )
    } else {
        Default::default()
    };
    let held = doc.oplog_vv();
    let mut linked = Vec::new();
    let peer = peers.synthetic();
    as_synthetic(doc, peer, || {
        // A value the field cannot take (a client can write any) is left
        // as Loro merged it.
        for (name, value) in &registers {
            if let Err(e) = apply_patch(doc, fields, &serde_json::json!({ *name: value })) {
                tracing::warn!(entity, row_id, field = %name, "apply a client's value again: {e}");
            }
        }
        if merging {
            linked = pylon_crdt::merge::merge_after_import(
                doc, fields, &imported, &prior, &bases, &mut links,
            )?;
        }
        Ok(())
    })
    .map_err(LoroStoreError::Apply)?;
    if doc.oplog_vv() != held {
        side.record_synthetic(entity, row_id, peer)?;
    }
    for source in linked {
        match links.get(&source) {
            Some(l) => {
                let json = serde_json::to_string(l)
                    .map_err(|e| LoroStoreError::Storage(format!("encode links: {e}")))?;
                side.write_json(SideTable::Links, entity, row_id, &source, &json)?
            }
            None => side.delete_json(SideTable::Links, entity, row_id, &source)?,
        }
    }
    Ok((before, Some(imported.touched)))
}

/// The side records in a SQLite database, on the caller's connection.
pub(crate) struct SqliteSide<'a>(pub &'a Connection);

impl SideRecords for SqliteSide<'_> {
    fn synthetic_peers(
        &mut self,
        entity: &str,
        row_id: &str,
    ) -> Result<std::collections::HashSet<u64>, LoroStoreError> {
        let err = |e: rusqlite::Error| sql_err("read synthetic peers", e);
        let mut stmt = self
            .0
            .prepare_cached(
                "SELECT peer FROM _pylon_crdt_synthetic WHERE entity = ?1 AND row_id = ?2",
            )
            .map_err(err)?;
        let peers = stmt
            .query_map(params![entity, row_id], |r| r.get::<_, i64>(0))
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        Ok(peers.into_iter().map(|p| p as u64).collect())
    }

    fn record_synthetic(
        &mut self,
        entity: &str,
        row_id: &str,
        peer: u64,
    ) -> Result<(), LoroStoreError> {
        self.0
            .prepare_cached(
                "INSERT OR IGNORE INTO _pylon_crdt_synthetic (entity, row_id, peer)
                 VALUES (?1, ?2, ?3)",
            )
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, peer as i64]))
            .map(|_| ())
            .map_err(|e| sql_err("record a synthetic peer", e))
    }

    fn read_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
    ) -> Result<Vec<(String, String)>, LoroStoreError> {
        let (name, key, value) = table.columns();
        let err = |e: rusqlite::Error| sql_err(format_args!("read {name}"), e);
        let mut stmt = self
            .0
            .prepare_cached(&format!(
                "SELECT {key}, {value} FROM {name} WHERE entity = ?1 AND row_id = ?2"
            ))
            .map_err(err)?;
        let rows = stmt
            .query_map(params![entity, row_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        Ok(rows)
    }

    fn write_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
        key: &str,
        json: &str,
    ) -> Result<(), LoroStoreError> {
        let (name, key_col, value_col) = table.columns();
        self.0
            .prepare_cached(&format!(
                "INSERT INTO {name} (entity, row_id, {key_col}, {value_col})
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (entity, row_id, {key_col}) DO UPDATE SET
                    {value_col} = excluded.{value_col}"
            ))
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, key, json]))
            .map(|_| ())
            .map_err(|e| sql_err(format_args!("write {name}"), e))
    }

    fn delete_json(
        &mut self,
        table: SideTable,
        entity: &str,
        row_id: &str,
        key: &str,
    ) -> Result<(), LoroStoreError> {
        let (name, key_col, _) = table.columns();
        self.0
            .prepare_cached(&format!(
                "DELETE FROM {name} WHERE entity = ?1 AND row_id = ?2 AND {key_col} = ?3"
            ))
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, key]))
            .map(|_| ())
            .map_err(|e| sql_err(format_args!("delete from {name}"), e))
    }
}

/// A row's stored snapshot and update log, in order.
pub(crate) fn read_stored_sqlite(
    conn: &Connection,
    entity: &str,
    row_id: &str,
) -> Result<(Option<Vec<u8>>, Vec<Vec<u8>>), LoroStoreError> {
    let err = |e: rusqlite::Error| sql_err("read stored doc", e);
    let snapshot: Option<Vec<u8>> = conn
        .prepare_cached(
            "SELECT snapshot FROM _pylon_crdt_snapshots WHERE entity = ?1 AND row_id = ?2",
        )
        .and_then(|mut stmt| stmt.query_row(params![entity, row_id], |r| r.get(0)))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(err(e)),
        })?;
    if snapshot.is_none() {
        return Ok((None, Vec::new()));
    }
    let log = conn
        .prepare_cached(
            "SELECT delta FROM _pylon_crdt_updates WHERE entity = ?1 AND row_id = ?2 ORDER BY seq",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![entity, row_id], |r| r.get::<_, Vec<u8>>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(err)?;
    Ok((snapshot, log))
}

/// The row's stored state as one snapshot (the snapshot with its log
/// applied), or None when it has none. For tools and tests that read the
/// sidecar directly.
pub fn stored_snapshot_sqlite(
    conn: &Connection,
    entity: &str,
    row_id: &str,
) -> Result<Option<Vec<u8>>, LoroStoreError> {
    let (snapshot, log) = read_stored_sqlite(conn, entity, row_id)?;
    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    if log.is_empty() {
        return Ok(Some(snapshot));
    }
    let doc = doc_from_stored(Some(&snapshot), &log, &Peers::new())?;
    Ok(Some(encode_snapshot(&doc)))
}

fn read_head_sqlite(
    conn: &Connection,
    entity: &str,
    row_id: &str,
) -> Result<Option<StoredHead>, LoroStoreError> {
    conn.prepare_cached(
        "SELECT length(snapshot), log_count, log_bytes, vv FROM _pylon_crdt_snapshots
         WHERE entity = ?1 AND row_id = ?2",
    )
    .and_then(|mut stmt| {
        stmt.query_row(params![entity, row_id], |r| {
            Ok(StoredHead::from_columns(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
            ))
        })
    })
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        e => Err(LoroStoreError::Storage(format!(
            "read the stored head: {e}"
        ))),
    })
}

/// Store `doc` for the row (see [`plan_persist`]).
pub(crate) fn persist_sqlite(
    conn: &Connection,
    entity: &str,
    row_id: &str,
    doc: &LoroDoc,
) -> Result<(), LoroStoreError> {
    let head = read_head_sqlite(conn, entity, row_id)?;
    let err = |what: &str, e: rusqlite::Error| sql_err(what, e);
    let now = chrono_now_iso();
    let vv = doc.oplog_vv().encode();
    match plan_persist(head.as_ref(), doc) {
        Persist::Unchanged => Ok(()),
        Persist::Snapshot => {
            let snap = encode_snapshot(doc);
            conn.prepare_cached(
                "INSERT INTO _pylon_crdt_snapshots
                    (entity, row_id, snapshot, updated_at, log_count, log_bytes, vv)
                 VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)
                 ON CONFLICT (entity, row_id) DO UPDATE SET
                    snapshot = excluded.snapshot, updated_at = excluded.updated_at,
                    log_count = 0, log_bytes = 0, vv = excluded.vv",
            )
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, snap, now, vv]))
            .map_err(|e| err("persist snapshot", e))?;
            conn.prepare_cached("DELETE FROM _pylon_crdt_updates WHERE entity = ?1 AND row_id = ?2")
                .and_then(|mut stmt| stmt.execute(params![entity, row_id]))
                .map(|_| ())
                .map_err(|e| err("clear the update log", e))
        }
        Persist::Append(delta) => {
            let head = head.expect("an append has a stored head");
            conn.prepare_cached(
                "INSERT INTO _pylon_crdt_updates (entity, row_id, seq, delta) VALUES (?1, ?2, ?3, ?4)",
            )
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, head.log_count + 1, delta]))
            .map_err(|e| err("append to the update log", e))?;
            conn.prepare_cached(
                "UPDATE _pylon_crdt_snapshots
                 SET log_count = log_count + 1, log_bytes = log_bytes + ?3, vv = ?4, updated_at = ?5
                 WHERE entity = ?1 AND row_id = ?2",
            )
            .and_then(|mut stmt| stmt.execute(params![entity, row_id, delta.len() as i64, vv, now]))
            .map(|_| ())
            .map_err(|e| err("record the update log", e))
        }
    }
}

thread_local! {
    /// Rows whose cached doc this thread changed since its write
    /// transaction began. The cache holds the change before the commit, so
    /// a rollback evicts them ([`LoroStore::rolled_back`]).
    static CHANGED_IN_TX: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Rows noted per write transaction; past this, a rollback clears the whole
/// cache instead.
const MAX_CHANGED_IN_TX: usize = 4096;

/// A write transaction began on this thread (see [`crate::begin_write`]).
pub(crate) fn write_tx_began() {
    CHANGED_IN_TX.with(|c| c.borrow_mut().clear());
}

fn note_changed(entity: &str, row_id: &str) {
    CHANGED_IN_TX.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() <= MAX_CHANGED_IN_TX {
            c.push((entity.to_string(), row_id.to_string()));
        }
    });
}

/// Server-side per-row LoroDoc cache + persistence layer.
///
/// One instance per Runtime. Holds a bounded cache of doc handles
/// (see [`crate::crdt_cache`]), each behind its own `Mutex` so
/// concurrent access to *different* rows doesn't contend.
pub struct LoroStore {
    /// Per-row cache. The cache lock is held only for lookup/insert;
    /// Loro work happens under the per-doc Mutex, so two requests
    /// targeting different rows never block each other.
    docs: crate::crdt_cache::DocCache,
    peers: Peers,
}

impl Default for LoroStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LoroStore {
    pub fn new() -> Self {
        Self {
            docs: Default::default(),
            peers: Peers::new(),
        }
    }

    /// Get the cached doc for a row, hydrating from the sidecar if absent.
    /// Returns a freshly-created doc if the row has no snapshot yet.
    fn get_or_hydrate(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<Arc<Mutex<LoroDoc>>, LoroStoreError> {
        // Fast path: already cached.
        if let Some(doc) = self.docs.get(entity, row_id) {
            return Ok(doc);
        }
        let token = self.docs.token(entity, row_id);

        // Slow path: hydrate (or create fresh) outside the cache lock.
        // Two concurrent first-accesses can both do this; the loser's
        // doc is dropped after the cache check below. Loro's snapshot
        // decode is deterministic, so both copies are byte-identical;
        // the race only wastes a microsecond, never produces divergence.
        let (snapshot, log) = read_stored_sqlite(conn, entity, row_id)?;
        let doc = doc_from_stored(snapshot.as_deref(), &log, &self.peers)?;
        let handle = Arc::new(Mutex::new(doc));

        // Publish, but defer to whatever's already there if we lost the
        // race.
        Ok(self.docs.get_or_insert(entity, row_id, handle, token))
    }

    /// The row's cache state, to pass to [`LoroStore::mark_complete`].
    pub(crate) fn cache_token(&self, entity: &str, row_id: &str) -> crate::crdt_cache::Token {
        self.docs.token(entity, row_id)
    }

    /// Whether the row's cached doc is known to hold every field its row
    /// has a value for.
    pub(crate) fn is_complete(&self, entity: &str, row_id: &str) -> bool {
        self.docs.is_complete(entity, row_id)
    }

    /// Record that the row's cached doc holds every field its row has a
    /// value for, when nothing replaced it since `token`.
    pub(crate) fn mark_complete(
        &self,
        entity: &str,
        row_id: &str,
        token: crate::crdt_cache::Token,
    ) {
        self.docs.mark_complete(entity, row_id, token);
    }

    /// Store the row's doc after a commit: the ops it added, appended to
    /// the update log, or a new snapshot when the log is long (see
    /// [`plan_persist`]). Synchronous, on the caller's connection and
    /// transaction; tests rely on read-after-write.
    fn persist_snapshot(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        doc: &LoroDoc,
    ) -> Result<(), LoroStoreError> {
        persist_sqlite(conn, entity, row_id, doc)
    }

    /// Apply a JSON `{field: value}` patch to the row's doc, persist the
    /// new snapshot, and return the projected JSON (the row shape SQLite
    /// stores in the materialized view).
    pub fn apply_patch(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
        patch: &Value,
    ) -> Result<Value, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        note_changed(entity, row_id);
        patch_doc(&mut SqliteSide(conn), &doc, entity, row_id, fields, patch)?;
        self.persist_snapshot(conn, entity, row_id, &doc)?;
        Ok(project_doc_to_json(&doc, fields))
    }

    /// The peers of the row's synthetic ops.
    pub fn synthetic_peers(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<std::collections::HashSet<u64>, LoroStoreError> {
        SqliteSide(conn).synthetic_peers(entity, row_id)
    }

    /// Apply `values` to the row's doc as one synthetic write (see
    /// [`seed_doc`]) and persist it. Returns the fields the doc could not
    /// take, with why.
    pub fn apply_seed_fields(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
        values: Vec<(String, Value)>,
    ) -> Result<Vec<(String, String)>, LoroStoreError> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        note_changed(entity, row_id);
        let failed = seed_doc(
            &mut SqliteSide(conn),
            &doc,
            &self.peers,
            entity,
            row_id,
            fields,
            values,
        )?;
        self.persist_snapshot(conn, entity, row_id, &doc)?;
        Ok(failed)
    }

    /// Import a client's update into the row's doc (see
    /// [`merge_client_update`]) and persist it.
    pub fn apply_client_update(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
        update: &[u8],
    ) -> Result<(Value, Option<Vec<String>>), LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        note_changed(entity, row_id);
        let stored = read_head_sqlite(conn, entity, row_id)?;
        let merged = merge_client_update(
            &mut SqliteSide(conn),
            &doc,
            stored.as_ref(),
            &self.peers,
            entity,
            row_id,
            fields,
            update,
        )?;
        if merged.1.is_some() {
            self.persist_snapshot(conn, entity, row_id, &doc)?;
        }
        Ok(merged)
    }

    /// Apply a binary update from a peer (typed-protocol client push or
    /// server-to-server replication). Persists the new snapshot. Returns
    /// the projected JSON for SQLite materialization so the materialized
    /// view stays in sync with the CRDT after remote-driven changes.
    pub fn apply_remote_update(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
        update: &[u8],
    ) -> Result<Value, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let projected = {
            let doc = handle.lock().unwrap();
            note_changed(entity, row_id);
            crdt_apply_update(&doc, update)?;
            self.persist_snapshot(conn, entity, row_id, &doc)?;
            project_doc_to_json(&doc, fields)
        };
        Ok(projected)
    }

    /// Which of `fields` the row's doc holds (a key in its root map).
    pub fn held_fields(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
    ) -> Result<Vec<String>, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        let map = pylon_crdt::root_map(&doc);
        Ok(fields
            .iter()
            .filter(|f| map.get(&f.name).is_some())
            .map(|f| f.name.clone())
            .collect())
    }

    /// Whether the row has a stored snapshot (a doc cached for a read of a
    /// row with none does not count).
    pub fn has_snapshot(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<bool, LoroStoreError> {
        conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM _pylon_crdt_snapshots WHERE entity = ?1 AND row_id = ?2)",
        )
        .and_then(|mut statement| statement.query_row(params![entity, row_id], |r| r.get(0)))
        .map_err(|e| LoroStoreError::Storage(format!("read snapshot: {e}")))
    }

    /// The row's doc as JSON, for `fields`.
    pub fn project(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        fields: &[CrdtField],
    ) -> Result<Value, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        Ok(project_doc_to_json(&doc, fields))
    }

    /// Get the full snapshot for a row. Sent to a fresh client when it
    /// subscribes. Returns an empty `Vec` for rows that don't exist yet.
    pub fn snapshot(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<Vec<u8>, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        Ok(encode_snapshot(&doc))
    }

    /// Get an incremental update since `since` — only the ops the peer
    /// hasn't seen. Used to catch up a peer that's been disconnected.
    pub fn update_since(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        since: &VersionVector,
    ) -> Result<Vec<u8>, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        Ok(encode_update_since(&doc, since))
    }

    /// Current Loro version vector for a row, as the encoded bytes the
    /// WS broadcast path remembers between writes. Returns `None` when
    /// the row has no LoroDoc yet (no writes have happened).
    pub fn current_vv_bytes(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<Option<Vec<u8>>, LoroStoreError> {
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        Ok(Some(doc.oplog_vv().encode()))
    }

    /// Bytes-shaped wrapper around `update_since` for the trait method
    /// in pylon-http. `since` is the opaque bytes the broadcaster
    /// previously stashed via `current_vv_bytes`; we decode + diff
    /// here so the trait surface stays plain Vec<u8>.
    pub fn update_since_bytes(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
        since: &[u8],
    ) -> Result<Option<Vec<u8>>, LoroStoreError> {
        let parsed = VersionVector::decode(since)
            .map_err(|e| LoroStoreError::Decode(format!("decode VV for {entity}/{row_id}: {e}")))?;
        let handle = self.get_or_hydrate(conn, entity, row_id)?;
        let doc = handle.lock().unwrap();
        Ok(Some(encode_update_since(&doc, &parsed)))
    }

    /// This thread's write transaction rolled back: drop the docs it
    /// changed from the cache, so the next read loads the committed
    /// snapshot.
    pub fn rolled_back(&self) {
        let changed = CHANGED_IN_TX.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if changed.len() > MAX_CHANGED_IN_TX {
            self.clear_cache();
            return;
        }
        for (entity, row_id) in changed {
            self.evict(&entity, &row_id);
        }
    }

    /// Drop a row's doc from the in-memory cache. Doesn't touch the
    /// sidecar; the next read will re-hydrate from disk.
    pub fn evict(&self, entity: &str, row_id: &str) {
        self.docs.remove(entity, row_id);
    }

    /// Delete a row's snapshot from the sidecar and drop its cached doc.
    /// Call on the same connection (and transaction) as the entity-row
    /// DELETE. Without this every deleted CRDT row left its snapshot
    /// behind: an app whose crons replace rollup rows hourly had 1.37M
    /// orphaned snapshots, 95% of its database (Stack0 Analytics,
    /// 2026-09). Evicting before commit is safe either way: a rollback
    /// leaves the sidecar row, which the next read re-hydrates.
    pub fn delete_row(
        &self,
        conn: &Connection,
        entity: &str,
        row_id: &str,
    ) -> Result<(), LoroStoreError> {
        conn.execute(
            "DELETE FROM _pylon_crdt_snapshots WHERE entity = ?1 AND row_id = ?2",
            params![entity, row_id],
        )
        .map_err(|e| LoroStoreError::Storage(format!("delete snapshot: {e}")))?;
        for table in ROW_SIDE_TABLES {
            conn.execute(
                &format!("DELETE FROM {table} WHERE entity = ?1 AND row_id = ?2"),
                params![entity, row_id],
            )
            .map_err(|e| LoroStoreError::Storage(format!("delete from {table}: {e}")))?;
        }
        self.evict(entity, row_id);
        Ok(())
    }

    /// Drop every cached doc. Tests only (`reset_for_tests`).
    pub fn clear_cache(&self) {
        self.docs.clear();
        self.peers.renew();
    }

    /// Number of rows currently held in memory. Diagnostic.
    pub fn cached_rows(&self) -> usize {
        self.docs.len()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn chrono_now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}Z", secs)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_crdt::CrdtFieldKind;

    fn open_test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_sidecar(&conn).unwrap();
        conn
    }

    fn fields() -> Vec<CrdtField> {
        vec![
            CrdtField {
                name: "title".into(),
                kind: CrdtFieldKind::LwwString,
            },
            CrdtField {
                name: "body".into(),
                kind: CrdtFieldKind::Text,
            },
            CrdtField {
                name: "qty".into(),
                kind: CrdtFieldKind::LwwNumber,
            },
        ]
    }

    fn log_rows(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM _pylon_crdt_updates", [], |r| r.get(0))
            .unwrap()
    }

    fn snapshot_bytes(conn: &Connection) -> Vec<u8> {
        conn.query_row("SELECT snapshot FROM _pylon_crdt_snapshots", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn title_in(conn: &Connection) -> serde_json::Value {
        // A fresh store: nothing cached, so this is what was stored.
        LoroStore::new()
            .project(conn, "Doc", "row", &fields())
            .unwrap()["title"]
            .clone()
    }

    #[test]
    fn a_commit_appends_only_its_ops_and_a_fresh_store_reads_them_back() {
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "one"}),
            )
            .unwrap();
        let first = snapshot_bytes(&conn);
        assert_eq!(log_rows(&conn), 0, "the first write is a snapshot");

        for (i, title) in ["two", "three", "four"].iter().enumerate() {
            store
                .apply_patch(
                    &conn,
                    "Doc",
                    "row",
                    &fields(),
                    &serde_json::json!({"title": title}),
                )
                .unwrap();
            assert_eq!(log_rows(&conn), i as i64 + 1);
        }
        assert_eq!(
            snapshot_bytes(&conn),
            first,
            "appends leave the snapshot as it was"
        );
        let delta: Vec<u8> = conn
            .query_row(
                "SELECT delta FROM _pylon_crdt_updates WHERE seq = 3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            delta.len() < first.len(),
            "{} vs {}",
            delta.len(),
            first.len()
        );
        assert_eq!(title_in(&conn), "four");
    }

    #[test]
    fn the_log_folds_into_a_new_snapshot_at_its_limit() {
        let conn = open_test_db();
        let store = LoroStore::new();
        for i in 0..=MAX_LOG_UPDATES + 1 {
            store
                .apply_patch(
                    &conn,
                    "Doc",
                    "row",
                    &fields(),
                    &serde_json::json!({"qty": i}),
                )
                .unwrap();
        }
        // Write 0 is the snapshot, writes 1..=MAX are appended, write MAX+1
        // folds them into a new snapshot.
        assert_eq!(log_rows(&conn), 0);
        let (count, bytes): (i64, i64) = conn
            .query_row(
                "SELECT log_count, log_bytes FROM _pylon_crdt_snapshots",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, bytes), (0, 0));
        let qty = LoroStore::new()
            .project(&conn, "Doc", "row", &fields())
            .unwrap()["qty"]
            .clone();
        assert_eq!(qty.as_f64(), Some((MAX_LOG_UPDATES + 1) as f64));
    }

    #[test]
    fn an_unchanged_doc_writes_nothing() {
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "one"}),
            )
            .unwrap();
        let handle = store.get_or_hydrate(&conn, "Doc", "row").unwrap();
        let doc = handle.lock().unwrap();
        store.persist_snapshot(&conn, "Doc", "row", &doc).unwrap();
        assert_eq!(log_rows(&conn), 0);
    }

    #[test]
    fn a_snapshot_from_before_the_log_starts_one_at_its_next_write() {
        let conn = open_test_db();
        let doc = LoroDoc::new();
        pylon_crdt::root_map(&doc)
            .insert("title", "legacy")
            .unwrap();
        doc.commit();
        conn.execute(
            "INSERT INTO _pylon_crdt_snapshots (entity, row_id, snapshot, updated_at)
             VALUES ('Doc', 'row', ?1, '2026-01-01T00:00:00Z')",
            params![encode_snapshot(&doc)],
        )
        .unwrap();
        assert_eq!(title_in(&conn), "legacy");
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "new"}),
            )
            .unwrap();
        let vv: Option<Vec<u8>> = conn
            .query_row("SELECT vv FROM _pylon_crdt_snapshots", [], |r| r.get(0))
            .unwrap();
        assert!(vv.is_some(), "the rewrite records the version");
        assert_eq!(log_rows(&conn), 0);
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "newer"}),
            )
            .unwrap();
        assert_eq!(log_rows(&conn), 1);
        assert_eq!(title_in(&conn), "newer");
    }

    #[test]
    fn a_rolled_back_append_leaves_the_stored_doc_as_it_was() {
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "kept"}),
            )
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        write_tx_began();
        store
            .apply_patch(
                &tx,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "dropped"}),
            )
            .unwrap();
        assert_eq!(log_rows(&tx), 1);
        tx.rollback().unwrap();
        store.rolled_back();
        assert_eq!(log_rows(&conn), 0);
        assert_eq!(title_in(&conn), "kept");
        // The next write appends after what was stored, not after the
        // rolled-back op.
        store
            .apply_patch(
                &conn,
                "Doc",
                "row",
                &fields(),
                &serde_json::json!({"title": "next"}),
            )
            .unwrap();
        assert_eq!(title_in(&conn), "next");
    }

    #[test]
    fn a_document_at_its_limit_takes_no_client_edits() {
        let doc = LoroDoc::new();
        // Not repetitive, so that the snapshot does not compress it away.
        let body: String = (0..4000u32)
            .map(|i| char::from_u32(0x4e00 + i.wrapping_mul(7919) % 20_000).unwrap())
            .collect();
        pylon_crdt::root_map(&doc).insert("title", body).unwrap();
        doc.commit();
        let size = encode_snapshot(&doc).len();
        let stored = |snapshot_len: usize, log_bytes: usize| {
            StoredHead::from_columns(snapshot_len as i64, 1, log_bytes as i64, None)
        };
        let check = |head: Option<&StoredHead>, update_len: usize, limit: usize| {
            check_doc_size(head, update_len, limit, "Doc", "row", &doc)
        };
        // A log that a snapshot packs does not count in full.
        assert!(check(Some(&stored(size / 2, size)), 10, size).is_ok());
        assert!(check(None, size, size).is_ok());
        for head in [stored(size / 2, size), stored(size, 0)] {
            let refused = check(Some(&head), 10, size - 1).unwrap_err();
            assert_eq!(refused.push_code(), "CRDT_DOC_TOO_LARGE");
            assert!(refused.to_string().contains(MAX_DOC_BYTES_ENV));
        }
    }

    #[test]
    fn deleting_a_row_clears_its_log() {
        let conn = open_test_db();
        let store = LoroStore::new();
        for t in ["a", "b"] {
            store
                .apply_patch(
                    &conn,
                    "Doc",
                    "row",
                    &fields(),
                    &serde_json::json!({"title": t}),
                )
                .unwrap();
        }
        assert_eq!(log_rows(&conn), 1);
        store.delete_row(&conn, "Doc", "row").unwrap();
        assert_eq!(log_rows(&conn), 0);
    }

    #[test]
    fn plan_persist_picks_snapshot_append_or_nothing() {
        let doc = LoroDoc::new();
        pylon_crdt::root_map(&doc).insert("title", "x").unwrap();
        doc.commit();
        assert_eq!(plan_persist(None, &doc), Persist::Snapshot);
        let legacy = StoredHead {
            snapshot_len: 100,
            log_count: 0,
            log_bytes: 0,
            vv: None,
        };
        assert_eq!(plan_persist(Some(&legacy), &doc), Persist::Snapshot);
        let current = StoredHead {
            snapshot_len: 100,
            log_count: 0,
            log_bytes: 0,
            vv: Some(doc.oplog_vv()),
        };
        assert_eq!(plan_persist(Some(&current), &doc), Persist::Unchanged);
        let before = doc.oplog_vv();
        pylon_crdt::root_map(&doc).insert("title", "y").unwrap();
        doc.commit();
        let behind = StoredHead {
            vv: Some(before.clone()),
            ..current.clone()
        };
        assert!(matches!(
            plan_persist(Some(&behind), &doc),
            Persist::Append(_)
        ));
        let full = StoredHead {
            log_count: MAX_LOG_UPDATES,
            vv: Some(before.clone()),
            ..current.clone()
        };
        assert_eq!(plan_persist(Some(&full), &doc), Persist::Snapshot);
        let heavy = StoredHead {
            log_bytes: MIN_LOG_BYTES,
            vv: Some(before),
            ..current
        };
        assert_eq!(plan_persist(Some(&heavy), &doc), Persist::Snapshot);
    }

    #[test]
    fn cached_snapshot_statements_observe_replacement_and_rollback() {
        let conn = open_test_db();
        let store = LoroStore::new();
        assert!(!store.has_snapshot(&conn, "Doc", "row").unwrap());
        let doc = LoroDoc::new();
        pylon_crdt::root_map(&doc).insert("title", "first").unwrap();
        store.persist_snapshot(&conn, "Doc", "row", &doc).unwrap();
        assert!(store.has_snapshot(&conn, "Doc", "row").unwrap());
        let before: Vec<u8> = stored_snapshot_sqlite(&conn, "Doc", "row")
            .map(|s| s.unwrap())
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        pylon_crdt::root_map(&doc)
            .insert("title", "second")
            .unwrap();
        store.persist_snapshot(&tx, "Doc", "row", &doc).unwrap();
        let during: Vec<u8> = stored_snapshot_sqlite(&tx, "Doc", "row")
            .map(|s| s.unwrap())
            .unwrap();
        assert_ne!(before, during);
        tx.execute("DELETE FROM _pylon_crdt_snapshots", []).unwrap();
        assert!(!store.has_snapshot(&tx, "Doc", "row").unwrap());
        tx.rollback().unwrap();
        assert!(store.has_snapshot(&conn, "Doc", "row").unwrap());
        let after: Vec<u8> = stored_snapshot_sqlite(&conn, "Doc", "row")
            .map(|s| s.unwrap())
            .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn sidecar_is_idempotent() {
        let conn = open_test_db();
        ensure_sidecar(&conn).unwrap(); // Re-create OK.
    }

    #[test]
    fn sidecar_drops_the_earlier_merge_tables() {
        let conn = open_test_db();
        conn.execute_batch(
            "CREATE TABLE _pylon_crdt_written (x TEXT);
             CREATE TABLE _pylon_crdt_merged (x TEXT);",
        )
        .unwrap();
        ensure_sidecar(&conn).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE name IN ('_pylon_crdt_written', '_pylon_crdt_merged')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn apply_patch_persists_and_projects() {
        let conn = open_test_db();
        let store = LoroStore::new();
        let projected = store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "Hello", "body": "world", "qty": 7}),
            )
            .unwrap();
        assert_eq!(projected["title"], "Hello");
        assert_eq!(projected["body"], "world");
        assert_eq!(projected["qty"], 7.0);

        // Sidecar row exists.
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity='Note' AND row_id='n1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn second_open_hydrates_from_sidecar() {
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "A", "qty": 1}),
            )
            .unwrap();

        // Drop in-memory cache; next read must rehydrate from disk.
        store.evict("Note", "n1");
        assert_eq!(store.cached_rows(), 0);

        let snap = store.snapshot(&conn, "Note", "n1").unwrap();
        assert!(
            !snap.is_empty(),
            "snapshot should be non-empty after writes"
        );
        assert_eq!(store.cached_rows(), 1, "snapshot() rehydrated the cache");
    }

    #[test]
    fn current_vv_bytes_round_trips_through_update_since() {
        // Validates the delta wire path used by the WS broadcast
        // route: snapshot a row, capture its VV, write again, ask
        // for the delta from that captured VV. Applying the delta
        // to a peer with the snapshot must yield the same projected
        // state as importing a fresh snapshot directly.
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "v1", "qty": 1}),
            )
            .unwrap();
        // Snapshot + VV at this point.
        let snap_v1 = store.snapshot(&conn, "Note", "n1").unwrap();
        let vv_v1 = store
            .current_vv_bytes(&conn, "Note", "n1")
            .unwrap()
            .unwrap();

        // Second write advances state.
        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "v2", "qty": 9}),
            )
            .unwrap();

        // Compute delta from the v1 VV.
        let delta = store
            .update_since_bytes(&conn, "Note", "n1", &vv_v1)
            .unwrap()
            .unwrap();
        // Delta is meaningfully smaller than the full snapshot
        // — that's the entire point of this batch.
        assert!(
            delta.len() < snap_v1.len(),
            "delta {} bytes should be smaller than snapshot {} bytes",
            delta.len(),
            snap_v1.len()
        );

        // Simulate a peer: open a fresh store, import the v1
        // snapshot, then apply the delta. Final projection must
        // match the server's v2 state.
        let peer_conn = open_test_db();
        let peer = LoroStore::new();
        peer.apply_remote_update(&peer_conn, "Note", "n1", &fields(), &snap_v1)
            .unwrap();
        let after_delta = peer
            .apply_remote_update(&peer_conn, "Note", "n1", &fields(), &delta)
            .unwrap();
        assert_eq!(after_delta["title"], "v2");
        assert_eq!(after_delta["qty"], 9.0);
    }

    #[test]
    fn update_since_bytes_rejects_garbage_vv() {
        // The trait surface accepts opaque bytes from the
        // broadcast layer; malformed bytes must produce a typed
        // error, not a panic. The caller falls back to a snapshot
        // broadcast on this error path.
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "x"}),
            )
            .unwrap();
        let err = store
            .update_since_bytes(&conn, "Note", "n1", b"not a real VV")
            .unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("decode VV"), "got {msg}");
    }

    #[test]
    fn empty_row_yields_empty_snapshot() {
        let conn = open_test_db();
        let store = LoroStore::new();
        let snap = store.snapshot(&conn, "Note", "missing").unwrap();
        // An empty Loro doc still produces a small snapshot with version
        // bookkeeping — just assert it round-trips, not its size.
        let store2 = LoroStore::new();
        store2
            .apply_remote_update(&conn, "Note", "missing", &fields(), &snap)
            .unwrap();
    }

    #[test]
    fn remote_update_merges_with_local_state() {
        let conn = open_test_db();

        // Server has a row with title=A, qty=1.
        let server = LoroStore::new();
        server
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "A", "qty": 1}),
            )
            .unwrap();
        let server_snap = server.snapshot(&conn, "Note", "n1").unwrap();

        // A different LoroStore (think: peer / replica) starts from a
        // fresh DB, applies the snapshot, then makes a divergent edit.
        let conn2 = open_test_db();
        let peer = LoroStore::new();
        peer.apply_remote_update(&conn2, "Note", "n1", &fields(), &server_snap)
            .unwrap();
        peer.apply_patch(
            &conn2,
            "Note",
            "n1",
            &fields(),
            &serde_json::json!({"qty": 2}),
        )
        .unwrap();
        let peer_update = peer.snapshot(&conn2, "Note", "n1").unwrap();

        // Server applies the peer's update. Both fields converge.
        let projected = server
            .apply_remote_update(&conn, "Note", "n1", &fields(), &peer_update)
            .unwrap();
        assert_eq!(projected["title"], "A");
        assert_eq!(projected["qty"], 2.0);
    }

    #[test]
    fn concurrent_text_writes_converge() {
        let conn_a = open_test_db();
        let conn_b = open_test_db();
        let a = LoroStore::new();
        let b = LoroStore::new();

        a.apply_patch(
            &conn_a,
            "Note",
            "n1",
            &fields(),
            &serde_json::json!({"body": "from-a"}),
        )
        .unwrap();
        b.apply_patch(
            &conn_b,
            "Note",
            "n1",
            &fields(),
            &serde_json::json!({"body": "from-b"}),
        )
        .unwrap();

        let snap_a = a.snapshot(&conn_a, "Note", "n1").unwrap();
        let snap_b = b.snapshot(&conn_b, "Note", "n1").unwrap();

        let projected_a = a
            .apply_remote_update(&conn_a, "Note", "n1", &fields(), &snap_b)
            .unwrap();
        let projected_b = b
            .apply_remote_update(&conn_b, "Note", "n1", &fields(), &snap_a)
            .unwrap();

        // Both stores converge to the same byte-for-byte state.
        assert_eq!(projected_a, projected_b);
        let body = projected_a["body"].as_str().unwrap();
        assert!(!body.is_empty(), "body should contain merged text");
    }

    #[test]
    fn incremental_update_carries_only_delta() {
        let conn = open_test_db();
        let store = LoroStore::new();

        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "v1", "qty": 1}),
            )
            .unwrap();

        // Snapshot before the next edit — represents what a connected
        // peer has already seen.
        let early_vv = {
            let handle = store.get_or_hydrate(&conn, "Note", "n1").unwrap();
            let vv = handle.lock().unwrap().oplog_vv();
            vv
        };
        let snap_full = store.snapshot(&conn, "Note", "n1").unwrap();

        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"qty": 7}),
            )
            .unwrap();

        let delta = store.update_since(&conn, "Note", "n1", &early_vv).unwrap();
        assert!(
            delta.len() < snap_full.len(),
            "incremental delta ({}) must be smaller than full snapshot ({})",
            delta.len(),
            snap_full.len()
        );
    }

    #[test]
    fn cache_keeps_distinct_rows_separate() {
        let conn = open_test_db();
        let store = LoroStore::new();
        store
            .apply_patch(
                &conn,
                "Note",
                "n1",
                &fields(),
                &serde_json::json!({"title": "first"}),
            )
            .unwrap();
        store
            .apply_patch(
                &conn,
                "Note",
                "n2",
                &fields(),
                &serde_json::json!({"title": "second"}),
            )
            .unwrap();
        assert_eq!(store.cached_rows(), 2);

        let p1 = store
            .apply_patch(&conn, "Note", "n1", &fields(), &serde_json::json!({}))
            .unwrap();
        let p2 = store
            .apply_patch(&conn, "Note", "n2", &fields(), &serde_json::json!({}))
            .unwrap();
        assert_eq!(p1["title"], "first");
        assert_eq!(p2["title"], "second");
    }
}
