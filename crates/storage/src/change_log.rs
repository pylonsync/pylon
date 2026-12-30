//! Change-log rows written inside the transaction that made the change.
//!
//! A one-row head table holds the last sequence number used. A write
//! transaction adds its change events as its last statements: it moves the
//! head forward by the number of events and inserts one log row per event.
//! The commit makes the data, the head and the log rows visible together.
//!
//! - A rollback undoes the head update, so the numbers have no holes.
//! - On Postgres the head row stays locked until COMMIT. A later
//!   transaction cannot take numbers until the earlier one is visible, so
//!   numbers become visible in order. On SQLite one connection does all
//!   writes, which gives the same order.
//!
//! The head starts at the highest number the old allocator assigned (see
//! [`Head::gap_floor`]). Readers allow holes at or below that number.
//!
//! A server of an older version can run on the database after the head
//! exists, for example after a deploy with an older version pinned. It
//! numbers events with the old allocator and does not move the head. The
//! next bootstrap moves the head above those numbers and keeps the gap
//! floor. The holes that server left are then above the floor, so a client
//! with a cursor before one of them resyncs.
//!
//! A one-row state table holds what the servers of one app share about the
//! log besides its numbers: the key that seals page cursors, and on Postgres
//! how many redactions ran (see [`LogRedaction`]).

use pylon_http::DataError;
use pylon_sync::{ChangeEvent, LogRedaction};

/// The head row after bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The last sequence number used.
    pub seq: u64,
    /// The highest number assigned before numbering moved into the write
    /// transaction. The old allocator skipped numbers and its background
    /// writer could drop events, so numbers at or below it may have holes.
    /// It never moves up: retention can prune events above it, and a raised
    /// floor would make those look like holes.
    pub gap_floor: u64,
}

/// Events to redact in one transaction.
pub const REDACT_BATCH: usize = 500;

/// A key as the state table stores it.
fn new_cursor_key() -> String {
    use rand::RngCore;
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key.iter().map(|b| format!("{b:02x}")).collect()
}

/// Read a key the state table stores.
pub fn parse_cursor_key(stored: &str) -> Result<[u8; 32], DataError> {
    let mut key = [0u8; 32];
    let valid = stored.len() == 64 && stored.is_ascii();
    for (i, byte) in key.iter_mut().enumerate().filter(|_| valid) {
        *byte = u8::from_str_radix(&stored[i * 2..i * 2 + 2], 16)
            .map_err(|e| data_error("CURSOR_KEY_INVALID", e.to_string()))?;
    }
    if valid {
        Ok(key)
    } else {
        Err(data_error(
            "CURSOR_KEY_INVALID",
            "the stored cursor key is not 32 bytes of hex".into(),
        ))
    }
}

fn data_error(code: &str, message: String) -> DataError {
    DataError {
        code: code.into(),
        message,
    }
}

/// Create `_pylon_change_log` and its head table if they are missing. A
/// new head starts at `legacy_high` or the highest logged number, whichever
/// is larger, and that number becomes the gap floor. A head below that
/// number moves up to it and keeps its gap floor.
pub fn sqlite_bootstrap(conn: &rusqlite::Connection, legacy_high: u64) -> Result<Head, DataError> {
    let err = |e: rusqlite::Error| data_error("SQLITE_CHANGE_LOG_BOOTSTRAP_FAILED", e.to_string());
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _pylon_change_log (\
         seq INTEGER PRIMARY KEY,\
         entity TEXT NOT NULL,\
         row_id TEXT NOT NULL,\
         kind TEXT NOT NULL,\
         data BLOB,\
         prev_data BLOB,\
         timestamp TEXT NOT NULL);\
         CREATE INDEX IF NOT EXISTS _pylon_change_log_entity_seq \
         ON _pylon_change_log(entity, seq);\
         CREATE TABLE IF NOT EXISTS _pylon_change_head (\
         id INTEGER PRIMARY KEY CHECK (id = 1),\
         seq INTEGER NOT NULL,\
         gap_floor INTEGER NOT NULL);\
         CREATE TABLE IF NOT EXISTS _pylon_change_state (\
         id INTEGER PRIMARY KEY CHECK (id = 1),\
         cursor_key TEXT NOT NULL);",
    )
    .map_err(err)?;
    conn.execute(
        "INSERT INTO _pylon_change_state (id, cursor_key) VALUES (1, ?1) \
         ON CONFLICT (id) DO NOTHING",
        [new_cursor_key()],
    )
    .map_err(err)?;
    conn.execute(
        "INSERT INTO _pylon_change_head (id, seq, gap_floor) \
         SELECT 1, m, m FROM (SELECT MAX(?1, COALESCE((SELECT MAX(seq) FROM _pylon_change_log), 0)) AS m) \
         WHERE true \
         ON CONFLICT (id) DO UPDATE SET seq = excluded.seq \
         WHERE excluded.seq > _pylon_change_head.seq",
        [legacy_high as i64],
    )
    .map_err(err)?;
    sqlite_head(conn)
}

