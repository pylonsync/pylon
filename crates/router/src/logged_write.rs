//! A write and its change-log rows in one transaction.

use std::sync::Mutex;

use pylon_http::{DataError, DataStore};
use pylon_sync::{ChangeEvent, ChangeLog, ChangeRecord};

/// Run `f` in one write transaction, log the change events of its writes
/// as the transaction's last statements, commit, and add the events to
/// `change_log`. Returns `f`'s value and the events with their numbers;
/// the caller broadcasts them.
///
/// The transaction store records one event per row change as `f` writes
/// through it ([`DataStore::take_changes`]). When `f` returns `Err`, or an
/// event could not be built, the transaction rolls back and nothing is
/// logged.
///
/// A store without write transactions (Workers D1, test stores) runs `f`
/// against a [`RecordingStore`], and the change log numbers the events in
/// memory. Its writes are not atomic: when `f` fails part way, the rows it
/// wrote stay, and their events are still added to the change log. A
/// change log with a durable store refuses that store: the events would
/// get numbers the durable log never saw.
pub fn write_logged<T, E: From<DataError>>(
    store: &dyn DataStore,
    change_log: &ChangeLog,
    mut f: impl FnMut(&dyn DataStore) -> Result<T, E>,
) -> Result<(T, Vec<ChangeEvent>), E> {
    let mut outcome: Option<Result<(T, Vec<ChangeEvent>), E>> = None;
    // Set once the store calls back: from then on `f` has run, and a
    // NOT_SUPPORTED error (from `log_changes`, say) must not run it again.
    let mut started = false;
    // Policy `exists(...)` checks inside `f` read through the transaction.
    let mut run =
        |tx: &dyn DataStore| pylon_policy::with_scoped_resolver(&StoreResolver(tx), || f(tx));
    let committed = store.in_transaction(&mut |tx| {
        started = true;
        match run(tx) {
            Ok(value) => {
                let mut events = tx.take_changes()?;
                change_log.prepare(&mut events);
                tx.log_changes(&mut events)?;
                outcome = Some(Ok((value, events)));
                Ok(())
            }
            Err(e) => {
                outcome = Some(Err(e));
                Err(DataError {
                    code: "ROLLED_BACK".into(),
                    message: "the write failed".into(),
                })
            }
        }
    });
    match (committed, outcome) {
        (Ok(()), Some(Ok((value, events)))) => Ok((value, change_log.publish(events))),
        (Err(_), Some(Err(e))) => Err(e),
        (Err(e), None) if !started && e.code == "NOT_SUPPORTED" => {
            if change_log.has_store() {
                return Err(E::from(DataError {
                    code: "CHANGE_LOG_NEEDS_TRANSACTION".into(),
                    message: "this store cannot log changes in a write transaction".into(),
                }));
            }
            let recording = RecordingStore::new(store);
            let result = run(&recording);
            let (events, failed) = recording.recorder.drain();
            let events = change_log.publish(events);
            let value = result?;
            match failed {
                Some(e) => Err(E::from(e)),
                None => Ok((value, events)),
            }
        }
        // `f` succeeded but event capture, logging or COMMIT failed, or
        // the store failed to open the transaction.
        (Err(e), _) => Err(E::from(e)),
        (Ok(()), _) => Err(E::from(DataError {
            code: "TRANSACTION_DID_NOT_RUN".into(),
            message: "the store committed without running the write".into(),
        })),
    }
}

/// Send committed events to live subscribers: the JSON change, and for a
/// CRDT row its document's binary frame, read from `store`.
pub fn broadcast_events(
    notifier: &dyn crate::ChangeNotifier,
    store: &dyn DataStore,
    events: &[ChangeEvent],
) {
    for event in events {
        notifier.notify(event);
        crate::broadcast_crdt_frame(
            notifier,
            store,
            event.seq,
            &event.entity,
            &event.row_id,
            &event.kind,
        );
    }
}

