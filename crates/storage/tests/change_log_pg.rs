//! Change-log numbering inside Postgres transactions.
//!
//! Runs with `--features postgres-live` and `TEST_POSTGRES_URL` set. Each
//! test works in its own schema.
#![cfg(feature = "postgres-live")]

use std::time::{Duration, Instant};

use pylon_storage::change_log::{
    pg_append, pg_bootstrap, Head, PgLegacy, CHANGE_LOG_CUTOVER_REQUIRED,
};
use pylon_storage::pg_exec::CachedTransaction;
use pylon_sync::{ChangeEvent, ChangeKind};

fn connect(schema: &str) -> Option<postgres::Client> {
    let url = std::env::var("TEST_POSTGRES_URL").ok()?;
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client
        .batch_execute(&format!(
            "CREATE SCHEMA IF NOT EXISTS {schema}; SET search_path TO {schema}"
        ))
        .unwrap();
    Some(client)
}

/// Give the schema the old allocator's sequence at `last_value`.
fn legacy_sequence(client: &mut postgres::Client, last_value: i64) {
    client
        .batch_execute(&format!(
            "CREATE SEQUENCE pylon_change_seq; SELECT setval('pylon_change_seq', {last_value})"
        ))
        .unwrap();
}

/// Bootstrap a schema, cut over from the old sequence at `legacy_high`
/// when it is above 0.
fn fresh_schema(client: &mut postgres::Client, legacy_high: i64) -> Head {
    if legacy_high > 0 {
        legacy_sequence(client, legacy_high);
    }
    pg_bootstrap(client, PgLegacy::Cut).unwrap()
}

fn has_head(client: &mut postgres::Client) -> bool {
    let table: bool = client
        .query_one("SELECT to_regclass('pylon_change_head') IS NOT NULL", &[])
        .unwrap()
        .get(0);
    table
        && client
            .query_opt("SELECT 1 FROM pylon_change_head WHERE id = 1", &[])
            .unwrap()
            .is_some()
}

fn schema_name() -> String {
    // Tests that start in the same clock tick need different names.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("change_log_{nanos}_{n}")
}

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

/// Number and log `rows` in `tx`. Returns their numbers.
fn append(tx: &mut CachedTransaction<'_>, rows: &[&str]) -> Vec<u64> {
    let mut events: Vec<ChangeEvent> = rows.iter().map(|r| event(r)).collect();
    pg_append(tx, &mut events).unwrap();
    events.iter().map(|e| e.seq).collect()
}

