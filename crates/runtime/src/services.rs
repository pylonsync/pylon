//! `ctx.services`: the machines of a service declared with `per`.
//!
//! A service with `per: "Film"` has one instance per row. The app asks for
//! a row's instance with `ctx.services.instance(name, key)` and talks to it
//! with `instance.fetch(path, init)`. This module is the host side of both.
//!
//! - **Where instances come from.** On Stack0 Cloud the host asks Cloud
//!   (`platformServiceInstanceEnsure`, with the project's
//!   `PYLON_SERVICES_TOKEN`), which makes the machine on first use and
//!   answers with its URL and token. Under `pylon dev` the host runs one
//!   local process per key ([`local`]). Anywhere else there are no
//!   instances and every call fails with `SERVICES_NOT_CONFIGURED`.
//! - **The token stays here.** The host makes each HTTP request and adds
//!   `Authorization: Bearer <the instance's token>`. Function code runs in
//!   the Bun child, which gets neither that token nor
//!   `PYLON_SERVICES_TOKEN` (the runner removes it from the child's
//!   environment).
//! - **The answer is kept for [`CACHE_TTL`].** After that the host asks
//!   again. That is how a new release reaches an instance (the backend
//!   moves it when it is asked for), how the backend learns the instance
//!   is still in use (`deleteAfterIdleDays`), and how an instance that was
//!   deleted elsewhere is found out.
//! - **Files an instance made.** `instance.store(path, opts)` has the host
//!   GET `path` from the instance into a temporary file and store it with
//!   the app's file storage, owned by the caller. The bytes never pass
//!   through the function, so the limit is the upload limit, not the 16 MB
//!   of a request body.
//! - **Deleted rows.** A write to a row of a `per` entity notes the row in
//!   the afterEdit outbox. When the row is gone at the end of the window,
//!   the dispatcher queues the instance with the row's id as its key for
//!   deletion ([`crate::service_rows`]).
//!
//! Blocking calls run on a worker thread. The thread that owns the event
//! sink waits on a channel and sends a heartbeat while nothing arrives, so
//! the function call is not timed out while a machine is made or a slow
//! response is awaited.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use pylon_kernel::ManifestService;

mod http;
pub mod local;
mod slots;

/// How long an instance's URL and token are used before the backend is
/// asked again. An idle machine on Cloud sleeps after about this long, so
/// the first request after a sleep always asks, and gets the new release.
pub const CACHE_TTL: Duration = Duration::from_secs(30);
/// How long `instance()` waits for an instance that is being made.
pub const ENSURE_WAIT: Duration = Duration::from_secs(120);
/// The longest one call to Cloud runs. Cloud moves an instance to a new
/// release inside one call, which can take over a minute.
const CLOUD_CALL_TIMEOUT: Duration = Duration::from_secs(130);
/// The most bytes of a request body. The TypeScript side checks it too.
pub const BODY_MAX_BYTES: usize = 16 * 1024 * 1024;
/// The most operations at once: on this server, and on one instance.
const MAX_RUNNING: usize = 128;
const MAX_RUNNING_PER_INSTANCE: usize = 32;
/// How long an operation over the limit waits for its turn.
const SLOT_WAIT: Duration = Duration::from_secs(30);
/// A heartbeat is sent when a call has produced nothing for this long.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// How often a waiting `handle_op` checks whether its call was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(250);
const CHUNK_BYTES: usize = 48 * 1024;

pub type OpError = (String, String);

/// Stores a file for `instance.store`: the file (at its start), its size,
/// its name, its content type, whether it is public, and the caller, who
/// owns it.
pub type StoreFileFn = dyn Fn(
        &mut std::fs::File,
        u64,
        &str,
        &str,
        bool,
        &pylon_functions::protocol::AuthInfo,
    ) -> Result<serde_json::Value, OpError>
    + Send
    + Sync;

/// Where `instance.store` puts files, and the most bytes one may hold.
struct FileStore {
    max_bytes: u64,
    store: Arc<StoreFileFn>,
}

fn err(code: &str, message: impl Into<String>) -> OpError {
    (code.to_string(), message.into())
}

/// Where a request to an instance goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    /// No trailing slash.
    pub url: String,
    pub token: String,
}

/// What makes and deletes instances.
pub trait Backend: Send + Sync {
    /// The instance for `key`, made when there is none. Blocks until it
    /// answers its health path, for at most [`ENSURE_WAIT`].
    fn ensure(&self, service: &ManifestService, key: &str) -> Result<Instance, OpError>;
    /// Delete the instance for `key`. False when there was none.
    fn destroy(&self, service_name: &str, key: &str) -> Result<bool, OpError>;
    /// A request to the instance is starting (`true`) or has ended.
    fn in_use(&self, _service_name: &str, _key: &str, _started: bool) {}
}

pub struct Services {
    /// The services declared with `per`, by name.
    per: HashMap<String, ManifestService>,
    backend: Option<Arc<dyn Backend>>,
    cache: Mutex<HashMap<(String, String), (Instance, Instant)>>,
    /// One lock per key: two calls for the same key ask the backend once.
    making: Mutex<HashMap<(String, String), Arc<Mutex<()>>>>,
    http: http::Client,
    slots: Arc<slots::Slots>,
    /// Set by the runtime once file storage exists.
    files: std::sync::OnceLock<FileStore>,
    /// Holds the queue of deleted rows. See [`Services::refuse_queued_keys`].
    rows: std::sync::OnceLock<std::sync::Weak<crate::Runtime>>,
}

/// One event of a `fetch`, from the worker thread to the event sink.
enum Event {
    Head(u16, Vec<(String, String)>),
    Chunk(Vec<u8>),
}

impl Services {
    /// `None` when the app declares no service with `per`.
    pub fn new(
        manifest: &pylon_kernel::AppManifest,
        backend: Option<Arc<dyn Backend>>,
    ) -> Option<Arc<Self>> {
        let per: HashMap<String, ManifestService> = manifest
            .services
            .iter()
            .filter(|s| s.per.is_some())
            .map(|s| (s.name.clone(), s.clone()))
            .collect();
        if per.is_empty() {
            return None;
        }
        Some(Arc::new(Self {
            per,
            backend,
            cache: Mutex::new(HashMap::new()),
            making: Mutex::new(HashMap::new()),
            files: std::sync::OnceLock::new(),
            rows: std::sync::OnceLock::new(),
            http: http::Client::new(),
            slots: slots::Slots::new(MAX_RUNNING, MAX_RUNNING_PER_INSTANCE, SLOT_WAIT),
        }))
    }