/// Read the SQLite head row.
pub fn sqlite_head(conn: &rusqlite::Connection) -> Result<Head, DataError> {
    conn.query_row(
        "SELECT seq, gap_floor FROM _pylon_change_head WHERE id = 1",
        [],
        |row| {
            Ok(Head {
                seq: row.get::<_, i64>(0)? as u64,
                gap_floor: row.get::<_, i64>(1)? as u64,
            })
        },
    )
    .map_err(|e| data_error("SQLITE_CHANGE_HEAD_READ_FAILED", e.to_string()))
}

/// The key that seals page cursors.
pub fn sqlite_cursor_key(conn: &rusqlite::Connection) -> Result<[u8; 32], DataError> {
    let stored: String = conn
        .query_row(
            "SELECT cursor_key FROM _pylon_change_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|e| data_error("SQLITE_CURSOR_KEY_READ_FAILED", e.to_string()))?;
    parse_cursor_key(&stored)
}

/// The numbers of the events in `redaction` that still hold a row, oldest
/// first. Reads the whole log.
pub fn sqlite_redactable(
    conn: &rusqlite::Connection,
    redaction: &LogRedaction<'_>,
) -> Result<Vec<i64>, DataError> {
    let err = |e: rusqlite::Error| data_error("SQLITE_CHANGE_LOG_REDACT_FAILED", e.to_string());
    // The byte search skips the JSON parse of a row without the id.
    let names_user = |column: &str| {
        let fields: Vec<String> = redaction
            .fields
            .iter()
            .map(|field| format!("json_extract(CAST({column} AS TEXT), '$.\"{field}\"') = ?1"))
            .collect();
        format!(
            "({column} IS NOT NULL AND instr({column}, ?2) > 0 AND \
             CASE WHEN json_valid(CAST({column} AS TEXT)) THEN ({}) ELSE 1 END)",
            fields.join(" OR ")
        )
    };
    let (data, prev) = (names_user("data"), names_user("prev_data"));
    let sql = format!(
        "SELECT seq FROM _pylon_change_log \
         WHERE (data IS NOT NULL OR prev_data IS NOT NULL) AND (\
         (entity = ?3 AND row_id = ?1) OR {data} OR {prev} \
         OR (entity, row_id) IN \
         (SELECT entity, row_id FROM _pylon_change_log WHERE kind = 'delete' AND {data})) \
         ORDER BY seq"
    );
    let escaped = serde_json::Value::from(redaction.user_id).to_string();
    let needle = escaped.as_bytes()[1..escaped.len() - 1].to_vec();
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let seqs = stmt
        .query_map(
            rusqlite::params![redaction.user_id, needle, redaction.user_entity],
            |row| row.get(0),
        )
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    Ok(seqs)
}

/// Remove the rows from the logged events `seqs`, and keep the events: a
/// client that is behind still learns that each row changed. Pass at most
/// [`REDACT_BATCH`] numbers, so writers wait only for a short time.
pub fn sqlite_redact(conn: &rusqlite::Connection, seqs: &[i64]) -> Result<u64, DataError> {
    let list = serde_json::Value::from(seqs).to_string();
    conn.execute(
        "UPDATE _pylon_change_log SET data = NULL, prev_data = NULL \
         WHERE seq IN (SELECT value FROM json_each(?1))",
        [list],
    )
    .map(|redacted| redacted as u64)
    .map_err(|e| data_error("SQLITE_CHANGE_LOG_REDACT_FAILED", e.to_string()))
}

/// [`pg_write_error`] on SQLite.
fn sqlite_write_error(code: &'static str, e: rusqlite::Error) -> DataError {
    data_error(crate::sqlite::sqlite_write_code(&e, code), e.to_string())
}

/// Number `events` in order from `_pylon_change_head`, without keeping
/// them in `_pylon_change_log`. For a database that nothing reads the log
/// back from (an in-memory one: it restarts empty). Call inside an open
/// write transaction, before COMMIT.
///
/// Numbers start above both the head and the highest logged number, as in
/// [`pg_append`].
pub fn sqlite_number(
    conn: &rusqlite::Connection,
    events: &mut [ChangeEvent],
) -> Result<(), DataError> {
    if events.is_empty() {
        return Ok(());
    }
    let last: i64 = conn
        .query_row(
            "UPDATE _pylon_change_head SET seq = MAX(seq, \
             COALESCE((SELECT MAX(seq) FROM _pylon_change_log), 0)) + ?1 \
             WHERE id = 1 RETURNING seq",
            [events.len() as i64],
            |row| row.get(0),
        )
        .map_err(|e| sqlite_write_error("SQLITE_CHANGE_HEAD_UPDATE_FAILED", e))?;
    let first = last as u64 - events.len() as u64 + 1;
    for (event, seq) in events.iter_mut().zip(first..) {
        event.seq = seq;
    }
    Ok(())
}

/// Number `events` in order and insert them into `_pylon_change_log`. Call
/// inside an open write transaction, after the data writes and before
/// COMMIT. Writes nothing for an empty slice.
pub fn sqlite_append(
    conn: &rusqlite::Connection,
    events: &mut [ChangeEvent],
) -> Result<(), DataError> {
    if events.is_empty() {
        return Ok(());
    }
    sqlite_number(conn, events)?;
    let mut stmt = conn
        .prepare_cached(
            "INSERT INTO _pylon_change_log \
             (seq, entity, row_id, kind, data, prev_data, timestamp) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(|e| sqlite_write_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e))?;
    let encode = |v: &Option<serde_json::Value>| {
        v.as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| data_error("SQLITE_CHANGE_LOG_ENCODE_FAILED", e.to_string()))
    };
    for event in events.iter() {
        stmt.execute(rusqlite::params![
            event.seq as i64,
            event.entity,
            event.row_id,
            event.kind.as_str(),
            encode(&event.data)?,
            encode(&event.prev_data)?,
            event.timestamp,
        ])
        .map_err(|e| sqlite_write_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e))?;
    }
    Ok(())
}