/// The change events of one transaction's entity writes, built by one
/// set of rules for every store:
///
/// - Each event carries the full row as stored, read inside the
///   transaction: per-subscriber read rules that key on row fields need
///   it.
/// - An Update carries the row before it as `prev_data`, so a subscriber
///   whose read rule stops matching gets a Delete. An update that leaves
///   the row as it was has no event ([`crate::update_is_noop`]).
/// - A Delete carries the deleted row.
///
/// When a store cannot read a row back after writing it, it calls
/// [`ChangeRecorder::after_write`]: the error is kept, and [`take`] returns
/// it, so the transaction cannot commit a write without its event even
/// when the caller handled the write's error.
///
/// [`take`]: ChangeRecorder::take
#[derive(Default)]
pub struct ChangeRecorder {
    events: Mutex<Vec<ChangeEvent>>,
    failed: Mutex<Option<DataError>>,
}

impl ChangeRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// `result` of a read after a write. An error is kept for [`take`].
    ///
    /// [`take`]: ChangeRecorder::take
    pub fn after_write<T>(&self, result: Result<T, DataError>) -> Result<T, DataError> {
        result.map_err(|e| self.fail(&e.code, &e.message))
    }

    /// Keep a [`CHANGE_CAPTURE_FAILED`] error (the first one) for [`take`],
    /// and return it. `cause` and `message` say what failed.
    ///
    /// [`take`]: ChangeRecorder::take
    pub fn fail(&self, cause: &str, message: &str) -> DataError {
        let e = DataError {
            code: CHANGE_CAPTURE_FAILED.into(),
            message: format!("the change event of a write could not be built ({cause}): {message}"),
        };
        let mut failed = self.failed.lock().unwrap_or_else(|p| p.into_inner());
        if failed.is_none() {
            *failed = Some(e.clone());
        }
        e
    }

    /// An insert of `entity/id`; `row` is the row as stored.
    pub fn inserted(
        &self,
        entity: &str,
        id: &str,
        row: Option<serde_json::Value>,
    ) -> Result<(), DataError> {
        let row = row.ok_or_else(|| self.missing(entity, id, "insert"))?;
        self.push(ChangeRecord::Insert { row }.into_event(entity, id));
        Ok(())
    }

    /// An update (or link, or unlink) of `entity/id` that found its row.
    /// `prev` and `row` are the row before and after it, as stored.
    pub fn updated(
        &self,
        manifest: &pylon_kernel::AppManifest,
        entity: &str,
        id: &str,
        prev: Option<serde_json::Value>,
        row: Option<serde_json::Value>,
    ) -> Result<(), DataError> {
        let row = row.ok_or_else(|| self.missing(entity, id, "update"))?;
        if !crate::update_is_noop(manifest, entity, prev.as_ref(), &row) {
            self.push(ChangeRecord::Update { row, prev }.into_event(entity, id));
        }
        Ok(())
    }

    /// A delete of `entity/id` that removed `snapshot`.
    pub fn deleted(&self, entity: &str, id: &str, snapshot: Option<serde_json::Value>) {
        self.push(ChangeRecord::Delete { snapshot }.into_event(entity, id));
    }

    /// The events so far, and clears them; the kept error if a write's
    /// event could not be built.
    pub fn take(&self) -> Result<Vec<ChangeEvent>, DataError> {
        if let Some(e) = self
            .failed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Err(e);
        }
        Ok(std::mem::take(
            &mut *self.events.lock().unwrap_or_else(|p| p.into_inner()),
        ))
    }

    /// The events so far and the kept error, if any; clears both.
    fn drain(&self) -> (Vec<ChangeEvent>, Option<DataError>) {
        let failed = self.failed.lock().unwrap_or_else(|p| p.into_inner()).take();
        let events = std::mem::take(&mut *self.events.lock().unwrap_or_else(|p| p.into_inner()));
        (events, failed)
    }

    fn missing(&self, entity: &str, id: &str, write: &str) -> DataError {
        self.fail(
            "ROW_MISSING_AFTER_WRITE",
            &format!("{entity}/{id} is missing after its {write}"),
        )
    }

    fn push(&self, event: ChangeEvent) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event);
    }
}

