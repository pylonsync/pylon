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

use pylon_http::DataError;
use pylon_sync::ChangeEvent;

/// The head row after bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The last sequence number used.
    pub seq: u64,
    /// The highest number assigned before numbering moved into the write
    /// transaction. The old allocator skipped numbers and its background
    /// writer could drop events, so numbers at or below it may have holes.
    pub gap_floor: u64,
}

fn data_error(code: &str, message: String) -> DataError {
    DataError {
        code: code.into(),
        message,
    }
}

/// Create `_pylon_change_log` and its head table if they are missing. A
/// new head starts at `legacy_high` or the highest logged number, whichever
/// is larger, and that number becomes the gap floor.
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
         gap_floor INTEGER NOT NULL);",
    )
    .map_err(err)?;
    conn.execute(
        "INSERT OR IGNORE INTO _pylon_change_head (id, seq, gap_floor) \
         SELECT 1, m, m FROM (SELECT MAX(?1, COALESCE((SELECT MAX(seq) FROM _pylon_change_log), 0)) AS m)",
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

/// Number `events` in order from `_pylon_change_head`, without keeping
/// them in `_pylon_change_log`. For a database that nothing reads the log
/// back from (an in-memory one: it restarts empty). Call inside an open
/// write transaction, before COMMIT.
pub fn sqlite_number(
    conn: &rusqlite::Connection,
    events: &mut [ChangeEvent],
) -> Result<(), DataError> {
    if events.is_empty() {
        return Ok(());
    }
    let last: i64 = conn
        .query_row(
            "UPDATE _pylon_change_head SET seq = seq + ?1 WHERE id = 1 RETURNING seq",
            [events.len() as i64],
            |row| row.get(0),
        )
        .map_err(|e| data_error("SQLITE_CHANGE_HEAD_UPDATE_FAILED", e.to_string()))?;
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
        .map_err(|e| data_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e.to_string()))?;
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
        .map_err(|e| data_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e.to_string()))?;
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

/// Create `pylon_change_log` and its head table if they are missing, in
/// one transaction. A database with a head keeps it. A new database starts
/// at the highest logged number (0 when empty). A database that still has
/// the old `pylon_change_seq` sequence gets a head only with
/// [`PgLegacy::Cut`]: servers of an older version number events from that
/// sequence and write them after commit, so a head started while one of
/// them runs hands out numbers it also uses.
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
         CREATE INDEX IF NOT EXISTS pylon_change_log_entity_seq \
         ON pylon_change_log(entity, seq);\
         CREATE TABLE IF NOT EXISTS pylon_change_head (\
         id SMALLINT PRIMARY KEY CHECK (id = 1),\
         seq BIGINT NOT NULL,\
         gap_floor BIGINT NOT NULL);",
    )
    .map_err(err)?;
    let head = |row: postgres::Row| Head {
        seq: row.get::<_, i64>(0) as u64,
        gap_floor: row.get::<_, i64>(1) as u64,
    };
    if let Some(row) = tx
        .query_opt(
            "SELECT seq, gap_floor FROM pylon_change_head WHERE id = 1",
            &[],
        )
        .map_err(|e| data_error("PG_CHANGE_HEAD_READ_FAILED", pg_error_detail(&e)))?
    {
        // Commit: the DDL above may have recreated a missing log table.
        tx.commit().map_err(err)?;
        return Ok(head(row));
    }
    // Postgres resolves a relation when it plans a statement, so the
    // sequence is read in a second statement only when it exists.
    let has_sequence: bool = tx
        .query_one("SELECT to_regclass('pylon_change_seq') IS NOT NULL", &[])
        .map_err(err)?
        .get(0);
    let legacy_high: i64 = if has_sequence {
        if legacy == PgLegacy::Refuse {
            return Err(data_error(
                CHANGE_LOG_CUTOVER_REQUIRED,
                "this database numbers changes with the pylon_change_seq sequence of an \
                 older Pylon version. Stop every server that uses the database, run \
                 `pylon migrate change-log` with DATABASE_URL set, then start this version"
                    .into(),
            ));
        }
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
    tx.commit().map_err(err)?;
    Ok(started)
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
        .map_err(|e| data_error("PG_CHANGE_HEAD_UPDATE_FAILED", pg_error_detail(&e)))?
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
    .map_err(|e| data_error("PG_CHANGE_LOG_INSERT_FAILED", pg_error_detail(&e)))?;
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
        // A second boot keeps the existing head.
        conn.execute("UPDATE _pylon_change_head SET seq = 45", [])
            .unwrap();
        assert_eq!(sqlite_bootstrap(&conn, 99).unwrap().seq, 45);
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