    /// The services for this process: Cloud's instances when the host has
    /// a services token, local processes under `pylon dev`, else none.
    /// `port` is the port this server listens on.
    pub fn from_env(manifest: &pylon_kernel::AppManifest, port: u16) -> Option<Arc<Self>> {
        if !manifest.services.iter().any(|s| s.per.is_some()) {
            return None;
        }
        let backend: Option<Arc<dyn Backend>> = if let Some(cloud) = CloudBackend::from_env() {
            Some(Arc::new(cloud))
        } else if crate::dev_access::dev_mode_enabled() {
            Some(Arc::new(local::LocalBackend::from_env(port)))
        } else {
            None
        };
        Self::new(manifest, backend)
    }

    /// Where `instance.store` puts files. A second call does nothing.
    pub fn set_file_store(&self, max_bytes: u64, store: Arc<StoreFileFn>) {
        let _ = self.files.set(FileStore { max_bytes, store });
    }

    /// Give out no instance for a key that is queued for deletion in
    /// `runtime`'s database: the instance holds the files of a deleted row.
    /// A second call does nothing.
    pub fn refuse_queued_keys(&self, runtime: &Arc<crate::Runtime>) {
        let _ = self.rows.set(Arc::downgrade(runtime));
    }

    fn check_not_queued(&self, name: &str, key: &str) -> Result<(), OpError> {
        let Some(rows) = self.rows.get() else {
            return Ok(());
        };
        let queued = rows
            .upgrade()
            .ok_or_else(|| "the server is stopping".to_string())
            .and_then(|runtime| crate::service_rows::is_queued(&runtime, name, key));
        match queued {
            Ok(false) => Ok(()),
            Ok(true) => Err(err(
                "SERVICE_INSTANCE_DELETING",
                format!("The row {key} was deleted, and its \"{name}\" instance is not deleted yet. Try again later."),
            )),
            Err(e) => Err(err(
                "SERVICES_BACKEND_ERROR",
                format!("The server could not read the queue of deleted instances: {e}"),
            )),
        }
    }

    fn backend(&self) -> Result<&Arc<dyn Backend>, OpError> {
        self.backend.as_ref().ok_or_else(|| {
            err(
                "SERVICES_NOT_CONFIGURED",
                "this host does not run service instances: it has no PYLON_SERVICES_TOKEN and is not `pylon dev`",
            )
        })
    }

    fn service(&self, name: &str) -> Result<&ManifestService, OpError> {
        self.per.get(name).ok_or_else(|| {
            err(
                "SERVICE_NOT_FOUND",
                format!("the app declares no service named \"{name}\" with per"),
            )
        })
    }

    fn check_key(key: &str) -> Result<(), OpError> {
        if pylon_kernel::is_service_instance_key(key) {
            Ok(())
        } else {
            Err(err(
                "INVALID_KEY",
                "an instance key is 1 to 64 letters, digits, _ or -",
            ))
        }
    }

    fn cached(&self, name: &str, key: &str) -> Option<Instance> {
        let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache
            .get(&(name.to_string(), key.to_string()))
            .filter(|(_, at)| at.elapsed() < CACHE_TTL)
            .map(|(instance, _)| instance.clone())
    }