/// Whether [`pg_bootstrap`] may move a database off the old allocator.
#[cfg(feature = "postgres-live")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgLegacy {
    /// Fail with [`CHANGE_LOG_CUTOVER_REQUIRED`]: a server of an older
    /// version may still be numbering events with `pylon_change_seq`.
    Refuse,
    /// Start the head above the old allocator. Only for `pylon migrate
    /// change-log`, run after every older server has stopped.
    Cut,
}

/// The error code of a server that starts on a Postgres database still
/// numbered by the old `pylon_change_seq` sequence.
pub const CHANGE_LOG_CUTOVER_REQUIRED: &str = "CHANGE_LOG_CUTOVER_REQUIRED";

/// Serializes head creation across servers and the cutover command.
#[cfg(feature = "postgres-live")]
const PG_HEAD_LOCK_KEY: i64 = 7_079_108_111_110_002;

#[cfg(feature = "postgres-live")]
fn pg_error_detail(e: &postgres::Error) -> String {
    use std::error::Error;
    let mut detail = format!("{e}");
    let mut src: Option<&dyn Error> = e.source();
    while let Some(s) = src {
        detail.push_str(": ");
        detail.push_str(&format!("{s}"));
        src = s.source();
    }
    detail
}

/// The error of a failed write to the log: the code of a temporary failure
/// when the write can pass if tried again, else `code`.
#[cfg(feature = "postgres-live")]
fn pg_write_error(code: &str, e: postgres::Error) -> DataError {
    let e = crate::pg_tx_store::pg_err_to_data(e);
    if e.code == "PG_TX_QUERY_FAILED" {
        return e;
    }
    data_error(code, e.message)
}

