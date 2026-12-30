//! Limits on the `ctx.services` operations that run at the same time. Each
//! one has a thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Key = (String, String);

pub(super) struct Slots {
    running: Mutex<HashMap<Key, usize>>,
    freed: Condvar,
    total: usize,
    per_instance: usize,
    /// How long an operation waits for a slot, so that a burst runs.
    wait: Duration,
}

pub(super) enum Refused {
    Cancelled,
    Busy(String),
}

impl Slots {
    pub(super) fn new(total: usize, per_instance: usize, wait: Duration) -> Arc<Self> {
        Arc::new(Self {
            running: Mutex::new(HashMap::new()),
            freed: Condvar::new(),
            total,
            per_instance,
            wait,
        })
    }

    /// A slot for one operation on the instance `key`. Calls `waiting` while
    /// there is none.
    pub(super) fn acquire(
        self: &Arc<Self>,
        key: Key,
        cancel: &AtomicBool,
        mut waiting: impl FnMut(),
    ) -> Result<Slot, Refused> {
        let started = Instant::now();
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let here = running.get(&key).copied().unwrap_or(0);
            let all: usize = running.values().sum();
            if here < self.per_instance && all < self.total {
                *running.entry(key.clone()).or_default() += 1;
                return Ok(Slot {
                    slots: Arc::clone(self),
                    key,
                });
            }
            if cancel.load(Ordering::SeqCst) {
                return Err(Refused::Cancelled);
            }
            if started.elapsed() >= self.wait {
                return Err(Refused::Busy(if here >= self.per_instance {
                    format!(
                        "{here} requests to this instance run now, and that is the limit. \
                         Try again later."
                    )
                } else {
                    format!(
                        "{all} requests to service instances run now, and that is the limit of \
                         this server. Try again later."
                    )
                }));
            }
            running = self
                .freed
                .wait_timeout(running, super::CANCEL_POLL)
                .unwrap_or_else(|p| p.into_inner())
                .0;
            drop(running);
            waiting();
            running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        }
    }
}

pub(super) struct Slot {
    slots: Arc<Slots>,
    key: Key,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut running = self.slots.running.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = running.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                running.remove(&self.key);
            }
        }
        drop(running);
        self.slots.freed.notify_all();
    }
}