    fn forget(&self, name: &str, key: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&(name.to_string(), key.to_string()));
    }

    /// The instance for `key`, from the cache or the backend.
    pub fn ensure(&self, name: &str, key: &str) -> Result<Instance, OpError> {
        let service = self.service(name)?;
        Self::check_key(key)?;
        self.check_not_queued(name, key)?;
        if let Some(instance) = self.cached(name, key) {
            return Ok(instance);
        }
        let backend = self.backend()?;
        let id = (name.to_string(), key.to_string());
        let lock = {
            let mut making = self.making.lock().unwrap_or_else(|p| p.into_inner());
            Arc::clone(making.entry(id.clone()).or_default())
        };
        let result = {
            let _one = lock.lock().unwrap_or_else(|p| p.into_inner());
            match self.cached(name, key) {
                Some(instance) => Ok(instance),
                None => backend.ensure(service, key).map(|instance| {
                    self.cache
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id.clone(), (instance.clone(), Instant::now()));
                    instance
                }),
            }
        };
        // The entry goes when no other call holds it, so the map does not
        // grow by one lock per key ever used.
        let mut making = self.making.lock().unwrap_or_else(|p| p.into_inner());
        if Arc::strong_count(&lock) <= 2 {
            making.remove(&id);
        }
        // The row can go while the backend makes the instance.
        if let Err(e) = self.check_not_queued(name, key) {
            self.forget(name, key);
            return Err(e);
        }
        result
    }

    /// Delete the instance for `key`. Also what the row-delete queue calls.
    pub fn destroy(&self, name: &str, key: &str) -> Result<bool, OpError> {
        Self::check_key(key)?;
        self.forget(name, key);
        self.backend()?.destroy(name, key)
    }

    /// Run one `services_op` from a function. `on_event` gets the response
    /// head and body chunks of a `fetch`, and a heartbeat while the call
    /// waits. `cancel` turns true when the handler stopped waiting.
    pub fn handle_op(
        self: &Arc<Self>,
        request: &serde_json::Value,
        auth: &pylon_functions::protocol::AuthInfo,
        on_event: &mut dyn FnMut(serde_json::Value),
        cancel: &AtomicBool,
    ) -> Result<serde_json::Value, OpError> {
        let text = |field: &str| -> Result<String, OpError> {
            request
                .get(field)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    err(
                        "INVALID_ARGS",
                        format!("ctx.services: {field} must be a string"),
                    )
                })
        };
        let op = text("op")?;
        let name = text("name")?;
        let key = text("key")?;
        // Refused before a thread starts.
        self.service(&name)?;
        Self::check_key(&key)?;

        // A heartbeat goes out once per HEARTBEAT of silence; the cancel
        // flag is checked every CANCEL_POLL.
        let mut last_event = Instant::now();
        let slot = self
            .slots
            .acquire((name.clone(), key.clone()), cancel, || {
                heartbeat(&mut last_event, on_event)
            })
            .map_err(|refused| match refused {
                slots::Refused::Cancelled => cancelled(),
                slots::Refused::Busy(why) => err("SERVICE_BUSY", why),
            })?;

        let (tx, rx) = mpsc::sync_channel::<Event>(8);
        let (done_tx, done_rx) = mpsc::channel::<Result<serde_json::Value, OpError>>();
        // True once this call returns for any reason. The worker's requests
        // stop then, and a `store` worker stores nothing.
        let abandoned = Arc::new(AtomicBool::new(false));
        let _abandon_on_return = SetOnDrop(Arc::clone(&abandoned));
        let stop = Arc::clone(&abandoned);
        let me = Arc::clone(self);
        let work: Box<dyn FnOnce() -> Result<serde_json::Value, OpError> + Send> = match op.as_str()
        {
            // Each closure owns the sender, so the channel closes when the
            // work ends and the loop below goes on to the result.
            "instance" => Box::new(move || {
                let _events = tx;
                me.ensure(&name, &key)
                    .map(|_| serde_json::json!({ "ok": true }))
            }),
            "destroy" => Box::new(move || {
                let _events = tx;
                me.destroy(&name, &key)
                    .map(|destroyed| serde_json::json!({ "destroyed": destroyed }))
            }),
            "fetch" => {
                let fetch = FetchRequest::parse(request)?;
                Box::new(move || {
                    let events = tx;
                    me.fetch(&name, &key, &fetch, &events)
                        .map(|_| serde_json::json!({ "done": true }))
                })
            }
            "store" => {
                let fetch = FetchRequest::parse(request)?;
                if fetch.method != "GET" || fetch.body.is_some() {
                    return Err(err(
                        "INVALID_ARGS",
                        "store: the request is a GET with no body",
                    ));
                }
                let file_name = text("file_name")?;
                let content_type = request
                    .get("content_type")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let public = request
                    .get("public")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let auth = auth.clone();
                let abandoned = Arc::clone(&abandoned);
                Box::new(move || {
                    let _events = tx;
                    me.store(
                        &name,
                        &key,
                        &fetch,
                        &file_name,
                        content_type.as_deref(),
                        public,
                        &auth,
                        &abandoned,
                    )
                })
            }
            other => {
                return Err(err(
                    "INVALID_ARGS",
                    format!("ctx.services: unknown op \"{other}\""),
                ))
            }
        };
        std::thread::Builder::new()
            .name("pylon-services-io".into())
            .spawn(move || {
                let _slot = slot;
                http::stop_when(stop);
                let _ = done_tx.send(work());
            })
            .map_err(|e| {
                err(
                    "SERVICES_OP_FAILED",
                    format!("could not start a thread: {e}"),
                )
            })?;

        let engine = base64::engine::general_purpose::STANDARD;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(Event::Head(status, headers)) => {
                    last_event = Instant::now();
                    on_event(serde_json::json!({
                        "kind": "head",
                        "status": status,
                        "headers": headers.iter().map(|(n, v)| [n, v]).collect::<Vec<_>>(),
                    }))
                }
                Ok(Event::Chunk(bytes)) => {
                    last_event = Instant::now();
                    on_event(serde_json::json!({
                        "kind": "chunk",
                        "data": engine.encode(&bytes),
                    }))
                }
                Err(RecvTimeoutError::Timeout) => heartbeat(&mut last_event, on_event),
                // The worker is done (it dropped its sender, or never had one).
                Err(RecvTimeoutError::Disconnected) => match done_rx.recv_timeout(CANCEL_POLL) {
                    Ok(result) => return result,
                    Err(RecvTimeoutError::Timeout) => heartbeat(&mut last_event, on_event),
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(err(
                            "SERVICES_OP_FAILED",
                            "the services thread ended without a result",
                        ))
                    }
                },
            }
        }
    }

    /// Send one request to the instance and pass its response to `tx`. An
    /// instance that refuses the token, or that cannot be reached, is asked
    /// for again once: it was deleted and made again since the answer was
    /// cached.
    fn fetch(
        &self,
        name: &str,
        key: &str,
        req: &FetchRequest,
        tx: &SyncSender<Event>,
    ) -> Result<(), OpError> {
        let backend = Arc::clone(self.backend()?);
        let mut retried = false;
        loop {
            let instance = self.ensure(name, key)?;
            backend.in_use(name, key, true);
            let outcome = self.send(&instance, req, tx);
            backend.in_use(name, key, false);
            match outcome {
                Ok(()) => return Ok(()),
                Err(SendError::Stale(_)) if !retried => {
                    retried = true;
                    self.forget(name, key);
                }
                Err(SendError::Stale(why)) | Err(SendError::Failed(why)) => {
                    return Err(err("SERVICE_REQUEST_FAILED", why))
                }
                // The handler stopped listening.
                Err(SendError::Gone) => return Ok(()),
            }
        }
    }

    fn send(
        &self,
        instance: &Instance,
        req: &FetchRequest,
        tx: &SyncSender<Event>,
    ) -> Result<(), SendError> {
        let mut call = self.http.request(&req.method, &instance.url, &req.path);
        for (name, value) in &req.headers {
            call = call.set(name, value);
        }
        call = call
            .set("authorization", &format!("Bearer {}", instance.token))
            // The body goes to the function as the instance sent it.
            .set("accept-encoding", "identity");
        let result = match &req.body {
            Some(body) => call.send_bytes(body),
            None => call.call(),
        };
        let response = match result {
            Ok(response) => response,
            // A status of 400 or more is still the instance's answer.
            Err(ureq::Error::Status(401, _)) => {
                return Err(SendError::Stale("the instance refused its token".into()))
            }
            Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(t)) => {
                let why = format!("the instance could not be reached: {t}");
                return Err(match t.kind() {
                    ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => {
                        SendError::Stale(why)
                    }
                    _ => SendError::Failed(why),
                });
            }
        };
        let headers: Vec<(String, String)> = response
            .headers_names()
            .into_iter()
            .filter(|name| !is_hop_header(name))
            .flat_map(|name| {
                response
                    .all(&name)
                    .into_iter()
                    .map(|value| (name.clone(), value.to_string()))
                    .collect::<Vec<_>>()
            })
            .collect();
        tx.send(Event::Head(response.status(), headers))
            .map_err(|_| SendError::Gone)?;
        let mut reader = response.into_reader();
        let mut buf = vec![0u8; CHUNK_BYTES];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => tx
                    .send(Event::Chunk(buf[..n].to_vec()))
                    .map_err(|_| SendError::Gone)?,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(SendError::Failed(format!("the response ended early: {e}"))),
            }
        }
    }
}

impl Services {
    /// GET `req.path` from the instance into a temporary file, then store
    /// the file. Retried once on a stale instance, as `fetch` is. Once
    /// `abandoned` is true nobody waits for the file's id, so the download
    /// stops and nothing is stored.
    #[allow(clippy::too_many_arguments)]
    fn store(
        &self,
        name: &str,
        key: &str,
        req: &FetchRequest,
        file_name: &str,
        content_type: Option<&str>,
        public: bool,
        auth: &pylon_functions::protocol::AuthInfo,
        abandoned: &AtomicBool,
    ) -> Result<serde_json::Value, OpError> {
        let files = self.files.get().ok_or_else(|| {
            err(
                "SERVICES_OP_FAILED",
                "this host has no file storage for instance.store",
            )
        })?;
        let backend = Arc::clone(self.backend()?);
        let mut retried = false;
        let (mut file, size, sent_type) = loop {
            let instance = self.ensure(name, key)?;
            if abandoned.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            backend.in_use(name, key, true);
            let outcome = self.download(&instance, req, files.max_bytes, abandoned);
            backend.in_use(name, key, false);
            match outcome {
                Ok(downloaded) => break downloaded,
                Err(DownloadError::Stale(_)) if !retried => {
                    retried = true;
                    self.forget(name, key);
                }
                Err(DownloadError::Stale(why)) => return Err(err("SERVICE_REQUEST_FAILED", why)),
                Err(DownloadError::Failed(e)) => return Err(e),
            }
        };
        let content_type = content_type
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .or(sent_type)
            .unwrap_or_else(|| "application/octet-stream".to_string());
        // The last point where nothing is stored yet.
        if abandoned.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        (files.store)(&mut file, size, file_name, &content_type, public, auth)
    }