/// Move an existing head above the numbers an older server used: those in
/// the log, and those it took from the old sequence. Fails when the log is
/// ahead of the head and the role cannot read the sequence: the older server
/// may have sent clients numbers that the log does not show. An unreadable
/// sequence alone is allowed, because a role that never ran an older server
/// has no need for access to it.
#[cfg(feature = "postgres-live")]
fn pg_raise_head(tx: &mut postgres::Transaction<'_>, has_sequence: bool) -> Result<(), DataError> {
    let err = |e: postgres::Error| data_error("PG_CHANGE_HEAD_UPDATE_FAILED", pg_error_detail(&e));
    let sequence_readable = has_sequence
        && tx
            .query_one(
                "SELECT has_sequence_privilege('pylon_change_seq', 'USAGE, SELECT')",
                &[],
            )
            .map_err(err)?
            .get(0);
    let legacy_high: i64 = if sequence_readable {
        tx.query_one(
            "SELECT COALESCE(pg_sequence_last_value('pylon_change_seq'::regclass), 0)",
            &[],
        )
        .map_err(err)?
        .get(0)
    } else {
        0
    };
    // One statement reads the head and the log from one snapshot, and a
    // writer commits both together, so a server that is writing now does
    // not make the log look ahead of the head.
    let raised = tx
        .execute(
            "UPDATE pylon_change_head h SET seq = used.m \
             FROM (SELECT GREATEST($1::bigint, \
             COALESCE((SELECT MAX(seq) FROM pylon_change_log), 0)) AS m) used \
             WHERE h.id = 1 AND used.m > h.seq",
            &[&legacy_high],
        )
        .map_err(err)?;
    if raised > 0 && has_sequence && !sequence_readable {
        return Err(data_error(
            "CHANGE_LOG_SEQUENCE_UNREADABLE",
            "an older Pylon version wrote to this database after the upgrade, and the \
             database role cannot read the last number it used. Run \
             `GRANT SELECT ON SEQUENCE pylon_change_seq` for the role, then start again"
                .into(),
        ));
    }
    Ok(())
}

