//! A write and its change-log rows in one transaction.

use pylon_http::{DataError, DataStore};
use pylon_sync::{ChangeEvent, ChangeLog, ChangeRecord};

/// Run `f` in one write transaction, log the change events it returns as
/// the transaction's last statements, commit, and add the events to
/// `change_log`. Returns `f`'s value and the events with their numbers;
/// the caller broadcasts them.
///
/// `f` must write through the store it is given and return one event per
/// committed row change. When `f` returns `Err`, the transaction rolls
/// back and nothing is logged.
///
/// A store without write transactions (Workers D1, test stores) runs `f`
/// directly, and the change log numbers the events in memory. A change log
/// with a durable store refuses that: the events would get numbers the
/// durable log never saw.
pub fn write_logged<T, E: From<DataError>>(
    store: &dyn DataStore,
    change_log: &ChangeLog,
    mut f: impl FnMut(&dyn DataStore) -> Result<(T, Vec<ChangeEvent>), E>,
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
            Ok((value, mut events)) => {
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
            let (value, events) = run(store)?;
            Ok((value, change_log.publish(events)))
        }
        // `f` succeeded but logging or COMMIT failed, or the store failed
        // to open the transaction.
        (Err(e), _) => Err(E::from(e)),
        (Ok(()), _) => Err(E::from(DataError {
            code: "TRANSACTION_DID_NOT_RUN".into(),
            message: "the store committed without running the write".into(),
        })),
    }
}

/// Inside a write transaction: run `write` on row `entity/id` and return
/// whether it changed the row, with its Update event. The event has the
/// row before as `prev_data`; an update that leaves the row as it was
/// has no event ([`crate::update_is_noop`]).
pub fn update_with_event(
    tx: &dyn DataStore,
    entity: &str,
    id: &str,
    write: impl FnOnce(&dyn DataStore) -> Result<bool, DataError>,
) -> Result<(bool, Option<ChangeEvent>), DataError> {
    let prev = tx.get_by_id(entity, id)?;
    if !write(tx)? {
        return Ok((false, None));
    }
    let row = tx.get_by_id(entity, id)?.ok_or_else(|| DataError {
        code: "ROW_MISSING_AFTER_WRITE".into(),
        message: format!("{entity}/{id} is missing after its update"),
    })?;
    if crate::update_is_noop(tx.manifest(), entity, prev.as_ref(), &row) {
        return Ok((true, None));
    }
    Ok((
        true,
        Some(ChangeRecord::Update { row, prev }.into_event(entity, id)),
    ))
}

/// Inside a write transaction: insert a row and return its id with its
/// Insert event, which carries the row as stored.
pub fn insert_with_event(
    tx: &dyn DataStore,
    entity: &str,
    data: &serde_json::Value,
) -> Result<(String, ChangeEvent), DataError> {
    let id = tx.insert(entity, data)?;
    let row = tx.get_by_id(entity, &id)?.ok_or_else(|| DataError {
        code: "ROW_MISSING_AFTER_WRITE".into(),
        message: format!("{entity}/{id} is missing after its insert"),
    })?;
    let event = ChangeRecord::Insert { row }.into_event(entity, &id);
    Ok((id, event))
}

/// Send committed events to live subscribers.
pub fn broadcast_events(notifier: &dyn crate::ChangeNotifier, events: &[ChangeEvent]) {
    for event in events {
        notifier.notify(event);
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
                "insert" => TransactOp::Insert {
                    entity,
                    data: data()?,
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

/// Run a `transact` batch (`[{op, entity, id?, data?}]`) in one
/// transaction with its change-log events. Every op is checked before
/// the transaction opens. Returns one result per op (`{op, id}`, with
/// `updated` or `deleted` saying whether a row changed) and the numbered
/// events; the caller broadcasts them and runs any `after_*` hooks.
///
/// Each event carries the full row as stored. An Update has the row
/// before it as `prev_data`, so a subscriber whose read rule stops
/// matching gets a Delete; an update that leaves the row as it was logs
/// nothing ([`crate::update_is_noop`]). A Delete carries the deleted row,
/// which row-scoped read rules need to decide delivery. No policy or
/// plugin hook runs here.
pub fn transact_logged(
    store: &dyn DataStore,
    change_log: &ChangeLog,
    ops: &[serde_json::Value],
) -> Result<(Vec<serde_json::Value>, Vec<ChangeEvent>), TransactError> {
    let ops = parse_transact_ops(ops).map_err(TransactError::Invalid)?;
    write_logged(store, change_log, |tx| {
        let mut results = Vec::with_capacity(ops.len());
        let mut events = Vec::new();
        for op in &ops {
            let fail = |mut results: Vec<serde_json::Value>, kind: &str, e: DataError| {
                results.push(serde_json::json!({"op": kind, "error": e.message}));
                TransactError::Failed(results)
            };
            match *op {
                TransactOp::Insert { entity, data } => {
                    let id = match tx.insert(entity, data) {
                        Ok(id) => id,
                        Err(e) => return Err(fail(results, "insert", e)),
                    };
                    let row = tx.get_by_id(entity, &id)?.ok_or_else(|| DataError {
                        code: "ROW_MISSING_AFTER_WRITE".into(),
                        message: format!("{entity}/{id} is missing after its insert"),
                    })?;
                    events.push(ChangeRecord::Insert { row }.into_event(entity, &id));
                    results.push(serde_json::json!({"op": "insert", "id": id}));
                }
                TransactOp::Update { entity, id, data } => {
                    let prev = tx.get_by_id(entity, id)?;
                    let updated = match tx.update(entity, id, data) {
                        Ok(updated) => updated,
                        Err(e) => return Err(fail(results, "update", e)),
                    };
                    if updated {
                        let row = tx.get_by_id(entity, id)?.ok_or_else(|| DataError {
                            code: "ROW_MISSING_AFTER_WRITE".into(),
                            message: format!("{entity}/{id} is missing after its update"),
                        })?;
                        if !crate::update_is_noop(tx.manifest(), entity, prev.as_ref(), &row) {
                            events.push(ChangeRecord::Update { row, prev }.into_event(entity, id));
                        }
                    }
                    results.push(serde_json::json!({"op": "update", "id": id, "updated": updated}));
                }
                TransactOp::Delete { entity, id } => {
                    let snapshot = tx.get_by_id(entity, id)?;
                    let deleted = match tx.delete(entity, id) {
                        Ok(deleted) => deleted,
                        Err(e) => return Err(fail(results, "delete", e)),
                    };
                    if deleted {
                        events.push(ChangeRecord::Delete { snapshot }.into_event(entity, id));
                    }
                    results.push(serde_json::json!({"op": "delete", "id": id, "deleted": deleted}));
                }
            }
        }
        Ok((results, events))
    })
}

/// Answers policy `exists(...)` from a store: true when a row of `entity`
/// matches every condition. Fails closed: a condition whose value is null
/// (almost always a policy that names a field the request does not have)
/// and any store error answer false.
pub struct StoreResolver<'a>(pub &'a dyn DataStore);

impl pylon_policy::PolicyDataResolver for StoreResolver<'_> {
    fn entity_exists(&self, entity: &str, conditions: &[(Vec<String>, serde_json::Value)]) -> bool {
        let mut filter = serde_json::Map::with_capacity(conditions.len() + 1);
        for (path, value) in conditions {
            if value.is_null() {
                return false;
            }
            filter.insert(path.join("."), value.clone());
        }
        filter.insert("$limit".to_string(), serde_json::json!(1));
        self.0
            .exists_matching(entity, &serde_json::Value::Object(filter))
            .unwrap_or(false)
    }
}