fn logged(client: &mut postgres::Client) -> Vec<(i64, String)> {
    client
        .query("SELECT seq, row_id FROM pylon_change_log ORDER BY seq", &[])
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

#[test]
fn numbers_continue_from_the_old_allocator_and_skip_nothing_on_rollback() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    assert_eq!(
        fresh_schema(&mut client, 12),
        Head {
            seq: 12,
            gap_floor: 12
        }
    );

    {
        let mut tx = CachedTransaction::new(client.transaction().unwrap());
        assert_eq!(append(&mut tx, &["a", "b"]), vec![13, 14]);
        tx.commit().unwrap();
    }
    {
        let mut tx = CachedTransaction::new(client.transaction().unwrap());
        append(&mut tx, &["rolled-back"]);
        // Dropped without commit.
    }
    {
        let mut tx = CachedTransaction::new(client.transaction().unwrap());
        assert_eq!(append(&mut tx, &["c"]), vec![15]);
        tx.commit().unwrap();
    }
    assert_eq!(
        logged(&mut client),
        vec![(13, "a".into()), (14, "b".into()), (15, "c".into())]
    );
    // A second bootstrap keeps the head, though the old sequence remains.
    assert_eq!(pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap().seq, 15);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

// A second writer cannot take a number until the first commits, so a
// reader never sees a higher number before a lower one.
#[test]
fn a_later_writer_waits_for_the_earlier_commit() {
    let schema = schema_name();
    let Some(mut first) = connect(&schema) else {
        return;
    };
    fresh_schema(&mut first, 0);
    let mut second = connect(&schema).unwrap();

    let mut tx = CachedTransaction::new(first.transaction().unwrap());
    assert_eq!(append(&mut tx, &["first"]), vec![1]);

    let hold = Duration::from_millis(300);
    let waiter = std::thread::spawn(move || {
        let started = Instant::now();
        let mut tx = CachedTransaction::new(second.transaction().unwrap());
        let seq = append(&mut tx, &["second"])[0];
        tx.commit().unwrap();
        (seq, started.elapsed())
    });
    std::thread::sleep(hold);
    tx.commit().unwrap();

    let (seq, waited) = waiter.join().unwrap();
    assert_eq!(seq, 2);
    assert!(
        waited >= hold - Duration::from_millis(50),
        "waited {waited:?}"
    );
    assert_eq!(
        logged(&mut first),
        vec![(1, "first".into()), (2, "second".into())]
    );
    first
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// A server refuses a database that the old sequence still numbers, and
/// leaves it without a head, so a server of an older version that runs
/// meanwhile cannot collide with it. The cutover starts the head above
/// both the sequence and the log.
#[test]
fn a_legacy_database_needs_the_cutover() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    legacy_sequence(&mut client, 12);
    // The log table as older versions created it.
    client
        .batch_execute(
            "CREATE TABLE pylon_change_log (seq BIGINT PRIMARY KEY, entity TEXT NOT NULL, \
             row_id TEXT NOT NULL, kind TEXT NOT NULL, data JSONB, prev_data JSONB, \
             ts TEXT NOT NULL)",
        )
        .unwrap();
    let err = pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap_err();
    assert_eq!(err.code, CHANGE_LOG_CUTOVER_REQUIRED);
    assert!(!has_head(&mut client));

    // The old persister logged 20 after the sequence read 12.
    client
        .execute(
            "INSERT INTO pylon_change_log (seq, entity, row_id, kind, ts) \
             VALUES (20, 'Todo', 'old', 'insert', '1Z')",
            &[],
        )
        .unwrap();
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Cut).unwrap(),
        Head {
            seq: 20,
            gap_floor: 20
        }
    );
    assert_eq!(pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap().seq, 20);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// A database with no old sequence gets its head without the cutover.
#[test]
fn a_new_database_starts_without_the_cutover() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap(),
        Head {
            seq: 0,
            gap_floor: 0
        }
    );
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// A row logged above the head by another writer does not make every
/// later write fail on its number.
#[test]
fn numbers_start_above_a_row_logged_past_the_head() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    fresh_schema(&mut client, 0);
    client
        .execute(
            "INSERT INTO pylon_change_log (seq, entity, row_id, kind, ts) \
             VALUES (3, 'Todo', 'other', 'insert', '1Z')",
            &[],
        )
        .unwrap();
    let mut tx = CachedTransaction::new(client.transaction().unwrap());
    assert_eq!(append(&mut tx, &["next"]), vec![4]);
    tx.commit().unwrap();
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// An older server that ran after the head existed left it behind. The next
/// bootstrap moves the head above the numbers it used and keeps the floor.
#[test]
fn the_head_moves_above_numbers_an_older_server_used() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    fresh_schema(&mut client, 12);
    client
        .batch_execute(
            "SELECT setval('pylon_change_seq', 30); \
             INSERT INTO pylon_change_log (seq, entity, row_id, kind, ts) \
             VALUES (20, 'Todo', 'old', 'insert', '1Z')",
        )
        .unwrap();
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap(),
        Head {
            seq: 30,
            gap_floor: 12
        }
    );
    let mut tx = CachedTransaction::new(client.transaction().unwrap());
    assert_eq!(append(&mut tx, &["next"]), vec![31]);
    tx.commit().unwrap();
    // The sequence is below the head now, so the head stays.
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap(),
        Head {
            seq: 31,
            gap_floor: 12
        }
    );
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// A role that cannot read the old sequence starts on a database no older
/// server used. After one did, the start fails until the role can read it.
#[test]
fn a_role_without_the_old_sequence_starts_unless_an_older_server_ran() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    let is_superuser: bool = client
        .query_one(
            "SELECT rolsuper FROM pg_roles WHERE rolname = current_user",
            &[],
        )
        .unwrap()
        .get(0);
    if !is_superuser {
        eprintln!("skipped: the test needs a superuser");
        client
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .unwrap();
        return;
    }
    let started = fresh_schema(&mut client, 12);
    let role = format!("{schema}_app");
    client
        .batch_execute(&format!(
            "CREATE ROLE {role}; \
             GRANT USAGE, CREATE ON SCHEMA {schema} TO {role}; \
             ALTER TABLE pylon_change_log OWNER TO {role}; \
             ALTER TABLE pylon_change_head OWNER TO {role}; \
             DROP TABLE pylon_change_state; \
             SET ROLE {role}"
        ))
        .unwrap();
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap(),
        started
    );

    client
        .batch_execute(&format!(
            "RESET ROLE; SELECT setval('pylon_change_seq', 30); \
             INSERT INTO pylon_change_log (seq, entity, row_id, kind, ts) \
             VALUES (20, 'Todo', 'old', 'insert', '1Z'); \
             SET ROLE {role}"
        ))
        .unwrap();
    let err = pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap_err();
    assert_eq!(err.code, "CHANGE_LOG_SEQUENCE_UNREADABLE");

    client
        .batch_execute(&format!(
            "RESET ROLE; GRANT SELECT ON SEQUENCE pylon_change_seq TO {role}; SET ROLE {role}"
        ))
        .unwrap();
    assert_eq!(
        pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap(),
        Head {
            seq: 30,
            gap_floor: 12
        }
    );
    client
        .batch_execute(&format!(
            "RESET ROLE; DROP SCHEMA {schema} CASCADE; DROP ROLE {role}"
        ))
        .unwrap();
}