    /// The body of a GET to the instance, in a temporary file at its start,
    /// with its size and its media type. Refuses a status that is not 2xx
    /// and a body over `max_bytes`.
    fn download(
        &self,
        instance: &Instance,
        req: &FetchRequest,
        max_bytes: u64,
        abandoned: &AtomicBool,
    ) -> Result<(std::fs::File, u64, Option<String>), DownloadError> {
        let failed = |code: &str, why: String| DownloadError::Failed(err(code, why));
        let too_large = || {
            failed(
                "FILE_TOO_LARGE",
                format!("instance.store accepts at most {max_bytes} bytes"),
            )
        };
        let mut call = self.http.request("GET", &instance.url, &req.path);
        for (name, value) in &req.headers {
            call = call.set(name, value);
        }
        let response = match call
            .set("authorization", &format!("Bearer {}", instance.token))
            .set("accept-encoding", "identity")
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::Status(401, _)) => {
                return Err(DownloadError::Stale(
                    "the instance refused its token".into(),
                ))
            }
            Err(ureq::Error::Status(code, _)) => {
                return Err(failed(
                    "SERVICE_REQUEST_FAILED",
                    format!("the instance answered HTTP {code}"),
                ))
            }
            Err(ureq::Error::Transport(t)) => {
                let why = format!("the instance could not be reached: {t}");
                return Err(match t.kind() {
                    ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => {
                        DownloadError::Stale(why)
                    }
                    _ => failed("SERVICE_REQUEST_FAILED", why),
                });
            }
        };
        // Redirects are not followed: one would send the token elsewhere.
        if !(200..300).contains(&response.status()) {
            return Err(failed(
                "SERVICE_REQUEST_FAILED",
                format!("the instance answered HTTP {}", response.status()),
            ));
        }
        if response
            .header("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .is_some_and(|declared| declared > max_bytes)
        {
            return Err(too_large());
        }
        let content_type = response
            .header("content-type")
            .and_then(pylon_storage::files::normalize_media_type);
        let mut file = tempfile::tempfile().map_err(|e| {
            failed(
                "SERVICES_OP_FAILED",
                format!("could not create a temporary file: {e}"),
            )
        })?;
        // One byte past the limit tells a body over it from one at it.
        // Saturating: the limit comes from the environment.
        let mut body = UntilAbandoned {
            inner: response.into_reader(),
            abandoned,
        }
        .take(max_bytes.saturating_add(1));
        let size = std::io::copy(&mut body, &mut file).map_err(|e| {
            if abandoned.load(Ordering::SeqCst) {
                DownloadError::Failed(cancelled())
            } else {
                failed(
                    "SERVICE_REQUEST_FAILED",
                    format!("the response ended early: {e}"),
                )
            }
        })?;
        if size > max_bytes {
            return Err(too_large());
        }
        file.seek(SeekFrom::Start(0)).map_err(|e| {
            failed(
                "SERVICES_OP_FAILED",
                format!("could not read the temporary file: {e}"),
            )
        })?;
        Ok((file, size, content_type))
    }
}

/// Send a `waiting` event when nothing went out for HEARTBEAT.
fn heartbeat(last_event: &mut Instant, on_event: &mut dyn FnMut(serde_json::Value)) {
    if last_event.elapsed() >= HEARTBEAT {
        on_event(serde_json::json!({ "kind": "waiting" }));
        *last_event = Instant::now();
    }
}

fn cancelled() -> OpError {
    err("SERVICE_REQUEST_CANCELLED", "the request was cancelled")
}

/// Sets its flag when dropped, on every way out of a scope.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A reader that fails once `abandoned` is true.
struct UntilAbandoned<'a, R> {
    inner: R,
    abandoned: &'a AtomicBool,
}

impl<R: Read> Read for UntilAbandoned<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.abandoned.load(Ordering::SeqCst) {
            // Not `Interrupted`: `io::copy` retries that one.
            return Err(std::io::Error::other("the request was cancelled"));
        }
        self.inner.read(buf)
    }
}

enum DownloadError {
    /// The cached URL or token no longer works. Worth one more try.
    Stale(String),
    Failed(OpError),
}

enum SendError {
    /// The cached URL or token no longer works. Worth one more try.
    Stale(String),
    Failed(String),
    /// Nothing listens for the response any more.
    Gone,
}

/// Headers that describe one connection, not the message.
fn is_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
    )
}

/// A `fetch` as the function sent it, checked.
#[derive(Debug)]
struct FetchRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl FetchRequest {
    fn parse(request: &serde_json::Value) -> Result<Self, OpError> {
        let bad = |what: &str| err("INVALID_ARGS", format!("fetch: {what}"));
        let method = request
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("GET")
            .to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
        ) {
            return Err(bad(
                "the method must be GET, HEAD, POST, PUT, PATCH, DELETE or OPTIONS",
            ));
        }
        let path = request.get("path").and_then(|v| v.as_str()).unwrap_or("");
        // The path is put after the instance's own URL, so the request can
        // only go to that instance. A control character could split the
        // request line.
        if !path.starts_with('/') || path.chars().any(|c| c.is_control() || c == ' ') {
            return Err(bad(
                "the path must start with \"/\" and hold no spaces or control characters",
            ));
        }
        let mut headers = Vec::new();
        for pair in request
            .get("headers")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(value)) = (
                pair.get(0).and_then(|v| v.as_str()),
                pair.get(1).and_then(|v| v.as_str()),
            ) else {
                return Err(bad("each header is a [name, value] pair of strings"));
            };
            let lower = name.to_ascii_lowercase();
            // The host sets these itself.
            if matches!(
                lower.as_str(),
                "authorization" | "host" | "content-length" | "accept-encoding"
            ) || is_hop_header(&lower)
            {
                continue;
            }
            let token = !lower.is_empty()
                && lower
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !token || value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
                return Err(bad("a header name or value is not valid"));
            }
            headers.push((lower, value.to_string()));
        }
        let body = match request.get("body").and_then(|v| v.as_str()) {
            None => None,
            Some(b64) => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|_| bad("the body is not base64"))?;
                if bytes.len() > BODY_MAX_BYTES {
                    return Err(err(
                        "SERVICE_BODY_TOO_LARGE",
                        format!(
                            "fetch: the request body is {} bytes; the most is {BODY_MAX_BYTES}",
                            bytes.len()
                        ),
                    ));
                }
                Some(bytes)
            }
        };
        if body.is_some() && matches!(method.as_str(), "GET" | "HEAD") {
            return Err(bad("a GET or HEAD request cannot have a body"));
        }
        Ok(Self {
            method,
            path: path.to_string(),
            headers,
            body,
        })
    }
}

