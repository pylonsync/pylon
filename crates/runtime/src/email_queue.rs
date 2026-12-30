//! Sends mail after the request that asked for it was answered.
//!
//! For an answer that must not show whether a mail was sent, not even by the
//! time it takes. One thread makes and sends the mails of this process. A
//! server that shuts down waits for them, up to the drain timeout.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pylon_auth::email::EmailTransport;
use pylon_router::LaterMail;

/// Mails that can wait. The routes that queue one are limited per IP, so this
/// fills up only when the provider hangs.
const MAX_WAITING: usize = 200;

/// How long a mail can wait. After it, the person has asked again or left.
const MAX_WAIT: Duration = Duration::from_secs(10 * 60);

struct Queued {
    transport: Arc<dyn EmailTransport>,
    mail: LaterMail,
    since: Instant,
}

static PENDING: AtomicUsize = AtomicUsize::new(0);

/// How many queued mails are not sent yet.
pub(crate) fn pending() -> usize {
    PENDING.load(Ordering::SeqCst)
}

/// Queue a mail. One that does not go out is logged, and its `failed` runs:
/// too many wait, it waited too long, it could not be made, or the provider
/// refused it.
pub(crate) fn send(transport: Arc<dyn EmailTransport>, mail: LaterMail) {
    queue(Queued {
        transport,
        mail,
        since: Instant::now(),
    });
}

fn queue(queued: Queued) {
    static QUEUE: OnceLock<Result<SyncSender<Queued>, String>> = OnceLock::new();
    let queue = match QUEUE.get_or_init(start) {
        Ok(queue) => queue,
        Err(e) => return not_sent(queued.mail.failed, e),
    };
    PENDING.fetch_add(1, Ordering::SeqCst);
    if let Err(TrySendError::Full(queued) | TrySendError::Disconnected(queued)) =
        queue.try_send(queued)
    {
        PENDING.fetch_sub(1, Ordering::SeqCst);
        not_sent(
            queued.mail.failed,
            &format!("{MAX_WAITING} mails are waiting for the email provider"),
        );
    }
}

fn not_sent(failed: Box<dyn FnOnce() + Send>, why: &str) {
    tracing::warn!("[email] a queued mail was not sent: {why}");
    failed();
}

fn deliver(queued: Queued) {
    let LaterMail { make, failed } = queued.mail;
    if queued.since.elapsed() > MAX_WAIT {
        return not_sent(failed, "it waited too long");
    }
    // A panic in a transport must not end the thread.
    let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mail = make()?;
        queued.transport.send(&mail).map_err(|e| e.message)
    }));
    match sent {
        Ok(Ok(())) => {}
        Ok(Err(e)) => not_sent(failed, &e),
        Err(_) => not_sent(failed, "the email provider code panicked"),
    }
}

fn start() -> Result<SyncSender<Queued>, String> {
    let (queue, mails) = sync_channel::<Queued>(MAX_WAITING);
    std::thread::Builder::new()
        .name("pylon-email".into())
        .spawn(move || {
            for queued in mails {
                deliver(queued);
                PENDING.fetch_sub(1, Ordering::SeqCst);
            }
        })
        .map(|_| queue)
        .map_err(|e| format!("starting the email thread failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::email::EmailError;
    use pylon_kernel::EmailMessage;
    use std::sync::Mutex;

    /// Blocks until the lock is free, then records the recipient. Refuses
    /// mail to "refused" and panics on "panic".
    struct Slow(Mutex<Vec<String>>, Mutex<()>);
    impl EmailTransport for Slow {
        fn send(&self, mail: &EmailMessage) -> Result<(), EmailError> {
            let _open = self.1.lock().unwrap();
            assert_ne!(mail.to, "panic");
            if mail.to == "refused" {
                return Err(EmailError {
                    message: "no such inbox".into(),
                });
            }
            self.0.lock().unwrap().push(mail.to.clone());
            Ok(())
        }
    }

    /// The tests share the queue of the process.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn wait_until_sent() {
        while pending() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn queued_mail_waits_for_the_provider_and_the_request_does_not() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let transport = Arc::new(Slow(Mutex::default(), Mutex::new(())));
        let refused = Arc::new(AtomicUsize::new(0));
        let made = Arc::new(AtomicUsize::new(0));
        let send = |to: &'static str| {
            let (made, refused) = (Arc::clone(&made), Arc::clone(&refused));
            let mail = LaterMail {
                make: Box::new(move || {
                    made.fetch_add(1, Ordering::SeqCst);
                    Ok(EmailMessage::plain(to, "s", "b"))
                }),
                failed: Box::new(move || {
                    refused.fetch_add(1, Ordering::SeqCst);
                }),
            };
            super::send(transport.clone(), mail)
        };
        let closed = transport.1.lock().unwrap();
        send("first");
        send("second");
        assert!(transport.0.lock().unwrap().is_empty());
        assert!(pending() >= 2);
        // One is with the provider and the others wait, up to the limit. Those
        // that wait are not made yet.
        for _ in 0..2 * MAX_WAITING {
            send("more");
        }
        assert!(refused.load(Ordering::SeqCst) >= MAX_WAITING);
        assert!(made.load(Ordering::SeqCst) <= 1);
        drop(closed);
        wait_until_sent();
        assert_eq!(transport.0.lock().unwrap()[..2], ["first", "second"]);
    }

    #[test]
    fn a_mail_that_does_not_go_out_says_so() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let transport = Arc::new(Slow(Mutex::default(), Mutex::new(())));
        let failed: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let send = |to: &'static str, since: Instant| {
            let failed = Arc::clone(&failed);
            queue(Queued {
                transport: transport.clone(),
                mail: LaterMail {
                    make: Box::new(move || match to {
                        "unmade" => Err("no connection".into()),
                        to => Ok(EmailMessage::plain(to, "s", "b")),
                    }),
                    failed: Box::new(move || failed.lock().unwrap().push(to)),
                },
                since,
            });
        };
        let now = Instant::now();
        send("refused", now);
        send("unmade", now);
        // A machine that just started has no clock value that old.
        let long_ago = now.checked_sub(MAX_WAIT + Duration::from_secs(1));
        if let Some(long_ago) = long_ago {
            send("late", long_ago);
        }
        // Last: it poisons the lock of the transport.
        send("sent", now);
        send("panic", now);
        wait_until_sent();
        let mut expected = vec!["refused", "unmade", "late", "panic"];
        expected.retain(|to| *to != "late" || long_ago.is_some());
        assert_eq!(*failed.lock().unwrap(), expected);
        assert_eq!(*transport.0.lock().unwrap(), ["sent"]);
    }
}