/// The error code of a write whose change event could not be built: a
/// read after the write failed, or found no row. The store failed, not
/// the write's input, so routes answer it with a 500.
pub const CHANGE_CAPTURE_FAILED: &str = "CHANGE_CAPTURE_FAILED";

/// A store without write transactions, recording the change events of
/// the writes made through it with a [`ChangeRecorder`]. [`write_logged`]
/// uses it for Workers D1 and test stores. It refuses `transact`: it
/// cannot make a batch atomic.
pub struct RecordingStore<'a> {
    inner: &'a dyn DataStore,
    recorder: ChangeRecorder,
}

impl<'a> RecordingStore<'a> {
    pub fn new(inner: &'a dyn DataStore) -> Self {
        Self {
            inner,
            recorder: ChangeRecorder::new(),
        }
    }

    /// Run an update-shaped write of `entity/id` and record its event.
    /// Returns the row before and after it; `None` when no row has `id`.
    fn change_row(
        &self,
        entity: &str,
        id: &str,
        write: impl FnOnce() -> Result<bool, DataError>,
    ) -> Result<Option<pylon_http::UpdatedRow>, DataError> {
        let before = self.inner.get_by_id(entity, id)?;
        if !write()? {
            return Ok(None);
        }
        let after = self
            .recorder
            .after_write(self.inner.get_by_id(entity, id))?;
        self.recorder.updated(
            self.inner.manifest(),
            entity,
            id,
            before.clone(),
            after.clone(),
        )?;
        Ok(Some(pylon_http::UpdatedRow { before, after }))
    }
}

