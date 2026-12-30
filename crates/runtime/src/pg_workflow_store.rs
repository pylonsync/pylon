//! Shared Postgres persistence and leases for workflow instances.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use pylon_storage::pg_datastore::PgPool;

use crate::workflow_store::SaveError;

use crate::workflows::{
    BufferedEvent, EventDelivery, StatusFilter, StepResult, StepStatus, WorkflowCounts,
    WorkflowFilter, WorkflowInstance, WorkflowStatus,
};

const WORKFLOW_COLUMNS: &str = "id,name,input,status,output,error,created_at,started_at,\
     completed_at,wake_at,waiting_for,current_step,max_retries,key,wait_deadline,cancel_reason,\
     encoded";
const TERMINAL: &str = "('Completed','Failed','Cancelled')";

/// `encoded`: the texts and JSON of the run can be encoded (see [`ENCODED`]).
const ROW_ENCODED: i16 = 1;
/// `encoded`: `cancel_reason` can be.
const REASON_ENCODED: i16 = 2;

/// Added to `lease_expires_at` of a run that `needs_decoder`. Such a run
/// always has a lease token, `''` when it is free. Servers up to 0.22.110
/// take a run whose lease is NULL or in the past, so they never take one with
/// values that they cannot read.
const LEASE_SHIFT: &str = "(CASE WHEN needs_decoder THEN 1099511627776 ELSE 0 END)";
/// The lease of a free run that `needs_decoder`.
const SHIFTED_FREE: i64 = 1 << 40;

const WORKFLOW_SCHEMA_LOCK_ID: i64 = 0x5059_5746;

pub struct PgWorkflowStore {
    pool: Arc<PgPool>,
    owner: String,
}

