//! Change-log numbering inside Postgres transactions.
//!
//! Runs with `--features postgres-live` and `TEST_POSTGRES_URL` set. Each
//! test works in its own schema.
#![cfg(feature = "postgres-live")]

use std::time::{Duration, Instant};

use pylon_storage::change_log::{pg_append, pg_bootstrap, Head, LogEntry};
use pylon_storage::pg_exec::CachedTransaction;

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

fn fresh_schema(client: &mut postgres::Client, legacy_high: u64) -> Head {
    client
        .batch_execute(
            "CREATE TABLE pylon_change_log (seq BIGINT PRIMARY KEY, entity TEXT NOT NULL, \
             row_id TEXT NOT NULL, kind TEXT NOT NULL, data JSONB, prev_data JSONB, ts TEXT NOT NULL)",
        )
        .unwrap();
    pg_bootstrap(client, legacy_high).unwrap()
}

fn schema_name() -> String {
    format!(
        "change_log_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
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
        assert_eq!(pg_append(&mut tx, &[entry("a"), entry("b")]).unwrap(), 13);
        tx.commit().unwrap();
    }
    {
        let mut tx = CachedTransaction::new(client.transaction().unwrap());
        pg_append(&mut tx, &[entry("rolled-back")]).unwrap();
        // Dropped without commit.
    }
    {
        let mut tx = CachedTransaction::new(client.transaction().unwrap());
        assert_eq!(pg_append(&mut tx, &[entry("c")]).unwrap(), 15);
        tx.commit().unwrap();
    }
    assert_eq!(
        logged(&mut client),
        vec![(13, "a".into()), (14, "b".into()), (15, "c".into())]
    );
    // A second bootstrap keeps the head.
    assert_eq!(pg_bootstrap(&mut client, 99).unwrap().seq, 15);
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
    assert_eq!(pg_append(&mut tx, &[entry("first")]).unwrap(), 1);

    let hold = Duration::from_millis(300);
    let waiter = std::thread::spawn(move || {
        let started = Instant::now();
        let mut tx = CachedTransaction::new(second.transaction().unwrap());
        let seq = pg_append(&mut tx, &[entry("second")]).unwrap();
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
