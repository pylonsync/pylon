//! Bounds the durable change log.
//!
//! Write transactions insert the change-log rows themselves (see
//! `pylon_storage::change_log`). This module only deletes old rows: a
//! background thread prunes once at boot and then every
//! [`PRUNE_INTERVAL`], keeping the newest events that fit
//! [`RetainBounds`]. After each prune it checks the free space on the
//! database's filesystem.
//!
//! A client whose cursor falls behind the pruned rows gets a resync from
//! `pull`.

use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::Runtime;

/// Default event-count bound for the persisted change log.
/// Override via `PYLON_CHANGE_LOG_RETAIN`. The count alone does not
/// bound disk use: each event stores the full row before and after the
/// write, so 100k events of 25 KB rows take about 2.4 GB.
const DEFAULT_RETAIN: u64 = 100_000;

/// Default byte bound for the persisted change log: 256 MiB of stored
/// event data. Override via `PYLON_CHANGE_LOG_RETAIN_BYTES`.
const DEFAULT_RETAIN_BYTES: u64 = 256 * 1024 * 1024;

/// Time between prunes. The first prune runs at boot.
const PRUNE_INTERVAL: Duration = Duration::from_secs(300);

/// How much of the persisted change log a prune keeps. A prune keeps the
/// newest events that fit both bounds, so whichever bound deletes more
/// wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainBounds {
    /// Most events to keep (`PYLON_CHANGE_LOG_RETAIN`).
    pub events: u64,
    /// Most bytes of stored event data to keep
    /// (`PYLON_CHANGE_LOG_RETAIN_BYTES`).
    pub bytes: u64,
}

impl Default for RetainBounds {
    fn default() -> Self {
        Self {
            events: DEFAULT_RETAIN,
            bytes: DEFAULT_RETAIN_BYTES,
        }
    }
}

impl RetainBounds {
    /// Read the bounds from the environment. A missing or unparsable
    /// value uses the default.
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var("PYLON_CHANGE_LOG_RETAIN").ok().as_deref(),
            std::env::var("PYLON_CHANGE_LOG_RETAIN_BYTES")
                .ok()
                .as_deref(),
        )
    }

    fn parse(events: Option<&str>, bytes: Option<&str>) -> Self {
        let read = |v: Option<&str>| v.and_then(|s| s.trim().parse::<u64>().ok());
        let defaults = Self::default();
        Self {
            events: read(events).unwrap_or(defaults.events),
            bytes: read(bytes).unwrap_or(defaults.bytes),
        }
    }

    /// `(events, bytes, scan_limit)` as SQL integers. `scan_limit` is
    /// `events + 1`: the prune query reads at most that many of the
    /// newest rows, because the row after the first `events` rows is
    /// always deleted, and every older row with it.
    pub(crate) fn sql_params(&self) -> (i64, i64, i64) {
        let clamp = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        let events = clamp(self.events);
        (events, clamp(self.bytes), events.saturating_add(1))
    }
}

/// Result of one prune.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct PruneOutcome {
    /// Rows deleted by this prune.
    pub deleted: u64,
    /// Events left in the persisted log.
    pub kept_events: u64,
    /// Bytes of stored event data left in the persisted log.
    pub kept_bytes: u64,
}

/// The prune operation of one database.
pub trait PruneBackend: Send + Sync + 'static {
    fn prune(&self, retain: RetainBounds) -> Result<PruneOutcome, String>;
    fn name(&self) -> &'static str;
    /// The local database file, when there is one. The pruner checks
    /// free space on its filesystem after each prune. `None` for
    /// Postgres and in-memory databases.
    fn local_db_path(&self) -> Option<PathBuf> {
        None
    }
    /// `(file_bytes, free_bytes)` of the local database file. See
    /// [`Runtime::sqlite_page_usage`].
    fn db_page_usage(&self) -> Option<(u64, u64)> {
        None
    }
}

/// Prunes `_pylon_change_log`.
pub struct SqliteBackend {
    pub runtime: Arc<Runtime>,
}

impl PruneBackend for SqliteBackend {
    fn prune(&self, retain: RetainBounds) -> Result<PruneOutcome, String> {
        self.runtime
            .sqlite_change_log_prune(retain)
            .map_err(|e| e.message)
    }
    fn name(&self) -> &'static str {
        "sqlite"
    }
    fn local_db_path(&self) -> Option<PathBuf> {
        self.runtime.db_path().map(PathBuf::from)
    }
    fn db_page_usage(&self) -> Option<(u64, u64)> {
        self.runtime.sqlite_page_usage()
    }
}

/// Prunes `pylon_change_log`.
pub struct PgBackend {
    pub runtime: Arc<Runtime>,
}

impl PruneBackend for PgBackend {
    fn prune(&self, retain: RetainBounds) -> Result<PruneOutcome, String> {
        self.runtime
            .pg_change_log_prune(retain)
            .map_err(|e| e.message)
    }
    fn name(&self) -> &'static str {
        "postgres"
    }
}

/// Handle to the prune thread. Dropping it stops the thread.
pub struct ChangeLogPruner {
    _stop: Sender<()>,
}