impl PgWorkflowStore {
    pub fn open(pool: Arc<PgPool>, owner: String) -> Result<Self, String> {
        let store = Self { pool, owner };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), String> {
        self.pool.with_client(|client| {
            let mut tx = client.transaction()?;
            tx.execute(
                "SELECT pg_advisory_xact_lock($1)",
                &[&WORKFLOW_SCHEMA_LOCK_ID],
            )?;
            tx.batch_execute(
                "CREATE TABLE IF NOT EXISTS _pylon_workflows (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    input JSONB NOT NULL,
                    status TEXT NOT NULL DEFAULT 'Pending',
                    output JSONB,
                    error TEXT,
                    created_at BIGINT NOT NULL,
                    started_at BIGINT,
                    completed_at BIGINT,
                    wake_at BIGINT,
                    waiting_for TEXT,
                    current_step BIGINT NOT NULL DEFAULT 0,
                    max_retries INTEGER NOT NULL DEFAULT 3,
                    version BIGINT NOT NULL DEFAULT 0,
                    lease_owner TEXT,
                    lease_token TEXT,
                    lease_expires_at BIGINT
                );
                CREATE INDEX IF NOT EXISTS _pylon_workflows_status_idx
                    ON _pylon_workflows (status, wake_at, created_at);
                CREATE INDEX IF NOT EXISTS _pylon_workflows_lease_idx
                    ON _pylon_workflows (lease_expires_at)
                    WHERE lease_token IS NOT NULL;
                CREATE TABLE IF NOT EXISTS _pylon_workflow_steps (
                    workflow_id TEXT NOT NULL REFERENCES _pylon_workflows(id) ON DELETE CASCADE,
                    step_index BIGINT NOT NULL,
                    step_id TEXT NOT NULL,
                    name TEXT NOT NULL,
                    status TEXT NOT NULL,
                    output JSONB,
                    error TEXT,
                    started_at BIGINT,
                    completed_at BIGINT,
                    duration_ms BIGINT,
                    retry_count INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (workflow_id, step_index)
                );
                ALTER TABLE _pylon_workflows
                    ADD COLUMN IF NOT EXISTS key TEXT,
                    ADD COLUMN IF NOT EXISTS wait_deadline BIGINT,
                    ADD COLUMN IF NOT EXISTS cancel_reason TEXT,
                    ADD COLUMN IF NOT EXISTS encoded SMALLINT NOT NULL DEFAULT 0,
                    ADD COLUMN IF NOT EXISTS needs_decoder BOOLEAN NOT NULL DEFAULT false,
                    ADD COLUMN IF NOT EXISTS decoder_token TEXT;
                ALTER TABLE _pylon_workflow_steps
                    ADD COLUMN IF NOT EXISTS encoded BOOLEAN NOT NULL DEFAULT false;
                CREATE UNIQUE INDEX IF NOT EXISTS _pylon_workflows_active_key_idx
                    ON _pylon_workflows (name, key)
                    WHERE key IS NOT NULL
                      AND status NOT IN ('Completed','Failed','Cancelled');
                CREATE INDEX IF NOT EXISTS _pylon_workflows_key_idx
                    ON _pylon_workflows (key) WHERE key IS NOT NULL;
                CREATE INDEX IF NOT EXISTS _pylon_workflows_wait_idx
                    ON _pylon_workflows (wait_deadline)
                    WHERE status = 'WaitingForEvent';
                CREATE TABLE IF NOT EXISTS _pylon_workflow_events (
                    seq BIGSERIAL PRIMARY KEY,
                    workflow_id TEXT NOT NULL REFERENCES _pylon_workflows(id) ON DELETE CASCADE,
                    event TEXT NOT NULL,
                    data JSONB NOT NULL,
                    received_at BIGINT NOT NULL
                );
                ALTER TABLE _pylon_workflow_events
                    ADD COLUMN IF NOT EXISTS encoded BOOLEAN NOT NULL DEFAULT false;
                CREATE INDEX IF NOT EXISTS _pylon_workflow_events_wf_idx
                    ON _pylon_workflow_events (workflow_id, event, seq);",
            )?;
            tx.commit()
        })
    }

    pub fn save(&self, workflow: &WorkflowInstance) -> Result<(), SaveError> {
        self.save_inner(workflow, None)
    }

    pub fn save_owned(&self, workflow: &WorkflowInstance, token: &str) -> Result<(), SaveError> {
        self.save_inner(workflow, Some(token))
    }

    fn save_inner(
        &self,
        workflow: &WorkflowInstance,
        token: Option<&str>,
    ) -> Result<(), SaveError> {
        let texts = StoredTexts::of(workflow);
        // An older server must not run it when a step alone is encoded, too.
        let needs_decoder = texts.encoded || workflow.steps.iter().any(step_needs_encoding);
        let encoded = if texts.encoded { ROW_ENCODED } else { 0 };
        let (free_token, free_until) = free_lease(needs_decoder);
        let status = workflow_status_to_str(&workflow.status);
        let created_at = parse_stamp_i64(&workflow.created_at);
        let started_at = workflow.started_at.as_deref().map(parse_stamp_i64);
        let completed_at = workflow.completed_at.as_deref().map(parse_stamp_i64);
        let wake_at = workflow.wake_at.map(|v| v.min(i64::MAX as u64) as i64);
        let current_step = workflow.current_step.min(i64::MAX as usize) as i64;
        let max_retries = workflow.max_retries.min(i32::MAX as u32) as i32;
        let wait_deadline = workflow
            .wait_deadline
            .map(|v| v.min(i64::MAX as u64) as i64);
        let consumed: Vec<i64> = workflow
            .consumed_events
            .iter()
            .map(|&seq| seq.min(i64::MAX as u64) as i64)
            .collect();
        let save = |client: &mut postgres::Client| -> Result<bool, postgres::Error> {
            let mut tx = client.transaction()?;
            let changed = if let Some(token) = token {
                tx.execute(
                    "UPDATE _pylon_workflows SET
                         name=$2,input=$3,status=$4,output=$5,error=$6,created_at=$7,
                         started_at=$8,completed_at=$9,wake_at=$10,waiting_for=$11,
                         current_step=$12,max_retries=$13,key=$15,wait_deadline=$16,
                         cancel_reason=$17,encoded=$18,
                         needs_decoder=needs_decoder OR $19,
                         lease_expires_at=lease_expires_at
                             + CASE WHEN $19 AND NOT needs_decoder THEN $20::BIGINT ELSE 0 END,
                         version=version+1
                     WHERE id=$1 AND lease_token=$14 AND status <> 'Cancelled'",
                    &[
                        &workflow.id,
                        &texts.name,
                        &texts.input,
                        &status,
                        &texts.output,
                        &texts.error,
                        &created_at,
                        &started_at,
                        &completed_at,
                        &wake_at,
                        &texts.waiting_for,
                        &current_step,
                        &max_retries,
                        &token,
                        &texts.key,
                        &wait_deadline,
                        &texts.cancel_reason,
                        &encoded,
                        &needs_decoder,
                        &SHIFTED_FREE,
                    ],
                )?
            } else {
                tx.execute(
                    "INSERT INTO _pylon_workflows
                     (id,name,input,status,output,error,created_at,started_at,completed_at,
                      wake_at,waiting_for,current_step,max_retries,key,wait_deadline,
                      cancel_reason,encoded,needs_decoder,lease_token,lease_expires_at)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,
                             $17,$18,$19,$20)
                     ON CONFLICT (id) DO UPDATE SET
                         name=EXCLUDED.name,input=EXCLUDED.input,status=EXCLUDED.status,
                         output=EXCLUDED.output,error=EXCLUDED.error,
                         started_at=EXCLUDED.started_at,completed_at=EXCLUDED.completed_at,
                         wake_at=EXCLUDED.wake_at,waiting_for=EXCLUDED.waiting_for,
                         current_step=EXCLUDED.current_step,max_retries=EXCLUDED.max_retries,
                         key=EXCLUDED.key,wait_deadline=EXCLUDED.wait_deadline,
                         cancel_reason=EXCLUDED.cancel_reason,
                         encoded=EXCLUDED.encoded,
                         needs_decoder=_pylon_workflows.needs_decoder OR EXCLUDED.needs_decoder,
                         lease_token=CASE
                             WHEN EXCLUDED.needs_decoder AND NOT _pylon_workflows.needs_decoder
                             THEN EXCLUDED.lease_token ELSE _pylon_workflows.lease_token END,
                         lease_expires_at=CASE
                             WHEN EXCLUDED.needs_decoder AND NOT _pylon_workflows.needs_decoder
                             THEN EXCLUDED.lease_expires_at
                             ELSE _pylon_workflows.lease_expires_at END,
                         version=_pylon_workflows.version+1
                     WHERE _pylon_workflows.status <> 'Cancelled'",
                    &[
                        &workflow.id,
                        &texts.name,
                        &texts.input,
                        &status,
                        &texts.output,
                        &texts.error,
                        &created_at,
                        &started_at,
                        &completed_at,
                        &wake_at,
                        &texts.waiting_for,
                        &current_step,
                        &max_retries,
                        &texts.key,
                        &wait_deadline,
                        &texts.cancel_reason,
                        &encoded,
                        &needs_decoder,
                        &free_token,
                        &free_until,
                    ],
                )?
            };
            if changed != 1 {
                tx.rollback()?;
                return Ok(false);
            }
            tx.execute(
                "DELETE FROM _pylon_workflow_steps WHERE workflow_id=$1",
                &[&workflow.id],
            )?;
            insert_steps(&mut tx, &workflow.id, &workflow.steps)?;
            // Buffered events consumed by this transition. Other processes
            // insert into the inbox without the lease, so only the consumed
            // rows are deleted; the inbox is never rewritten from memory.
            if !consumed.is_empty() {
                tx.execute(
                    "DELETE FROM _pylon_workflow_events WHERE workflow_id=$1 AND seq = ANY($2)",
                    &[&workflow.id, &consumed],
                )?;
            }
            tx.commit()?;
            Ok(true)
        };
        let saved = self.pool.with_client(|client| match save(client) {
            Err(e) if refuses_value(&e) => Ok(Err(e)),
            other => other.map(Ok),
        });
        let (refused, message) = match saved {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => (
                false,
                "workflow lease is no longer owned or the run was cancelled".to_string(),
            ),
            Ok(Err(e)) => (true, format!("PG statement failed: {e}")),
            Err(message) => (false, message),
        };
        Err(SaveError { refused, message })
    }

    pub fn load(&self, id: &str) -> Result<Option<WorkflowInstance>, String> {
        self.pool.with_client(|client| {
            let row = client.query_opt(
                &format!("SELECT {WORKFLOW_COLUMNS} FROM _pylon_workflows WHERE id=$1"),
                &[&id],
            )?;
            match row {
                Some(row) => {
                    let mut workflow = row_to_workflow(&row);
                    workflow.steps = load_steps(client, id)?;
                    workflow.pending_events = load_events(client, id)?;
                    Ok(Some(workflow))
                }
                None => Ok(None),
            }
        })
    }

    pub fn status_counts(&self) -> Result<WorkflowCounts, String> {
        self.pool.with_client(load_status_counts)
    }

    pub fn list(&self, status: Option<&str>) -> Result<Vec<WorkflowInstance>, String> {
        self.pool.with_client(|client| {
            let rows = client.query(
                &format!(
                    "SELECT {WORKFLOW_COLUMNS} FROM _pylon_workflows
                     WHERE ($1::TEXT IS NULL OR status=$1)
                     ORDER BY created_at DESC"
                ),
                &[&status],
            )?;
            let mut workflows: Vec<_> = rows.iter().map(row_to_workflow).collect();
            load_history(client, &mut workflows, true, false)?;
            Ok(workflows)
        })
    }

    /// Insert a new run. When the run has a key and a non-terminal run
    /// with the same name and key exists, nothing is inserted and that
    /// run's id is returned.
    pub fn insert_new(&self, workflow: &WorkflowInstance) -> Result<Option<String>, String> {
        let created_at = parse_stamp_i64(&workflow.created_at);
        let max_retries = workflow.max_retries.min(i32::MAX as u32) as i32;
        let status = workflow_status_to_str(&workflow.status);
        let texts = StoredTexts::of(workflow);
        let encoded = if texts.encoded { ROW_ENCODED } else { 0 };
        let (free_token, free_until) = free_lease(texts.encoded);
        // Two tries: the conflicting run can finish between the insert
        // and the lookup, which frees the key.
        for _ in 0..2 {
            let outcome = self.pool.with_client(|client| {
                let inserted = client.execute(
                    "INSERT INTO _pylon_workflows
                     (id,name,input,status,created_at,current_step,max_retries,key,
                      encoded,needs_decoder,lease_token,lease_expires_at)
                     VALUES ($1,$2,$3,$4,$5,0,$6,$7,$8,$9,$10,$11)
                     ON CONFLICT DO NOTHING",
                    &[
                        &workflow.id,
                        &texts.name,
                        &texts.input,
                        &status,
                        &created_at,
                        &max_retries,
                        &texts.key,
                        &encoded,
                        &texts.encoded,
                        &free_token,
                        &free_until,
                    ],
                )?;
                if inserted == 1 {
                    return Ok(Some(None));
                }
                let existing = client.query_opt(
                    &format!(
                        "SELECT id FROM _pylon_workflows
                         WHERE name=$1 AND key=$2 AND status NOT IN {TERMINAL}"
                    ),
                    &[&texts.name, &texts.key],
                )?;
                Ok(existing.map(|row| Some(row.get::<_, String>(0))))
            })?;
            if let Some(result) = outcome {
                return Ok(result);
            }
        }
        Err(format!(
            "could not start workflow '{}': key conflict did not resolve",
            workflow.name
        ))
    }

    /// Add an event to a run's inbox without taking the lease. Returns
    /// whether the run is waiting for it right now.
    pub fn push_event(
        &self,
        id: &str,
        event: &str,
        data: &serde_json::Value,
        max_buffered: usize,
    ) -> Result<EventDelivery, String> {
        let now = now_secs_i64();
        let (event, data) = (encode_text(event), encode_json(data));
        let encoded = is_encoded(&event) || data.is_encoded();
        let max_buffered = max_buffered.min(i64::MAX as usize) as i64;
        let outcome = self.pool.with_client(|client| {
            let mut tx = client.transaction()?;
            // FOR UPDATE serializes senders to one run (so two cannot
            // pass the capacity check for the same last slot) and orders
            // this insert against a concurrent cancel: an event never
            // lands after the cancel commits.
            let Some(row) = tx.query_opt(
                "SELECT status, waiting_for, wait_deadline,
                        needs_decoder OR lease_token IS NULL
                            OR lease_token IS NOT DISTINCT FROM decoder_token
                            OR lease_expires_at < $2
                 FROM _pylon_workflows
                 WHERE id=$1 FOR UPDATE",
                &[&id, &now],
            )?
            else {
                return Ok(Err(format!("Workflow '{id}' not found")));
            };
            let status = workflow_status_from_str(row.get::<_, String>(0).as_str());
            let waiting_for: Option<String> = row.get(1);
            let wait_deadline: Option<i64> = row.get(2);
            if status.is_terminal() {
                return Ok(Err(format!(
                    "Workflow is {}; it no longer accepts events",
                    status.api_name()
                )));
            }
            let buffered: i64 = tx
                .query_one(
                    "SELECT COUNT(*) FROM _pylon_workflow_events WHERE workflow_id=$1",
                    &[&id],
                )?
                .get(0);
            if buffered >= max_buffered {
                return Ok(Err(format!(
                    "Workflow has {max_buffered} buffered events; it must consume some before more can be sent"
                )));
            }
            if encoded {
                if !row.get::<_, bool>(3) {
                    return Ok(Err(format!(
                        "Workflow '{id}' runs on an older server that cannot read a NUL \
                         character (U+0000). Send the event again."
                    )));
                }
                // A server that reads the event keeps its lease.
                tx.execute(
                    "UPDATE _pylon_workflows
                     SET needs_decoder=true,
                         lease_token=CASE WHEN lease_token=decoder_token
                             THEN lease_token ELSE '' END,
                         lease_expires_at=$2 + CASE WHEN lease_token=decoder_token
                             THEN lease_expires_at ELSE 0 END
                     WHERE id=$1 AND NOT needs_decoder",
                    &[&id, &SHIFTED_FREE],
                )?;
            }
            tx.execute(
                "INSERT INTO _pylon_workflow_events (workflow_id,event,data,received_at,encoded)
                 VALUES ($1,$2,$3,$4,$5)",
                &[&id, &event, &data, &now, &encoded],
            )?;
            tx.commit()?;
            let delivered = status == WorkflowStatus::WaitingForEvent
                && waiting_for.as_deref() == Some(&*event)
                && wait_deadline.is_none_or(|d| now <= d);
            Ok(Ok(EventDelivery {
                delivered,
                buffered: !delivered,
            }))
        })?;
        outcome
    }

    /// Insert stored events for a run as they were, with their receive
    /// times. Used to copy a SQLite store; [`Self::push_event`] is the path
    /// for new events. Postgres numbers the events again, in the given order.
    pub fn restore_events(&self, id: &str, events: &[BufferedEvent]) -> Result<(), String> {
        if events.is_empty() {
            return Ok(());
        }
        self.pool.with_client(|client| {
            let mut tx = client.transaction()?;
            for event in events {
                let received_at = parse_stamp_i64(&event.received_at);
                let (name, data) = (encode_text(&event.event), encode_json(&event.data));
                let encoded = is_encoded(&name) || data.is_encoded();
                tx.execute(
                    "INSERT INTO _pylon_workflow_events
                     (workflow_id,event,data,received_at,encoded)
                     VALUES ($1,$2,$3,$4,$5)",
                    &[&id, &name, &data, &received_at, &encoded],
                )?;
                if encoded {
                    tx.execute(
                        "UPDATE _pylon_workflows
                         SET needs_decoder=true,lease_token='',lease_expires_at=$2
                         WHERE id=$1 AND NOT needs_decoder",
                        &[&id, &SHIFTED_FREE],
                    )?;
                }
            }
            tx.commit()
        })
    }

    pub fn load_events(&self, id: &str) -> Result<Vec<BufferedEvent>, String> {
        self.pool.with_client(|client| load_events(client, id))
    }

    /// Cancel a run without taking the lease. Returns false when the run
    /// had already finished. The Cancelled status fences later writes
    /// from a driver that still holds the lease (see `save_inner`).
    pub fn cancel(&self, id: &str, reason: Option<&str>, now: u64) -> Result<bool, String> {
        let now = now.min(i64::MAX as u64) as i64;
        let reason = reason.map(encode_text);
        let encoded = if reason.as_deref().is_some_and(is_encoded) {
            REASON_ENCODED
        } else {
            0
        };
        let outcome = self.pool.with_client(|client| {
            let changed = client.execute(
                &format!(
                    "UPDATE _pylon_workflows
                     SET status='Cancelled',completed_at=$2,cancel_reason=$3,
                         waiting_for=NULL,wait_deadline=NULL,wake_at=NULL,
                         encoded=encoded | $4,version=version+1
                     WHERE id=$1 AND status NOT IN {TERMINAL}"
                ),
                &[&id, &now, &reason, &encoded],
            )?;
            if changed == 1 {
                return Ok(Ok(true));
            }
            let exists = client
                .query_opt("SELECT 1 FROM _pylon_workflows WHERE id=$1", &[&id])?
                .is_some();
            Ok(if exists {
                Ok(false)
            } else {
                Err(format!("Workflow '{id}' not found"))
            })
        })?;
        outcome
    }

    pub fn list_filtered(
        &self,
        filter: &WorkflowFilter,
        limit: usize,
        include_steps: bool,
    ) -> Result<Vec<WorkflowInstance>, String> {
        let (status, active) = match &filter.status {
            Some(StatusFilter::Is(s)) => (Some(workflow_status_to_str(s)), false),
            Some(StatusFilter::Active) => (None, true),
            None => (None, false),
        };
        let limit = limit.min(i64::MAX as usize) as i64;
        let name = filter.name.as_deref().map(encode_text);
        let key = filter.key.as_deref().map(encode_text);
        self.pool.with_client(|client| {
            let rows = client.query(
                &format!(
                    "SELECT {WORKFLOW_COLUMNS} FROM _pylon_workflows
                     WHERE ($1::TEXT IS NULL OR status=$1)
                       AND (NOT $2 OR status NOT IN {TERMINAL})
                       AND ($3::TEXT IS NULL OR name=$3)
                       AND ($4::TEXT IS NULL OR key=$4)
                     ORDER BY created_at DESC, id DESC
                     LIMIT $5"
                ),
                &[&status, &active, &name, &key, &limit],
            )?;
            let mut workflows: Vec<_> = rows.iter().map(row_to_workflow).collect();
            load_history(client, &mut workflows, include_steps, true)?;
            Ok(workflows)
        })
    }

    /// Whether the run has work right now: runnable, a sleep that is due,
    /// or a wait that timed out or has a matching buffered event.
    pub fn has_due_work(&self, id: &str, now: u64) -> Result<bool, String> {
        let now = now.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .query_opt(
                    "SELECT 1 FROM _pylon_workflows w WHERE w.id=$1 AND (
                         w.status IN ('Pending','Running')
                         OR (w.status='Sleeping' AND (w.wake_at IS NULL OR w.wake_at <= $2))
                         OR (w.status='WaitingForEvent' AND (
                             (w.wait_deadline IS NOT NULL AND w.wait_deadline <= $2)
                             OR EXISTS (SELECT 1 FROM _pylon_workflow_events e
                                        WHERE e.workflow_id=w.id AND e.event=w.waiting_for
                                   AND (w.wait_deadline IS NULL OR e.received_at <= w.wait_deadline)))))",
                    &[&id, &now],
                )
                .map(|row| row.is_some())
        })
    }

    /// Waiting runs whose timeout passed or that have a matching
    /// buffered event.
    pub fn due_wait_ids(&self, now: u64) -> Result<Vec<String>, String> {
        let now = now.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .query(
                    "SELECT w.id FROM _pylon_workflows w
                     WHERE w.status='WaitingForEvent' AND (
                         (w.wait_deadline IS NOT NULL AND w.wait_deadline <= $1)
                         OR EXISTS (SELECT 1 FROM _pylon_workflow_events e
                                    WHERE e.workflow_id=w.id AND e.event=w.waiting_for
                                   AND (w.wait_deadline IS NULL OR e.received_at <= w.wait_deadline)))",
                    &[&now],
                )
                .map(|rows| rows.into_iter().map(|row| row.get(0)).collect())
        })
    }

    pub fn due_sleeping_ids(&self, now: u64) -> Result<Vec<String>, String> {
        let now = now.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .query(
                    "SELECT id FROM _pylon_workflows
                     WHERE status='Sleeping' AND wake_at IS NOT NULL AND wake_at <= $1",
                    &[&now],
                )
                .map(|rows| rows.into_iter().map(|row| row.get(0)).collect())
        })
    }

    pub fn runnable_ids(&self) -> Result<Vec<String>, String> {
        self.pool.with_client(|client| {
            client
                .query(
                    "SELECT id FROM _pylon_workflows
                     WHERE status IN ('Pending','Running')",
                    &[],
                )
                .map(|rows| rows.into_iter().map(|row| row.get(0)).collect())
        })
    }

    pub fn try_acquire(&self, id: &str, token: &str, lease_secs: u64) -> Result<bool, String> {
        let lease_secs = lease_secs.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .execute(
                    &format!(
                        "UPDATE _pylon_workflows
                         SET lease_owner=$2,lease_token=$3,decoder_token=$3,
                             lease_expires_at=
                                 EXTRACT(EPOCH FROM clock_timestamp())::BIGINT+$4+{LEASE_SHIFT}
                         WHERE id=$1 AND (
                             lease_token IS NULL OR
                             lease_expires_at-{LEASE_SHIFT}
                                 < EXTRACT(EPOCH FROM clock_timestamp())::BIGINT
                         )"
                    ),
                    &[&id, &self.owner, &token, &lease_secs],
                )
                .map(|n| n == 1)
        })
    }

    pub fn heartbeat(&self, id: &str, token: &str, lease_secs: u64) -> Result<bool, String> {
        let lease_secs = lease_secs.min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .execute(
                    &format!(
                        "UPDATE _pylon_workflows
                         SET lease_expires_at=
                             EXTRACT(EPOCH FROM clock_timestamp())::BIGINT+$3+{LEASE_SHIFT}
                         WHERE id=$1 AND lease_token=$2"
                    ),
                    &[&id, &token, &lease_secs],
                )
                .map(|n| n == 1)
        })
    }

    pub fn release(&self, id: &str, token: &str) -> Result<bool, String> {
        self.pool.with_client(|client| {
            client
                .execute(
                    "UPDATE _pylon_workflows
                     SET lease_owner=NULL,decoder_token=NULL,
                         lease_token=CASE WHEN needs_decoder THEN '' END,
                         lease_expires_at=CASE WHEN needs_decoder THEN $3::BIGINT END
                     WHERE id=$1 AND lease_token=$2",
                    &[&id, &token, &SHIFTED_FREE],
                )
                .map(|n| n == 1)
        })
    }

    pub fn cleanup_terminal(&self, max_age_secs: u64) -> Result<usize, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let cutoff = now.saturating_sub(max_age_secs).min(i64::MAX as u64) as i64;
        self.pool.with_client(|client| {
            client
                .execute(
                    "DELETE FROM _pylon_workflows
                     WHERE status IN ('Completed','Failed','Cancelled')
                       AND completed_at IS NOT NULL AND completed_at < $1",
                    &[&cutoff],
                )
                .map(|n| n as usize)
        })
    }
}

