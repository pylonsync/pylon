//! The SQLite change-log prune keeps the newest events that fit both the
//! event-count bound and the byte bound, whichever deletes more.
use pylon_kernel::AppManifest;
use pylon_runtime::change_log_persister::{PruneOutcome, RetainBounds};
use pylon_runtime::Runtime;
use pylon_sync::{ChangeEvent, ChangeKind};
use serde_json::json;

/// Every event has the same stored size: same-length row id, same body.
fn event(seq: u64) -> ChangeEvent {
    ChangeEvent {
        seq,
        entity: "Envelope".into(),
        row_id: format!("row-{seq:04}"),
        kind: ChangeKind::Insert,
        data: Some(json!({ "body": "x".repeat(1_000) })),
        prev_data: None,
        timestamp: "2026-12-09T00:00:00Z".into(),
    }
}

fn seqs(runtime: &Runtime) -> Vec<u64> {
    runtime
        .sqlite_change_log_pull_range(0, 1_000)
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect()
}

fn bounds(events: u64, bytes: u64) -> RetainBounds {
    RetainBounds { events, bytes }
}

#[test]
fn prune_applies_the_count_and_byte_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(
        dir.path().join("prune.sqlite").to_str().unwrap(),
        AppManifest::default(),
    )
    .unwrap();
    runtime.bootstrap_sqlite_change_log().unwrap();
    let events: Vec<_> = (1..=10).map(event).collect();
    runtime.sqlite_change_log_persist_batch(&events).unwrap();

    // Both bounds are above the log: nothing is deleted.
    let all = runtime
        .sqlite_change_log_prune(bounds(100, u64::MAX))
        .unwrap();
    assert_eq!(all.deleted, 0);
    assert_eq!(all.kept_events, 10);
    assert_eq!(all.kept_bytes % 10, 0);
    let size = all.kept_bytes / 10;
    assert!(size > 1_000, "an event's size includes its data: {size}");

    // The count bound deletes more.
    let pruned = runtime
        .sqlite_change_log_prune(bounds(6, u64::MAX))
        .unwrap();
    assert_eq!(
        pruned,
        PruneOutcome {
            deleted: 4,
            kept_events: 6,
            kept_bytes: 6 * size,
        }
    );
    assert_eq!(seqs(&runtime), [5, 6, 7, 8, 9, 10]);

    // The byte bound deletes more: room for three and a half events.
    let pruned = runtime
        .sqlite_change_log_prune(bounds(6, 3 * size + size / 2))
        .unwrap();
    assert_eq!(
        pruned,
        PruneOutcome {
            deleted: 3,
            kept_events: 3,
            kept_bytes: 3 * size,
        }
    );
    assert_eq!(seqs(&runtime), [8, 9, 10]);

    // An exact fit keeps the event.
    let pruned = runtime
        .sqlite_change_log_prune(bounds(6, 2 * size))
        .unwrap();
    assert_eq!(pruned.deleted, 1);
    assert_eq!(seqs(&runtime), [9, 10]);

    // The newest event stays even when it alone is over the byte bound.
    let pruned = runtime.sqlite_change_log_prune(bounds(6, 1)).unwrap();
    assert_eq!(
        pruned,
        PruneOutcome {
            deleted: 1,
            kept_events: 1,
            kept_bytes: size,
        }
    );
    assert_eq!(seqs(&runtime), [10]);

    // A count bound of zero empties the log.
    let pruned = runtime
        .sqlite_change_log_prune(bounds(0, u64::MAX))
        .unwrap();
    assert_eq!(pruned.deleted, 1);
    assert_eq!(pruned.kept_events, 0);
    assert!(seqs(&runtime).is_empty());

    // An empty log prunes to nothing.
    assert_eq!(
        runtime.sqlite_change_log_prune(bounds(6, 1)).unwrap(),
        PruneOutcome::default()
    );
}

