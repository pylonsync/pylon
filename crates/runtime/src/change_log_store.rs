//! `ChangeLogStore` impls backed by SQLite and Postgres through
//! [`Runtime`].
//!
//! Write transactions insert the log rows (see
//! `pylon_storage::change_log`). A store reads them back and keeps a
//! [`ChangeLogPruner`] running for as long as it lives.

use std::sync::Arc;

use pylon_sync::{ChangeEvent, ChangeLogStore, ChangedRow};

use crate::change_log_pruner::ChangeLogPruner;
use crate::Runtime;

/// Reads `_pylon_change_log`.
pub struct SqliteChangeLogStore {
    runtime: Arc<Runtime>,
    _pruner: ChangeLogPruner,
}

impl std::fmt::Debug for SqliteChangeLogStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteChangeLogStore").finish()
    }
}

impl SqliteChangeLogStore {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        let pruner = ChangeLogPruner::spawn_sqlite(Arc::clone(&runtime));
        Self {
            runtime,
            _pruner: pruner,
        }
    }
}

impl ChangeLogStore for SqliteChangeLogStore {
    fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent> {
        self.runtime.sqlite_change_log_load_recent(limit, max_bytes)
    }
    fn pull_range(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<ChangeEvent>, pylon_sync::StoreReadError> {
        self.runtime.sqlite_change_log_pull_range(since, limit)
    }
    fn pull_changed_rows(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<ChangedRow>, pylon_sync::StoreReadError> {
        self.runtime.sqlite_change_log_changed_rows(since, limit)
    }
}

/// Reads `pylon_change_log`.
pub struct PgChangeLogStore {
    runtime: Arc<Runtime>,
    _pruner: ChangeLogPruner,
}

impl std::fmt::Debug for PgChangeLogStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgChangeLogStore").finish()
    }
}

impl PgChangeLogStore {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        let pruner = ChangeLogPruner::spawn_pg(Arc::clone(&runtime));
        Self {
            runtime,
            _pruner: pruner,
        }
    }
}

impl ChangeLogStore for PgChangeLogStore {
    fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent> {
        self.runtime.pg_change_log_load_recent(limit, max_bytes)
    }
    fn pull_range(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<ChangeEvent>, pylon_sync::StoreReadError> {
        self.runtime.pg_change_log_pull_range(since, limit)
    }
    fn pull_changed_rows(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<ChangedRow>, pylon_sync::StoreReadError> {
        self.runtime.pg_change_log_changed_rows(since, limit)
    }
    fn head(&self) -> pylon_sync::StoreHead {
        match self.runtime.pg_change_log_head() {
            Some(seq) => pylon_sync::StoreHead::At(seq),
            None => pylon_sync::StoreHead::Unavailable,
        }
    }
}
