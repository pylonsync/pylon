//! What the metrics token reads of jobs, workflow runs and function traces.
//!
//! The metrics token is for monitoring. It reads names, states, times and
//! errors. The data that an app passes to its jobs, workflows and functions
//! needs the admin token.

use pylon_functions::trace::{FnOutcome, FnTrace};
use serde_json::{json, Value};

use crate::jobs::Job;
use crate::workflows::WorkflowInstance;

/// A job without `payload` and `auth`.
pub(super) fn job(job: &Job) -> Value {
    json!({
        "id": job.id,
        "name": job.name,
        "queue": job.queue,
        "priority": job.priority,
        "status": job.status,
        "max_retries": job.max_retries,
        "retry_count": job.retry_count,
        "created_at": job.created_at,
        "started_at": job.started_at,
        "completed_at": job.completed_at,
        "error": job.error,
        "delay_secs": job.delay_secs,
        "ready_at": job.ready_at,
    })
}

/// A workflow run without `input`, `output`, `key`, `pending_events`,
/// `cancel_reason` and the `output` of its steps.
pub(super) fn workflow(run: &WorkflowInstance) -> Value {
    let steps: Vec<Value> = run
        .steps
        .iter()
        .map(|step| {
            json!({
                "step_id": step.step_id,
                "name": step.name,
                "status": step.status,
                "error": step.error,
                "started_at": step.started_at,
                "completed_at": step.completed_at,
                "duration_ms": step.duration_ms,
                "retry_count": step.retry_count,
            })
        })
        .collect();
    json!({
        "id": run.id,
        "name": run.name,
        "status": run.status,
        "steps": steps,
        "error": run.error,
        "created_at": run.created_at,
        "started_at": run.started_at,
        "completed_at": run.completed_at,
        "wake_at": run.wake_at,
        "waiting_for": run.waiting_for,
        "current_step": run.current_step,
        "max_retries": run.max_retries,
        "wait_deadline": run.wait_deadline,
    })
}

/// A function trace without the value that the function returned.
pub(super) fn trace(mut trace: FnTrace) -> FnTrace {
    if let FnOutcome::Ok { value } = &mut trace.outcome {
        *value = None;
    }
    trace
}