impl DataStore for RecordingStore<'_> {
    fn manifest(&self) -> &pylon_kernel::AppManifest {
        self.inner.manifest()
    }

    fn take_changes(&self) -> Result<Vec<ChangeEvent>, DataError> {
        self.recorder.take()
    }

    fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, DataError> {
        self.insert_returning(entity, data).map(|(id, _)| id)
    }

    /// The row the event was built from: without transactions, a second
    /// read could fail after the insert is stored.
    fn insert_returning(
        &self,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<(String, Option<serde_json::Value>), DataError> {
        let id = self.inner.insert(entity, data)?;
        let row = self
            .recorder
            .after_write(self.inner.get_by_id(entity, &id))?;
        self.recorder.inserted(entity, &id, row.clone())?;
        Ok((id, row))
    }

    fn update(&self, entity: &str, id: &str, data: &serde_json::Value) -> Result<bool, DataError> {
        self.update_returning(entity, id, data)
            .map(|written| written.is_some())
    }

    fn update_returning(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<Option<pylon_http::UpdatedRow>, DataError> {
        self.change_row(entity, id, || self.inner.update(entity, id, data))
    }

    fn delete(&self, entity: &str, id: &str) -> Result<bool, DataError> {
        let snapshot = self.inner.get_by_id(entity, id)?;
        let deleted = self.inner.delete(entity, id)?;
        if deleted {
            self.recorder.deleted(entity, id, snapshot);
        }
        Ok(deleted)
    }

    fn link(
        &self,
        entity: &str,
        id: &str,
        relation: &str,
        target_id: &str,
    ) -> Result<bool, DataError> {
        self.change_row(entity, id, || {
            self.inner.link(entity, id, relation, target_id)
        })
        .map(|written| written.is_some())
    }

    fn unlink(&self, entity: &str, id: &str, relation: &str) -> Result<bool, DataError> {
        self.change_row(entity, id, || self.inner.unlink(entity, id, relation))
            .map(|written| written.is_some())
    }

    fn transact(
        &self,
        _ops: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
        Err(DataError {
            code: "NOT_SUPPORTED".into(),
            message: "an atomic batch needs a store with write transactions".into(),
        })
    }

    fn get_by_id(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError> {
        self.inner.get_by_id(entity, id)
    }

    fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, DataError> {
        self.inner.list(entity)
    }

    fn list_after(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.inner.list_after(entity, after, limit)
    }

    fn lookup(
        &self,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, DataError> {
        self.inner.lookup(entity, field, value)
    }

    fn query_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.inner.query_filtered(entity, filter)
    }

    fn query_graph(&self, query: &serde_json::Value) -> Result<serde_json::Value, DataError> {
        self.inner.query_graph(query)
    }

    fn has_private_crdt_history(&self, entity: &str) -> Result<bool, DataError> {
        self.inner.has_private_crdt_history(entity)
    }

    fn count_filtered(&self, entity: &str, filter: &serde_json::Value) -> Result<usize, DataError> {
        self.inner.count_filtered(entity, filter)
    }

    fn count_matching(&self, entity: &str, filter: &serde_json::Value) -> Result<u64, DataError> {
        self.inner.count_matching(entity, filter)
    }

    fn exists_matching(&self, entity: &str, filter: &serde_json::Value) -> Result<bool, DataError> {
        self.inner.exists_matching(entity, filter)
    }

    fn aggregate(
        &self,
        entity: &str,
        spec: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        self.inner.aggregate(entity, spec)
    }

    fn search(
        &self,
        entity: &str,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        self.inner.search(entity, query)
    }

    fn vector_search(
        &self,
        entity: &str,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        self.inner.vector_search(entity, query)
    }

    fn crdt_snapshot(&self, entity: &str, row_id: &str) -> Result<Option<Vec<u8>>, DataError> {
        self.inner.crdt_snapshot(entity, row_id)
    }
}

/// Why [`transact_logged`] did not commit.
#[derive(Debug)]
pub enum TransactError {
    /// An op is malformed (`TX_INVALID_OP`). Checked before anything runs.
    Invalid(DataError),
    /// An op failed and the batch rolled back. The results end with the
    /// failed op's error.
    Failed(Vec<serde_json::Value>),
    /// The store failed: no transaction, a failed read, or COMMIT.
    Store(DataError),
}

impl From<DataError> for TransactError {
    fn from(e: DataError) -> Self {
        TransactError::Store(e)
    }
}

/// One `transact` op, checked.
enum TransactOp<'a> {
    Insert {
        entity: &'a str,
        data: &'a serde_json::Value,
    },
    Update {
        entity: &'a str,
        id: &'a str,
        data: &'a serde_json::Value,
    },
    Delete {
        entity: &'a str,
        id: &'a str,
    },
}

static EMPTY_ROW: std::sync::LazyLock<serde_json::Value> =
    std::sync::LazyLock::new(|| serde_json::json!({}));

fn parse_transact_ops(ops: &[serde_json::Value]) -> Result<Vec<TransactOp<'_>>, DataError> {
    let invalid = |message: String| DataError {
        code: "TX_INVALID_OP".into(),
        message,
    };
    fn str_field<'v>(op: &'v serde_json::Value, key: &str) -> Option<&'v str> {
        op.get(key).and_then(|v| v.as_str())
    }
    ops.iter()
        .map(|op| {
            let kind = str_field(op, "op").unwrap_or("");
            let entity = str_field(op, "entity")
                .ok_or_else(|| invalid("each transact op needs an \"entity\"".into()))?;
            let id = || {
                str_field(op, "id").ok_or_else(|| invalid(format!("a {kind} op needs an \"id\"")))
            };
            let data = || {
                op.get("data")
                    .ok_or_else(|| invalid(format!("a {kind} op needs \"data\"")))
            };
            Ok(match kind {
                // An insert without `data` inserts an empty row.
                "insert" => TransactOp::Insert {
                    entity,
                    data: op.get("data").unwrap_or(&EMPTY_ROW),
                },
                "update" => TransactOp::Update {
                    entity,
                    id: id()?,
                    data: data()?,
                },
                "delete" => TransactOp::Delete { entity, id: id()? },
                other => return Err(invalid(format!("unknown op \"{other}\""))),
            })
        })
        .collect()
}

