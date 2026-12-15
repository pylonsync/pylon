//! Service instances under `pylon dev`: one local process per key.
//!
//! - `setup` runs once per service, in the service's source directory, and
//!   again when the command changes.
//! - Each instance is the `start` command, run in the source directory on
//!   a free port, with its own token and its own data directory
//!   `.pylon/services/<name>/<key>/` (`PYLON_SERVICE_DATA_DIR`). The
//!   directory is the instance: it stays when the process stops, and
//!   `destroy` deletes it.
//! - A process with no request for [`IDLE_STOP`] is stopped. The next
//!   request starts it again with the same files.
//! - `maxInstances` counts the data directories.
//! - The processes stop when the dev server stops, also when it is killed.
//!
//! Secrets named in the service's `env` are read from the dev server's own
//! environment (its `.env` files). The commands run in a shell that is not
//! a login shell: they get the dev server's environment, `PATH` included.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pylon_kernel::ManifestService;
use sha2::{Digest, Sha256};

use super::{err, Backend, Instance, OpError};

/// A process with no request for this long is stopped.
pub const IDLE_STOP: Duration = Duration::from_secs(300);
/// How long a new process has to answer its health path.
const START_WAIT: Duration = Duration::from_secs(60);
const REAP_EVERY: Duration = Duration::from_secs(20);

struct Running {
    child: Child,
    instance: Instance,
    last_used: Instant,
    /// Requests in flight. A process that is serving one is not idle.
    busy: usize,
}

pub struct LocalBackend {
    app_dir: PathBuf,
    root: PathBuf,
    app_url: String,
    idle_stop: Duration,
    running: Arc<Mutex<HashMap<(String, String), Running>>>,
    /// One setup at a time.
    setup: Mutex<()>,
}