/// Gaps in the seq range (events another node persisted, or dropped
/// events) do not shift the count bound: it counts rows, not seq numbers.
#[test]
fn count_bound_counts_rows_across_seq_gaps() {
    let runtime = Runtime::in_memory(AppManifest::default()).unwrap();
    runtime.bootstrap_sqlite_change_log().unwrap();
    let events: Vec<_> = [1, 2, 50, 51, 100].into_iter().map(event).collect();
    runtime.sqlite_change_log_persist_batch(&events).unwrap();
    let pruned = runtime
        .sqlite_change_log_prune(bounds(3, u64::MAX))
        .unwrap();
    assert_eq!(pruned.deleted, 2);
    assert_eq!(seqs(&runtime), [50, 51, 100]);
}

#[test]
fn page_usage_reports_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(
        dir.path().join("pages.sqlite").to_str().unwrap(),
        AppManifest::default(),
    )
    .unwrap();
    runtime.bootstrap_sqlite_change_log().unwrap();
    let events: Vec<_> = (1..=200).map(event).collect();
    runtime.sqlite_change_log_persist_batch(&events).unwrap();
    let (file_before, _) = runtime.sqlite_page_usage().unwrap();
    assert!(file_before > 200 * 1_000);

    runtime
        .sqlite_change_log_prune(bounds(1, u64::MAX))
        .unwrap();
    let (file_after, free_after) = runtime.sqlite_page_usage().unwrap();
    assert!(free_after > 0, "deleted rows leave free pages in the file");
    assert!(free_after <= file_after);
}

/// Same bounds on Postgres. Run against an isolated database with
/// TEST_POSTGRES_URL; the test truncates `pylon_change_log`.
#[test]
fn postgres_prune_applies_the_count_and_byte_bounds() {
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let runtime = Runtime::open_postgres(&url, AppManifest::default()).unwrap();
    runtime.bootstrap_pg_change_log().unwrap();
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client.batch_execute("TRUNCATE pylon_change_log").unwrap();
    let pg_seqs = |runtime: &Runtime| -> Vec<u64> {
        runtime
            .pg_change_log_pull_range(0, 1_000)
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect()
    };

    let events: Vec<_> = (1..=10).map(event).collect();
    runtime.pg_change_log_persist_batch(&events).unwrap();

    let all = runtime.pg_change_log_prune(bounds(100, u64::MAX)).unwrap();
    assert_eq!(all.deleted, 0);
    assert_eq!(all.kept_events, 10);
    assert_eq!(all.kept_bytes % 10, 0);
    let size = all.kept_bytes / 10;
    assert!(size > 1_000, "an event's size includes its data: {size}");

    let pruned = runtime.pg_change_log_prune(bounds(6, u64::MAX)).unwrap();
    assert_eq!(
        pruned,
        PruneOutcome {
            deleted: 4,
            kept_events: 6,
            kept_bytes: 6 * size,
        }
    );
    assert_eq!(pg_seqs(&runtime), [5, 6, 7, 8, 9, 10]);

    let pruned = runtime
        .pg_change_log_prune(bounds(6, 3 * size + size / 2))
        .unwrap();
    assert_eq!(
        pruned,
        PruneOutcome {
            deleted: 3,
            kept_events: 3,
            kept_bytes: 3 * size,
        }
    );
    assert_eq!(pg_seqs(&runtime), [8, 9, 10]);

    let pruned = runtime.pg_change_log_prune(bounds(6, 1)).unwrap();
    assert_eq!(pruned.deleted, 2);
    assert_eq!(pruned.kept_events, 1);
    assert_eq!(pg_seqs(&runtime), [10]);

    let pruned = runtime.pg_change_log_prune(bounds(0, u64::MAX)).unwrap();
    assert_eq!(pruned.deleted, 1);
    assert!(pg_seqs(&runtime).is_empty());
    assert_eq!(
        runtime.pg_change_log_prune(bounds(6, 1)).unwrap(),
        PruneOutcome::default()
    );
}