/// Create `pylon_change_log` and its head table if they are missing, in one
/// transaction. A database with a head keeps it, unless an older server used
/// higher numbers: then the head moves up to them and keeps its gap floor.
/// A new database starts at the highest logged number (0 when empty).
///
/// A database without a head that still has the old `pylon_change_seq`
/// sequence gets a head only with [`PgLegacy::Cut`]: servers of an older
/// version number events from that sequence and write them after commit, so
/// a head started while one of them runs hands out numbers it also uses.
#[cfg(feature = "postgres-live")]
pub fn pg_bootstrap(client: &mut postgres::Client, legacy: PgLegacy) -> Result<Head, DataError> {
    let err =
        |e: postgres::Error| data_error("PG_CHANGE_LOG_BOOTSTRAP_FAILED", pg_error_detail(&e));
    let mut tx = client.transaction().map_err(err)?;
    // Before the DDL: concurrent CREATE TABLE IF NOT EXISTS can fail on a
    // duplicate catalog key.
    tx.execute("SELECT pg_advisory_xact_lock($1)", &[&PG_HEAD_LOCK_KEY])
        .map_err(err)?;
    tx.batch_execute(
        "CREATE TABLE IF NOT EXISTS pylon_change_log (\
         seq BIGINT PRIMARY KEY,\
         entity TEXT NOT NULL,\
         row_id TEXT NOT NULL,\
         kind TEXT NOT NULL,\
         data JSONB,\
         prev_data JSONB,\
         ts TEXT NOT NULL);\
         CREATE TABLE IF NOT EXISTS pylon_change_head (\
         id SMALLINT PRIMARY KEY CHECK (id = 1),\
         seq BIGINT NOT NULL,\
         gap_floor BIGINT NOT NULL);\
         CREATE TABLE IF NOT EXISTS pylon_change_state (\
         id SMALLINT PRIMARY KEY CHECK (id = 1),\
         cursor_key TEXT NOT NULL,\
         redactions BIGINT NOT NULL DEFAULT 0);",
    )
    .map_err(err)?;
    tx.execute(
        "INSERT INTO pylon_change_state (id, cursor_key) VALUES (1, $1) \
         ON CONFLICT (id) DO NOTHING",
        &[&new_cursor_key()],
    )
    .map_err(err)?;
    // Last: this locks the log against inserts even when the index exists.
    // Writers lock the head before the log, so the head comes first here too.
    let create_index = "CREATE INDEX IF NOT EXISTS pylon_change_log_entity_seq \
                        ON pylon_change_log(entity, seq)";
    let head = |row: postgres::Row| Head {
        seq: row.get::<_, i64>(0) as u64,
        gap_floor: row.get::<_, i64>(1) as u64,
    };
    let has_head = tx
        .query_opt("SELECT 1 FROM pylon_change_head WHERE id = 1", &[])
        .map_err(|e| data_error("PG_CHANGE_HEAD_READ_FAILED", pg_error_detail(&e)))?
        .is_some();
    // Postgres resolves a relation when it plans a statement, so the
    // sequence is read in a second statement only when it exists.
    let has_sequence: bool = tx
        .query_one("SELECT to_regclass('pylon_change_seq') IS NOT NULL", &[])
        .map_err(err)?
        .get(0);
    if has_sequence && !has_head && legacy == PgLegacy::Refuse {
        return Err(data_error(
            CHANGE_LOG_CUTOVER_REQUIRED,
            "this database numbers changes with the pylon_change_seq sequence of an \
             older Pylon version. Stop every server that uses the database, run \
             `pylon migrate change-log` with DATABASE_URL set, then start this version"
                .into(),
        ));
    }
    if has_head {
        pg_raise_head(&mut tx, has_sequence)?;
        let row = tx
            .query_one(
                "SELECT seq, gap_floor FROM pylon_change_head WHERE id = 1",
                &[],
            )
            .map_err(|e| data_error("PG_CHANGE_HEAD_READ_FAILED", pg_error_detail(&e)))?;
        tx.batch_execute(create_index).map_err(err)?;
        // Commit: the DDL above may have recreated a missing log table.
        tx.commit().map_err(err)?;
        return Ok(head(row));
    }
    let legacy_high: i64 = if has_sequence {
        tx.query_one(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM pylon_change_seq",
            &[],
        )
        .map_err(err)?
        .get(0)
    } else {
        0
    };
    let row = tx
        .query_one(
            "INSERT INTO pylon_change_head (id, seq, gap_floor) \
             SELECT 1, m, m FROM (SELECT GREATEST($1::bigint, \
             COALESCE((SELECT MAX(seq) FROM pylon_change_log), 0)) AS m) s \
             RETURNING seq, gap_floor",
            &[&legacy_high.max(0)],
        )
        .map_err(err)?;
    let started = head(row);
    tx.batch_execute(create_index).map_err(err)?;
    tx.commit().map_err(err)?;
    Ok(started)
}