/// Instances on Stack0 Cloud: the host asks Cloud for each one.
pub struct CloudBackend {
    ensure_url: String,
    destroy_url: String,
    token: String,
    agent: ureq::Agent,
    /// Tests shorten the waits.
    wait: Duration,
    first_backoff: Duration,
}

impl CloudBackend {
    /// `None` unless both `PYLON_CLOUD_URL` and `PYLON_SERVICES_TOKEN` are set.
    pub fn from_env() -> Option<Self> {
        let cloud = std::env::var("PYLON_CLOUD_URL")
            .ok()
            .filter(|s| !s.is_empty())?;
        let token = std::env::var("PYLON_SERVICES_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())?;
        Some(Self::new(&cloud, token))
    }

    pub fn new(cloud_url: &str, token: String) -> Self {
        let base = cloud_url.trim_end_matches('/');
        Self {
            ensure_url: format!("{base}/api/fn/platformServiceInstanceEnsure"),
            destroy_url: format!("{base}/api/fn/platformServiceInstanceDestroy"),
            token,
            agent: ureq::AgentBuilder::new()
                .timeout(CLOUD_CALL_TIMEOUT)
                .build(),
            wait: ENSURE_WAIT,
            first_backoff: Duration::from_millis(500),
        }
    }

    #[cfg(test)]
    fn with_waits(mut self, wait: Duration, first_backoff: Duration) -> Self {
        self.wait = wait;
        self.first_backoff = first_backoff;
        self
    }

    /// One call. `Err(Some(..))` is an answer from Cloud that will not
    /// change (a limit, a bad key); `Err(None)` is worth another try.
    fn call(
        &self,
        url: &str,
        service: &str,
        key: &str,
    ) -> Result<serde_json::Value, Option<OpError>> {
        let result = self
            .agent
            .post(url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_json(serde_json::json!({ "service": service, "key": key }));
        match result {
            Ok(response) => response.into_json::<serde_json::Value>().map_err(|e| {
                tracing::warn!("[services] Cloud sent an answer that is not JSON: {e}");
                None
            }),
            Err(ureq::Error::Status(status, response)) => {
                let body: serde_json::Value =
                    response.into_json().unwrap_or(serde_json::Value::Null);
                let detail = body.get("error").filter(|e| e.is_object()).unwrap_or(&body);
                let code = detail.get("code").and_then(|v| v.as_str()).unwrap_or("");
                let message = detail.get("message").and_then(|v| v.as_str()).unwrap_or("");
                // Cloud being busy or restarting passes; its own refusals do not.
                if status >= 500 || status == 429 && !code.starts_with("SERVICE_") {
                    tracing::warn!("[services] Cloud answered {status} {code}; trying again");
                    return Err(None);
                }
                Err(Some(err(
                    if code.is_empty() {
                        "SERVICES_BACKEND_ERROR"
                    } else {
                        code
                    },
                    if message.is_empty() {
                        format!("Stack0 Cloud answered {status}")
                    } else {
                        message.to_string()
                    },
                )))
            }
            Err(ureq::Error::Transport(t)) => {
                tracing::warn!("[services] Cloud could not be reached: {t}");
                Err(None)
            }
        }
    }
}

impl Backend for CloudBackend {
    fn ensure(&self, service: &ManifestService, key: &str) -> Result<Instance, OpError> {
        let until = Instant::now() + self.wait;
        let mut backoff = self.first_backoff;
        loop {
            match self.call(&self.ensure_url, &service.name, key) {
                Ok(answer) => {
                    if answer.get("status").and_then(|v| v.as_str()) == Some("ready") {
                        let url = answer.get("url").and_then(|v| v.as_str()).unwrap_or("");
                        let token = answer.get("token").and_then(|v| v.as_str()).unwrap_or("");
                        if !url.starts_with("https://") || token.is_empty() {
                            return Err(err(
                                "SERVICES_BACKEND_ERROR",
                                "Stack0 Cloud sent an instance with no URL or token",
                            ));
                        }
                        return Ok(Instance {
                            url: url.trim_end_matches('/').to_string(),
                            token: token.to_string(),
                        });
                    }
                    // "creating": it is being made, or moved to a new release.
                }
                Err(Some(refusal)) => return Err(refusal),
                Err(None) => {}
            }
            if Instant::now() + backoff >= until {
                return Err(err(
                    "SERVICE_INSTANCE_TIMEOUT",
                    format!(
                        "the \"{}\" instance for {key} was not ready in {} seconds; try again",
                        service.name,
                        self.wait.as_secs()
                    ),
                ));
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(3));
        }
    }

    fn destroy(&self, service_name: &str, key: &str) -> Result<bool, OpError> {
        match self.call(&self.destroy_url, service_name, key) {
            Ok(answer) => Ok(answer
                .get("destroyed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)),
            Err(Some(refusal)) => Err(refusal),
            Err(None) => Err(err(
                "SERVICES_BACKEND_ERROR",
                "Stack0 Cloud could not be reached; the delete was not done",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    fn manifest() -> pylon_kernel::AppManifest {
        let services: Vec<ManifestService> = serde_json::from_value(serde_json::json!([
            { "name": "editor", "dir": "services/editor", "start": "run", "per": "Film", "maxInstances": 5 },
            { "name": "worker", "dir": "services/worker", "start": "run", "urlEnv": "WORKER_URL" }
        ]))
        .expect("services");
        pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Film".into(),
                ..Default::default()
            }],
            services,
            ..Default::default()
        }
    }

    /// A backend that counts its calls and hands out what the test set.
    struct Fake {
        instance: Mutex<Instance>,
        ensures: AtomicUsize,
        destroys: AtomicUsize,
    }

    impl Fake {
        fn at(url: &str, token: &str) -> Arc<Self> {
            Arc::new(Self {
                instance: Mutex::new(Instance {
                    url: url.into(),
                    token: token.into(),
                }),
                ensures: AtomicUsize::new(0),
                destroys: AtomicUsize::new(0),
            })
        }
    }

    impl Backend for Fake {
        fn ensure(&self, _service: &ManifestService, _key: &str) -> Result<Instance, OpError> {
            self.ensures.fetch_add(1, Ordering::SeqCst);
            Ok(self.instance.lock().unwrap().clone())
        }
        fn destroy(&self, _name: &str, _key: &str) -> Result<bool, OpError> {
            Ok(self.destroys.fetch_add(1, Ordering::SeqCst) == 0)
        }
    }

    /// An HTTP server that answers each request with `answer(request text)`.
    /// Returns its URL and the requests it got.
    fn server(
        answer: impl Fn(&str) -> String + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut text = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    let end = line == "\r\n";
                    text.push_str(&line);
                    if end {
                        break;
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                text.push_str(&String::from_utf8_lossy(&body));
                let reply = answer(&text);
                log.lock().unwrap().push(text);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, seen)
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\nx-extra: 1\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn run(
        services: &Arc<Services>,
        request: serde_json::Value,
    ) -> (Result<serde_json::Value, OpError>, Vec<serde_json::Value>) {
        let mut events = Vec::new();
        let result = services.handle_op(
            &request,
            &pylon_functions::protocol::AuthInfo::default(),
            &mut |e| events.push(e),
            &AtomicBool::new(false),
        );
        (result, events)
    }

    #[test]
    fn only_services_with_per_are_served() {
        let fake = Fake::at("http://127.0.0.1:1", "t");
        let services = Services::new(&manifest(), Some(fake)).unwrap();
        let (result, _) = run(
            &services,
            serde_json::json!({ "op": "instance", "name": "worker", "key": "a" }),
        );
        assert_eq!(result.unwrap_err().0, "SERVICE_NOT_FOUND");
        let mut none = manifest();
        none.services.retain(|s| s.per.is_none());
        assert!(Services::new(&none, None).is_none());
    }

    #[test]
    fn a_bad_key_never_reaches_the_backend() {
        let fake = Fake::at("http://127.0.0.1:1", "t");
        let services = Services::new(&manifest(), Some(fake.clone())).unwrap();
        for key in ["", "a/b", "a b", "../x", "é", &"a".repeat(65)] {
            let (result, _) = run(
                &services,
                serde_json::json!({ "op": "instance", "name": "editor", "key": key }),
            );
            assert_eq!(result.unwrap_err().0, "INVALID_KEY", "key {key:?}");
            assert_eq!(
                services.destroy("editor", key).unwrap_err().0,
                "INVALID_KEY"
            );
        }
        assert_eq!(fake.ensures.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_instance_is_asked_for_once_and_then_kept() {
        let fake = Fake::at("http://127.0.0.1:1", "t");
        let services = Services::new(&manifest(), Some(fake.clone())).unwrap();
        for _ in 0..3 {
            let (result, _) = run(
                &services,
                serde_json::json!({ "op": "instance", "name": "editor", "key": "film_1" }),
            );
            assert_eq!(result.unwrap(), serde_json::json!({ "ok": true }));
        }
        assert_eq!(fake.ensures.load(Ordering::SeqCst), 1);
        services.ensure("editor", "film_2").unwrap();
        assert_eq!(fake.ensures.load(Ordering::SeqCst), 2);
        // A destroy drops the kept answer.
        let (result, _) = run(
            &services,
            serde_json::json!({ "op": "destroy", "name": "editor", "key": "film_1" }),
        );
        assert_eq!(result.unwrap(), serde_json::json!({ "destroyed": true }));
        let (again, _) = run(
            &services,
            serde_json::json!({ "op": "destroy", "name": "editor", "key": "film_1" }),
        );
        assert_eq!(again.unwrap(), serde_json::json!({ "destroyed": false }));
        services.ensure("editor", "film_1").unwrap();
        assert_eq!(fake.ensures.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn no_backend_says_so() {
        let services = Services::new(&manifest(), None).unwrap();
        let (result, _) = run(
            &services,
            serde_json::json!({ "op": "instance", "name": "editor", "key": "a" }),
        );
        assert_eq!(result.unwrap_err().0, "SERVICES_NOT_CONFIGURED");
    }

    #[test]
    fn fetch_adds_the_token_and_streams_the_response() {
        let (url, seen) = server(|_| ok("hello from the instance"));
        let services = Services::new(&manifest(), Some(Fake::at(&url, "instance-token"))).unwrap();
        let body = base64::engine::general_purpose::STANDARD.encode(b"{\"frame\":1}");
        let (result, events) = run(
            &services,
            serde_json::json!({
                "op": "fetch", "name": "editor", "key": "film_1", "method": "post", "path": "/render?x=1",
                "headers": [["Content-Type", "application/json"], ["Authorization", "Bearer from-the-app"], ["Host", "evil.example"]],
                "body": body,
            }),
        );
        assert_eq!(result.unwrap(), serde_json::json!({ "done": true }));
        let request = seen.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /render?x=1 HTTP/1.1"),
            "{request}"
        );
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer instance-token"),
            "{request}"
        );
        assert!(
            !request.contains("from-the-app"),
            "the app cannot set the token"
        );
        assert!(
            !request.contains("evil.example"),
            "the app cannot set the host"
        );
        assert!(lower.contains("content-type: application/json"));
        assert!(request.ends_with("{\"frame\":1}"));

        assert_eq!(events[0]["kind"], "head");
        assert_eq!(events[0]["status"], 200);
        let headers = events[0]["headers"].as_array().unwrap();
        assert!(headers.contains(&serde_json::json!(["x-extra", "1"])));
        assert!(
            !headers.iter().any(|h| h[0] == "connection"),
            "hop headers are dropped"
        );
        let data: Vec<u8> = events
            .iter()
            .filter(|e| e["kind"] == "chunk")
            .flat_map(|e| {
                base64::engine::general_purpose::STANDARD
                    .decode(e["data"].as_str().unwrap())
                    .unwrap()
            })
            .collect();
        assert_eq!(data, b"hello from the instance");
    }

    #[test]
    fn an_error_status_is_still_a_response() {
        let (url, _) = server(|_| {
            "HTTP/1.1 503 Service Unavailable\r\nconnection: close\r\ncontent-length: 4\r\n\r\nbusy"
                .into()
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let (result, events) = run(
            &services,
            serde_json::json!({ "op": "fetch", "name": "editor", "key": "a", "path": "/" }),
        );
        assert!(result.is_ok());
        assert_eq!(events[0]["status"], 503);
    }

    #[test]
    fn a_refused_token_asks_for_the_instance_again_once() {
        let hits = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&hits);
        let (url, _) = server(move |request| {
            n.fetch_add(1, Ordering::SeqCst);
            if request.to_ascii_lowercase().contains("bearer new-token") {
                ok("in")
            } else {
                "HTTP/1.1 401 Unauthorized\r\nconnection: close\r\ncontent-length: 2\r\n\r\nno"
                    .into()
            }
        });
        let fake = Fake::at(&url, "old-token");
        let services = Services::new(&manifest(), Some(fake.clone())).unwrap();
        services.ensure("editor", "a").unwrap();
        // The instance was made again elsewhere: it has a new token.
        fake.instance.lock().unwrap().token = "new-token".into();
        let (result, events) = run(
            &services,
            serde_json::json!({ "op": "fetch", "name": "editor", "key": "a", "path": "/" }),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(events[0]["status"], 200);
        assert_eq!(fake.ensures.load(Ordering::SeqCst), 2);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // A token that stays refused is an error, after one more try.
        fake.instance.lock().unwrap().token = "wrong".into();
        services.forget("editor", "a");
        let (result, _) = run(
            &services,
            serde_json::json!({ "op": "fetch", "name": "editor", "key": "a", "path": "/" }),
        );
        assert_eq!(result.unwrap_err().0, "SERVICE_REQUEST_FAILED");
    }

    #[test]
    fn a_fetch_that_could_leave_the_instance_is_refused() {
        let services =
            Services::new(&manifest(), Some(Fake::at("http://127.0.0.1:1", "t"))).unwrap();
        let base = serde_json::json!({ "op": "fetch", "name": "editor", "key": "a" });
        let with = |extra: serde_json::Value| {
            let mut request = base.clone();
            request
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            run(&services, request).0.unwrap_err().0
        };
        assert_eq!(
            with(serde_json::json!({ "path": "https://evil.example/x" })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "@evil.example/x" })),
            "INVALID_ARGS"
        );
        assert_eq!(with(serde_json::json!({ "path": "/x y" })), "INVALID_ARGS");
        assert_eq!(
            with(serde_json::json!({ "path": "/x\r\nHost: evil" })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "/", "method": "CONNECT" })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "/", "headers": [["x-a", "b\r\nx-c: d"]] })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "/", "headers": [["bad name", "v"]] })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "/", "body": "aGk=" })),
            "INVALID_ARGS"
        );
        assert_eq!(
            with(serde_json::json!({ "path": "/", "method": "POST", "body": "not base64!" })),
            "INVALID_ARGS"
        );
    }

