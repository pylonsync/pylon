//! Shared Postgres storage and distributed claims for background jobs.
//!
//! The table is internal to the runtime. It is not an app entity and it is
//! never replicated to clients. Each claim is a short transaction. User code
//! runs after that transaction commits and renews a bounded lease while it is
//! active. This gives at-least-once execution and lets another replica recover
//! work after a process or machine failure.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use pylon_storage::pg_datastore::PgPool;

use crate::jobs::{
    interrupted_error, Job, JobAuth, JobStatus, Priority, QueueStats, DEAD_JOB_KEEP_SECS,
    MAX_DEAD_JOBS, MAX_INTERRUPTIONS,
};

const JOB_SCHEMA_LOCK_ID: i64 = 0x5059_4A4F;

pub struct PgJobStore {
    pool: Arc<PgPool>,
    owner: String,
    claim_seq: AtomicU64,
}

impl PgJobStore {
    pub fn open(pool: Arc<PgPool>, owner: String) -> Result<Self, String> {
        let store = Self {
            pool,
            owner,
            claim_seq: AtomicU64::new(1),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), String> {
        self.pool.with_client(|client| {
            let mut tx = client.transaction()?;
            tx.execute("SELECT pg_advisory_xact_lock($1)", &[&JOB_SCHEMA_LOCK_ID])?;
            tx.batch_execute(
                "CREATE TABLE IF NOT EXISTS _pylon_jobs (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    payload JSONB NOT NULL,
                    priority SMALLINT NOT NULL DEFAULT 1,
                    status TEXT NOT NULL DEFAULT 'pending',
                    max_retries INTEGER NOT NULL DEFAULT 3,
                    retry_count INTEGER NOT NULL DEFAULT 0,
                    queue TEXT NOT NULL DEFAULT 'default',
                    delay_secs BIGINT NOT NULL DEFAULT 0,
                    ready_at BIGINT NOT NULL,
                    error TEXT,
                    created_at BIGINT NOT NULL,
                    started_at BIGINT,
                    completed_at BIGINT,
                    auth JSONB,
                    lease_owner TEXT,
                    lease_token TEXT,
                    lease_expires_at BIGINT
                );
                ALTER TABLE _pylon_jobs
                    ADD COLUMN IF NOT EXISTS interruptions INTEGER NOT NULL DEFAULT 0;
                CREATE INDEX IF NOT EXISTS _pylon_jobs_ready_idx
                    ON _pylon_jobs (queue, priority DESC, ready_at, created_at)
                    WHERE status IN ('pending', 'retrying');
                CREATE INDEX IF NOT EXISTS _pylon_jobs_expired_lease_idx
                    ON _pylon_jobs (lease_expires_at)
                    WHERE status = 'running';
                CREATE INDEX IF NOT EXISTS _pylon_jobs_terminal_idx
                    ON _pylon_jobs (completed_at)
                    WHERE status IN ('completed', 'dead');
                CREATE INDEX IF NOT EXISTS _pylon_jobs_cancelled_idx
                    ON _pylon_jobs (completed_at)
                    WHERE status = 'cancelled';",
            )?;
            tx.commit()
        })
    }

    pub fn enqueue(&self, job: &Job) -> Result<(), String> {
        self.insert(job).map(|_| ())
    }

    /// Enqueue `job` unless a job with its id exists (in any state).
    /// Returns whether it was enqueued.
    pub fn enqueue_once(&self, job: &Job) -> Result<bool, String> {
        self.insert(job).map(|rows| rows == 1)
    }