/// A writer locks the head, then the log. A bootstrap that moves the head
/// at the same time waits for the writer and does not deadlock with it.
#[test]
fn a_bootstrap_that_moves_the_head_waits_for_a_writer() {
    let schema = schema_name();
    let (Some(mut client), Some(mut other)) = (connect(&schema), connect(&schema)) else {
        return;
    };
    fresh_schema(&mut client, 12);
    client
        .batch_execute("SELECT setval('pylon_change_seq', 30)")
        .unwrap();
    let mut writer = client.transaction().unwrap();
    writer
        .batch_execute("UPDATE pylon_change_head SET seq = seq + 1 WHERE id = 1")
        .unwrap();
    let pid: i32 = other
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let bootstrap = std::thread::spawn(move || pg_bootstrap(&mut other, PgLegacy::Refuse));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let blocked: bool = writer
            .query_one("SELECT cardinality(pg_blocking_pids($1)) > 0", &[&pid])
            .unwrap()
            .get(0);
        if blocked {
            break;
        }
        assert!(Instant::now() < deadline, "the bootstrap did not wait");
        std::thread::sleep(Duration::from_millis(10));
    }
    writer
        .batch_execute(
            "INSERT INTO pylon_change_log (seq, entity, row_id, kind, ts) \
             VALUES (13, 'Todo', 'a', 'insert', '1Z')",
        )
        .unwrap();
    writer.commit().unwrap();
    assert_eq!(
        bootstrap.join().unwrap().unwrap(),
        Head {
            seq: 30,
            gap_floor: 12
        }
    );
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}

/// A bootstrap that finds the head still keeps the log table it had to
/// recreate.
#[test]
fn a_bootstrap_with_a_head_recreates_a_missing_log_table() {
    let schema = schema_name();
    let Some(mut client) = connect(&schema) else {
        return;
    };
    fresh_schema(&mut client, 0);
    client.batch_execute("DROP TABLE pylon_change_log").unwrap();
    pg_bootstrap(&mut client, PgLegacy::Refuse).unwrap();
    let mut tx = CachedTransaction::new(client.transaction().unwrap());
    assert_eq!(append(&mut tx, &["after"]), vec![1]);
    tx.commit().unwrap();
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}
