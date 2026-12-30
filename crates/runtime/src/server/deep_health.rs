//! The result of `/health/deep`, shared between callers.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long one result answers other callers.
const FRESH: Duration = Duration::from_secs(1);

/// Runs the health probe at most once each second. Callers that arrive
/// during a probe wait for its result.
#[derive(Default)]
pub(super) struct DeepHealth {
    last: Mutex<Option<(Instant, Result<(), String>)>>,
}

impl DeepHealth {
    pub(super) fn check(&self, probe: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, result)) = last.as_ref() {
            if at.elapsed() < FRESH {
                return result.clone();
            }
        }
        let result = probe();
        if let Err(reason) = &result {
            tracing::warn!("[health] /health/deep: {reason}");
        }
        *last = Some((Instant::now(), result.clone()));
        result
    }
}

/// The reason of a failed probe as the caller reads it. It can name hosts and
/// quote database errors, so only an operator reads it.
pub(super) fn reason_for(operator: bool, reason: String) -> String {
    if operator {
        reason
    } else {
        "See the server log, or send the admin or metrics token.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn callers_share_one_probe() {
        let health = DeepHealth::default();
        let probes = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    let result = health.check(|| {
                        probes.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(50));
                        Err("down".into())
                    });
                    assert_eq!(result, Err("down".to_string()));
                });
            }
        });
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        std::thread::sleep(FRESH);
        assert_eq!(health.check(|| Ok(())), Ok(()));
    }

    #[test]
    fn only_an_operator_reads_the_reason() {
        let reason = "database: connect to db.internal failed".to_string();
        assert_eq!(reason_for(true, reason.clone()), reason);
        assert!(!reason_for(false, reason).contains("db.internal"));
    }
}