    /// Enqueue `job` unless a job with its name, queue and payload waits for
    /// the same time, or is due now as this one is (see
    /// `JobQueue::enqueue_unless_waiting`). Returns whether it was enqueued.
    /// Two machines that ask at the same moment can each add one.
    pub fn enqueue_unless_waiting(&self, job: &Job) -> Result<bool, String> {
        let due = parse_stamp(&job.created_at).saturating_add(job.delay_secs) as i64;
        let earliest = if job.delay_secs == 0 { 0 } else { due };
        self.pool.with_client(|client| {
            let waits: bool = client
                .query_one(
                    "SELECT EXISTS (
                         SELECT 1 FROM _pylon_jobs
                         WHERE queue = $1 AND status IN ('pending', 'retrying')
                           AND name = $2 AND payload = $3 AND ready_at BETWEEN $5 AND $4)",
                    &[&job.queue, &job.name, &job.payload, &due, &earliest],
                )?
                .get(0);
            if waits {
                return Ok(false);
            }
            insert_job(client, job).map(|_| true)
        })
    }

    fn insert(&self, job: &Job) -> Result<u64, String> {
        self.pool.with_client(|client| insert_job(client, job))
    }

    /// Claim the next job that is due, or whose lease ended while it ran.
    /// The second kind counts as an interruption, and a job with
    /// [`MAX_INTERRUPTIONS`] of them is dead and is not returned.
    pub fn claim(
        &self,
        queue: Option<&str>,
        handlers: &[String],
        lease_secs: u64,
    ) -> Result<Option<(Job, String)>, String> {
        if handlers.is_empty() {
            return Ok(None);
        }
        loop {
            match self.claim_next(queue, handlers, lease_secs)? {
                Some((job, _)) if job.status == JobStatus::Dead => {
                    tracing::warn!(
                        "[jobs] job {} ({}) is dead: {}",
                        job.id,
                        job.name,
                        interrupted_error()
                    );
                }
                claimed => return Ok(claimed),
            }
        }
    }

    fn claim_next(
        &self,
        queue: Option<&str>,
        handlers: &[String],
        lease_secs: u64,
    ) -> Result<Option<(Job, String)>, String> {
        let token = format!(
            "{}-{}",
            self.owner,
            self.claim_seq.fetch_add(1, Ordering::Relaxed)
        );
        let owner = self.owner.clone();
        let lease_secs = lease_secs.min(i64::MAX as u64) as i64;
        let max_interruptions = MAX_INTERRUPTIONS as i32;
        let interrupted = interrupted_error();
        self.pool.with_client_once(|client| {
            let mut tx = client.transaction()?;
            let row = tx.query_opt(
                "WITH candidate AS (
                    SELECT id, (status = 'running') AS interrupted,
                           (status = 'running' AND interruptions + 1 >= $6) AS dead
                    FROM _pylon_jobs
                    WHERE (
                        (status IN ('pending','retrying') AND ready_at <= EXTRACT(EPOCH FROM clock_timestamp())::BIGINT)
                        OR
                        (status = 'running' AND lease_expires_at < EXTRACT(EPOCH FROM clock_timestamp())::BIGINT)
                    )
                    AND ($1::TEXT IS NULL OR queue = $1)
                    AND name = ANY($5)
                    ORDER BY priority DESC, ready_at ASC, created_at ASC
                    FOR UPDATE SKIP LOCKED
                    LIMIT 1
                 )
                 UPDATE _pylon_jobs AS jobs
                 SET status = CASE WHEN candidate.dead THEN 'dead' ELSE 'running' END,
                     interruptions = jobs.interruptions
                         + CASE WHEN candidate.interrupted THEN 1 ELSE 0 END,
                     error = CASE WHEN candidate.dead THEN $7 ELSE jobs.error END,
                     completed_at = CASE WHEN candidate.dead
                         THEN EXTRACT(EPOCH FROM clock_timestamp())::BIGINT
                         ELSE jobs.completed_at END,
                     started_at = EXTRACT(EPOCH FROM clock_timestamp())::BIGINT,
                     lease_owner = CASE WHEN candidate.dead THEN NULL ELSE $2 END,
                     lease_token = CASE WHEN candidate.dead THEN NULL ELSE $3 END,
                     lease_expires_at = CASE WHEN candidate.dead THEN NULL
                         ELSE EXTRACT(EPOCH FROM clock_timestamp())::BIGINT + $4 END
                 FROM candidate
                 WHERE jobs.id = candidate.id
                 RETURNING jobs.id, jobs.name, jobs.payload, jobs.priority,
                           jobs.status, jobs.max_retries, jobs.retry_count,
                           jobs.queue, jobs.delay_secs, jobs.ready_at, jobs.error,
                           jobs.created_at, jobs.started_at, jobs.completed_at,
                           jobs.auth, jobs.interruptions",
                &[
                    &queue,
                    &owner,
                    &token,
                    &lease_secs,
                    &handlers,
                    &max_interruptions,
                    &interrupted,
                ],
            )?;
            tx.commit()?;
            Ok(row.map(|row| (row_to_job(&row), token.clone())))
        })
    }

    pub fn heartbeat(&self, id: &str, token: &str, lease_secs: u64) -> Result<bool, String> {
        let lease_secs = lease_secs.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs
                     SET lease_expires_at = EXTRACT(EPOCH FROM clock_timestamp())::BIGINT + $3
                     WHERE id = $1 AND status = 'running' AND lease_token = $2",
                    &[&id, &token, &lease_secs],
                )
                .map(|n| n == 1)
        })
    }

    /// The process that runs this job is about to end: the claim after its
    /// lease ends does not count as an interruption.
    pub fn expect_stop(&self, id: &str, token: &str) -> Result<bool, String> {
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs SET interruptions = interruptions - 1
                     WHERE id = $1 AND status = 'running' AND lease_token = $2",
                    &[&id, &token],
                )
                .map(|n| n == 1)
        })
    }

    /// Give back a claimed job that did not start. It does not count as a
    /// retry or an interruption.
    pub fn release(&self, id: &str, token: &str) -> Result<bool, String> {
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs
                     SET status = 'pending', started_at = NULL,
                         lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
                     WHERE id = $1 AND status = 'running' AND lease_token = $2",
                    &[&id, &token],
                )
                .map(|n| n == 1)
        })
    }

    pub fn complete(&self, id: &str, token: &str) -> Result<bool, String> {
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs
                     SET status = 'completed',
                         completed_at = EXTRACT(EPOCH FROM clock_timestamp())::BIGINT,
                         lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
                     WHERE id = $1 AND status = 'running' AND lease_token = $2",
                    &[&id, &token],
                )
                .map(|n| n == 1)
        })
    }

    pub fn fail(
        &self,
        job: &Job,
        token: &str,
        error: &str,
        ready_at: u64,
    ) -> Result<Option<JobStatus>, String> {
        // A TEXT column does not accept a NUL character.
        let error = error.replace('\0', "\u{FFFD}");
        let retrying = job.retry_count < job.max_retries;
        let status = if retrying { "retrying" } else { "dead" };
        let retry_count = if retrying {
            job.retry_count.saturating_add(1)
        } else {
            job.retry_count
        }
        .min(i32::MAX as u32) as i32;
        let completed_at: Option<i64> = (!retrying).then(now_secs_i64);
        let ready_at = ready_at.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            let changed = client.execute(
                "UPDATE _pylon_jobs
                 SET status = $3, retry_count = $4, error = $5, ready_at = $6,
                     started_at = NULL, completed_at = $7,
                     interruptions = GREATEST(interruptions, 0),
                     lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
                 WHERE id = $1 AND status = 'running' AND lease_token = $2",
                &[
                    &job.id,
                    &token,
                    &status,
                    &retry_count,
                    &error,
                    &ready_at,
                    &completed_at,
                ],
            )?;
            Ok((changed == 1).then_some(if retrying {
                JobStatus::Retrying
            } else {
                JobStatus::Dead
            }))
        })
    }

    pub fn load(&self, id: &str) -> Result<Option<Job>, String> {
        self.pool.with_client(|client| {
            client
                .query_opt(
                    "SELECT id,name,payload,priority,status,max_retries,retry_count,
                            queue,delay_secs,ready_at,error,created_at,started_at,
                            completed_at,auth,interruptions
                     FROM _pylon_jobs WHERE id=$1",
                    &[&id],
                )
                .map(|row| row.map(|r| row_to_job(&r)))
        })
    }

    pub fn list(
        &self,
        status: Option<&str>,
        queue: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Job>, String> {
        let limit = limit.min(i64::MAX as usize) as i64;
        self.pool.with_client(|client| {
            client
                .query(
                    "SELECT id,name,payload,priority,status,max_retries,retry_count,
                            queue,delay_secs,ready_at,error,created_at,started_at,
                            completed_at,auth,interruptions
                     FROM _pylon_jobs
                     WHERE ($1::TEXT IS NULL OR status=$1)
                       AND ($2::TEXT IS NULL OR queue=$2)
                     ORDER BY created_at DESC LIMIT $3",
                    &[&status, &queue, &limit],
                )
                .map(|rows| rows.iter().map(row_to_job).collect())
        })
    }

    pub fn stats(&self, handlers: Vec<String>) -> Result<QueueStats, String> {
        self.pool.with_client(|client| {
            let row = client.query_one(
                "SELECT
                    COUNT(*) FILTER (WHERE status IN ('pending','retrying')),
                    COUNT(*) FILTER (WHERE status='running'),
                    COUNT(*) FILTER (WHERE status='completed'),
                    COUNT(*) FILTER (WHERE status='dead'),
                    COUNT(*) FILTER (WHERE status='failed')
                 FROM _pylon_jobs",
                &[],
            )?;
            Ok(QueueStats {
                pending: count_to_usize(row.get::<_, i64>(0)),
                running: count_to_usize(row.get::<_, i64>(1)),
                completed: row.get::<_, i64>(2).max(0) as u64,
                failed: row.get::<_, i64>(4).max(0) as u64,
                dead: count_to_usize(row.get::<_, i64>(3)),
                handlers: handlers.clone(),
            })
        })
    }

    /// The earliest time (unix seconds) that a pending job became due, over
    /// the whole queue. `None` when no pending job is due at `now`.
    pub fn oldest_due_at(&self, now: u64) -> Result<Option<u64>, String> {
        let now = now.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            let row = client.query_one(
                "SELECT MIN(ready_at) FROM _pylon_jobs
                 WHERE status IN ('pending','retrying') AND ready_at <= $1",
                &[&now],
            )?;
            Ok(row.get::<_, Option<i64>>(0).map(|v| v.max(0) as u64))
        })
    }

    pub fn retry_dead(&self, id: &str) -> Result<bool, String> {
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs
                     SET status='pending', retry_count=0, interruptions=0,
                         error=NULL, ready_at=0,
                         started_at=NULL, completed_at=NULL
                     WHERE id=$1 AND status='dead'",
                    &[&id],
                )
                .map(|n| n == 1)
        })
    }

    /// Cancel a job that has not started. Returns false when the job is
    /// unknown, running, or finished. The row lock orders this against
    /// `claim`, so a job is either claimed or cancelled, never both.
    pub fn cancel(&self, id: &str) -> Result<bool, String> {
        let now = now_secs_i64();
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_jobs
                     SET status='cancelled', completed_at=$2
                     WHERE id=$1 AND status IN ('pending','retrying')",
                    &[&id, &now],
                )
                .map(|n| n == 1)
        })
    }

    /// Delete completed and cancelled jobs older than `max_age_secs`, dead
    /// jobs older than [`DEAD_JOB_KEEP_SECS`], and dead jobs beyond the
    /// newest [`MAX_DEAD_JOBS`]. Returns the number of rows deleted.
    pub fn cleanup_completed(&self, max_age_secs: u64) -> Result<usize, String> {
        let now = now_secs_i64();
        let cutoff = now.saturating_sub(max_age_secs.min(i64::MAX as u64) as i64);
        let dead_cutoff = now.saturating_sub(DEAD_JOB_KEEP_SECS as i64);
        let max_dead = MAX_DEAD_JOBS as i64;
        self.pool.with_client(|client| {
            // One statement for each partial index.
            let finished = client.execute(
                "DELETE FROM _pylon_jobs
                 WHERE status = 'completed' AND completed_at < $1",
                &[&cutoff],
            )?;
            let dead = client.execute(
                "DELETE FROM _pylon_jobs
                 WHERE status = 'dead' AND (completed_at < $1 OR id IN (
                     SELECT id FROM _pylon_jobs WHERE status = 'dead'
                     ORDER BY completed_at DESC OFFSET $2))",
                &[&dead_cutoff, &max_dead],
            )?;
            let cancelled = client.execute(
                "DELETE FROM _pylon_jobs WHERE status = 'cancelled' AND completed_at < $1",
                &[&cutoff],
            )?;
            Ok((finished + dead + cancelled) as usize)
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }
}

fn row_to_job(row: &postgres::Row) -> Job {
    let created_at = row.get::<_, i64>(11).max(0) as u64;
    Job {
        id: row.get(0),
        name: row.get(1),
        payload: row.get(2),
        priority: priority_from_i16(row.get(3)),
        status: status_from_str(row.get::<_, String>(4).as_str()),
        max_retries: row.get::<_, i32>(5).max(0) as u32,
        retry_count: row.get::<_, i32>(6).max(0) as u32,
        queue: row.get(7),
        delay_secs: row.get::<_, i64>(8).max(0) as u64,
        ready_at: row.get::<_, i64>(9).max(0) as u64,
        error: row.get(10),
        created_at: format!("{created_at}Z"),
        started_at: row
            .get::<_, Option<i64>>(12)
            .map(|v| format!("{}Z", v.max(0))),
        completed_at: row
            .get::<_, Option<i64>>(13)
            .map(|v| format!("{}Z", v.max(0))),
        auth: row
            .get::<_, Option<serde_json::Value>>(14)
            .and_then(|v| serde_json::from_value::<JobAuth>(v).ok()),
        interruptions: row.get::<_, i32>(15).max(0) as u32,
    }
}

fn priority_to_i16(priority: Priority) -> i16 {
    match priority {
        Priority::Low => 0,
        Priority::Normal => 1,
        Priority::High => 2,
        Priority::Critical => 3,
    }
}

fn priority_from_i16(priority: i16) -> Priority {
    match priority {
        0 => Priority::Low,
        2 => Priority::High,
        3 => Priority::Critical,
        _ => Priority::Normal,
    }
}

fn status_to_str(status: &JobStatus) -> &'static str {
    status.as_str()
}

