//! Removes what a deleted user can sign in with, and tries again while a
//! store cannot be reached.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// `user_id -> removed`. `Err` when it has to run again. Safe to call again.
type Remove = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

struct Retry {
    due: Instant,
    /// The wait after the next failure.
    wait: Duration,
}

struct Cleanup {
    remove: Remove,
    first_wait: Duration,
    /// The users to try again, and whether a thread does it.
    waiting: Mutex<(BTreeMap<String, Retry>, bool)>,
    added: Condvar,
}

/// `remove` for each deleted user: at once, and when that fails again and
/// again on a thread of its own, from one second to one minute apart.
pub(super) fn with_retries(remove: Remove) -> crate::datastore::UserDeleted {
    with_first_wait(remove, FIRST_WAIT)
}

fn with_first_wait(remove: Remove, first_wait: Duration) -> crate::datastore::UserDeleted {
    let cleanup = Arc::new(Cleanup {
        remove,
        first_wait,
        waiting: Mutex::default(),
        added: Condvar::new(),
    });
    Arc::new(move |user_id: &str| {
        if let Err(e) = (cleanup.remove)(user_id) {
            tracing::error!(
                "[auth] removing the credentials of deleted user \"{user_id}\" failed: {e}. The server tries again."
            );
            retry_later(&cleanup, user_id);
        }
    })
}

fn retry_later(cleanup: &Arc<Cleanup>, user_id: &str) {
    let mut waiting = cleanup.waiting.lock().unwrap();
    let (users, running) = &mut *waiting;
    let wait = cleanup.first_wait;
    users.entry(user_id.to_string()).or_insert(Retry {
        due: Instant::now() + wait,
        wait: wait * 2,
    });
    if *running {
        cleanup.added.notify_one();
        return;
    }
    let worker = Arc::clone(cleanup);
    match std::thread::Builder::new()
        .name("pylon-deleted-users".into())
        .spawn(move || worker.run())
    {
        Ok(_) => *running = true,
        // The next failed removal starts it.
        Err(e) => tracing::error!("[auth] starting the thread for deleted users failed: {e}"),
    }
}

impl Cleanup {
    /// Work until no user is left.
    fn run(&self) {
        let mut waiting = self.waiting.lock().unwrap();
        loop {
            let (users, running) = &mut *waiting;
            let Some((user_id, retry)) = users.iter().min_by_key(|(_, r)| r.due) else {
                *running = false;
                return;
            };
            let left = retry.due.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                waiting = self.added.wait_timeout(waiting, left).unwrap().0;
                continue;
            }
            let user_id = user_id.clone();
            drop(waiting);
            let removed = (self.remove)(&user_id);
            waiting = self.waiting.lock().unwrap();
            match removed {
                Ok(()) => {
                    waiting.0.remove(&user_id);
                }
                Err(e) => {
                    tracing::warn!(
                        "[auth] removing the credentials of deleted user \"{user_id}\" failed again: {e}"
                    );
                    if let Some(retry) = waiting.0.get_mut(&user_id) {
                        retry.due = Instant::now() + retry.wait;
                        retry.wait = (retry.wait * 2).min(LONGEST_WAIT);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_removal_runs_again_until_it_works() {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&calls);
        let deleted = with_first_wait(
            Arc::new(move |user: &str| {
                let mut seen = seen.lock().unwrap();
                seen.push(user.to_string());
                let tries = seen.iter().filter(|u| *u == user).count();
                match user.starts_with("fails") && tries < 4 {
                    true => Err("no connection".into()),
                    false => Ok(()),
                }
            }),
            Duration::from_millis(5),
        );
        let wait_for = |total: usize| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while calls.lock().unwrap().len() < total {
                assert!(Instant::now() < deadline, "{:?}", calls.lock().unwrap());
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(calls.lock().unwrap().len(), total);
        };
        deleted("works");
        wait_for(1);
        deleted("fails-a");
        deleted("fails-b");
        wait_for(9);
        // The thread ended; the next failure starts another.
        deleted("fails-c");
        wait_for(13);
    }
}