/// One write of a committed `transact` batch, for its `after_*` hook.
#[derive(Debug, Clone)]
pub struct TransactWrite {
    pub kind: pylon_sync::ChangeKind,
    pub entity: String,
    pub id: String,
    /// The row as stored after an insert or update, read in the
    /// transaction. `None` for a delete.
    pub row: Option<serde_json::Value>,
}

/// What a committed `transact` batch did.
#[derive(Debug)]
pub struct Transacted {
    /// One result per op: `{op, id}`, with `updated` or `deleted` saying
    /// whether a row changed.
    pub results: Vec<serde_json::Value>,
    /// The ops that wrote a row, in order. An update that left the row as
    /// it was is here (its hook runs) but has no event.
    pub writes: Vec<TransactWrite>,
    /// The numbered change events, for the broadcast.
    pub events: Vec<ChangeEvent>,
}

/// Run a `transact` batch (`[{op, entity, id?, data?}]`) in one
/// transaction with its change-log events. Every op is checked before
/// the transaction opens. The caller broadcasts the events and runs the
/// `after_*` hooks of the writes.
///
/// The events follow the rules of [`ChangeRecorder`]. No policy or plugin
/// hook runs here.
pub fn transact_logged(
    store: &dyn DataStore,
    change_log: &ChangeLog,
    ops: &[serde_json::Value],
) -> Result<Transacted, TransactError> {
    use pylon_sync::ChangeKind;
    let ops = parse_transact_ops(ops).map_err(TransactError::Invalid)?;
    let ((results, writes), events) = write_logged(store, change_log, |tx| {
        let mut results = Vec::with_capacity(ops.len());
        let mut writes = Vec::with_capacity(ops.len());
        for op in &ops {
            // The stores return the row they built the event from, so the
            // after-hooks need no second read.
            let write = |kind, entity: &str, id: &str, row| TransactWrite {
                kind,
                entity: entity.to_string(),
                id: id.to_string(),
                row,
            };
            let (kind, result) = match *op {
                TransactOp::Insert { entity, data } => (
                    "insert",
                    tx.insert_returning(entity, data).map(|(id, row)| {
                        let result = serde_json::json!({"op": "insert", "id": id});
                        (result, Some(write(ChangeKind::Insert, entity, &id, row)))
                    }),
                ),
                TransactOp::Update { entity, id, data } => (
                    "update",
                    tx.update_returning(entity, id, data).map(|written| {
                        let result = serde_json::json!({
                            "op": "update", "id": id, "updated": written.is_some(),
                        });
                        (
                            result,
                            written.map(|w| write(ChangeKind::Update, entity, id, w.after)),
                        )
                    }),
                ),
                TransactOp::Delete { entity, id } => (
                    "delete",
                    tx.delete(entity, id).map(|deleted| {
                        let result =
                            serde_json::json!({"op": "delete", "id": id, "deleted": deleted});
                        (
                            result,
                            deleted.then(|| write(ChangeKind::Delete, entity, id, None)),
                        )
                    }),
                ),
            };
            match result {
                Ok((result, done)) => {
                    results.push(result);
                    writes.extend(done);
                }
                Err(e) if e.code == CHANGE_CAPTURE_FAILED => return Err(TransactError::Store(e)),
                Err(e) => {
                    results.push(serde_json::json!({"op": kind, "error": e.message}));
                    return Err(TransactError::Failed(results));
                }
            }
        }
        Ok((results, writes))
    })?;
    Ok(Transacted {
        results,
        writes,
        events,
    })
}

/// Answers policy `exists(...)` from a store: true when a row of `entity`
/// matches every condition. Fails closed: a condition whose value is null
/// (almost always a policy that names a field the request does not have)
/// answers false, and a store error is returned, which denies the rule.
pub struct StoreResolver<'a>(pub &'a dyn DataStore);