fn status_from_str(status: &str) -> JobStatus {
    JobStatus::from_stored(status)
}

fn parse_stamp(value: &str) -> u64 {
    value.trim_end_matches('Z').parse().unwrap_or(0)
}

fn parse_stamp_i64(value: &str) -> i64 {
    parse_stamp(value).min(i64::MAX as u64) as i64
}

fn now_secs_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn count_to_usize(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

/// Insert `job` through `client` (a connection or a transaction) unless a
/// job with its id exists. Returns how many rows it inserted (0 or 1).
pub(crate) fn insert_job<C: postgres::GenericClient>(
    client: &mut C,
    job: &Job,
) -> Result<u64, postgres::Error> {
    let created_at = parse_stamp(&job.created_at);
    let ready_at = if job.ready_at == 0 {
        created_at.saturating_add(job.delay_secs)
    } else {
        job.ready_at
    } as i64;
    let created_at = created_at as i64;
    let priority = priority_to_i16(job.priority);
    let status = status_to_str(&job.status);
    let delay_secs = job.delay_secs.min(i64::MAX as u64) as i64;
    let max_retries = job.max_retries.min(i32::MAX as u32) as i32;
    let retry_count = job.retry_count.min(i32::MAX as u32) as i32;
    let interruptions = job.interruptions.min(i32::MAX as u32) as i32;
    let auth = job
        .auth
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        // A JobAuth is plain data: serializing it cannot fail.
        .unwrap_or(None);
    client.execute(
        "INSERT INTO _pylon_jobs
             (id, name, payload, priority, status, max_retries, retry_count,
              queue, delay_secs, ready_at, error, created_at, started_at,
              completed_at, auth, interruptions)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
             ON CONFLICT (id) DO NOTHING",
        &[
            &job.id,
            &job.name,
            &job.payload,
            &priority,
            &status,
            &max_retries,
            &retry_count,
            &job.queue,
            &delay_secs,
            &ready_at,
            &job.error,
            &created_at,
            &job.started_at.as_deref().map(parse_stamp_i64),
            &job.completed_at.as_deref().map(parse_stamp_i64),
            &auth,
            &interruptions,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_http::DataError;

    /// `usize::MAX as i64` is -1: a clamp against it turned every count
    /// into usize::MAX.
    #[test]
    fn counts_convert_as_counts() {
        assert_eq!(count_to_usize(0), 0);
        assert_eq!(count_to_usize(3), 3);
        assert_eq!(count_to_usize(-1), 0);
        assert_eq!(count_to_usize(i64::MAX), i64::MAX as usize);
    }
    use pylon_kernel::AppManifest;
    use pylon_storage::pg_datastore::PostgresDataStore;
    use std::time::Duration;

    fn test_pool() -> Option<Arc<PgPool>> {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return None;
        };
        Some(PgPool::connect(&url, 2, Duration::from_secs(5)).expect("test Postgres pool"))
    }

    fn test_job(id: String, name: String) -> Job {
        Job {
            id,
            name,
            payload: serde_json::json!({"value": 1}),
            priority: Priority::Normal,
            status: JobStatus::Pending,
            max_retries: 3,
            retry_count: 0,
            created_at: format!("{}Z", now_secs_i64()),
            started_at: None,
            completed_at: None,
            error: None,
            delay_secs: 0,
            ready_at: 0,
            interruptions: 0,
            queue: "distributed-test".into(),
            auth: None,
        }
    }

    #[test]
    fn claim_is_exclusive_and_an_expired_lease_is_recoverable() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let id = format!("job_test_{suffix}");
        let name = format!("handler_test_{suffix}");
        let handlers = vec![name.clone()];
        let first =
            PgJobStore::open(Arc::clone(&pool), format!("first_{suffix}")).expect("first store");
        let second =
            PgJobStore::open(Arc::clone(&pool), format!("second_{suffix}")).expect("second store");

        first.enqueue(&test_job(id.clone(), name)).expect("enqueue");
        let (claimed, first_token) = first
            .claim(Some("distributed-test"), &handlers, 30)
            .expect("first claim")
            .expect("job available");
        assert_eq!(claimed.id, id);
        assert!(second
            .claim(Some("distributed-test"), &handlers, 30)
            .expect("contending claim")
            .is_none());

        pool.with_client(|client| {
            client.execute(
                "UPDATE _pylon_jobs SET lease_expires_at=0 WHERE id=$1",
                &[&id],
            )?;
            Ok(())
        })
        .expect("expire lease");

        let (_, second_token) = second
            .claim(Some("distributed-test"), &handlers, 30)
            .expect("recovery claim")
            .expect("expired job available");
        assert_ne!(first_token, second_token);
        assert!(!first.complete(&id, &first_token).expect("stale completion"));
        assert!(second
            .complete(&id, &second_token)
            .expect("owned completion"));

        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_jobs WHERE id=$1", &[&id])?;
            Ok(())
        })
        .expect("cleanup test job");
    }

    #[test]
    fn cancel_wins_or_loses_against_claim_but_never_both() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let name = format!("cancel_handler_{suffix}");
        let store = Arc::new(
            PgJobStore::open(Arc::clone(&pool), format!("cancel_{suffix}")).expect("job store"),
        );

        // A pending job cancels once, then reports false.
        let id = format!("job_cancel_{suffix}");
        store.enqueue(&test_job(id.clone(), name.clone())).unwrap();
        assert!(store.cancel(&id).unwrap());
        assert!(!store.cancel(&id).unwrap());
        assert_eq!(
            store.load(&id).unwrap().unwrap().status,
            JobStatus::Cancelled
        );
        assert!(store
            .claim(Some("distributed-test"), &[name.clone()], 30)
            .unwrap()
            .is_none());
        assert!(!store.cancel(&format!("missing_{suffix}")).unwrap());

        // A claimed job cannot be cancelled.
        let running = format!("job_running_{suffix}");
        store
            .enqueue(&test_job(running.clone(), name.clone()))
            .unwrap();
        let (_, token) = store
            .claim(Some("distributed-test"), &[name.clone()], 30)
            .unwrap()
            .unwrap();
        assert!(!store.cancel(&running).unwrap());
        assert!(store.complete(&running, &token).unwrap());

        // Race claim against cancel; exactly one side wins each round.
        let mut ids = vec![id, running];
        for round in 0..30 {
            let race = format!("job_race_{suffix}_{round}");
            store
                .enqueue(&test_job(race.clone(), name.clone()))
                .unwrap();
            let claimer = Arc::clone(&store);
            let handlers = vec![name.clone()];
            let claim = std::thread::spawn(move || {
                claimer
                    .claim(Some("distributed-test"), &handlers, 30)
                    .unwrap()
                    .is_some()
            });
            let cancelled = store.cancel(&race).unwrap();
            let claimed = claim.join().unwrap();
            assert!(
                cancelled ^ claimed,
                "round {round}: cancelled={cancelled} claimed={claimed}"
            );
            ids.push(race);
        }

        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_jobs WHERE id = ANY($1)", &[&ids])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_job_that_already_waits_is_not_added_again() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let name = format!("kick_{suffix}");
        let store = PgJobStore::open(Arc::clone(&pool), format!("kick_{suffix}")).unwrap();
        let job = |n: u32, delay_secs: u64| Job {
            delay_secs,
            ..test_job(format!("job_kick_{suffix}_{n}"), name.clone())
        };
        assert!(store.enqueue_unless_waiting(&job(1, 60)).unwrap());
        assert!(!store.enqueue_unless_waiting(&job(2, 60)).unwrap());
        // Later than the one that waits, which can find nothing to do yet.
        assert!(store.enqueue_unless_waiting(&job(6, 90)).unwrap());
        assert!(store.enqueue_unless_waiting(&job(3, 0)).unwrap());
        assert!(!store.enqueue_unless_waiting(&job(4, 0)).unwrap());
        store
            .claim(Some("distributed-test"), &[name.clone()], 30)
            .unwrap()
            .expect("the job that is due");
        assert!(store.enqueue_unless_waiting(&job(5, 0)).unwrap());
        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_jobs WHERE name=$1", &[&name])?;
            Ok(())
        })
        .unwrap();
    }

    fn end_lease(pool: &PgPool, id: &str) {
        pool.with_client(|client| {
            client.execute(
                "UPDATE _pylon_jobs SET lease_expires_at = 0 WHERE id = $1",
                &[&id],
            )
        })
        .unwrap();
    }

    fn remove_jobs(pool: &PgPool, name: &str) {
        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_jobs WHERE name = $1", &[&name])
        })
        .unwrap();
    }

    #[test]
    fn a_job_that_ends_the_server_each_time_is_dead_after_the_limit() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let name = format!("interrupted_{suffix}");
        let id = format!("job_{suffix}");
        let store = PgJobStore::open(Arc::clone(&pool), format!("o_{suffix}")).unwrap();
        store.enqueue(&test_job(id.clone(), name.clone())).unwrap();
        let handlers = [name.clone()];
        let claim = || store.claim(None, &handlers, 30).unwrap();

        // A server that gives its job back does not count.
        for _ in 0..MAX_INTERRUPTIONS + 2 {
            let (job, token) = claim().expect("the job runs");
            assert_eq!(job.interruptions, 0);
            assert!(store.release(&id, &token).unwrap());
            assert!(!store.complete(&id, &token).unwrap());
        }
        // Nor does one that says it stops. It keeps the lease until it ends.
        for _ in 0..MAX_INTERRUPTIONS + 2 {
            let (job, token) = claim().expect("the job runs");
            assert_eq!(job.interruptions, 0);
            assert!(store.expect_stop(&id, &token).unwrap());
            assert!(claim().is_none());
            end_lease(&pool, &id);
        }
        store.release(&id, &claim().unwrap().1).unwrap();
        for run in 0..MAX_INTERRUPTIONS {
            let (job, _) = claim().expect("the job runs again");
            assert_eq!(job.interruptions, run);
            end_lease(&pool, &id);
        }
        assert!(claim().is_none());
        let dead = store.load(&id).unwrap().unwrap();
        assert_eq!(dead.status, JobStatus::Dead);
        assert_eq!(dead.error, Some(interrupted_error()));
        assert!(dead.completed_at.is_some());

        assert!(store.retry_dead(&id).unwrap());
        assert_eq!(claim().expect("the job runs").0.interruptions, 0);
        remove_jobs(&pool, &name);
    }

    #[test]
    fn an_error_text_with_a_nul_character_is_saved() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let name = format!("nul_{suffix}");
        let store = PgJobStore::open(Arc::clone(&pool), format!("o_{suffix}")).unwrap();
        let id = format!("job_{suffix}");
        store.enqueue(&test_job(id.clone(), name.clone())).unwrap();
        let (job, token) = store.claim(None, &[name.clone()], 30).unwrap().unwrap();
        assert_eq!(
            store.fail(&job, &token, "a\0b", 0).unwrap(),
            Some(JobStatus::Retrying)
        );
        remove_jobs(&pool, &name);
    }

    #[test]
    fn dead_jobs_are_kept_within_the_limits() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let name = format!("dead_{suffix}");
        let store = PgJobStore::open(Arc::clone(&pool), format!("o_{suffix}")).unwrap();
        let now = now_secs_i64();
        pool.with_client(|client| {
            client.execute(
                "INSERT INTO _pylon_jobs (id, name, payload, status, ready_at, created_at, completed_at)
                 SELECT $1 || '-' || n, $1, '{}'::jsonb, 'dead', 0, 0, $2::bigint - 5000 + n
                 FROM generate_series(1, $3::bigint) AS n",
                &[&name, &now, &(MAX_DEAD_JOBS as i64 + 5)],
            )?;
            client.execute(
                "UPDATE _pylon_jobs SET completed_at = $2 WHERE id = $1",
                &[
                    &format!("{name}-1005"),
                    &(now - DEAD_JOB_KEEP_SECS as i64 - 10),
                ],
            )
        })
        .unwrap();
        store.cleanup_completed(3600).unwrap();
        let there = |n: u32| store.load(&format!("{name}-{n}")).unwrap().is_some();
        assert!(!there(1005));
        assert!(!there(4));
        assert!(there(5));
        assert!(there(1004));
        remove_jobs(&pool, &name);
    }

    #[test]
    fn claim_skips_jobs_without_a_local_handler() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let id = format!("job_handler_test_{suffix}");
        let name = format!("new_release_handler_{suffix}");
        let store =
            PgJobStore::open(Arc::clone(&pool), format!("owner_{suffix}")).expect("job store");
        store
            .enqueue(&test_job(id.clone(), name.clone()))
            .expect("enqueue");

        assert!(store
            .claim(
                Some("distributed-test"),
                &["old_release_handler".into()],
                30,
            )
            .expect("old release claim")
            .is_none());
        let (_, token) = store
            .claim(Some("distributed-test"), &[name], 30)
            .expect("new release claim")
            .expect("supported job available");
        assert!(store.complete(&id, &token).expect("completion"));

        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_jobs WHERE id=$1", &[&id])?;
            Ok(())
        })
        .expect("cleanup test job");
    }

    #[test]
    fn transaction_commit_and_rollback_include_the_job_row() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        let datastore =
            PostgresDataStore::connect(&url, AppManifest::default()).expect("Postgres data store");
        let suffix = pylon_cluster::new_instance_id();
        let store = PgJobStore::open(datastore.shared_pool(), format!("owner_{suffix}"))
            .expect("job store");
        let rollback_id = format!("job_tx_rollback_{suffix}");
        let committed_id = format!("job_tx_commit_{suffix}");
        let rollback_job =
            serde_json::to_value(test_job(rollback_id.clone(), format!("handler_{suffix}")))
                .expect("serialize rollback job");
        let committed_job =
            serde_json::to_value(test_job(committed_id.clone(), format!("handler_{suffix}")))
                .expect("serialize committed job");

        let rolled_back: Result<(), DataError> = datastore.with_transaction(|tx| {
            tx.enqueue_internal_job(&rollback_job)?;
            Err(DataError {
                code: "TEST_ROLLBACK".into(),
                message: "force rollback".into(),
            })
        });
        assert!(rolled_back.is_err());
        assert!(store
            .load(&rollback_id)
            .expect("load rolled-back job")
            .is_none());

        let committed: Result<(), DataError> = datastore.with_transaction(|tx| {
            tx.enqueue_internal_job(&committed_job)?;
            Ok(())
        });
        committed.expect("commit transaction");
        assert!(store
            .load(&committed_id)
            .expect("load committed job")
            .is_some());

        datastore
            .shared_pool()
            .with_client(|client| {
                client.execute(
                    "DELETE FROM _pylon_jobs WHERE id=$1 OR id=$2",
                    &[&rollback_id, &committed_id],
                )?;
                Ok(())
            })
            .expect("cleanup transaction jobs");
    }
}