    #[test]
    fn a_redirect_is_returned_and_not_followed() {
        let (url, seen) = server(|_| {
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/steal\r\nconnection: close\r\ncontent-length: 0\r\n\r\n".into()
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let (result, events) = run(
            &services,
            serde_json::json!({ "op": "fetch", "name": "editor", "key": "a", "path": "/" }),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(events[0]["status"], 302);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_cancelled_call_stops() {
        let services =
            Services::new(&manifest(), Some(Fake::at("http://127.0.0.1:1", "t"))).unwrap();
        let cancel = AtomicBool::new(true);
        let result = services.handle_op(
            &serde_json::json!({ "op": "instance", "name": "editor", "key": "a" }),
            &pylon_functions::protocol::AuthInfo::default(),
            &mut |_| {},
            &cancel,
        );
        assert_eq!(result.unwrap_err().0, "SERVICE_REQUEST_CANCELLED");
    }

    #[test]
    fn a_cancelled_fetch_leaves_a_silent_instance() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (closed_tx, closed) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Reads the request, answers nothing, and sees the connection end.
            let _ = std::io::copy(&mut stream, &mut std::io::sink());
            let _ = closed_tx.send(());
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        });
        let result = services.handle_op(
            &serde_json::json!({ "op": "fetch", "name": "editor", "key": "a", "path": "/" }),
            &pylon_functions::protocol::AuthInfo::default(),
            &mut |_| {},
            &cancel,
        );
        assert_eq!(result.unwrap_err().0, "SERVICE_REQUEST_CANCELLED");
        closed
            .recv_timeout(Duration::from_secs(5))
            .expect("the request goes on after its call ended");
    }

    #[test]
    fn operations_over_the_limit_wait_and_then_are_refused() {
        let slots = slots::Slots::new(3, 2, Duration::from_millis(600));
        let never = AtomicBool::new(false);
        let id = |key: &str| ("editor".to_string(), key.to_string());
        let first = slots.acquire(id("a"), &never, || {}).ok().unwrap();
        let _second = slots.acquire(id("a"), &never, || {}).ok().unwrap();
        assert!(matches!(
            slots.acquire(id("a"), &never, || {}),
            Err(slots::Refused::Busy(_))
        ));
        let _other = slots.acquire(id("b"), &never, || {}).ok().unwrap();
        assert!(matches!(
            slots.acquire(id("c"), &never, || {}),
            Err(slots::Refused::Busy(_))
        ));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        let _third = slots.acquire(id("a"), &never, || {}).ok().unwrap();
        assert!(matches!(
            slots.acquire(id("a"), &AtomicBool::new(true), || {}),
            Err(slots::Refused::Cancelled)
        ));
    }

    /// What a test file store was given: name, content type, public, owner, bytes.
    type Stored = Arc<Mutex<Vec<(String, String, bool, Option<String>, Vec<u8>)>>>;

    fn with_store(services: &Arc<Services>, max_bytes: u64) -> Stored {
        let stored: Stored = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&stored);
        services.set_file_store(
            max_bytes,
            Arc::new(move |file, size, name, content_type, public, auth| {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes.len() as u64, size);
                log.lock().unwrap().push((
                    name.to_string(),
                    content_type.to_string(),
                    public,
                    auth.user_id.clone(),
                    bytes,
                ));
                Ok(serde_json::json!({ "id": "f1", "url": "/api/files/f1", "size": size }))
            }),
        );
        stored
    }

    fn store_op(path: &str) -> serde_json::Value {
        serde_json::json!({
            "op": "store", "name": "editor", "key": "a", "path": path,
            "file_name": "cut.mp4", "public": false,
        })
    }

    #[test]
    fn store_saves_the_body_for_the_caller_with_the_token() {
        let (url, seen) = server(|_| {
            "HTTP/1.1 200 OK\r\ncontent-type: video/mp4\r\nconnection: close\r\ncontent-length: 5\r\n\r\nmovie".into()
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "tok"))).unwrap();
        let stored = with_store(&services, 1024);
        let auth = pylon_functions::protocol::AuthInfo {
            user_id: Some("u1".into()),
            ..Default::default()
        };
        let result = services.handle_op(
            &store_op("/exports/1.mp4"),
            &auth,
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert_eq!(result.unwrap()["id"], "f1");
        let stored = stored.lock().unwrap();
        assert_eq!(
            stored[0],
            (
                "cut.mp4".to_string(),
                "video/mp4".to_string(),
                false,
                Some("u1".to_string()),
                b"movie".to_vec()
            )
        );
        let request = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(request.starts_with("get /exports/1.mp4 "), "{request}");
        assert!(request.contains("authorization: bearer tok"), "{request}");
    }

    #[test]
    fn store_takes_the_largest_limit_without_wrapping() {
        let (url, _) = server(|_| ok("movie"));
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let stored = with_store(&services, u64::MAX);
        assert_eq!(run(&services, store_op("/x")).0.unwrap()["size"], 5);
        assert_eq!(stored.lock().unwrap()[0].4, b"movie".to_vec());
    }

    #[test]
    fn a_store_cancelled_while_downloading_stores_nothing() {
        // An instance that sends its head, then one byte every 50 ms.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let sending = Arc::new(AtomicBool::new(true));
        let still_sending = Arc::clone(&sending);
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: video/mp4\r\ncontent-length: 200\r\n\r\n",
            );
            for _ in 0..200 {
                if stream.write_all(b"x").and_then(|_| stream.flush()).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            still_sending.store(false, Ordering::SeqCst);
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let stored = with_store(&services, 1024);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let caller = std::thread::spawn(move || {
            services
                .handle_op(
                    &store_op("/slow"),
                    &pylon_functions::protocol::AuthInfo::default(),
                    &mut |_| {},
                    &flag,
                )
                .unwrap_err()
                .0
        });
        std::thread::sleep(Duration::from_millis(300));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(caller.join().unwrap(), "SERVICE_REQUEST_CANCELLED");
        // The worker stops reading at its next chunk and closes the
        // connection, so the instance's writes fail long before its 10 s.
        let started = Instant::now();
        while sending.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!sending.load(Ordering::SeqCst), "the download kept going");
        assert!(stored.lock().unwrap().is_empty());
    }

    #[test]
    fn store_refuses_an_error_a_large_body_and_a_request_with_a_body() {
        let (url, _) = server(|_| {
            "HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n".into()
        });
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let stored = with_store(&services, 1024);
        assert_eq!(
            run(&services, store_op("/missing")).0.unwrap_err().0,
            "SERVICE_REQUEST_FAILED"
        );

        let (url, _) = server(|_| ok("0123456789"));
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        let small = with_store(&services, 4);
        assert_eq!(
            run(&services, store_op("/big")).0.unwrap_err().0,
            "FILE_TOO_LARGE"
        );

        let mut posted = store_op("/x");
        posted["method"] = "POST".into();
        assert_eq!(run(&services, posted).0.unwrap_err().0, "INVALID_ARGS");
        assert!(stored.lock().unwrap().is_empty());
        assert!(small.lock().unwrap().is_empty());
    }

    #[test]
    fn store_needs_file_storage() {
        let (url, _) = server(|_| ok("x"));
        let services = Services::new(&manifest(), Some(Fake::at(&url, "t"))).unwrap();
        assert_eq!(
            run(&services, store_op("/x")).0.unwrap_err().0,
            "SERVICES_OP_FAILED"
        );
    }

    fn editor() -> ManifestService {
        manifest()
            .services
            .into_iter()
            .find(|s| s.name == "editor")
            .unwrap()
    }

    fn json(status: &str, body: serde_json::Value) -> String {
        let text = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{text}",
            text.len()
        )
    }

    #[test]
    fn cloud_waits_while_an_instance_is_made() {
        let calls = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&calls);
        let (url, seen) = server(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) < 2 {
                json("200 OK", serde_json::json!({ "status": "creating" }))
            } else {
                json(
                    "200 OK",
                    serde_json::json!({ "status": "ready", "url": "https://svi-a.sprites.app/", "token": "tok" }),
                )
            }
        });
        let cloud = CloudBackend::new(&url, "services-token".into())
            .with_waits(Duration::from_secs(5), Duration::from_millis(5));
        let instance = cloud.ensure(&editor(), "film_1").unwrap();
        assert_eq!(
            instance,
            Instance {
                url: "https://svi-a.sprites.app".into(),
                token: "tok".into()
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let request = seen.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /api/fn/platformServiceInstanceEnsure "),
            "{request}"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer services-token"));
        assert!(
            request.ends_with(r#"{"key":"film_1","service":"editor"}"#),
            "{request}"
        );
    }

    #[test]
    fn cloud_passes_on_a_refusal_and_gives_up_on_a_wait_that_is_too_long() {
        let (url, _) = server(|_| {
            json(
                "400 Bad Request",
                serde_json::json!({ "error": { "code": "SERVICE_INSTANCE_LIMIT", "message": "Service \"editor\" has 5 instances, and its maxInstances is 5." } }),
            )
        });
        let cloud = CloudBackend::new(&url, "t".into())
            .with_waits(Duration::from_secs(5), Duration::from_millis(5));
        let refused = cloud.ensure(&editor(), "a").unwrap_err();
        assert_eq!(refused.0, "SERVICE_INSTANCE_LIMIT");
        assert!(refused.1.contains("maxInstances is 5"));

        let (slow, _) = server(|_| json("200 OK", serde_json::json!({ "status": "creating" })));
        let cloud = CloudBackend::new(&slow, "t".into())
            .with_waits(Duration::from_millis(60), Duration::from_millis(5));
        assert_eq!(
            cloud.ensure(&editor(), "a").unwrap_err().0,
            "SERVICE_INSTANCE_TIMEOUT"
        );

        // Cloud restarting is waited out.
        let calls = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&calls);
        let (flaky, _) = server(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                json("503 Service Unavailable", serde_json::json!({}))
            } else {
                json(
                    "200 OK",
                    serde_json::json!({ "status": "ready", "url": "https://svi-a.sprites.app", "token": "tok" }),
                )
            }
        });
        let cloud = CloudBackend::new(&flaky, "t".into())
            .with_waits(Duration::from_secs(5), Duration::from_millis(5));
        assert!(cloud.ensure(&editor(), "a").is_ok());
    }

    #[test]
    fn cloud_refuses_an_instance_that_is_not_https() {
        let (url, _) = server(|_| {
            json(
                "200 OK",
                serde_json::json!({ "status": "ready", "url": "http://10.0.0.1", "token": "tok" }),
            )
        });
        let cloud = CloudBackend::new(&url, "t".into())
            .with_waits(Duration::from_secs(1), Duration::from_millis(5));
        assert_eq!(
            cloud.ensure(&editor(), "a").unwrap_err().0,
            "SERVICES_BACKEND_ERROR"
        );
    }

    #[test]
    fn cloud_destroy_reports_what_happened() {
        let (url, seen) = server(|_| json("200 OK", serde_json::json!({ "destroyed": true })));
        let cloud = CloudBackend::new(&url, "t".into());
        assert!(cloud.destroy("editor", "film_1").unwrap());
        assert!(seen.lock().unwrap()[0].starts_with("POST /api/fn/platformServiceInstanceDestroy "));
    }
}