/// Postgres does not store U+0000 in TEXT or JSONB. A text with one is stored
/// as `ENCODED` and the text, with U+0000 as `ESCAPE` and `0`, and `ESCAPE` as
/// `ESCAPE` and `1`. Other text is stored as it is. The `encoded` column of a
/// row says whether to look for `ENCODED`: older servers stored every text as
/// it is and leave the column at its default.
const ENCODED: &str = "\u{FDD0}nul:";
const ESCAPE: char = '\u{FDD0}';

fn needs_encoding(text: &str) -> bool {
    text.contains('\0') || is_encoded(text)
}

fn is_encoded(text: &str) -> bool {
    text.starts_with(ENCODED)
}

fn step_needs_encoding(step: &StepResult) -> bool {
    needs_encoding(&step.name)
        || step.error.as_deref().is_some_and(needs_encoding)
        || step.output.as_ref().is_some_and(json_needs_encoding)
}

/// The lease columns of a new run that no server holds.
fn free_lease(needs_decoder: bool) -> (Option<&'static str>, Option<i64>) {
    if needs_decoder {
        (Some(""), Some(SHIFTED_FREE))
    } else {
        (None, None)
    }
}

fn encode_text(text: &str) -> Cow<'_, str> {
    if !needs_encoding(text) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + ENCODED.len() + 8);
    out.push_str(ENCODED);
    for c in text.chars() {
        match c {
            '\0' => out.extend([ESCAPE, '0']),
            ESCAPE => out.extend([ESCAPE, '1']),
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// `encoded` is the column of the row that holds the text.
fn decode_text(text: String, encoded: bool) -> String {
    let Some(text) = text.strip_prefix(ENCODED).filter(|_| encoded) else {
        return text;
    };
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let decoded = match (c, chars.peek()) {
            (ESCAPE, Some('0')) => '\0',
            (ESCAPE, Some('1')) => ESCAPE,
            _ => {
                out.push(c);
                continue;
            }
        };
        chars.next();
        out.push(decoded);
    }
    out
}

/// A JSON parameter. `Cow<Value>` has no `ToSql` of its own.
#[derive(Debug)]
struct JsonParam<'a>(Cow<'a, Value>);