impl pylon_policy::PolicyDataResolver for StoreResolver<'_> {
    fn entity_exists(
        &self,
        entity: &str,
        conditions: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
    ) -> Result<bool, pylon_policy::LookupError> {
        use pylon_policy::ExistsOp;
        let mut eq_map: std::collections::HashMap<String, Vec<serde_json::Value>> =
            std::collections::HashMap::new();
        let mut ne_map: std::collections::HashMap<String, Vec<serde_json::Value>> =
            std::collections::HashMap::new();

        for (path, op, value) in conditions {
            let col = path.join(".");
            match op {
                ExistsOp::Eq => {
                    if value.is_null() {
                        return Ok(false);
                    }
                    eq_map.entry(col).or_default().push(value.clone());
                }
                ExistsOp::Ne => {
                    ne_map.entry(col).or_default().push(value.clone());
                }
            }
        }

        let mut cols: std::collections::BTreeSet<String> = eq_map.keys().cloned().collect();
        cols.extend(ne_map.keys().cloned());

        let mut filter = serde_json::Map::with_capacity(cols.len() + 1);
        for col in cols {
            let eq_vals = eq_map.remove(&col).unwrap_or_default();
            let ne_vals = ne_map.remove(&col).unwrap_or_default();
            if ne_vals.is_empty() && eq_vals.len() == 1 {
                filter.insert(col, eq_vals.into_iter().next().unwrap());
                continue;
            }
            let mut ops = serde_json::Map::new();
            if eq_vals.len() == 1 {
                ops.insert("$eq".to_string(), eq_vals.into_iter().next().unwrap());
            } else if eq_vals.len() > 1 {
                ops.insert("$eqAll".to_string(), serde_json::Value::Array(eq_vals));
            }
            if ne_vals.len() == 1 {
                ops.insert("$distinct".to_string(), ne_vals.into_iter().next().unwrap());
            } else if ne_vals.len() > 1 {
                ops.insert(
                    "$distinctAll".to_string(),
                    serde_json::Value::Array(ne_vals),
                );
            }
            filter.insert(col, serde_json::Value::Object(ops));
        }
        filter.insert("$limit".to_string(), serde_json::json!(1));
        self.0
            .exists_matching(entity, &serde_json::Value::Object(filter))
            .map_err(|e| pylon_policy::LookupError {
                permanent: matches!(
                    e.code.as_str(),
                    "ENTITY_NOT_FOUND"
                        | "UNKNOWN_COLUMN"
                        | "INVALID_COLUMN"
                        | "INVALID_QUERY"
                        | "PG_REJECTED"
                ),
                message: format!("{}: {}", e.code, e.message),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A transactional store whose inserted rows cannot be read back, as
    /// when the read after a write fails. Records whether it committed.
    struct UnreadableTxStore {
        manifest: pylon_kernel::AppManifest,
        changes: ChangeRecorder,
        committed: AtomicBool,
    }

    impl DataStore for UnreadableTxStore {
        fn manifest(&self) -> &pylon_kernel::AppManifest {
            &self.manifest
        }
        fn in_transaction(
            &self,
            f: &mut dyn FnMut(&dyn DataStore) -> Result<(), DataError>,
        ) -> Result<(), DataError> {
            f(self)?;
            self.committed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn take_changes(&self) -> Result<Vec<ChangeEvent>, DataError> {
            self.changes.take()
        }
        fn log_changes(&self, _events: &mut [ChangeEvent]) -> Result<(), DataError> {
            Ok(())
        }
        fn insert(&self, entity: &str, _data: &serde_json::Value) -> Result<String, DataError> {
            let read = Err(DataError {
                code: "READ_FAILED".into(),
                message: "the read after the insert failed".into(),
            });
            let row = self.changes.after_write(read)?;
            self.changes.inserted(entity, "r1", row)?;
            Ok("r1".into())
        }
        fn get_by_id(&self, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
            Ok(None)
        }
        fn list(&self, _: &str) -> Result<Vec<serde_json::Value>, DataError> {
            Ok(Vec::new())
        }
        fn list_after(
            &self,
            _: &str,
            _: Option<&str>,
            _: usize,
        ) -> Result<Vec<serde_json::Value>, DataError> {
            Ok(Vec::new())
        }
        fn update(&self, _: &str, _: &str, _: &serde_json::Value) -> Result<bool, DataError> {
            Ok(false)
        }
        fn delete(&self, _: &str, _: &str) -> Result<bool, DataError> {
            Ok(false)
        }
        fn lookup(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Option<serde_json::Value>, DataError> {
            Ok(None)
        }
        fn link(&self, _: &str, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
            Ok(false)
        }
        fn unlink(&self, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
            Ok(false)
        }
        fn query_filtered(
            &self,
            _: &str,
            _: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, DataError> {
            Ok(Vec::new())
        }
        fn query_graph(&self, _: &serde_json::Value) -> Result<serde_json::Value, DataError> {
            Ok(serde_json::Value::Null)
        }
        fn transact(
            &self,
            _: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
            Ok((false, Vec::new()))
        }
    }

    /// A function that catches the failed write and returns success
    /// still does not commit: the write's event could not be built.
    #[test]
    fn a_caught_event_failure_still_rolls_back() {
        let store = UnreadableTxStore {
            manifest: Default::default(),
            changes: ChangeRecorder::new(),
            committed: AtomicBool::new(false),
        };
        let result = write_logged(&store, &ChangeLog::new(), |tx| {
            let _ignored = tx.insert("Doc", &serde_json::json!({}));
            Ok::<_, DataError>("handled")
        });
        let err = result.expect_err("the write must not commit");
        assert_eq!(err.code, CHANGE_CAPTURE_FAILED);
        assert!(err.message.contains("READ_FAILED"), "{}", err.message);
        assert!(!store.committed.load(Ordering::SeqCst));
    }

    /// Live subscribers get the committed event as logged, timestamp
    /// included.
    #[test]
    fn broadcast_events_sends_the_committed_event() {
        #[derive(Default)]
        struct Seen(std::sync::Mutex<Vec<ChangeEvent>>);
        impl crate::ChangeNotifier for Seen {
            fn notify(&self, event: &ChangeEvent) {
                self.0.lock().unwrap().push(event.clone());
            }
            fn notify_presence(&self, _: &str) {}
        }
        let store = UnreadableTxStore {
            manifest: Default::default(),
            changes: ChangeRecorder::new(),
            committed: AtomicBool::new(false),
        };
        let mut event = ChangeRecord::Insert {
            row: serde_json::json!({"id": "a"}),
        }
        .into_event("Doc", "a");
        event.seq = 7;
        event.timestamp = "2026-12-12T00:00:00Z".into();
        let seen = Seen::default();
        broadcast_events(&seen, &store, std::slice::from_ref(&event));
        let sent = seen.0.into_inner().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].seq, 7);
        assert_eq!(sent[0].timestamp, "2026-12-12T00:00:00Z");
    }

    #[test]
    fn the_recorder_keeps_the_first_failure_and_drops_no_events() {
        let recorder = ChangeRecorder::new();
        recorder
            .inserted("Doc", "a", Some(serde_json::json!({"id": "a"})))
            .unwrap();
        assert_eq!(recorder.take().unwrap().len(), 1);
        assert!(recorder.take().unwrap().is_empty(), "take clears");

        let missing = recorder.inserted("Doc", "b", None).unwrap_err();
        assert_eq!(missing.code, CHANGE_CAPTURE_FAILED);
        let _ = recorder.after_write::<()>(Err(DataError {
            code: "LATER".into(),
            message: String::new(),
        }));
        let kept = recorder.take().unwrap_err();
        assert!(
            kept.message.contains("ROW_MISSING_AFTER_WRITE"),
            "{}",
            kept.message
        );
    }
}
