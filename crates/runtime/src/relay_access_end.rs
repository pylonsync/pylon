//! Tells the sync relay that a user's access changed.
//!
//! The relay holds client sockets with a signed copy of the identity they
//! connected with. When a session or a key ends, or a role changes, this
//! server sends `POST /sync/end` with the user and the time. The relay
//! closes the user's sockets and refuses the tokens issued before that time;
//! the client then asks this server for a new token.
//!
//! One thread sends the messages, so a request never waits for the relay. A
//! failed message is sent again until the tokens it is about have expired.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pylon_auth::relay_blob::{AccessEnd, DEFAULT_TTL_SECS};

use crate::sync_relay::{signed_post, PostError, RelayConfig};

/// The most users in one message.
const BATCH_USERS: usize = 200;
/// The pause after a failed message doubles from the first to the last.
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_secs(5);
/// A user is dropped after this time without an answer from the relay: every
/// token issued before the change has expired.
const KEEP_MS: u64 = DEFAULT_TTL_SECS * 1000;

#[derive(Default)]
struct Pending {
    /// User id to the time of the last change, in Unix milliseconds.
    users: Mutex<HashMap<String, u64>>,
    changed: Condvar,
}

/// Queues the users whose access changed. The thread stops when the last
/// sender is dropped.
pub(crate) struct RelayAccessEnd {
    pending: Arc<Pending>,
}

impl Drop for RelayAccessEnd {
    fn drop(&mut self) {
        self.pending.changed.notify_all();
    }
}

impl RelayAccessEnd {
    /// The sender for this server, or `None` when its clients do not sync
    /// over a relay.
    pub(crate) fn for_runtime(runtime: &crate::Runtime) -> Option<Self> {
        let manifest = runtime.manifest();
        let cfg = RelayConfig::from_env(&manifest.name)?;
        let engine = pylon_policy::PolicyEngine::from_manifest(manifest);
        pylon_router::relay_limits(manifest, &engine)
            .is_empty()
            .then(|| Self::start(cfg))
    }

    fn start(cfg: RelayConfig) -> Self {
        let pending = Arc::new(Pending::default());
        let weak = Arc::downgrade(&pending);
        std::thread::Builder::new()
            .name("pylon-relay-end".into())
            .stack_size(256 * 1024)
            .spawn(move || run(&weak, &cfg))
            .expect("spawn pylon-relay-end thread");
        Self { pending }
    }

    pub(crate) fn access_ended(&self, users: &[String]) {
        let now = now_ms();
        let mut pending = lock(&self.pending.users);
        for user in users {
            pending.insert(user.clone(), now);
        }
        drop(pending);
        self.pending.changed.notify_all();
    }
}

fn lock(users: &Mutex<HashMap<String, u64>>) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
    users
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Up to [`BATCH_USERS`] waiting users with the newest time among them. Waits
/// until there is one. `None` when the sender was dropped.
fn next_batch(pending: &Weak<Pending>) -> Option<(Vec<(String, u64)>, u64)> {
    loop {
        let pending = pending.upgrade()?;
        let users = lock(&pending.users);
        // A bounded wait: the strong reference must go for the sender's drop
        // to be seen.
        let (users, _) = pending
            .changed
            .wait_timeout_while(users, Duration::from_secs(1), |users| users.is_empty())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if users.is_empty() {
            continue;
        }
        let batch: Vec<(String, u64)> = users
            .iter()
            .take(BATCH_USERS)
            .map(|(user, at)| (user.clone(), *at))
            .collect();
        let at_ms = batch.iter().map(|(_, at)| *at).max().unwrap_or(0);
        return Some((batch, at_ms));
    }
}

fn run(pending: &Weak<Pending>, cfg: &RelayConfig) {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build();
    let mut pause = FIRST_RETRY;
    let mut told_unsupported = false;
    while let Some((batch, at_ms)) = next_batch(pending) {
        let body = serde_json::to_string(&AccessEnd {
            app: cfg.app.clone(),
            users: batch.iter().map(|(user, _)| user.clone()).collect(),
            at_ms,
        })
        .expect("an access end serializes");
        let done = match signed_post(&agent, cfg, "end", &body) {
            Ok(_) => true,
            Err(PostError::Status(404)) => {
                if !told_unsupported {
                    told_unsupported = true;
                    tracing::warn!(
                        "[sync-relay] the relay worker is older than this server and cannot end a user's connections at once: they end when their token expires. Deploy the relay worker again."
                    );
                }
                true
            }
            Err(e) => {
                tracing::warn!("[sync-relay] ending a user's connections failed: {e}");
                false
            }
        };
        let Some(pending) = pending.upgrade() else {
            return;
        };
        let expired = now_ms().saturating_sub(KEEP_MS);
        lock(&pending.users).retain(|user, at| {
            let sent = done && batch.iter().any(|(u, sent_at)| u == user && sent_at == at);
            !sent && *at >= expired
        });
        drop(pending);
        if done {
            pause = FIRST_RETRY;
        } else {
            std::thread::sleep(pause);
            pause = (pause * 2).min(LAST_RETRY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A relay that answers with `statuses` in turn, then 200, and reports
    /// each request's path and body.
    fn relay(statuses: Vec<u16>) -> (RelayConfig, mpsc::Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut statuses = statuses.into_iter();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let status = statuses.next().unwrap_or(200);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let path = first.split(' ').nth(1).unwrap_or_default().to_string();
                if tx.send((path, String::from_utf8(body).unwrap())).is_err() {
                    return;
                }
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            secret: "s".into(),
            app: "app".into(),
        };
        (cfg, rx)
    }

    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn a_failed_end_is_sent_again() {
        let (cfg, requests) = relay(vec![503]);
        let sender = RelayAccessEnd::start(cfg);
        let before = now_ms();
        sender.access_ended(&["u1".to_string()]);
        for _ in 0..2 {
            let (path, body) = requests.recv_timeout(WAIT).unwrap();
            assert_eq!(path, "/sync/end?app=app");
            let end: AccessEnd = serde_json::from_str(&body).unwrap();
            assert_eq!(end.users, vec!["u1"]);
            assert_eq!(end.app, "app");
            assert!(end.at_ms >= before);
        }
        // Accepted: not sent again.
        assert!(requests.recv_timeout(Duration::from_millis(500)).is_err());
    }

    #[test]
    fn an_older_relay_gets_each_end_once() {
        let (cfg, requests) = relay(vec![404, 404]);
        let sender = RelayAccessEnd::start(cfg);
        sender.access_ended(&["u1".to_string()]);
        requests.recv_timeout(WAIT).unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(500)).is_err());
        sender.access_ended(&["u2".to_string()]);
        let (_, body) = requests.recv_timeout(WAIT).unwrap();
        assert!(body.contains("u2") && !body.contains("u1"), "{body}");
    }
}