impl JsonParam<'_> {
    fn is_encoded(&self) -> bool {
        matches!(self.0, Cow::Owned(_))
    }
}

impl postgres::types::ToSql for JsonParam<'_> {
    fn to_sql(
        &self,
        ty: &postgres::types::Type,
        out: &mut bytes::BytesMut,
    ) -> Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        self.0.as_ref().to_sql(ty, out)
    }

    fn accepts(ty: &postgres::types::Type) -> bool {
        <Value as postgres::types::ToSql>::accepts(ty)
    }

    postgres::types::to_sql_checked!();
}

fn json_needs_encoding(value: &Value) -> bool {
    match value {
        Value::String(s) => needs_encoding(s),
        Value::Array(items) => items.iter().any(json_needs_encoding),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| needs_encoding(k) || json_needs_encoding(v)),
        _ => false,
    }
}

fn encode_json(value: &Value) -> JsonParam<'_> {
    if json_needs_encoding(value) {
        let encode = |s: String| encode_text(&s).into_owned();
        JsonParam(Cow::Owned(map_strings(value.clone(), &encode)))
    } else {
        JsonParam(Cow::Borrowed(value))
    }
}

fn decode_json(value: Value, encoded: bool) -> Value {
    if encoded {
        map_strings(value, &|text| decode_text(text, true))
    } else {
        value
    }
}

/// `value` with `f` applied to each string and object key.
fn map_strings(value: Value, f: &dyn Fn(String) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(f(s)),
        Value::Array(items) => items.into_iter().map(|v| map_strings(v, f)).collect(),
        Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| (f(k), map_strings(v, f)))
            .collect(),
        other => other,
    }
}

/// The values of a run as they are stored.
struct StoredTexts<'a> {
    name: Cow<'a, str>,
    input: JsonParam<'a>,
    output: Option<JsonParam<'a>>,
    error: Option<Cow<'a, str>>,
    waiting_for: Option<Cow<'a, str>>,
    key: Option<Cow<'a, str>>,
    cancel_reason: Option<Cow<'a, str>>,
    /// One of the values is encoded.
    encoded: bool,
}

impl<'a> StoredTexts<'a> {
    fn of(workflow: &'a WorkflowInstance) -> Self {
        let mut texts = Self {
            name: encode_text(&workflow.name),
            input: encode_json(&workflow.input),
            output: workflow.output.as_ref().map(encode_json),
            error: workflow.error.as_deref().map(encode_text),
            waiting_for: workflow.waiting_for.as_deref().map(encode_text),
            key: workflow.key.as_deref().map(encode_text),
            cancel_reason: workflow.cancel_reason.as_deref().map(encode_text),
            encoded: false,
        };
        let optional = [
            &texts.error,
            &texts.waiting_for,
            &texts.key,
            &texts.cancel_reason,
        ];
        texts.encoded = is_encoded(&texts.name)
            || texts.input.is_encoded()
            || texts.output.as_ref().is_some_and(JsonParam::is_encoded)
            || optional
                .iter()
                .any(|t| t.as_deref().is_some_and(is_encoded));
        texts
    }
}

/// Whether Postgres refuses the value of a statement, so that the same
/// statement fails each time: a bad or too large value, or a constraint.
fn refuses_value(e: &postgres::Error) -> bool {
    match e.code() {
        Some(state) => ["22", "23", "54"].contains(&&state.code()[..2]),
        // The client could not write the value into a message.
        None => {
            let text = e.to_string();
            text.starts_with("error serializing parameter")
                || text.starts_with("error encoding message")
        }
    }
}

const STEP_BATCH_ROWS: usize = 256;
const STEP_BATCH_BYTES: usize = 1024 * 1024;

fn load_status_counts<C: pylon_storage::pg_exec::PgConn>(
    client: &mut C,
) -> Result<WorkflowCounts, postgres::Error> {
    let mut counts = WorkflowCounts::default();
    for row in client.query(
        "SELECT status, COUNT(*) FROM _pylon_workflows GROUP BY status",
        &[],
    )? {
        counts.add(
            &workflow_status_from_str(row.get(0)),
            row.get::<_, i64>(1) as u64,
        );
    }
    Ok(counts)
}