/// The key that seals page cursors.
#[cfg(feature = "postgres-live")]
pub fn pg_cursor_key(client: &mut impl postgres::GenericClient) -> Result<[u8; 32], DataError> {
    let stored: String = client
        .query_one(
            "SELECT cursor_key FROM pylon_change_state WHERE id = 1",
            &[],
        )
        .map_err(|e| data_error("PG_CURSOR_KEY_READ_FAILED", pg_error_detail(&e)))?
        .get(0);
    parse_cursor_key(&stored)
}

/// [`sqlite_redactable`] on Postgres.
#[cfg(feature = "postgres-live")]
pub fn pg_redactable(
    client: &mut impl postgres::GenericClient,
    redaction: &LogRedaction<'_>,
) -> Result<Vec<i64>, DataError> {
    let names_user = |column: &str| {
        let fields: Vec<String> = redaction
            .fields
            .iter()
            .map(|field| format!("{column}->>'{field}' = $1"))
            .collect();
        format!("({})", fields.join(" OR "))
    };
    let (data, prev) = (names_user("data"), names_user("prev_data"));
    let sql = format!(
        "SELECT seq FROM pylon_change_log \
         WHERE (data IS NOT NULL OR prev_data IS NOT NULL) AND (\
         (entity = $2 AND row_id = $1) OR {data} OR {prev} \
         OR (entity, row_id) IN \
         (SELECT entity, row_id FROM pylon_change_log WHERE kind = 'delete' AND {data})) \
         ORDER BY seq"
    );
    let rows = client
        .query(&sql, &[&redaction.user_id, &redaction.user_entity])
        .map_err(|e| data_error("PG_CHANGE_LOG_REDACT_FAILED", pg_error_detail(&e)))?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// [`sqlite_redact`] on Postgres. Each batch also raises the redaction count,
/// which tells the other servers to drop the events they hold in memory.
#[cfg(feature = "postgres-live")]
pub fn pg_redact(client: &mut postgres::Client, seqs: &[i64]) -> Result<u64, DataError> {
    let err = |e: postgres::Error| data_error("PG_CHANGE_LOG_REDACT_FAILED", pg_error_detail(&e));
    let mut redacted = 0;
    for batch in seqs.chunks(REDACT_BATCH) {
        let mut tx = client.transaction().map_err(err)?;
        tx.execute(
            "UPDATE pylon_change_state SET redactions = redactions + 1 WHERE id = 1",
            &[],
        )
        .map_err(err)?;
        // Locks the rows in the order the prune deletes them.
        redacted += tx
            .execute(
                "UPDATE pylon_change_log SET data = NULL, prev_data = NULL WHERE seq IN \
                 (SELECT seq FROM pylon_change_log WHERE seq = ANY($1) ORDER BY seq FOR UPDATE)",
                &[&batch],
            )
            .map_err(err)?;
        tx.commit().map_err(err)?;
    }
    Ok(redacted)
}

/// Number `events` in order and insert them into `pylon_change_log` in one
/// statement. Call as the last statements of an open transaction: the head
/// row stays locked until COMMIT. Writes nothing for an empty slice.
///
/// Numbers start above both the head and the highest logged number, so a
/// row that some other writer logged above the head (a server of an older
/// version started after the cutover) fails one transaction, not every
/// later one.
#[cfg(feature = "postgres-live")]
pub fn pg_append(
    tx: &mut crate::pg_exec::CachedTransaction<'_>,
    events: &mut [ChangeEvent],
) -> Result<(), DataError> {
    if events.is_empty() {
        return Ok(());
    }
    let n = events.len() as i64;
    let last: i64 = tx
        .query_one(
            "UPDATE pylon_change_head SET seq = GREATEST(seq, \
             COALESCE((SELECT MAX(seq) FROM pylon_change_log), 0)) + $1 \
             WHERE id = 1 RETURNING seq",
            &[&n],
        )
        .map_err(|e| pg_write_error("PG_CHANGE_HEAD_UPDATE_FAILED", e))?
        .get(0);
    let seqs: Vec<i64> = (last - n + 1..=last).collect();
    for (event, seq) in events.iter_mut().zip(&seqs) {
        event.seq = *seq as u64;
    }
    let entities: Vec<&str> = events.iter().map(|e| e.entity.as_str()).collect();
    let row_ids: Vec<&str> = events.iter().map(|e| e.row_id.as_str()).collect();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let data: Vec<Option<&serde_json::Value>> = events.iter().map(|e| e.data.as_ref()).collect();
    let prev: Vec<Option<&serde_json::Value>> =
        events.iter().map(|e| e.prev_data.as_ref()).collect();
    let timestamps: Vec<&str> = events.iter().map(|e| e.timestamp.as_str()).collect();
    tx.execute(
        "INSERT INTO pylon_change_log (seq, entity, row_id, kind, data, prev_data, ts) \
         SELECT * FROM UNNEST($1::bigint[], $2::text[], $3::text[], $4::text[], $5::jsonb[], $6::jsonb[], $7::text[])",
        &[&seqs, &entities, &row_ids, &kinds, &data, &prev, &timestamps],
    )
    .map_err(|e| pg_write_error("PG_CHANGE_LOG_INSERT_FAILED", e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_sync::ChangeKind;

    fn event(row_id: &str) -> ChangeEvent {
        ChangeEvent {
            seq: 0,
            entity: "Todo".into(),
            row_id: row_id.into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": row_id })),
            prev_data: None,
            timestamp: "1Z".into(),
        }
    }

    #[test]
    fn a_write_to_a_locked_log_is_a_temporary_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.db");
        let writer = rusqlite::Connection::open(&path).unwrap();
        sqlite_bootstrap(&writer, 0).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        let err = sqlite_append(&other, &mut [event("a")]).unwrap_err();
        assert_eq!(err.code, "SQLITE_BUSY", "{err:?}");
        writer
            .execute_batch("ROLLBACK; DROP TABLE _pylon_change_log")
            .unwrap();
        let err = sqlite_append(&other, &mut [event("a")]).unwrap_err();
        assert_eq!(err.code, "SQLITE_CHANGE_HEAD_UPDATE_FAILED", "{err:?}");
    }

    fn logged(conn: &rusqlite::Connection) -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare("SELECT seq, row_id FROM _pylon_change_log ORDER BY seq")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn sqlite_cursor_key_stays_the_same() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 0).unwrap();
        let key = sqlite_cursor_key(&conn).unwrap();
        assert_ne!(key, [0; 32]);
        sqlite_bootstrap(&conn, 0).unwrap();
        assert_eq!(sqlite_cursor_key(&conn).unwrap(), key);
        assert!(parse_cursor_key("00").is_err());
        assert!(parse_cursor_key(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn sqlite_redaction_keeps_the_events_and_other_rows() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 0).unwrap();
        let user = "u\"1";
        let log = |entity: &str, row_id: &str, kind, data, prev_data| ChangeEvent {
            entity: entity.into(),
            kind,
            data: Some(data),
            prev_data,
            ..event(row_id)
        };
        use serde_json::json;
        let mut events = [
            log("User", user, ChangeKind::Insert, json!({"id": user}), None),
            // Another owner had this row before the user, who had it when it
            // was deleted.
            log(
                "Note",
                "n1",
                ChangeKind::Insert,
                json!({"userId": "bob"}),
                None,
            ),
            log(
                "Note",
                "n1",
                ChangeKind::Delete,
                json!({"userId": user}),
                None,
            ),
            // The user gave this row away.
            log(
                "Note",
                "n2",
                ChangeKind::Update,
                json!({"userId": "bob"}),
                Some(json!({"userId": user})),
            ),
            // Only mentions the user.
            log(
                "Note",
                "n3",
                ChangeKind::Insert,
                json!({"title": user}),
                None,
            ),
        ];
        sqlite_append(&conn, &mut events).unwrap();
        let redaction = LogRedaction {
            user_entity: "User",
            user_id: user,
            fields: &["userId", "ownerId"],
        };
        let found = sqlite_redactable(&conn, &redaction).unwrap();
        assert_eq!(found, vec![1, 2, 3, 4]);
        assert_eq!(sqlite_redact(&conn, &found).unwrap(), 4);
        assert!(sqlite_redactable(&conn, &redaction).unwrap().is_empty());
        assert_eq!(logged(&conn).len(), 5);
        let kept: i64 = conn
            .query_row(
                "SELECT seq FROM _pylon_change_log \
                 WHERE data IS NOT NULL OR prev_data IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, 5);
    }

    #[test]
    fn sqlite_head_starts_at_the_highest_old_number() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 0).unwrap();
        conn.execute_batch(
            "DELETE FROM _pylon_change_head;\
             INSERT INTO _pylon_change_log VALUES (40, 'Todo', 'a', 'insert', NULL, NULL, '1Z')",
        )
        .unwrap();
        let head = sqlite_bootstrap(&conn, 25).unwrap();
        assert_eq!(
            head,
            Head {
                seq: 40,
                gap_floor: 40
            }
        );
        // A second boot keeps the existing head and its floor.
        conn.execute("UPDATE _pylon_change_head SET seq = 45", [])
            .unwrap();
        assert_eq!(
            sqlite_bootstrap(&conn, 25).unwrap(),
            Head {
                seq: 45,
                gap_floor: 40
            }
        );
    }

    #[test]
    fn sqlite_head_moves_above_numbers_an_older_server_used() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 1000).unwrap();
        sqlite_append(&conn, &mut [event("a")]).unwrap();
        // An older server ran here: it logged up to 1500, reserved numbers
        // up to 2000 and left the head at 1001.
        conn.execute_batch(
            "INSERT INTO _pylon_change_log VALUES (1002, 'Todo', 'b', 'insert', NULL, NULL, '1Z');\
             INSERT INTO _pylon_change_log VALUES (1500, 'Todo', 'c', 'insert', NULL, NULL, '1Z')",
        )
        .unwrap();
        // It may have sent clients a number it did not log.
        assert_eq!(
            sqlite_bootstrap(&conn, 2000).unwrap(),
            Head {
                seq: 2000,
                gap_floor: 1000
            }
        );
        let mut next = [event("d")];
        sqlite_append(&conn, &mut next).unwrap();
        assert_eq!(next[0].seq, 2001);
    }

    #[test]
    fn sqlite_append_skips_numbers_logged_above_the_head() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 10).unwrap();
        conn.execute(
            "INSERT INTO _pylon_change_log VALUES (14, 'Todo', 'a', 'insert', NULL, NULL, '1Z')",
            [],
        )
        .unwrap();
        let mut next = [event("b"), event("c")];
        sqlite_append(&conn, &mut next).unwrap();
        assert_eq!([next[0].seq, next[1].seq], [15, 16]);
    }

    #[test]
    fn sqlite_append_numbers_events_in_order() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 7).unwrap();
        let mut first = [event("a"), event("b")];
        sqlite_append(&conn, &mut first).unwrap();
        let mut second = [event("c")];
        sqlite_append(&conn, &mut second).unwrap();
        sqlite_append(&conn, &mut []).unwrap();
        assert_eq!([first[0].seq, first[1].seq, second[0].seq], [8, 9, 10]);
        assert_eq!(
            logged(&conn),
            vec![(8, "a".into()), (9, "b".into()), (10, "c".into())]
        );
        assert_eq!(sqlite_head(&conn).unwrap().seq, 10);
    }

    #[test]
    fn sqlite_rollback_leaves_no_number_used() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        sqlite_bootstrap(&conn, 0).unwrap();
        {
            let tx = conn.transaction().unwrap();
            sqlite_append(&tx, &mut [event("a")]).unwrap();
            // Dropped without commit.
        }
        let mut after = [event("b")];
        sqlite_append(&conn, &mut after).unwrap();
        assert_eq!(after[0].seq, 1);
        assert_eq!(logged(&conn), vec![(1, "b".into())]);
    }
}