impl LocalBackend {
    /// The dev server's working directory is the app's root.
    /// `port` is the port the dev server listens on.
    pub fn from_env(port: u16) -> Self {
        let app_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let app_url = std::env::var("PYLON_PUBLIC_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("http://localhost:{port}"));
        Self::new(app_dir, app_url, IDLE_STOP)
    }

    pub fn new(app_dir: PathBuf, app_url: String, idle_stop: Duration) -> Self {
        let backend = Self {
            root: app_dir.join(".pylon").join("services"),
            app_dir,
            app_url,
            idle_stop,
            running: Arc::new(Mutex::new(HashMap::new())),
            setup: Mutex::new(()),
        };
        backend.start_reaper();
        backend
    }

    /// Stops idle processes. Ends when the backend is dropped.
    fn start_reaper(&self) {
        let running = Arc::downgrade(&self.running);
        let idle_stop = self.idle_stop;
        let every = REAP_EVERY.min(idle_stop);
        let _ = std::thread::Builder::new()
            .name("pylon-services-idle".into())
            .spawn(move || loop {
                std::thread::sleep(every);
                let Some(running) = running.upgrade() else {
                    break;
                };
                let mut map = running.lock().unwrap_or_else(|p| p.into_inner());
                let idle: Vec<(String, String)> = map
                    .iter()
                    .filter(|(_, r)| r.busy == 0 && r.last_used.elapsed() >= idle_stop)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in idle {
                    if let Some(mut gone) = map.remove(&id) {
                        tracing::info!("[services] {} {}: idle, stopped", id.0, id.1);
                        stop(&mut gone.child);
                    }
                }
            });
    }

    fn data_dir(&self, name: &str, key: &str) -> PathBuf {
        self.root.join(name).join(key)
    }

    /// The data directories of a service: its instances.
    fn instance_count(&self, name: &str) -> usize {
        std::fs::read_dir(self.root.join(name))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .count()
            })
            .unwrap_or(0)
    }

    fn source_dir(&self, service: &ManifestService) -> Result<PathBuf, OpError> {
        let dir = self.app_dir.join(&service.dir);
        if dir.is_dir() {
            Ok(dir)
        } else {
            Err(err(
                "SERVICE_INSTANCE_FAILED",
                format!(
                    "service \"{}\": its directory {} does not exist",
                    service.name, service.dir
                ),
            ))
        }
    }

    /// The environment of the service's commands, without an instance's own values.
    fn base_env(&self, service: &ManifestService) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = service
            .vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for name in &service.env {
            match std::env::var(name) {
                Ok(value) => env.push((name.clone(), value)),
                Err(_) => tracing::warn!(
                    "[services] {}: the secret {name} is not set in this environment",
                    service.name
                ),
            }
        }
        env.push(("PYLON_APP_URL".into(), self.app_url.clone()));
        let host = self
            .app_url
            .split("://")
            .nth(1)
            .unwrap_or(&self.app_url)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        env.push(("PYLON_APP_HOST".into(), host));
        env
    }

    /// Run `setup` unless it already ran with this command.
    fn run_setup(&self, service: &ManifestService, source: &Path) -> Result<(), OpError> {
        let Some(command) = service.setup.as_deref().filter(|c| !c.trim().is_empty()) else {
            return Ok(());
        };
        let _one = self.setup.lock().unwrap_or_else(|p| p.into_inner());
        let dir = self.root.join(&service.name);
        std::fs::create_dir_all(&dir).map_err(|e| {
            err(
                "SERVICE_INSTANCE_FAILED",
                format!("create {}: {e}", dir.display()),
            )
        })?;
        let marker = dir.join(".setup");
        let hash = format!("{:x}", Sha256::digest(command.as_bytes()));
        if std::fs::read_to_string(&marker)
            .map(|done| done.trim() == hash)
            .unwrap_or(false)
        {
            return Ok(());
        }
        tracing::info!("[services] {}: running setup: {command}", service.name);
        let status = Command::new("bash")
            .arg("-c")
            .arg(command)
            .current_dir(source)
            .envs(self.base_env(service))
            .stdin(Stdio::null())
            .status()
            .map_err(|e| {
                err(
                    "SERVICE_INSTANCE_FAILED",
                    format!("service \"{}\": could not run setup: {e}", service.name),
                )
            })?;
        if !status.success() {
            return Err(err(
                "SERVICE_INSTANCE_FAILED",
                format!(
                    "service \"{}\": its setup command failed ({status}). Its output is above.",
                    service.name
                ),
            ));
        }
        std::fs::write(&marker, hash).map_err(|e| {
            err(
                "SERVICE_INSTANCE_FAILED",
                format!("write {}: {e}", marker.display()),
            )
        })
    }

    fn start(&self, service: &ManifestService, key: &str) -> Result<Running, OpError> {
        let fail = |why: String| {
            err(
                "SERVICE_INSTANCE_FAILED",
                format!("service \"{}\", instance {key}: {why}", service.name),
            )
        };
        let source = self.source_dir(service)?;
        self.run_setup(service, &source)?;
        let data = self.data_dir(&service.name, key);
        if !data.is_dir() {
            let limit = service.max_instances.unwrap_or(0) as usize;
            let count = self.instance_count(&service.name);
            if count >= limit {
                return Err(err(
                    "SERVICE_INSTANCE_LIMIT",
                    format!(
                        "Service \"{}\" has {count} instances, and its maxInstances is {limit}. Destroy one, or raise maxInstances.",
                        service.name
                    ),
                ));
            }
            std::fs::create_dir_all(&data)
                .map_err(|e| fail(format!("create {}: {e}", data.display())))?;
        }
        let data = data
            .canonicalize()
            .map_err(|e| fail(format!("{}: {e}", data.display())))?;
        let port = free_port().map_err(|e| fail(format!("no free port: {e}")))?;
        let token = format!(
            "{:032x}{:032x}",
            rand::random::<u128>(),
            rand::random::<u128>()
        );

        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(with_parent_watch(&service.start))
            .current_dir(&source)
            .envs(self.base_env(service))
            .env("PORT", port.to_string())
            .env("PYLON_SERVICE_TOKEN", &token)
            .env("PYLON_SERVICE_KEY", key)
            .env("PYLON_SERVICE_DATA_DIR", &data)
            .stdin(Stdio::null());
        // Its own process group, so stopping it also stops what the shell started.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .spawn()
            .map_err(|e| fail(format!("could not start: {e}")))?;
        let url = format!("http://127.0.0.1:{port}");
        let health = format!("{url}{}", service.health_path);
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(2))
            .build();
        let until = Instant::now() + START_WAIT;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(fail(format!(
                    "its start command exited ({status}). Its output is above."
                )));
            }
            if agent.get(&health).call().is_ok() {
                break;
            }
            if Instant::now() >= until {
                stop(&mut child);
                return Err(fail(format!(
                    "it did not answer {} on port {port} within {} seconds. The server must listen on $PORT.",
                    service.health_path,
                    START_WAIT.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        tracing::info!("[services] {} {key}: running on port {port}", service.name);
        Ok(Running {
            child,
            instance: Instance { url, token },
            last_used: Instant::now(),
            busy: 0,
        })
    }
}

/// The start command, with a watcher that stops the instance's process
/// group when this process is gone. A dev server that is killed cannot stop
/// its instances itself.
fn with_parent_watch(start: &str) -> String {
    if cfg!(unix) {
        format!(
            "(while kill -0 {} 2>/dev/null; do sleep 2; done; kill -TERM -- -$$) </dev/null >/dev/null 2>&1 &\n{start}",
            std::process::id()
        )
    } else {
        start.to_string()
    }
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

/// Stop a process and everything in its group.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        signal_group(child, libc::SIGTERM);
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        signal_group(child, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Send a signal to the child's process group. The system call is used
/// directly: the `kill` program of some systems reads a negative number
/// after the signal as an option, and can then signal other processes.
#[cfg(unix)]
fn signal_group(child: &Child, signal: libc::c_int) {
    let Ok(group) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    // A group id of 0 or 1 would address this process's own group or every
    // process. A child's id is never that small; refuse it anyway.
    if group <= 1 {
        return;
    }
    // SAFETY: kill takes two integers and touches no memory.
    unsafe {
        libc::kill(-group, signal);
    }
}

impl Backend for LocalBackend {
    fn ensure(&self, service: &ManifestService, key: &str) -> Result<Instance, OpError> {
        let id = (service.name.clone(), key.to_string());
        {
            let mut map = self.running.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(running) = map.get_mut(&id) {
                if matches!(running.child.try_wait(), Ok(None)) {
                    running.last_used = Instant::now();
                    return Ok(running.instance.clone());
                }
                // It exited on its own. Start it again below.
                map.remove(&id);
            }
        }
        // Started outside the lock: other keys go on meanwhile. Two calls
        // for one key do not get here together (Services holds a lock per key).
        let started = self.start(service, key)?;
        let instance = started.instance.clone();
        self.running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, started);
        Ok(instance)
    }

    fn destroy(&self, service_name: &str, key: &str) -> Result<bool, OpError> {
        // The key is a directory name here. Services checks it first; this
        // is the last line before a delete.
        if !pylon_kernel::is_service_instance_key(key) {
            return Err(err(
                "INVALID_KEY",
                "an instance key is 1 to 64 letters, digits, _ or -",
            ));
        }
        let stopped = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&(service_name.to_string(), key.to_string()));
        if let Some(mut running) = stopped {
            stop(&mut running.child);
        }
        let data = self.data_dir(service_name, key);
        if !data.is_dir() {
            return Ok(false);
        }
        std::fs::remove_dir_all(&data).map_err(|e| {
            err(
                "SERVICES_BACKEND_ERROR",
                format!("delete {}: {e}", data.display()),
            )
        })?;
        Ok(true)
    }

    fn in_use(&self, service_name: &str, key: &str, started: bool) {
        let mut map = self.running.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(running) = map.get_mut(&(service_name.to_string(), key.to_string())) {
            running.last_used = Instant::now();
            running.busy = if started {
                running.busy + 1
            } else {
                running.busy.saturating_sub(1)
            };
        }
    }
}

impl Drop for LocalBackend {
    fn drop(&mut self) {
        let mut map = self.running.lock().unwrap_or_else(|p| p.into_inner());
        for (_, mut running) in map.drain() {
            stop(&mut running.child);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A service whose server is a few lines of Python: `/health` is open,
    /// everything else wants the token, `/write` saves a file in the data
    /// directory and `/read` returns it.
    const SERVER: &str = r#"
import os, socketserver
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def reply(self, code, text):
        self.send_response(code); self.send_header("content-length", str(len(text))); self.end_headers(); self.wfile.write(text.encode())
    def do_GET(self):
        if self.path == "/health": return self.reply(200, "ok")
        if self.headers.get("authorization") != "Bearer " + os.environ["PYLON_SERVICE_TOKEN"]: return self.reply(401, "no")
        note = os.path.join(os.environ["PYLON_SERVICE_DATA_DIR"], "note")
        if self.path == "/write":
            open(note, "w").write(os.environ["PYLON_SERVICE_KEY"]); return self.reply(200, "saved")
        if self.path == "/read": return self.reply(200, open(note).read() if os.path.exists(note) else "")
        if self.path == "/setup": return self.reply(200, open("built").read().strip())
        self.reply(404, "")
class S(HTTPServer):
    # HTTPServer looks up the host's name when it binds, which takes many seconds on some machines.
    def server_bind(self):
        socketserver.TCPServer.server_bind(self); self.server_name = "localhost"; self.server_port = self.server_address[1]
S(("127.0.0.1", int(os.environ["PORT"])), H).serve_forever()
"#;

    fn app(max: u32) -> (tempfile::TempDir, ManifestService) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("services/editor");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.py"), SERVER).unwrap();
        let service: ManifestService = serde_json::from_value(serde_json::json!({
            "name": "editor", "dir": "services/editor",
            "setup": "echo run >> setup-runs && date +%s%N > built",
            "start": "exec python3 server.py",
            "healthPath": "/health", "per": "Film", "maxInstances": max,
            "vars": { "LEVEL": "info" },
        }))
        .unwrap();
        (tmp, service)
    }

    fn get(instance: &Instance, path: &str, token: &str) -> (u16, String) {
        match ureq::get(&format!("{}{path}", instance.url))
            .set("authorization", &format!("Bearer {token}"))
            .call()
        {
            Ok(r) => (r.status(), r.into_string().unwrap()),
            Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
            Err(e) => panic!("{e}"),
        }
    }

    fn python() -> bool {
        Command::new("python3").arg("--version").output().is_ok()
    }

    #[test]
    fn each_key_gets_a_process_a_token_and_a_directory() {
        if !python() {
            return;
        }
        let (tmp, service) = app(2);
        let local = LocalBackend::new(
            tmp.path().to_path_buf(),
            "http://localhost:4321".into(),
            IDLE_STOP,
        );
        let a = local.ensure(&service, "film_1").unwrap();
        let b = local.ensure(&service, "film_2").unwrap();
        assert_ne!(a.url, b.url);
        assert_ne!(a.token, b.token);
        assert_eq!(get(&a, "/write", &a.token), (200, "saved".into()));
        assert_eq!(get(&a, "/read", &a.token).1, "film_1");
        assert_eq!(
            get(&b, "/read", &b.token).1,
            "",
            "another key has its own files"
        );
        assert_eq!(
            get(&b, "/read", &a.token).0,
            401,
            "another key's token is refused"
        );
        assert!(tmp
            .path()
            .join(".pylon/services/editor/film_1/note")
            .is_file());

        // Setup ran once for both.
        assert_eq!(get(&a, "/setup", &a.token).1, get(&b, "/setup", &b.token).1);
        let runs = std::fs::read_to_string(tmp.path().join("services/editor/setup-runs")).unwrap();
        assert_eq!(runs.lines().count(), 1);

        // The same key again is the same process.
        assert_eq!(local.ensure(&service, "film_1").unwrap(), a);

        // maxInstances.
        let refused = local.ensure(&service, "film_3").unwrap_err();
        assert_eq!(refused.0, "SERVICE_INSTANCE_LIMIT");
        assert!(refused.1.contains("maxInstances is 2"), "{}", refused.1);

        // Destroy stops the process and deletes its files, and frees a place.
        assert!(local.destroy("editor", "film_1").unwrap());
        assert!(!local.destroy("editor", "film_1").unwrap());
        assert!(!tmp.path().join(".pylon/services/editor/film_1").exists());
        assert!(ureq::get(&format!("{}/health", a.url)).call().is_err());
        assert!(local.ensure(&service, "film_3").is_ok());
        assert_eq!(
            local.destroy("editor", "../film_2").unwrap_err().0,
            "INVALID_KEY"
        );
    }

    #[test]
    fn an_idle_process_stops_and_the_next_use_starts_it_with_its_files() {
        if !python() {
            return;
        }
        let (tmp, service) = app(5);
        let local = LocalBackend::new(
            tmp.path().to_path_buf(),
            "http://localhost:4321".into(),
            Duration::from_millis(300),
        );
        let first = local.ensure(&service, "film_1").unwrap();
        get(&first, "/write", &first.token);

        // A request in flight keeps it.
        local.in_use("editor", "film_1", true);
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(get(&first, "/read", &first.token).0, 200);
        local.in_use("editor", "film_1", false);

        let until = Instant::now() + Duration::from_secs(10);
        while ureq::get(&format!("{}/health", first.url)).call().is_ok() {
            assert!(Instant::now() < until, "the idle process was not stopped");
            std::thread::sleep(Duration::from_millis(100));
        }
        let again = local.ensure(&service, "film_1").unwrap();
        assert_ne!(again.token, first.token, "a new process has a new token");
        assert_eq!(
            get(&again, "/read", &again.token).1,
            "film_1",
            "its files stayed"
        );
    }

    #[test]
    fn a_server_that_exits_or_a_missing_directory_is_reported() {
        let (tmp, mut service) = app(5);
        service.setup = None;
        service.start = "echo boom; exit 3".into();
        let local = LocalBackend::new(
            tmp.path().to_path_buf(),
            "http://localhost:4321".into(),
            IDLE_STOP,
        );
        let failed = local.ensure(&service, "a").unwrap_err();
        assert_eq!(failed.0, "SERVICE_INSTANCE_FAILED");
        assert!(failed.1.contains("exited"), "{}", failed.1);
        service.dir = "services/missing".into();
        assert!(local
            .ensure(&service, "b")
            .unwrap_err()
            .1
            .contains("does not exist"));
    }
}