fn insert_steps<C: pylon_storage::pg_exec::PgConn>(
    tx: &mut C,
    workflow_id: &str,
    steps: &[StepResult],
) -> Result<(), postgres::Error> {
    let mut start = 0;
    let mut bytes = 0usize;
    for (index, step) in steps.iter().enumerate() {
        struct CountBytes(usize);
        impl std::io::Write for CountBytes {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.saturating_add(bytes.len());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut size = CountBytes(
            workflow_id
                .len()
                .saturating_add(step.step_id.len())
                .saturating_add(step.name.len())
                .saturating_add(step.error.as_ref().map_or(0, String::len))
                .saturating_add(128),
        );
        if let Some(output) = &step.output {
            serde_json::to_writer(&mut size, output).expect("counting JSON bytes cannot fail");
        }
        if index > start
            && (index - start == STEP_BATCH_ROWS || bytes.saturating_add(size.0) > STEP_BATCH_BYTES)
        {
            insert_step_batch(tx, workflow_id, start, &steps[start..index])?;
            start = index;
            bytes = 0;
        }
        bytes = bytes.saturating_add(size.0);
    }
    if start < steps.len() {
        insert_step_batch(tx, workflow_id, start, &steps[start..])?;
    }
    Ok(())
}

fn insert_step_batch<C: pylon_storage::pg_exec::PgConn>(
    tx: &mut C,
    workflow_id: &str,
    start: usize,
    steps: &[StepResult],
) -> Result<(), postgres::Error> {
    use std::fmt::Write;
    let converted: Vec<_> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            (
                start.saturating_add(i).min(i64::MAX as usize) as i64,
                step_status_to_str(&step.status),
                step.started_at.as_deref().map(parse_stamp_i64),
                step.completed_at.as_deref().map(parse_stamp_i64),
                step.duration_ms.map(|v| v.min(i64::MAX as u64) as i64),
                step.retry_count.min(i32::MAX as u32) as i32,
                encode_text(&step.name),
                step.output.as_ref().map(encode_json),
                step.error.as_deref().map(encode_text),
                step_needs_encoding(step),
            )
        })
        .collect();
    let mut sql = String::from(
        "INSERT INTO _pylon_workflow_steps
         (workflow_id,step_index,step_id,name,status,output,error,started_at,
          completed_at,duration_ms,retry_count,encoded) VALUES ",
    );
    let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> =
        Vec::with_capacity(steps.len() * 12);
    for (i, (step, converted)) in steps.iter().zip(&converted).enumerate() {
        let (
            index,
            status,
            started_at,
            completed_at,
            duration_ms,
            retry_count,
            name,
            output,
            error,
            encoded,
        ) = converted;
        if i > 0 {
            sql.push(',');
        }
        sql.push('(');
        for column in 0..12 {
            if column > 0 {
                sql.push(',');
            }
            write!(sql, "${}", i * 12 + column + 1).unwrap();
        }
        sql.push(')');
        params.extend_from_slice(&[
            &workflow_id,
            index,
            &step.step_id,
            name,
            status,
            output,
            error,
            started_at,
            completed_at,
            duration_ms,
            retry_count,
            encoded,
        ]);
    }
    tx.execute(&sql, &params)?;
    Ok(())
}

fn load_history<C: pylon_storage::pg_exec::PgConn>(
    client: &mut C,
    workflows: &mut [WorkflowInstance],
    include_steps: bool,
    include_events: bool,
) -> Result<(), postgres::Error> {
    // Bound recovery reads as well as the paginated list path.
    for workflows in workflows.chunks_mut(1000) {
        let ids: Vec<_> = workflows
            .iter()
            .map(|workflow| workflow.id.clone())
            .collect();
        let indexes: HashMap<_, _> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        if include_steps {
            for workflow in workflows.iter_mut() {
                workflow.steps.clear();
            }
            client.query_each(
                "SELECT step_id,name,status,output,error,started_at,completed_at,
                    duration_ms,retry_count,encoded,workflow_id
             FROM _pylon_workflow_steps WHERE workflow_id = ANY($1::text[])
             ORDER BY workflow_id,step_index",
                &[&ids],
                &mut |row| {
                    let id: &str = row.get(10);
                    if let Some(&index) = indexes.get(id) {
                        workflows[index].steps.push(row_to_step(&row));
                    }
                },
            )?;
        }
        if include_events {
            for workflow in workflows.iter_mut() {
                workflow.pending_events.clear();
            }
            client.query_each(
                "SELECT seq,event,data,received_at,encoded,workflow_id FROM _pylon_workflow_events
             WHERE workflow_id = ANY($1::text[]) ORDER BY workflow_id,seq",
                &[&ids],
                &mut |row| {
                    let id: &str = row.get(5);
                    if let Some(&index) = indexes.get(id) {
                        workflows[index].pending_events.push(row_to_event(&row));
                    }
                },
            )?;
        }
    }
    Ok(())
}

fn load_steps(
    client: &mut postgres::Client,
    workflow_id: &str,
) -> Result<Vec<StepResult>, postgres::Error> {
    client
        .query(
            "SELECT step_id,name,status,output,error,started_at,completed_at,
                    duration_ms,retry_count,encoded
             FROM _pylon_workflow_steps WHERE workflow_id=$1 ORDER BY step_index",
            &[&workflow_id],
        )
        .map(|rows| rows.iter().map(row_to_step).collect())
}

fn load_events(
    client: &mut postgres::Client,
    workflow_id: &str,
) -> Result<Vec<BufferedEvent>, postgres::Error> {
    client
        .query(
            "SELECT seq,event,data,received_at,encoded FROM _pylon_workflow_events
             WHERE workflow_id=$1 ORDER BY seq",
            &[&workflow_id],
        )
        .map(|rows| rows.iter().map(row_to_event).collect())
}

fn row_to_event(row: &postgres::Row) -> BufferedEvent {
    let encoded = row.get(4);
    BufferedEvent {
        seq: row.get::<_, i64>(0).max(0) as u64,
        event: decode_text(row.get(1), encoded),
        data: decode_json(row.get(2), encoded),
        received_at: stamp(row.get(3)),
    }
}

fn now_secs_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn row_to_workflow(row: &postgres::Row) -> WorkflowInstance {
    let flags: i16 = row.get(16);
    let encoded = flags & ROW_ENCODED != 0;
    let text = |text| decode_text(text, encoded);
    let json = |json| decode_json(json, encoded);
    WorkflowInstance {
        id: row.get(0),
        name: text(row.get(1)),
        input: json(row.get(2)),
        status: workflow_status_from_str(row.get::<_, String>(3).as_str()),
        output: row.get::<_, Option<_>>(4).map(json),
        error: row.get::<_, Option<_>>(5).map(text),
        created_at: stamp(row.get(6)),
        started_at: row.get::<_, Option<i64>>(7).map(stamp),
        completed_at: row.get::<_, Option<i64>>(8).map(stamp),
        wake_at: row.get::<_, Option<i64>>(9).map(|v| v.max(0) as u64),
        waiting_for: row.get::<_, Option<_>>(10).map(text),
        current_step: row.get::<_, i64>(11).max(0) as usize,
        max_retries: row.get::<_, i32>(12).max(0) as u32,
        steps: Vec::new(),
        key: row.get::<_, Option<_>>(13).map(text),
        wait_deadline: row.get::<_, Option<i64>>(14).map(|v| v.max(0) as u64),
        pending_events: Vec::new(),
        cancel_reason: row
            .get::<_, Option<_>>(15)
            .map(|text| decode_text(text, flags != 0)),
        consumed_events: Vec::new(),
    }
}

fn row_to_step(row: &postgres::Row) -> StepResult {
    let encoded = row.get(9);
    StepResult {
        step_id: row.get(0),
        name: decode_text(row.get(1), encoded),
        status: step_status_from_str(row.get::<_, String>(2).as_str()),
        output: row.get::<_, Option<_>>(3).map(|v| decode_json(v, encoded)),
        error: row.get::<_, Option<_>>(4).map(|v| decode_text(v, encoded)),
        started_at: row.get::<_, Option<i64>>(5).map(stamp),
        completed_at: row.get::<_, Option<i64>>(6).map(stamp),
        duration_ms: row.get::<_, Option<i64>>(7).map(|v| v.max(0) as u64),
        retry_count: row.get::<_, i32>(8).max(0) as u32,
    }
}

fn workflow_status_from_str(value: &str) -> WorkflowStatus {
    match value {
        "Running" => WorkflowStatus::Running,
        "Sleeping" => WorkflowStatus::Sleeping,
        "WaitingForEvent" => WorkflowStatus::WaitingForEvent,
        "Completed" => WorkflowStatus::Completed,
        "Failed" => WorkflowStatus::Failed,
        "Cancelled" => WorkflowStatus::Cancelled,
        _ => WorkflowStatus::Pending,
    }
}

fn workflow_status_to_str(value: &WorkflowStatus) -> &'static str {
    match value {
        WorkflowStatus::Pending => "Pending",
        WorkflowStatus::Running => "Running",
        WorkflowStatus::Sleeping => "Sleeping",
        WorkflowStatus::WaitingForEvent => "WaitingForEvent",
        WorkflowStatus::Completed => "Completed",
        WorkflowStatus::Failed => "Failed",
        WorkflowStatus::Cancelled => "Cancelled",
    }
}

fn step_status_from_str(value: &str) -> StepStatus {
    match value {
        "Running" => StepStatus::Running,
        "Completed" => StepStatus::Completed,
        "Failed" => StepStatus::Failed,
        "Skipped" => StepStatus::Skipped,
        _ => StepStatus::Pending,
    }
}

