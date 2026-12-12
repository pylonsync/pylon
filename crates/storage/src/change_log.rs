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

/// SQLite head table. One row, `id = 1`.
pub const SQLITE_HEAD_TABLE: &str = "_pylon_change_head";
/// Postgres head table. One row, `id = 1`.
pub const PG_HEAD_TABLE: &str = "pylon_change_head";

/// One change event to log. `kind` is `insert`, `update` or `delete`.
#[derive(Debug, Clone, Copy)]
pub struct LogEntry<'a> {
    pub entity: &'a str,
    pub row_id: &'a str,
    pub kind: &'static str,
    pub data: Option<&'a serde_json::Value>,
    pub prev_data: Option<&'a serde_json::Value>,
    pub timestamp: &'a str,
}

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

/// Create the SQLite head table if it is missing. A new head starts at
/// `legacy_high` or the highest logged number, whichever is larger, and
/// that number becomes the gap floor. Expects `_pylon_change_log` to exist.
pub fn sqlite_bootstrap(conn: &rusqlite::Connection, legacy_high: u64) -> Result<Head, DataError> {
    let err = |e: rusqlite::Error| data_error("SQLITE_CHANGE_HEAD_BOOTSTRAP_FAILED", e.to_string());
    conn.execute(
        "CREATE TABLE IF NOT EXISTS _pylon_change_head (\
         id INTEGER PRIMARY KEY CHECK (id = 1),\
         seq INTEGER NOT NULL,\
         gap_floor INTEGER NOT NULL)",
        [],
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

/// Number `entries` and insert them into `_pylon_change_log`. Call inside
/// an open write transaction, after the data writes and before COMMIT.
/// Returns the first number; entry `i` gets `first + i`. Returns 0 and
/// writes nothing for an empty slice.
pub fn sqlite_append(
    conn: &rusqlite::Connection,
    entries: &[LogEntry<'_>],
) -> Result<u64, DataError> {
    if entries.is_empty() {
        return Ok(0);
    }
    let last: i64 = conn
        .query_row(
            "UPDATE _pylon_change_head SET seq = seq + ?1 WHERE id = 1 RETURNING seq",
            [entries.len() as i64],
            |row| row.get(0),
        )
        .map_err(|e| data_error("SQLITE_CHANGE_HEAD_UPDATE_FAILED", e.to_string()))?;
    let first = last as u64 - entries.len() as u64 + 1;
    let mut stmt = conn
        .prepare_cached(
            "INSERT INTO _pylon_change_log \
             (seq, entity, row_id, kind, data, prev_data, timestamp) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(|e| data_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e.to_string()))?;
    for (i, entry) in entries.iter().enumerate() {
        let data = entry.data.map(serde_json::to_vec).transpose();
        let prev = entry.prev_data.map(serde_json::to_vec).transpose();
        let (data, prev) = match (data, prev) {
            (Ok(d), Ok(p)) => (d, p),
            (Err(e), _) | (_, Err(e)) => {
                return Err(data_error("SQLITE_CHANGE_LOG_ENCODE_FAILED", e.to_string()))
            }
        };
        stmt.execute(rusqlite::params![
            (first + i as u64) as i64,
            entry.entity,
            entry.row_id,
            entry.kind,
            data,
            prev,
            entry.timestamp,
        ])
        .map_err(|e| data_error("SQLITE_CHANGE_LOG_INSERT_FAILED", e.to_string()))?;
    }
    Ok(first)
}

/// Create the Postgres head table if it is missing. Same starting rule as
/// [`sqlite_bootstrap`]. Safe to run from several servers at once.
/// Expects `pylon_change_log` to exist.
#[cfg(feature = "postgres-live")]
pub fn pg_bootstrap(client: &mut postgres::Client, legacy_high: u64) -> Result<Head, DataError> {
    let err = |e: postgres::Error| data_error("PG_CHANGE_HEAD_BOOTSTRAP_FAILED", e.to_string());
    client
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS pylon_change_head (\
             id SMALLINT PRIMARY KEY CHECK (id = 1),\
             seq BIGINT NOT NULL,\
             gap_floor BIGINT NOT NULL)",
        )
        .map_err(err)?;
    client
        .execute(
            "INSERT INTO pylon_change_head (id, seq, gap_floor) \
             SELECT 1, m, m FROM (SELECT GREATEST($1::bigint, COALESCE((SELECT MAX(seq) FROM pylon_change_log), 0)) AS m) s \
             ON CONFLICT (id) DO NOTHING",
            &[&(legacy_high as i64)],
        )
        .map_err(err)?;
    let row = client
        .query_one(
            "SELECT seq, gap_floor FROM pylon_change_head WHERE id = 1",
            &[],
        )
        .map_err(|e| data_error("PG_CHANGE_HEAD_READ_FAILED", e.to_string()))?;
    Ok(Head {
        seq: row.get::<_, i64>(0) as u64,
        gap_floor: row.get::<_, i64>(1) as u64,
    })
}

/// Number `entries` and insert them into `pylon_change_log` in one
/// statement. Call as the last statements of an open transaction: the head
/// row stays locked until COMMIT. Returns the first number, or 0 for an
/// empty slice.
#[cfg(feature = "postgres-live")]
pub fn pg_append(
    tx: &mut crate::pg_exec::CachedTransaction<'_>,
    entries: &[LogEntry<'_>],
) -> Result<u64, DataError> {
    if entries.is_empty() {
        return Ok(0);
    }
    let n = entries.len() as i64;
    let last: i64 = tx
        .query_one(
            "UPDATE pylon_change_head SET seq = seq + $1 WHERE id = 1 RETURNING seq",
            &[&n],
        )
        .map_err(|e| data_error("PG_CHANGE_HEAD_UPDATE_FAILED", e.to_string()))?
        .get(0);
    let first = last - n + 1;
    let seqs: Vec<i64> = (first..=last).collect();
    let entities: Vec<&str> = entries.iter().map(|e| e.entity).collect();
    let row_ids: Vec<&str> = entries.iter().map(|e| e.row_id).collect();
    let kinds: Vec<&str> = entries.iter().map(|e| e.kind).collect();
    let data: Vec<Option<&serde_json::Value>> = entries.iter().map(|e| e.data).collect();
    let prev: Vec<Option<&serde_json::Value>> = entries.iter().map(|e| e.prev_data).collect();
    let timestamps: Vec<&str> = entries.iter().map(|e| e.timestamp).collect();
    tx.execute(
        "INSERT INTO pylon_change_log (seq, entity, row_id, kind, data, prev_data, ts) \
         SELECT * FROM UNNEST($1::bigint[], $2::text[], $3::text[], $4::text[], $5::jsonb[], $6::jsonb[], $7::text[])",
        &[&seqs, &entities, &row_ids, &kinds, &data, &prev, &timestamps],
    )
    .map_err(|e| data_error("PG_CHANGE_LOG_INSERT_FAILED", e.to_string()))?;
    Ok(first as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sqlite() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE _pylon_change_log (seq INTEGER PRIMARY KEY, entity TEXT NOT NULL, \
             row_id TEXT NOT NULL, kind TEXT NOT NULL, data BLOB, prev_data BLOB, \
             timestamp TEXT NOT NULL)",
        )
        .unwrap();
        conn
    }

    fn entry(row_id: &str) -> LogEntry<'_> {
        LogEntry {
            entity: "Todo",
            row_id,
            kind: "insert",
            data: None,
            prev_data: None,
            timestamp: "1Z",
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
        let conn = sqlite();
        conn.execute(
            "INSERT INTO _pylon_change_log VALUES (40, 'Todo', 'a', 'insert', NULL, NULL, '1Z')",
            [],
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
    fn sqlite_append_numbers_entries_in_order() {
        let conn = sqlite();
        sqlite_bootstrap(&conn, 7).unwrap();
        assert_eq!(sqlite_append(&conn, &[entry("a"), entry("b")]).unwrap(), 8);
        assert_eq!(sqlite_append(&conn, &[entry("c")]).unwrap(), 10);
        assert_eq!(sqlite_append(&conn, &[]).unwrap(), 0);
        assert_eq!(
            logged(&conn),
            vec![(8, "a".into()), (9, "b".into()), (10, "c".into())]
        );
    }

    #[test]
    fn sqlite_rollback_leaves_no_number_used() {
        let mut conn = sqlite();
        sqlite_bootstrap(&conn, 0).unwrap();
        {
            let tx = conn.transaction().unwrap();
            sqlite_append(&tx, &[entry("a")]).unwrap();
            // Dropped without commit.
        }
        assert_eq!(sqlite_append(&conn, &[entry("b")]).unwrap(), 1);
        assert_eq!(logged(&conn), vec![(1, "b".into())]);
    }
}