impl std::fmt::Debug for ChangeLogPruner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeLogPruner").finish()
    }
}

impl ChangeLogPruner {
    /// Start the prune thread for `backend` with the bounds from the
    /// environment.
    pub fn spawn(backend: Arc<dyn PruneBackend>) -> Self {
        Self::spawn_with(backend, RetainBounds::from_env(), PRUNE_INTERVAL)
    }

    fn spawn_with(backend: Arc<dyn PruneBackend>, retain: RetainBounds, every: Duration) -> Self {
        let (stop, stopped) = channel::<()>();
        thread::Builder::new()
            .name(format!("pylon-change-log-pruner-{}", backend.name()))
            .spawn(move || loop {
                prune_once(backend.as_ref(), retain);
                match stopped.recv_timeout(every) {
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                }
            })
            .expect("spawn change-log pruner thread");
        Self { _stop: stop }
    }

    /// Prune a SQLite runtime's change log.
    pub fn spawn_sqlite(runtime: Arc<Runtime>) -> Self {
        Self::spawn(Arc::new(SqliteBackend { runtime }))
    }

    /// Prune a Postgres runtime's change log.
    pub fn spawn_pg(runtime: Arc<Runtime>) -> Self {
        Self::spawn(Arc::new(PgBackend { runtime }))
    }
}

/// One prune, then a free-space check on the database's filesystem.
fn prune_once(backend: &dyn PruneBackend, retain: RetainBounds) {
    let outcome = match backend.prune(retain) {
        Ok(outcome) => {
            if outcome.deleted > 0 {
                tracing::info!(
                    rows = outcome.deleted,
                    kept_events = outcome.kept_events,
                    kept_bytes = outcome.kept_bytes,
                    retain_events = retain.events,
                    retain_bytes = retain.bytes,
                    backend = backend.name(),
                    "[change_log] pruned"
                );
            }
            Some(outcome)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                backend = backend.name(),
                "[change_log] prune failed"
            );
            None
        }
    };
    let Some(path) = backend.local_db_path() else {
        return;
    };
    let Some(usage) = crate::disk::usage(&path) else {
        return;
    };
    crate::disk::log_if_full(&usage, outcome.as_ref(), backend.db_page_usage());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    #[test]
    fn retain_bounds_parse_with_defaults() {
        let d = RetainBounds::parse(None, None);
        assert_eq!(d.events, 100_000);
        assert_eq!(d.bytes, 256 * 1024 * 1024);
        let set = RetainBounds::parse(Some("500"), Some(" 1048576 "));
        assert_eq!(set.events, 500);
        assert_eq!(set.bytes, 1_048_576);
        assert_eq!(RetainBounds::parse(Some("lots"), Some("-1")), d);
        assert_eq!(
            RetainBounds {
                events: u64::MAX,
                bytes: 7
            }
            .sql_params(),
            (i64::MAX, 7, i64::MAX)
        );
        assert_eq!(set.sql_params(), (500, 1_048_576, 501));
    }

    /// Records the bounds each prune was called with.
    struct PruneRecorder {
        calls: Mutex<Vec<RetainBounds>>,
    }
    impl PruneBackend for PruneRecorder {
        fn prune(&self, retain: RetainBounds) -> Result<PruneOutcome, String> {
            self.calls.lock().unwrap().push(retain);
            Ok(PruneOutcome::default())
        }
        fn name(&self) -> &'static str {
            "recorder"
        }
    }

    fn wait_for_calls(backend: &PruneRecorder, n: usize) -> Vec<RetainBounds> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let calls = backend.calls.lock().unwrap().clone();
            if calls.len() >= n || Instant::now() > deadline {
                return calls;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    // A log that outgrew its bounds before a restart is pruned at boot,
    // not after the first interval.
    #[test]
    fn prunes_at_boot_and_on_every_interval() {
        let backend = Arc::new(PruneRecorder {
            calls: Mutex::new(Vec::new()),
        });
        let retain = RetainBounds {
            events: 10,
            bytes: 100,
        };
        let pruner = ChangeLogPruner::spawn_with(
            Arc::clone(&backend) as Arc<dyn PruneBackend>,
            retain,
            Duration::from_millis(20),
        );
        assert_eq!(wait_for_calls(&backend, 3)[..3], [retain; 3]);
        drop(pruner);
    }

    #[test]
    fn dropping_the_handle_stops_the_thread() {
        let backend = Arc::new(PruneRecorder {
            calls: Mutex::new(Vec::new()),
        });
        let pruner = ChangeLogPruner::spawn_with(
            Arc::clone(&backend) as Arc<dyn PruneBackend>,
            RetainBounds::default(),
            Duration::from_millis(20),
        );
        wait_for_calls(&backend, 1);
        drop(pruner);
        thread::sleep(Duration::from_millis(30));
        let after_stop = backend.calls.lock().unwrap().len();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(backend.calls.lock().unwrap().len(), after_stop);
        // The thread held the only other reference.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&backend) > 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&backend), 1);
    }
}