fn step_status_to_str(value: &StepStatus) -> &'static str {
    match value {
        StepStatus::Pending => "Pending",
        StepStatus::Running => "Running",
        StepStatus::Completed => "Completed",
        StepStatus::Failed => "Failed",
        StepStatus::Skipped => "Skipped",
    }
}

fn parse_stamp_i64(value: &str) -> i64 {
    value
        .trim_end_matches('Z')
        .parse::<u64>()
        .unwrap_or(0)
        .min(i64::MAX as u64) as i64
}

fn stamp(value: i64) -> String {
    format!("{}Z", value.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_pool() -> Option<Arc<PgPool>> {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return None;
        };
        Some(PgPool::connect(&url, 2, Duration::from_secs(5)).expect("test Postgres pool"))
    }

    fn test_workflow(id: String) -> WorkflowInstance {
        WorkflowInstance {
            id,
            name: "distributed-test".into(),
            input: serde_json::json!({"value": 1}),
            status: WorkflowStatus::Running,
            steps: vec![StepResult {
                step_id: "step_0".into(),
                name: "first".into(),
                status: StepStatus::Completed,
                output: Some(serde_json::json!({"done": true})),
                error: None,
                started_at: Some("1Z".into()),
                completed_at: Some("2Z".into()),
                duration_ms: Some(1000),
                retry_count: 0,
            }],
            output: None,
            error: None,
            created_at: "1Z".into(),
            started_at: Some("1Z".into()),
            completed_at: None,
            wake_at: None,
            waiting_for: None,
            current_step: 1,
            max_retries: 3,
            key: None,
            wait_deadline: None,
            pending_events: Vec::new(),
            cancel_reason: None,
            consumed_events: Vec::new(),
        }
    }

    #[test]
    fn stored_text_round_trips() {
        for text in [
            "",
            "plain",
            "a\0b",
            "\0\0",
            "\u{FDD0}",
            "\u{FDD0}0\0\u{FDD0}1",
            "\u{FDD0}nul:a",
            "\u{FDD0}nul:\0",
        ] {
            let stored = encode_text(text);
            assert!(!stored.contains('\0'));
            assert_eq!(decode_text(stored.into_owned(), true), text);
            // A row that an older server stored.
            assert_eq!(decode_text(text.into(), false), text);
        }
        assert_eq!(encode_text("\u{FDD0}0"), "\u{FDD0}0");
        assert!(matches!(encode_text("plain"), Cow::Borrowed(_)));
        let json = serde_json::json!({ "k\0": ["a\0", { "b": "\u{FDD0}0" }], "n": 1.5 });
        let stored = encode_json(&json).0.into_owned();
        assert!(!stored.to_string().contains("\\u0000"));
        assert_eq!(decode_json(stored, true), json);
        assert_eq!(decode_json(json.clone(), false), json);
        assert!(matches!(
            encode_json(&serde_json::json!([1])).0,
            Cow::Borrowed(_)
        ));
    }

    /// What a 0.22.110 server runs to take a run.
    fn old_server_takes(pool: &PgPool, id: &str) -> bool {
        pool.with_client(|client| {
            client.execute(
                "UPDATE _pylon_workflows
                 SET lease_owner='old',lease_token='old',
                     lease_expires_at=EXTRACT(EPOCH FROM clock_timestamp())::BIGINT+30
                 WHERE id=$1 AND (lease_token IS NULL OR
                     lease_expires_at < EXTRACT(EPOCH FROM clock_timestamp())::BIGINT)",
                &[&id],
            )
        })
        .unwrap()
            == 1
    }

    #[test]
    fn a_run_of_an_older_server_reads_back_unchanged() {
        let Some(pool) = test_pool() else {
            return;
        };
        let id = format!("wf_{}", pylon_cluster::new_instance_id());
        let store = PgWorkflowStore::open(Arc::clone(&pool), "new".into()).unwrap();
        let text = "\u{FDD0}0\u{FDD0}1";
        let input = serde_json::json!({ text: [text] });
        // The columns that 0.22.110 writes.
        pool.with_client(|client| {
            client.execute(
                "INSERT INTO _pylon_workflows (id,name,input,status,output,error,created_at,
                     waiting_for,key,cancel_reason)
                 VALUES ($1,$2,$3,'WaitingForEvent',$3,$2,1,$2,$1::TEXT || $2::TEXT,$2)",
                &[&id, &text, &input],
            )?;
            client.execute(
                "INSERT INTO _pylon_workflow_steps
                     (workflow_id,step_index,step_id,name,status,output,error)
                 VALUES ($1,0,'s',$2,'Completed',$3,$2)",
                &[&id, &text, &input],
            )?;
            client.execute(
                "INSERT INTO _pylon_workflow_events (workflow_id,event,data,received_at)
                 VALUES ($1,$2,$3,1)",
                &[&id, &text, &input],
            )
        })
        .unwrap();
        let check = |waits: bool| {
            let run = store.load(&id).unwrap().unwrap();
            assert_eq!(run.name, text);
            assert_eq!((&run.input, run.output.as_ref()), (&input, Some(&input)));
            for value in [&run.error, &run.cancel_reason] {
                assert_eq!(value.as_deref(), Some(text));
            }
            assert_eq!(run.key.as_deref(), Some(&*format!("{id}{text}")));
            assert_eq!(run.waiting_for.is_some(), waits);
            assert_eq!(run.steps[0].name, text);
            assert_eq!(run.steps[0].output.as_ref(), Some(&input));
            assert_eq!(run.pending_events[0].event, text);
            assert_eq!(run.pending_events[0].data, input);
            run
        };
        let mut run = check(true);
        // Saved by this server, it still reads the same, here and there.
        store.save(&run).unwrap();
        check(true);
        assert!(store.has_due_work(&id, 2).unwrap());
        assert!(old_server_takes(&pool, &id));
        assert!(!store.try_acquire(&id, "new", 30).unwrap());
        assert!(store.release(&id, "old").unwrap());
        // With a NUL in it, too.
        run.waiting_for = None;
        run.steps.push(StepResult {
            name: "\0".into(),
            ..run.steps[0].clone()
        });
        store.save(&run).unwrap();
        assert_eq!(check(false).steps[1].name, "\0");
        store.cancel(&id, Some("x"), 1).unwrap();
        assert_eq!(check_reason(&store, &id), "x");
    }

    fn check_reason(store: &PgWorkflowStore, id: &str) -> String {
        store.load(id).unwrap().unwrap().cancel_reason.unwrap()
    }

    #[test]
    fn an_older_server_does_not_take_a_run_that_it_cannot_read() {
        let Some(pool) = test_pool() else {
            return;
        };
        let store = PgWorkflowStore::open(Arc::clone(&pool), "new".into()).unwrap();
        let new_run = || {
            let mut run = test_workflow(format!("wf_{}", pylon_cluster::new_instance_id()));
            run.status = WorkflowStatus::Pending;
            run
        };
        let nul = serde_json::json!("a\0");
        // Only this server takes it: free, leased, after a crash, released.
        let only_here = |id: &str| {
            assert!(!old_server_takes(&pool, id));
            assert!(store.try_acquire(id, "t1", 30).unwrap());
            assert!(!store.try_acquire(id, "t2", 30).unwrap());
            assert!(store.heartbeat(id, "t1", 30).unwrap());
            assert!(!old_server_takes(&pool, id));
            assert!(!store.try_acquire(id, "t2", 30).unwrap());
            assert!(store.heartbeat(id, "t1", 0).unwrap());
            std::thread::sleep(Duration::from_millis(1100));
            assert!(!old_server_takes(&pool, id));
            assert!(store.try_acquire(id, "t2", 30).unwrap());
            assert!(store.release(id, "t2").unwrap());
            assert!(!old_server_takes(&pool, id));
            assert!(store.try_acquire(id, "t3", 30).unwrap());
        };

        // The value is there from the start.
        let mut run = new_run();
        run.input = nul.clone();
        store.insert_new(&run).unwrap();
        only_here(&run.id);

        // A step gives the value.
        let mut run = new_run();
        store.insert_new(&run).unwrap();
        assert!(store.try_acquire(&run.id, "t0", 30).unwrap());
        run.steps[0].output = Some(nul.clone());
        store.save_owned(&run, "t0").unwrap();
        assert!(!store.try_acquire(&run.id, "t1", 30).unwrap());
        assert!(store.release(&run.id, "t0").unwrap());
        only_here(&run.id);

        // An event brings the value.
        let run = new_run();
        store.insert_new(&run).unwrap();
        assert!(store.try_acquire(&run.id, "t0", 30).unwrap());
        store.push_event(&run.id, "e", &nul, 10).unwrap();
        assert!(!store.try_acquire(&run.id, "t1", 30).unwrap());
        assert!(store.release(&run.id, "t0").unwrap());
        only_here(&run.id);
        assert_eq!(
            store.load(&run.id).unwrap().unwrap().pending_events[0].data,
            nul
        );

        // While an older server runs it, such an event is refused.
        let run = new_run();
        store.insert_new(&run).unwrap();
        assert!(old_server_takes(&pool, &run.id));
        assert!(store.push_event(&run.id, "e", &nul, 10).is_err());
        store
            .push_event(&run.id, "e", &serde_json::json!("a"), 10)
            .unwrap();
        assert!(store.release(&run.id, "old").unwrap());
        store.push_event(&run.id, "e", &nul, 10).unwrap();
        only_here(&run.id);
    }

    struct CountingReads<'a> {
        client: &'a mut postgres::Client,
        queries: usize,
    }

    impl pylon_storage::pg_exec::PgConn for CountingReads<'_> {
        fn execute(
            &mut self,
            _: &str,
            _: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<u64, postgres::Error> {
            panic!("history reads must not write");
        }
        fn query(
            &mut self,
            _: &str,
            _: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<Vec<postgres::Row>, postgres::Error> {
            panic!("history reads must stream rows");
        }
        fn query_opt(
            &mut self,
            _: &str,
            _: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<Option<postgres::Row>, postgres::Error> {
            panic!("history reads must use a batch");
        }
        fn query_each(
            &mut self,
            sql: &str,
            params: &[&(dyn postgres::types::ToSql + Sync)],
            visit: &mut dyn FnMut(postgres::Row),
        ) -> Result<(), postgres::Error> {
            self.queries += 1;
            pylon_storage::pg_exec::PgConn::query_each(self.client, sql, params, visit)
        }
    }

    #[test]
    fn list_batches_history_and_preserves_child_order() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let store = PgWorkflowStore::open(Arc::clone(&pool), format!("list_{suffix}")).unwrap();
        let name = format!("list_{suffix}");
        let mut ids = Vec::new();
        for i in 0..12 {
            let mut workflow = test_workflow(format!("wf_{suffix}_{i:02}"));
            workflow.name = name.clone();
            workflow.created_at = format!("{}Z", i / 2);
            let step = workflow.steps[0].clone();
            workflow.steps = (0..i % 3)
                .map(|n| StepResult {
                    step_id: format!("step_{n}"),
                    output: Some(serde_json::json!({"workflow":i,"step":n})),
                    ..step.clone()
                })
                .collect();
            store.save(&workflow).unwrap();
            ids.push(workflow.id);
        }
        for round in 0..3 {
            for (i, id) in ids.iter().enumerate() {
                if i % 4 > round {
                    store
                        .restore_events(
                            id,
                            &[BufferedEvent {
                                seq: 0,
                                event: format!("event_{round}"),
                                data: serde_json::json!({"workflow":i,"round":round}),
                                received_at: format!("{round}Z"),
                            }],
                        )
                        .unwrap();
                }
            }
        }
        for include_steps in [false, true] {
            let rows = store
                .list_filtered(
                    &WorkflowFilter {
                        name: Some(name.clone()),
                        ..Default::default()
                    },
                    8,
                    include_steps,
                )
                .unwrap();
            assert_eq!(
                rows.iter().map(|row| &row.id).collect::<Vec<_>>(),
                ids.iter().rev().take(8).collect::<Vec<_>>()
            );
            for row in &rows {
                let mut expected = store.load(&row.id).unwrap().unwrap();
                if !include_steps {
                    expected.steps.clear();
                }
                assert_eq!(
                    serde_json::to_value(row).unwrap(),
                    serde_json::to_value(expected).unwrap()
                );
            }
            pool.with_client(|client| {
                let mut counter = CountingReads { client, queries: 0 };
                let mut copies = rows.clone();
                load_history(&mut counter, &mut copies, include_steps, true)?;
                assert_eq!(counter.queries, 1 + usize::from(include_steps));
                assert_eq!(
                    serde_json::to_value(copies).unwrap(),
                    serde_json::to_value(&rows).unwrap()
                );
                load_history(&mut counter, &mut [], include_steps, true)?;
                assert_eq!(counter.queries, 1 + usize::from(include_steps));
                Ok(())
            })
            .unwrap();
        }
        let recovery_rows: Vec<_> = store
            .list(Some("Running"))
            .unwrap()
            .into_iter()
            .filter(|row| row.name == name)
            .collect();
        assert_eq!(recovery_rows.len(), ids.len());
        for row in recovery_rows {
            let mut expected = store.load(&row.id).unwrap().unwrap();
            expected.pending_events.clear();
            assert_eq!(
                serde_json::to_value(row).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        pool.with_client(|client| {
            let mut missing: Vec<_> = (0..1001)
                .map(|i| test_workflow(format!("missing_{suffix}_{i}")))
                .collect();
            let mut counter = CountingReads { client, queries: 0 };
            load_history(&mut counter, &mut missing, true, true)?;
            assert_eq!(counter.queries, 4);
            assert!(missing
                .iter()
                .all(|workflow| workflow.steps.is_empty() && workflow.pending_events.is_empty()));
            counter.client.execute(
                "DELETE FROM _pylon_workflows WHERE id = ANY($1::text[])",
                &[&ids],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn status_counts_need_only_the_status_column() {
        let Some(pool) = test_pool() else {
            return;
        };
        pool.with_client(|client| {
            let mut tx = client.transaction()?;
            tx.batch_execute("CREATE TEMP TABLE _pylon_workflows (status TEXT NOT NULL) ON COMMIT DROP")?;
            assert_eq!(load_status_counts(&mut tx)?, WorkflowCounts::default());
            for (i, status) in ["Pending", "Running", "WaitingForEvent", "Sleeping", "Completed", "Failed", "Cancelled"].iter().enumerate() {
                tx.execute("INSERT INTO _pylon_workflows (status) SELECT $1 FROM generate_series(1, $2)", &[status, &((i + 1) as i32)])?;
            }
            assert_eq!(serde_json::to_value(load_status_counts(&mut tx)?).unwrap(), serde_json::json!({"pending":1,"running":2,"waiting":3,"sleeping":4,"completed":5,"failed":6,"cancelled":7}));
            tx.rollback()
        }).unwrap();
    }

    #[test]
    fn step_batches_bound_rows_and_payloads() {
        #[derive(Default)]
        struct BatchSizes(Vec<usize>);
        impl pylon_storage::pg_exec::PgConn for BatchSizes {
            fn execute(
                &mut self,
                _: &str,
                params: &[&(dyn postgres::types::ToSql + Sync)],
            ) -> Result<u64, postgres::Error> {
                let rows = params.len() / 12;
                self.0.push(rows);
                Ok(rows as u64)
            }
            fn query(
                &mut self,
                _: &str,
                _: &[&(dyn postgres::types::ToSql + Sync)],
            ) -> Result<Vec<postgres::Row>, postgres::Error> {
                panic!("unexpected read")
            }
            fn query_opt(
                &mut self,
                _: &str,
                _: &[&(dyn postgres::types::ToSql + Sync)],
            ) -> Result<Option<postgres::Row>, postgres::Error> {
                panic!("unexpected read")
            }
        }
        let step = test_workflow("batch".into()).steps.remove(0);
        let mut sizes = BatchSizes::default();
        insert_steps(&mut sizes, "batch", &[]).unwrap();
        assert!(sizes.0.is_empty());
        insert_steps(
            &mut sizes,
            "batch",
            &vec![step.clone(); STEP_BATCH_ROWS + 1],
        )
        .unwrap();
        assert_eq!(sizes.0, [STEP_BATCH_ROWS, 1]);
        sizes.0.clear();
        let mut large = step.clone();
        large.output = Some(serde_json::json!("x".repeat(STEP_BATCH_BYTES / 2)));
        insert_steps(&mut sizes, "batch", &[large.clone(), large]).unwrap();
        assert_eq!(sizes.0, [1, 1]);
        sizes.0.clear();
        let mut oversized = step.clone();
        oversized.output = Some(serde_json::json!("x".repeat(STEP_BATCH_BYTES * 2)));
        insert_steps(&mut sizes, "batch", &[step.clone(), oversized, step]).unwrap();
        assert_eq!(sizes.0, [1, 1, 1]);
    }

    #[test]
    fn step_batches_preserve_updates_and_rollback_later_failures() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let id = format!("wf_batch_{suffix}");
        let store = PgWorkflowStore::open(pool.clone(), suffix).unwrap();
        let mut workflow = test_workflow(id.clone());
        let template = workflow.steps[0].clone();
        workflow.steps = (0..STEP_BATCH_ROWS + 3)
            .map(|i| {
                let mut step = template.clone();
                step.step_id = format!("step-{i}");
                step.name = format!("step {i}");
                step.retry_count = i as u32;
                step.output = if i % 2 == 0 {
                    Some(serde_json::json!({"index": i}))
                } else {
                    None
                };
                step.error = if i % 3 == 0 {
                    Some("retry error".into())
                } else {
                    None
                };
                step.started_at = if i % 2 == 0 {
                    Some(format!("{i}Z"))
                } else {
                    None
                };
                step.completed_at = None;
                step.duration_ms = Some(i as u64);
                step
            })
            .collect();
        store.save(&workflow).unwrap();
        let original = store.load(&id).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&original).unwrap(),
            serde_json::to_value(&workflow).unwrap()
        );
        let mut bad = workflow.clone();
        bad.output = Some(serde_json::json!("must roll back"));
        // The engine makes step ids, so they are not encoded.
        bad.steps[STEP_BATCH_ROWS].step_id = "invalid\0text".into();
        assert!(store.save(&bad).unwrap_err().refused);
        assert_eq!(
            serde_json::to_value(store.load(&id).unwrap().unwrap()).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
        workflow.steps[0].retry_count += 1;
        workflow.steps[0].output = Some(serde_json::json!({"retried": true}));
        workflow.steps.truncate(2);
        store.save(&workflow).unwrap();
        assert_eq!(
            serde_json::to_value(store.load(&id).unwrap().unwrap()).unwrap(),
            serde_json::to_value(&workflow).unwrap()
        );
        workflow.steps.clear();
        store.save(&workflow).unwrap();
        assert!(store.load(&id).unwrap().unwrap().steps.is_empty());
        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_workflows WHERE id=$1", &[&id])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    #[ignore = "release-mode performance benchmark with local PostgreSQL"]
    fn benchmark_step_batches() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let id = format!("wf_bench_{suffix}");
        let store = PgWorkflowStore::open(pool.clone(), suffix).unwrap();
        let workflow = test_workflow(id.clone());
        store.save(&workflow).unwrap();
        let steps = vec![workflow.steps[0].clone(); 512];
        for batched in [false, true] {
            let mut samples = Vec::new();
            for _ in 0..7 {
                pool.with_client(|client| {
                    let mut tx = client.transaction()?;
                    tx.execute(
                        "DELETE FROM _pylon_workflow_steps WHERE workflow_id=$1",
                        &[&id],
                    )?;
                    let start = std::time::Instant::now();
                    if batched {
                        insert_steps(&mut tx, &id, &steps)?;
                    } else {
                        for (i, step) in steps.iter().enumerate() {
                            insert_step_batch(&mut tx, &id, i, std::slice::from_ref(step))?;
                        }
                    }
                    samples.push(start.elapsed().as_secs_f64() * 1000.0);
                    tx.rollback()
                })
                .unwrap();
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "512 workflow steps, batched={batched}: {:.3} ms median",
                samples[3]
            );
        }
        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_workflows WHERE id=$1", &[&id])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn workflow_state_and_steps_survive_and_stale_owners_are_fenced() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let id = format!("wf_test_{suffix}");
        let first = PgWorkflowStore::open(Arc::clone(&pool), format!("first_{suffix}"))
            .expect("first store");
        let second = PgWorkflowStore::open(Arc::clone(&pool), format!("second_{suffix}"))
            .expect("second store");
        let workflow = test_workflow(id.clone());
        first.save(&workflow).expect("initial save");

        let restored = second.load(&id).expect("load").expect("stored workflow");
        assert_eq!(restored.current_step, 1);
        assert_eq!(restored.steps.len(), 1);
        assert_eq!(restored.steps[0].output, workflow.steps[0].output);

        let first_token = format!("first-token-{suffix}");
        let second_token = format!("second-token-{suffix}");
        assert!(first
            .try_acquire(&id, &first_token, 30)
            .expect("first lease"));
        assert!(!second
            .try_acquire(&id, &second_token, 30)
            .expect("contending lease"));
        pool.with_client(|client| {
            client.execute(
                "UPDATE _pylon_workflows SET lease_expires_at=0 WHERE id=$1",
                &[&id],
            )?;
            Ok(())
        })
        .expect("expire workflow lease");
        assert!(second
            .try_acquire(&id, &second_token, 30)
            .expect("recovery lease"));
        assert!(first.save_owned(&workflow, &first_token).is_err());

        let mut completed = workflow.clone();
        completed.status = WorkflowStatus::Completed;
        completed.output = Some(serde_json::json!({"ok": true}));
        completed.completed_at = Some("3Z".into());
        second
            .save_owned(&completed, &second_token)
            .expect("owned transition");
        second.release(&id, &second_token).expect("release");
        assert_eq!(
            first.load(&id).expect("reload").expect("workflow").status,
            WorkflowStatus::Completed
        );

        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_workflows WHERE id=$1", &[&id])?;
            Ok(())
        })
        .expect("cleanup test workflow");
    }

    #[test]
    fn cancel_and_events_work_without_the_lease_and_fence_the_driver() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let store = PgWorkflowStore::open(Arc::clone(&pool), format!("drv_{suffix}")).unwrap();
        let id = format!("wf_fence_{suffix}");
        let mut workflow = test_workflow(id.clone());
        workflow.status = WorkflowStatus::WaitingForEvent;
        workflow.waiting_for = Some("reply".into());
        workflow.wait_deadline = Some(now_secs_i64() as u64 + 3600);
        store.save(&workflow).unwrap();

        // A driver holds the lease (a step is running elsewhere).
        let token = format!("tok_{suffix}");
        assert!(store.try_acquire(&id, &token, 30).unwrap());

        // Events still land, and the waiting run reports delivered.
        let d = store
            .push_event(&id, "reply", &serde_json::json!({"body": "yes"}), 100)
            .unwrap();
        assert!(d.delivered && !d.buffered);
        let d = store
            .push_event(&id, "other", &serde_json::json!({}), 100)
            .unwrap();
        assert!(!d.delivered && d.buffered);
        let events = store.load_events(&id).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, "reply");
        assert!(store.has_due_work(&id, 0).unwrap());
        assert!(store.due_wait_ids(0).unwrap().contains(&id));

        // Consuming an event deletes exactly that row in the save tx.
        let mut consumed = store.load(&id).unwrap().unwrap();
        consumed.consumed_events = vec![events[0].seq];
        consumed.status = WorkflowStatus::Running;
        consumed.waiting_for = None;
        store.save_owned(&consumed, &token).unwrap();
        let left = store.load_events(&id).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].event, "other");

        // Cancel succeeds while the lease is held...
        assert!(store.cancel(&id, Some("STOP"), 5).unwrap());
        assert!(!store.cancel(&id, Some("again"), 6).unwrap());
        // ...and the lease holder can no longer overwrite it.
        let mut late = consumed.clone();
        late.status = WorkflowStatus::Running;
        assert!(store.save_owned(&late, &token).is_err());
        assert!(store.save(&late).is_err());
        let after = store.load(&id).unwrap().unwrap();
        assert_eq!(after.status, WorkflowStatus::Cancelled);
        assert_eq!(after.cancel_reason.as_deref(), Some("STOP"));
        // A cancelled run rejects events.
        assert!(store
            .push_event(&id, "reply", &serde_json::json!({}), 100)
            .is_err());
        assert!(store.cancel(&format!("missing_{suffix}"), None, 1).is_err());

        pool.with_client(|client| {
            client.execute("DELETE FROM _pylon_workflows WHERE id=$1", &[&id])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn insert_new_dedupes_active_runs_by_name_and_key() {
        let Some(pool) = test_pool() else {
            return;
        };
        let suffix = pylon_cluster::new_instance_id();
        let store = PgWorkflowStore::open(Arc::clone(&pool), format!("key_{suffix}")).unwrap();
        let key = format!("lead_{suffix}");
        let mut a = test_workflow(format!("wf_a_{suffix}"));
        a.status = WorkflowStatus::Pending;
        a.key = Some(key.clone());
        assert_eq!(store.insert_new(&a).unwrap(), None);
        let mut b = a.clone();
        b.id = format!("wf_b_{suffix}");
        assert_eq!(store.insert_new(&b).unwrap(), Some(a.id.clone()));

        let listed = store
            .list_filtered(
                &WorkflowFilter {
                    key: Some(key.clone()),
                    status: Some(StatusFilter::Active),
                    ..Default::default()
                },
                10,
                false,
            )
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, a.id);
        assert!(listed[0].steps.is_empty());

        store.cancel(&a.id, None, 1).unwrap();
        assert_eq!(store.insert_new(&b).unwrap(), None);
        assert_eq!(store.load(&b.id).unwrap().unwrap().key, Some(key.clone()));

        pool.with_client(|client| {
            client.execute(
                "DELETE FROM _pylon_workflows WHERE id = ANY($1)",
                &[&vec![a.id.clone(), b.id.clone()]],
            )?;
            Ok(())
        })
        .unwrap();
    }
}
