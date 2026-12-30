//! Pluggable file storage abstraction.
//!
//! Provides a trait for file storage operations that can be implemented
//! for local disk, S3, R2, GCS, or any other storage backend.

use serde::{Deserialize, Serialize};
use std::io::Read;

// ---------------------------------------------------------------------------
// File ownership
// ---------------------------------------------------------------------------

/// Owner of a stored file. Recorded at upload time; checked on retrieval so
/// a logged-in caller cannot enumerate file IDs uploaded by other users.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOwner {
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// The uploader asked for `visibility: "public"` at `/api/files/init`:
    /// anyone may read the file, signed in or not. Writes and deletes stay
    /// owner-only. Sidecars written before this field read as private.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
}

impl FileOwner {
    /// Whether this is `user_id` acting in `tenant_id`.
    pub fn is(&self, user_id: &str, tenant_id: Option<&str>) -> bool {
        self.user_id == user_id && self.tenant_id.as_deref() == tenant_id
    }
}

/// Who may read a stored file. A backend with separate public and private
/// storage (Stack0) picks where the bytes go from this, so it is given
/// when the file is created, not only to [`FileStorage::record_owner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// The owner, a signed URL, or an unscoped admin.
    Private,
    /// Anyone, signed in or not.
    Public,
}

impl Visibility {
    pub fn from_public(public: bool) -> Self {
        if public {
            Visibility::Public
        } else {
            Visibility::Private
        }
    }

    pub fn is_public(self) -> bool {
        self == Visibility::Public
    }
}

// ---------------------------------------------------------------------------
// File storage trait
// ---------------------------------------------------------------------------

/// Pluggable file storage backend.
///
/// As of v0.3.91 the canonical upload flow is the 3-step
/// `init_upload` → client PUTs to returned `upload_url` → `confirm_upload`
/// dance. Bytes never go through pylon's HTTP server for backends that
/// support direct-to-storage uploads (Stack0 returns S3 presigned URLs).
/// `store()` is still useful for server-side internal callers (jobs,
/// codegen, fixtures) that want to upload bytes they already have in
/// memory — implementations typically express it as init + bytes + confirm.
pub trait FileStorage: Send + Sync {
    /// Step 1: prepare an upload slot. Returns the URL the client will
    /// PUT the raw bytes to, plus the backend-native `asset_id` the
    /// client passes to `confirm_upload` once the PUT completes.
    ///
    /// For Stack0 this is an S3 presigned URL — pylon never sees the
    /// bytes. For LocalFileStorage this is a pylon-served PUT endpoint
    /// like `/api/files/local-put/<id>` that writes to the local disk.
    fn init_upload(
        &self,
        name: &str,
        content_type: &str,
        size: usize,
        visibility: Visibility,
    ) -> Result<UploadInit, FileStorageError>;

    /// Step 3: confirm the upload completed. Returns the canonical
    /// `StoredFile` (id + public/CDN URL + size). The router records
    /// ownership at this point — the caller's user_id becomes the
    /// asset's owner.
    fn confirm_upload(&self, asset_id: &str) -> Result<StoredFile, FileStorageError>;

    /// One-shot server-side upload. Convenience for callers that have
    /// the bytes in memory already (server-internal jobs, tests,
    /// pre-staged fixtures). Default impl does init → write → confirm
    /// against `self`, so backends only have to implement init/confirm
    /// + a private "write" path. Stack0 overrides this to do its
    /// 3-step S3 dance internally.
    fn store(
        &self,
        name: &str,
        content: &[u8],
        content_type: &str,
        visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError>;

    /// [`Self::store`] from a reader that yields exactly `size` bytes. A
    /// reader that ends early, or has more, is refused with `SIZE_MISMATCH`.
    ///
    /// The built-in backends stream the bytes to storage. The default reads
    /// them into memory first.
    fn store_reader(
        &self,
        name: &str,
        content: &mut dyn Read,
        size: u64,
        content_type: &str,
        visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        let mut buf = Vec::new();
        content
            .take(size.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(read_failed)?;
        if buf.len() as u64 != size {
            return Err(size_mismatch(size));
        }
        self.store(name, &buf, content_type, visibility)
    }

    /// Retrieve file content by ID. Only used by local backend; Stack0
    /// (and other CDN-fronted backends) prefers serving via
    /// `direct_url`. The HTTP layer's `GET /api/files/<id>` checks
    /// `direct_url` first and 302-redirects when available, falling
    /// back to `get()` for backends without a CDN URL.
    fn get(&self, id: &str) -> Result<Vec<u8>, FileStorageError>;

    /// [`Self::get`], reading at most `max` bytes: a larger file is refused
    /// with `FILE_TOO_LARGE` without holding it all in memory. The
    /// built-in backends stop reading at the limit; the default reads the
    /// whole file first, so a backend with large files should override it.
    fn get_limited(&self, id: &str, max: usize) -> Result<Vec<u8>, FileStorageError> {
        let bytes = self.get(id)?;
        if bytes.len() > max {
            return Err(file_too_large(max));
        }
        Ok(bytes)
    }

    /// Delete a file by ID. Returns `Ok(true)` when the file existed
    /// and was removed, `Ok(false)` when it was already absent.
    fn delete(&self, id: &str) -> Result<bool, FileStorageError>;

    /// Public URL where bytes can be served from directly, bypassing
    /// pylon. For Stack0 this is the asset's `cdnUrl`. For
    /// LocalFileStorage this returns `None` because there's no public
    /// CDN — bytes are proxied through pylon's `GET /api/files/<id>`.
    ///
    /// The HTTP layer uses this to 302-redirect retrievals straight
    /// to the CDN for backends that have one, so large files never
    /// transit pylon's process. Pre-0.3.91 pylon's `get()` did a
    /// 2-step lookup that read bytes from the CDN and re-served them
    /// — a 30MB recording would balloon pylon's RSS twice (once for
    /// the upload proxy, once for the read).
    fn direct_url(&self, _id: &str) -> Result<Option<String>, FileStorageError> {
        Ok(None)
    }

    /// A URL that a service outside the app can fetch the file from, with
    /// no session and no Pylon in between: the CDN URL of a public file, or
    /// a presigned URL for a private one. It is a bearer capability.
    ///
    /// The URL works for `ttl_secs`, within what the backend allows: at
    /// most 7 days on S3 and Stack0, and at least 1 hour for a private
    /// Stack0 file. `Ok(None)`: the file does not exist. A private S3 URL is
    /// signed without a lookup, so it is returned for any id.
    ///
    /// Local disk has no such URL and answers `NO_EXTERNAL_URL`.
    fn external_url(&self, _id: &str, _ttl_secs: u64) -> Result<Option<String>, FileStorageError> {
        Err(FileStorageError {
            code: "NO_EXTERNAL_URL".into(),
            message: "this file storage has no URL outside the app; use PYLON_FILES_PROVIDER=stack0 or s3".into(),
        })
    }

    /// Record the owner of a stored file. Called by the confirm path
    /// immediately after `confirm_upload()` so ownership is persisted
    /// next to the bytes. Default impl is a noop for backends that
    /// delegate auth elsewhere (e.g., Stack0, where access is mediated
    /// by a CDN-level API key + the URL is opaque enough to not
    /// enumerate).
    fn record_owner(&self, _id: &str, _owner: &FileOwner) -> Result<(), FileStorageError> {
        Ok(())
    }

    /// Bind the asset that [`Self::init_upload`] made to the user who
    /// uploads it, before any bytes come. `size` is the declared size. The
    /// default records the owner. Local disk also refuses the upload when
    /// the user has too many open uploads or the disk has no room.
    fn begin_upload(
        &self,
        id: &str,
        owner: &FileOwner,
        _size: u64,
    ) -> Result<(), FileStorageError> {
        self.record_owner(id, owner)
    }

    /// Look up the owner of a stored file. Returns `Ok(None)` for backends
    /// that don't track ownership, or for files predating the ownership
    /// machinery (legacy uploads). Callers that require owner enforcement
    /// must combine this with `requires_owner_check()`.
    fn owner_of(&self, _id: &str) -> Result<Option<FileOwner>, FileStorageError> {
        Ok(None)
    }

    /// Content type recorded when the file was uploaded.
    ///
    /// `GET /api/files/<id>` needs this to answer with the right
    /// `Content-Type`. Serving audio or video as `application/octet-stream`
    /// makes it unplayable in mobile browsers, which — unlike desktop — will
    /// not sniff the bytes and play anyway.
    ///
    /// Returns `None` for backends that do not keep the type, or for files
    /// stored before the type was kept.
    fn content_type(&self, _id: &str) -> Option<String> {
        None
    }

    /// Open the file stored at `id` for reading, with its length in bytes.
    /// `GET /api/files/<id>` streams from the handle, so a download holds
    /// one read buffer in memory and a range request reads only its range.
    ///
    /// Returns `None` for backends whose bytes are not a file on this
    /// machine; the caller then reads them with [`FileStorage::get`].
    fn open(&self, _id: &str) -> Option<Result<(std::fs::File, u64), FileStorageError>> {
        None
    }

    /// Validator for the bytes stored at `id`, as an HTTP `ETag` value
    /// (quotes included). It changes when the bytes change, so
    /// `GET /api/files/<id>` can answer a matching `If-None-Match` with 304.
    ///
    /// Returns `None` for backends that serve their own bytes, and for a file
    /// that does not exist.
    fn entity_tag(&self, _id: &str) -> Option<String> {
        None
    }

    /// Whether the router should enforce per-file owner checks against this
    /// backend. Local disk, Stack0 and a private S3 bucket: yes. A public S3
    /// bucket: no (every object is on its public URL).
    fn requires_owner_check(&self) -> bool {
        false
    }

    /// Whether this backend keeps the owner of every file made through
    /// `/api/files/init` or `ctx.files`. Confirm and delete go by it, and
    /// without it only an unscoped admin deletes over HTTP. Separate from
    /// [`FileStorage::requires_owner_check`], which is about reads: anyone
    /// may read a public bucket, and only the uploader deletes from it.
    fn tracks_owners(&self) -> bool {
        self.requires_owner_check()
    }

    /// Whether `user_id`, acting in `tenant_id`, owns the file. `false` for
    /// a file with no owner record.
    fn is_owner(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: Option<&str>,
    ) -> Result<bool, FileStorageError> {
        Ok(self
            .owner_of(id)?
            .is_some_and(|owner| owner.is(user_id, tenant_id)))
    }

    /// Whether `PUT /api/files/local-put/<id>` writes this backend's
    /// uploads. Only local disk; the others take bytes at their own URL.
    fn accepts_local_put(&self) -> bool {
        false
    }
}

/// The error [`FileStorage::store_reader`] returns when the reader's length
/// is not the declared size.
pub fn size_mismatch(size: u64) -> FileStorageError {
    FileStorageError {
        code: "SIZE_MISMATCH".into(),
        message: format!("the file is not the declared {size} bytes"),
    }
}

/// Copy exactly `size` bytes from `content` to `out`, refusing a reader that
/// is shorter or longer.
pub(crate) fn copy_exact(
    content: &mut dyn Read,
    out: &mut dyn std::io::Write,
    size: u64,
) -> Result<(), FileStorageError> {
    let mut exact = ExactReader::new(content, size);
    match std::io::copy(&mut exact, out) {
        Ok(_) => Ok(()),
        Err(e) => Err(exact.mismatch().unwrap_or_else(|| FileStorageError {
            code: "WRITE_FAILED".into(),
            message: format!("could not store the file: {e}"),
        })),
    }
}

/// A reader that yields exactly `size` bytes of `inner`, then ends. It
/// fails, and [`ExactReader::mismatch`] says why, when `inner` ends early
/// or has bytes past `size`. A streaming upload uses it so a short or long
/// source fails the upload instead of storing the wrong file.
pub(crate) struct ExactReader<'a> {
    inner: &'a mut dyn Read,
    remaining: u64,
    size: u64,
    mismatch: Option<FileStorageError>,
}

impl<'a> ExactReader<'a> {
    pub(crate) fn new(inner: &'a mut dyn Read, size: u64) -> Self {
        Self {
            inner,
            remaining: size,
            size,
            mismatch: None,
        }
    }

    /// The reason the stream failed, when the source was the wrong length
    /// or could not be read.
    pub(crate) fn mismatch(&mut self) -> Option<FileStorageError> {
        self.mismatch.take()
    }

    fn fail(&mut self, err: FileStorageError) -> std::io::Error {
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, err.message.clone());
        self.mismatch = Some(err);
        io
    }
}

impl Read for ExactReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            let mut extra = [0u8; 1];
            return match self.inner.read(&mut extra) {
                Ok(0) => Ok(0),
                Ok(_) => Err(self.fail(size_mismatch(self.size))),
                Err(e) => Err(self.fail(read_failed(e))),
            };
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let want = buf
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        match self.inner.read(&mut buf[..want]) {
            Ok(0) => Err(self.fail(size_mismatch(self.size))),
            Ok(n) => {
                self.remaining -= n as u64;
                Ok(n)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Err(e),
            Err(e) => Err(self.fail(read_failed(e))),
        }
    }
}

fn read_failed(e: std::io::Error) -> FileStorageError {
    FileStorageError {
        code: "READ_FAILED".into(),
        message: format!("could not read the file: {e}"),
    }
}

/// HTTP `ETag` value for a file on disk, from its size and modification
/// time. A write that changes either one changes the tag. Returns `None`
/// when the platform reports no modification time.
pub fn entity_tag_for(metadata: &std::fs::Metadata) -> Option<String> {
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("\"{:x}-{:x}\"", metadata.len(), modified))
}

/// The error a bounded read returns for a file over its limit.
pub fn file_too_large(max: usize) -> FileStorageError {
    FileStorageError {
        code: "FILE_TOO_LARGE".into(),
        message: format!("the file is larger than {max} bytes"),
    }
}

/// Read a response body, refusing it past `max` bytes without buffering more.
pub(crate) fn read_limited(
    reader: impl std::io::Read,
    max: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    reader
        .take((max as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    Ok(if buf.len() > max { None } else { Some(buf) })
}

/// An uploader's declared type as a bare `type/subtype`, lowercase, or
/// `None` when it is not one. Parameters (`; charset=...`) are dropped.
///
/// The type ends up in a response header, so anything outside RFC 9110's
/// token characters is refused: a line break in it would let the uploader
/// add headers of their own (Set-Cookie) to every download of the file.
pub fn normalize_media_type(declared: &str) -> Option<String> {
    let essence = declared.split(';').next().unwrap_or("").trim();
    let (kind, sub) = essence.split_once('/')?;
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#'
                            | b'$'
                            | b'&'
                            | b'\''
                            | b'*'
                            | b'+'
                            | b'-'
                            | b'.'
                            | b'^'
                            | b'_'
                            | b'`'
                            | b'|'
                            | b'~'
                    )
            })
    };
    if !token(kind) || !token(sub) {
        return None;
    }
    // Parameters may not smuggle control characters either.
    if declared
        .bytes()
        .any(|b| b.is_ascii_control() || !b.is_ascii())
    {
        return None;
    }
    Some(format!(
        "{}/{}",
        kind.to_ascii_lowercase(),
        sub.to_ascii_lowercase()
    ))
}

/// Whether a browser may display an uploaded file of this (normalized) type
/// inline on the app's origin. Only types that cannot run script: raster
/// images, audio, video, PDF and plain text. Everything else (HTML, SVG,
/// XML, JavaScript, and types this list does not know) is served as a
/// download.
pub fn displays_inline(media_type: &str) -> bool {
    const RASTER_IMAGES: &[&str] = &[
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
        "image/bmp",
        "image/heic",
        "image/heif",
        "image/x-icon",
        "image/vnd.microsoft.icon",
    ];
    RASTER_IMAGES.contains(&media_type)
        || media_type.starts_with("audio/")
        || media_type.starts_with("video/")
        || media_type == "application/pdf"
        || media_type == "text/plain"
}

/// Result of `FileStorage::init_upload`.
///
/// Wire shape mirrors what the HTTP layer returns from
/// `POST /api/files/init`: the client PUTs bytes to `upload_url`,
/// then POSTs `{ asset_id }` to `/api/files/confirm`.
#[derive(Debug, Clone, Serialize)]
pub struct UploadInit {
    /// Backend-native asset ID. Opaque to the client; pass back to
    /// `confirm_upload` and `delete` unchanged.
    #[serde(rename = "assetId")]
    pub asset_id: String,
    /// Where to PUT the raw bytes. For Stack0 this is an S3
    /// presigned URL; for local it's a pylon endpoint.
    #[serde(rename = "uploadUrl")]
    pub upload_url: String,
    /// Best-effort prediction of where the asset will be served from
    /// after confirm. Stack0 returns this from its init call;
    /// LocalFileStorage returns the same value `confirm_upload`
    /// will later produce. Apps can stash this URL in a row before
    /// the upload finishes (the row will 404 until confirm, but the
    /// URL itself is stable).
    #[serde(rename = "cdnUrl")]
    pub cdn_url: String,
    /// Unix seconds after which the upload URL is no longer valid.
    /// For Stack0 this matches the S3 presign expiry; local backends
    /// can pick any short-but-finite window (default 1 hour).
    #[serde(rename = "expiresAt")]
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredFile {
    pub id: String,
    pub url: String,
    pub size: usize,
}

#[derive(Debug, Clone)]
pub struct FileStorageError {
    pub code: String,
    pub message: String,
}

/// The code of an error that says the storage backend could not answer for
/// now (rate limited, a server error, or no connection), as opposed to an
/// answer about the file. A caller may try again later.
pub const STORAGE_UNAVAILABLE: &str = "STORAGE_UNAVAILABLE";

impl FileStorageError {
    /// True when the backend could not answer for now. See
    /// [`STORAGE_UNAVAILABLE`].
    pub fn is_unavailable(&self) -> bool {
        self.code == STORAGE_UNAVAILABLE
    }
}

impl std::fmt::Display for FileStorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for FileStorageError {}

// ---------------------------------------------------------------------------
// Provider selection
// ---------------------------------------------------------------------------

/// Pick a [`FileStorage`] backend from environment variables. Single
/// source of truth for env-driven provider selection so every code
/// path (router-level `FileOpsAdapter`, the runtime's multipart
/// upload handler, plugin-driven callers) agrees on which backend
/// receives an upload.
///
/// Selects via `PYLON_FILES_PROVIDER`:
/// - `local` (default) — `LocalFileStorage` rooted at
///   `PYLON_FILES_DIR` (default `uploads/`), served at
///   `PYLON_FILES_URL_PREFIX` (default `/api/files`).
/// - `stack0` — `Stack0FileStorage` from `PYLON_STACK0_API_KEY`
///   (+ optional `PYLON_STACK0_FOLDER`, `PYLON_STACK0_BASE_URL`).
/// - `s3` — [`crate::s3::S3FileStorage`] against any S3-compatible bucket
///   (AWS S3, Cloudflare R2, Tigris, MinIO, GCS interop) from
///   `PYLON_S3_BUCKET` / `PYLON_S3_ACCESS_KEY` / `PYLON_S3_SECRET_KEY`
///   (+ optional `PYLON_S3_REGION`, `PYLON_S3_ENDPOINT`,
///   `PYLON_S3_PUBLIC_URL`, `PYLON_S3_FOLDER`).
///
/// For `stack0`/`s3`, a missing companion var logs a warning and falls back
/// to local storage rather than failing uploads outright — but the
/// user-visible error already fired at boot via [`validate_provider_env`],
/// so this branch is only reachable if the env was mutated mid-run.
///
/// Real-world bug this exists to prevent: pylon ≤0.3.86 had the
/// runtime upload handler hardcoded to `LocalFileStorage::new(...)`,
/// so every upload landed on local disk regardless of provider env.
/// Apps set `PYLON_FILES_PROVIDER=stack0` thinking files would go to
/// the CDN, and got silent local storage instead. A misconfigured `s3`
/// provider is worse — files silently land on a stateless container's
/// disk and vanish on the next deploy — which is why `s3` is validated at
/// boot too.
pub fn select_from_env() -> Box<dyn FileStorage> {
    let provider = std::env::var("PYLON_FILES_PROVIDER").unwrap_or_else(|_| "local".into());
    match provider.as_str() {
        "stack0" => match Stack0FileStorage::from_env() {
            Some(s) => Box::new(s),
            None => {
                tracing::warn!(
                    "PYLON_FILES_PROVIDER=stack0 but PYLON_STACK0_API_KEY / PYLON_STACK0_PROJECT_SLUG is not set; falling back to local storage"
                );
                Box::new(local_from_env())
            }
        },
        "s3" => match crate::s3::S3FileStorage::from_env() {
            Some(s) => Box::new(s),
            None => {
                tracing::warn!(
                    "PYLON_FILES_PROVIDER=s3 but PYLON_S3_BUCKET / PYLON_S3_ACCESS_KEY / PYLON_S3_SECRET_KEY is not set; falling back to local storage"
                );
                Box::new(local_from_env())
            }
        },
        _ => Box::new(local_from_env()),
    }
}

/// Boot-time validation. Returns `Err(message)` when the file-storage
/// env vars are internally inconsistent — e.g. `PYLON_FILES_PROVIDER=stack0`
/// without `PYLON_STACK0_API_KEY` + `PYLON_STACK0_PROJECT_SLUG`. The
/// server's `start()` calls this before opening the listener, so a
/// misconfigured deploy fails loud at boot instead of producing
/// confusing per-upload 400s.
///
/// This exists because of the yapless rollout: v0.3.87 routed uploads
/// to Stack0 successfully but Stack0's `/v1/cdn/upload` requires
/// `projectSlug`, which pylon didn't pass; every upload 400'd. The
/// upstream symptom ("upload failed") gave no hint that the operator
/// had to set a new env var. Now they get
/// `PYLON_FILES_PROVIDER=stack0 requires PYLON_STACK0_PROJECT_SLUG`
/// at boot, before any user ever tries to upload.
/// Read a Stack0 setting, accepting the name Pylon Cloud provisions.
///
/// Pylon reads `PYLON_STACK0_*`; Pylon Cloud injects the unprefixed
/// `STACK0_API_KEY` / `STACK0_PROJECT` into every project. Without this
/// fallback, turning on `PYLON_FILES_PROVIDER=stack0` in a cloud project
/// fails boot validation even though the credentials are right there — the
/// operator is asked for a variable the platform has already set under
/// another name.
///
/// The prefixed name wins, so an explicit override still beats the platform.
fn stack0_env(suffix: &str, cloud_alias: &str) -> Option<String> {
    let read = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
    read(&format!("PYLON_STACK0_{suffix}")).or_else(|| read(cloud_alias))
}

/// Stack0 settings and the cloud-provisioned name each one also accepts.
const STACK0_REQUIRED: &[(&str, &str)] = &[
    ("API_KEY", "STACK0_API_KEY"),
    ("PROJECT_SLUG", "STACK0_PROJECT"),
];

pub fn validate_provider_env() -> Result<(), String> {
    let provider = std::env::var("PYLON_FILES_PROVIDER").unwrap_or_else(|_| "local".into());
    crate::local_uploads::validate_env(&provider)?;

    if provider == "stack0" {
        let missing: Vec<String> = STACK0_REQUIRED
            .iter()
            .filter(|(suffix, alias)| stack0_env(suffix, alias).is_none())
            .map(|(suffix, alias)| format!("PYLON_STACK0_{suffix} (or {alias})"))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "PYLON_FILES_PROVIDER=stack0 requires {} to be set. \
                 Configure it alongside PYLON_FILES_PROVIDER, or remove \
                 PYLON_FILES_PROVIDER (defaults to local disk).",
                missing.join(" + "),
            ));
        }
        return Ok(());
    }

    let required: &[&str] = match provider.as_str() {
        // S3 needs the bucket + both credentials. Region defaults to
        // us-east-1 and endpoint/public-url/folder are optional, so they're
        // not required here.
        "s3" => &[
            "PYLON_S3_BUCKET",
            "PYLON_S3_ACCESS_KEY",
            "PYLON_S3_SECRET_KEY",
        ],
        "local" => &[],
        // Anything else used to fall through to local disk, so a typo (or a
        // missing line break in .env) stored every upload on a machine's
        // disk with no error.
        other => {
            return Err(format!(
                "PYLON_FILES_PROVIDER={other:?} is not a file storage provider. \
                 Use local, stack0 or s3."
            ))
        }
    };
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|k| std::env::var(k).map(|v| v.is_empty()).unwrap_or(true))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "PYLON_FILES_PROVIDER={provider} requires {} to be set. \
             Configure {} alongside PYLON_FILES_PROVIDER, or remove \
             PYLON_FILES_PROVIDER (defaults to local disk).",
            missing.join(" + "),
            missing.join(" + "),
        ));
    }
    Ok(())
}

/// Construct the local-disk backend from env. Public so callers that
/// explicitly want local storage (tests, the fallback path inside
/// `select_from_env`) can skip the provider dispatch.
pub fn local_from_env() -> LocalFileStorage {
    let dir = std::env::var("PYLON_FILES_DIR").unwrap_or_else(|_| "uploads".into());
    let url_prefix =
        std::env::var("PYLON_FILES_URL_PREFIX").unwrap_or_else(|_| "/api/files".into());
    LocalFileStorage::new(&dir, &url_prefix)
}

// ---------------------------------------------------------------------------
// Local filesystem implementation
// ---------------------------------------------------------------------------

/// File storage backed by a local directory.
pub struct LocalFileStorage {
    pub(crate) dir: std::path::PathBuf,
    url_prefix: String,
}

impl LocalFileStorage {
    pub fn new(dir: &str, url_prefix: &str) -> Self {
        let path = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&path);
        let _ = std::fs::create_dir_all(path.join(".ownership"));
        Self {
            dir: path,
            url_prefix: url_prefix.to_string(),
        }
    }

    /// Remove what is stored beside the bytes of a file, best effort, so no
    /// record outlives its file.
    pub(crate) fn remove_sidecars(&self, id: &str) {
        let _ = std::fs::remove_file(self.owner_sidecar_path(id));
        let _ = std::fs::remove_file(self.content_type_sidecar_path(id));
    }

    fn owner_sidecar_path(&self, id: &str) -> std::path::PathBuf {
        // id is validated by `validate_local_id` at every entry point that
        // accepts external input, so no traversal segments can leak in.
        self.dir.join(".ownership").join(format!("{id}.json"))
    }

    fn content_type_sidecar_path(&self, id: &str) -> std::path::PathBuf {
        self.dir.join(".contenttype").join(format!("{id}.txt"))
    }

    /// Persist the declared content type beside the bytes.
    ///
    /// Best-effort: a file whose type could not be recorded is still a
    /// perfectly good file, and failing the upload over a sidecar would be
    /// worse than serving it as octet-stream later.
    fn record_content_type(&self, id: &str, content_type: &str) {
        if validate_local_id(id).is_err() {
            return;
        }
        let Some(content_type) = normalize_media_type(content_type) else {
            return;
        };
        let dir = self.dir.join(".contenttype");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let _ = std::fs::write(self.content_type_sidecar_path(id), content_type);
    }
}

/// Reject IDs that try to escape the storage dir or the ownership sidecar dir.
pub(crate) fn validate_local_id(id: &str) -> Result<(), FileStorageError> {
    if id.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(FileStorageError {
            code: "INVALID_ID".into(),
            message: "Invalid file ID".into(),
        });
    }
    Ok(())
}

/// Mint a fresh asset ID for the local backend: a timestamp (IDs sort by
/// upload time in the uploads dir), 64 random bits, then the sanitised
/// filename, which stays last because `stored_content_type` reads the
/// extension from the tail.
///
/// The random part is required. The clock often has only microsecond
/// resolution, so two uploads of the same filename could get the same ID,
/// and the second init then overwrote the first's owner and type.
fn local_mint_id(name: &str) -> String {
    format!(
        "file_{}_{:016x}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        rand::random::<u64>(),
        name.replace(['/', '\\', '.'], "_")
    )
}

impl FileStorage for LocalFileStorage {
    // Visibility is kept in the owner sidecar (`record_owner`): local disk
    // has one place for bytes.
    fn init_upload(
        &self,
        name: &str,
        content_type: &str,
        _size: usize,
        _visibility: Visibility,
    ) -> Result<UploadInit, FileStorageError> {
        // Local backend doesn't pre-allocate disk space — the PUT
        // handler `/api/files/local-put/<id>` validates auth, writes
        // bytes to `<dir>/<id>`, then the client calls confirm_upload
        // to verify + record ownership. We return the ID + the PUT URL.
        //
        // The bytes must start to arrive within `UPLOAD_START_LIMIT` (see
        // `crate::local_uploads`).
        let id = local_mint_id(name);
        // Recorded now, while it is known: the PUT that follows carries only
        // bytes, and confirm_upload sees nothing but a path on disk.
        self.record_content_type(&id, content_type);
        let upload_url = format!("{}/local-put/{}", self.url_prefix, id);
        let cdn_url = format!("{}/{}", self.url_prefix, id);
        let expires_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            + crate::local_uploads::UPLOAD_START_LIMIT.as_secs() as i64;
        Ok(UploadInit {
            asset_id: id,
            upload_url,
            cdn_url,
            expires_at,
        })
    }

    fn confirm_upload(&self, asset_id: &str) -> Result<StoredFile, FileStorageError> {
        validate_local_id(asset_id)?;
        let size = self.complete(asset_id)?;
        Ok(StoredFile {
            id: asset_id.to_string(),
            url: format!("{}/{}", self.url_prefix, asset_id),
            size: size as usize,
        })
    }

    fn store(
        &self,
        name: &str,
        content: &[u8],
        content_type: &str,
        _visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        // Server-side internal path: mint an ID, write bytes, return
        // the same shape `confirm_upload` would have. No PUT-URL
        // indirection because the caller already has the bytes in
        // memory.
        let id = local_mint_id(name);
        let path = self.dir.join(&id);
        std::fs::write(&path, content).map_err(|e| FileStorageError {
            code: "WRITE_FAILED".into(),
            message: format!("Failed to write file: {e}"),
        })?;
        self.record_content_type(&id, content_type);
        Ok(StoredFile {
            url: format!("{}/{}", self.url_prefix, id),
            size: content.len(),
            id,
        })
    }

    fn store_reader(
        &self,
        name: &str,
        content: &mut dyn Read,
        size: u64,
        content_type: &str,
        _visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        let id = local_mint_id(name);
        let path = self.dir.join(&id);
        let write_err = |e: std::io::Error| FileStorageError {
            code: "WRITE_FAILED".into(),
            message: format!("Failed to write file: {e}"),
        };
        let mut file = std::fs::File::create(&path).map_err(write_err)?;
        if let Err(e) = copy_exact(content, &mut file, size) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        file.sync_all().map_err(write_err)?;
        self.record_content_type(&id, content_type);
        Ok(StoredFile {
            url: format!("{}/{}", self.url_prefix, id),
            size: size as usize,
            id,
        })
    }

    fn get(&self, id: &str) -> Result<Vec<u8>, FileStorageError> {
        validate_local_id(id)?;
        let path = self.dir.join(id);
        std::fs::read(&path).map_err(|_| FileStorageError {
            code: "NOT_FOUND".into(),
            message: "File not found".into(),
        })
    }

    fn get_limited(&self, id: &str, max: usize) -> Result<Vec<u8>, FileStorageError> {
        validate_local_id(id)?;
        let path = self.dir.join(id);
        let not_found = || FileStorageError {
            code: "NOT_FOUND".into(),
            message: "File not found".into(),
        };
        let file = std::fs::File::open(&path).map_err(|_| not_found())?;
        read_limited(file, max)
            .map_err(|_| not_found())?
            .ok_or_else(|| file_too_large(max))
    }

    fn delete(&self, id: &str) -> Result<bool, FileStorageError> {
        validate_local_id(id)?;
        let path = self.dir.join(id);
        let existed = match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(FileStorageError {
                    code: "DELETE_FAILED".into(),
                    message: format!("Failed to delete file: {e}"),
                });
            }
        };
        self.forget_upload(id);
        self.remove_sidecars(id);
        Ok(existed)
    }

    fn begin_upload(&self, id: &str, owner: &FileOwner, size: u64) -> Result<(), FileStorageError> {
        self.begin(id, owner, size)
    }

    fn record_owner(&self, id: &str, owner: &FileOwner) -> Result<(), FileStorageError> {
        validate_local_id(id)?;
        let dir = self.dir.join(".ownership");
        std::fs::create_dir_all(&dir).map_err(|e| FileStorageError {
            code: "OWNERSHIP_DIR_FAILED".into(),
            message: format!("Failed to create ownership dir: {e}"),
        })?;
        let path = self.owner_sidecar_path(id);
        let body = serde_json::to_vec(owner).map_err(|e| FileStorageError {
            code: "OWNERSHIP_ENCODE_FAILED".into(),
            message: format!("Failed to serialize owner: {e}"),
        })?;
        std::fs::write(&path, body).map_err(|e| FileStorageError {
            code: "OWNERSHIP_WRITE_FAILED".into(),
            message: format!("Failed to write owner sidecar: {e}"),
        })?;
        if let Ok(meta) = std::fs::metadata(self.dir.join(id)) {
            self.note_size(id, &owner.user_id, meta.len());
        }
        Ok(())
    }

    fn owner_of(&self, id: &str) -> Result<Option<FileOwner>, FileStorageError> {
        validate_local_id(id)?;
        let path = self.owner_sidecar_path(id);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let owner: FileOwner =
                    serde_json::from_slice(&bytes).map_err(|e| FileStorageError {
                        code: "OWNERSHIP_DECODE_FAILED".into(),
                        message: format!("Corrupt owner sidecar for {id}: {e}"),
                    })?;
                Ok(Some(owner))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(FileStorageError {
                code: "OWNERSHIP_READ_FAILED".into(),
                message: format!("Failed to read owner sidecar: {e}"),
            }),
        }
    }

    fn content_type(&self, id: &str) -> Option<String> {
        if validate_local_id(id).is_err() {
            return None;
        }
        let raw = std::fs::read_to_string(self.content_type_sidecar_path(id)).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(trimmed.to_string())
    }

    fn open(&self, id: &str) -> Option<Result<(std::fs::File, u64), FileStorageError>> {
        let not_found = || FileStorageError {
            code: "NOT_FOUND".into(),
            message: "File not found".into(),
        };
        let opened = validate_local_id(id).and_then(|()| {
            let file = std::fs::File::open(self.dir.join(id)).map_err(|_| not_found())?;
            let metadata = file.metadata().map_err(|_| not_found())?;
            if !metadata.is_file() {
                return Err(not_found());
            }
            Ok((file, metadata.len()))
        });
        Some(opened)
    }

    fn entity_tag(&self, id: &str) -> Option<String> {
        validate_local_id(id).ok()?;
        let metadata = std::fs::metadata(self.dir.join(id)).ok()?;
        metadata.is_file().then(|| entity_tag_for(&metadata))?
    }

    fn requires_owner_check(&self) -> bool {
        true
    }

    fn accepts_local_put(&self) -> bool {
        true
    }
}

// S3-compatible storage (AWS S3, R2, Tigris, MinIO, GCS interop) lives in
// the sibling `crate::s3` module: a full SigV4 presigned-URL implementation,
// not a stub. `S3Config` + `S3FileStorage` are defined there and wired into
// `select_from_env` / `validate_provider_env` below.

// ---------------------------------------------------------------------------
// Stack0 CDN/storage implementation
// ---------------------------------------------------------------------------

/// File storage backed by Stack0.
///
/// Uploads use a 3-step flow: mint a presigned URL, PUT the bytes to it,
/// then confirm. A public file goes to the CDN (`/cdn/upload`) and its URL
/// is the public `cdnUrl`. A private file goes to Stack0's private bucket
/// (`/cdn/private/upload`); its id starts with `private_`, its URL is
/// `/api/files/<id>`, and reads redirect to a presigned URL after the
/// owner check. Owners are kept in each file's Stack0 metadata.
pub struct Stack0FileStorage {
    api_key: String,
    /// Stack0 project slug — every `/cdn/upload` call must name the
    /// project the asset belongs to. Stack0's API rejects bodies
    /// without it with `400 Bad Request`. Read from
    /// `PYLON_STACK0_PROJECT_SLUG` at boot.
    project_slug: String,
    /// Base API URL — typically `https://api.stack0.dev/v1`. Configurable
    /// so tests can point at a local mock server, and so ops can hotfix
    /// via `PYLON_STACK0_BASE_URL` if Stack0 ever changes its API
    /// version prefix without forcing a pylon republish.
    ///
    /// The `/v1` suffix is part of the base because every Stack0
    /// endpoint pylon hits (`/cdn/upload`, `/cdn/upload/<id>/confirm`,
    /// `/cdn/assets/<id>`) sits under it. Without `/v1` every request
    /// 404s — caught by yapless when voice-clone uploads started
    /// 500'ing post-v0.3.87 (which was the release that finally
    /// wired Stack0 into the upload path at all).
    base_url: String,
    /// Optional folder/prefix for organizing uploads.
    folder: Option<String>,
    agent: ureq::Agent,
    /// Owners and download URLs already read from Stack0. See [`Stack0Cache`].
    cache: std::sync::Mutex<Stack0Cache>,
}

/// Answers from Stack0 that stay true for a time, kept so that a page that
/// shows many files does not use up Stack0's request limit (200 a minute
/// per key). Every `GET /api/files/<id>` asks Stack0 for the file's owner,
/// then for a download URL: without the cache, 100 files on a page use
/// the limit for a minute.
///
/// An owner is recorded once, when the upload is confirmed, and a file id
/// is public or private for its life, so a cached owner stays true until
/// the file is deleted. `record_owner` and `delete` on this instance drop
/// the entry before their request and again after it, so a read that
/// refills the entry while the request runs does not outlive the change. Another instance that deletes the file leaves this one's
/// entry for at most [`STACK0_OWNER_CACHE`]; the file's bytes are gone
/// then, so its URL fails at the CDN. A missing file and an error are not
/// cached.
#[derive(Default)]
struct Stack0Cache {
    owners: std::collections::HashMap<String, (std::time::Instant, FileOwner)>,
    urls: std::collections::HashMap<String, (std::time::Instant, String)>,
}

/// How long a cached owner is used.
const STACK0_OWNER_CACHE: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// How long a cached download URL is used: half the shortest life Stack0
/// gives one, so a URL Pylon redirects to is valid for 30 minutes or more.
const STACK0_URL_CACHE: std::time::Duration =
    std::time::Duration::from_secs(STACK0_DOWNLOAD_MIN_SECS / 2);
/// The most entries of each kind. A full map drops its expired entries,
/// then everything when none had expired.
const STACK0_CACHE_ENTRIES: usize = 10_000;

fn cached<T: Clone>(
    map: &std::collections::HashMap<String, (std::time::Instant, T)>,
    id: &str,
    ttl: std::time::Duration,
) -> Option<T> {
    map.get(id)
        .filter(|(at, _)| at.elapsed() < ttl)
        .map(|(_, v)| v.clone())
}

fn keep<T>(
    map: &mut std::collections::HashMap<String, (std::time::Instant, T)>,
    id: &str,
    value: T,
    ttl: std::time::Duration,
) {
    if map.len() >= STACK0_CACHE_ENTRIES && !map.contains_key(id) {
        map.retain(|_, (at, _)| at.elapsed() < ttl);
        if map.len() >= STACK0_CACHE_ENTRIES {
            map.clear();
        }
    }
    map.insert(id.to_string(), (std::time::Instant::now(), value));
}

/// Prefix of the Pylon id of a private Stack0 file. Stack0 keeps public
/// assets and private files apart, each with UUID ids; the prefix says
/// which one an id names. Public assets keep their bare UUID, so ids stored
/// before private files existed still work. A UUID never starts with `p`.
const STACK0_PRIVATE_PREFIX: &str = "private_";

/// Key in a Stack0 file's metadata where Pylon records its [`FileOwner`].
const STACK0_OWNER_KEY: &str = "pylonOwner";

/// Shortest and longest lifetime Stack0 gives a private download URL.
const STACK0_DOWNLOAD_MIN_SECS: u64 = 3600;
const STACK0_DOWNLOAD_MAX_SECS: u64 = 7 * 24 * 3600;

/// Where a Pylon file id lives on Stack0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stack0Ref<'a> {
    /// A public CDN asset: `/cdn/assets/{id}`.
    Asset(&'a str),
    /// A private file: `/cdn/private/{id}`.
    Private(&'a str),
}

impl Stack0FileStorage {
    /// Validate a Stack0 id. Stack0 ids are UUIDs: letters, digits, `-`,
    /// `_`, and `.` only. Anything else (`?`, `#`, `/`) would change which
    /// URL the request reaches, so it is refused.
    fn validate_asset_id(id: &str) -> Result<(), FileStorageError> {
        let safe = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && id != "."
            && id != "..";
        if !safe {
            return Err(stack0_err("INVALID_ID", "Invalid file ID"));
        }
        Ok(())
    }

    /// Split a Pylon file id into the Stack0 store and id it names.
    fn parse_id(id: &str) -> Result<Stack0Ref<'_>, FileStorageError> {
        let parsed = match id.strip_prefix(STACK0_PRIVATE_PREFIX) {
            Some(file_id) => Stack0Ref::Private(file_id),
            None => Stack0Ref::Asset(id),
        };
        let (Stack0Ref::Asset(raw) | Stack0Ref::Private(raw)) = parsed;
        Self::validate_asset_id(raw)?;
        Ok(parsed)
    }

    /// The API URL of a file's record.
    fn record_url(&self, file: Stack0Ref<'_>) -> String {
        match file {
            Stack0Ref::Asset(id) => format!("{}/cdn/assets/{}", self.base_url, id),
            Stack0Ref::Private(id) => format!("{}/cdn/private/{}", self.base_url, id),
        }
    }

    /// The URL an app embeds for a private file: Pylon's own route, which
    /// checks the owner and redirects to a presigned URL.
    fn private_served_url(id: &str) -> String {
        format!("/api/files/{STACK0_PRIVATE_PREFIX}{id}")
    }

    pub fn new(api_key: impl Into<String>, project_slug: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            project_slug: project_slug.into(),
            base_url: "https://api.stack0.dev/v1".into(),
            folder: None,
            agent: stack0_agent(),
            cache: Default::default(),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Stack0Cache> {
        // The maps hold no invariant a panic could break.
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn forget(&self, id: &str) {
        let mut cache = self.cache();
        cache.owners.remove(id);
        cache.urls.remove(id);
    }

    pub fn with_folder(mut self, folder: impl Into<String>) -> Self {
        self.folder = Some(folder.into());
        self
    }

    /// Override the API base URL (useful for tests or self-hosted Stack0).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Construct from environment variables.
    ///
    /// Required: `PYLON_STACK0_API_KEY`, `PYLON_STACK0_PROJECT_SLUG`. Pylon
    /// Cloud's own `STACK0_API_KEY` / `STACK0_PROJECT` are accepted too.
    /// Optional: `PYLON_STACK0_FOLDER`, `PYLON_STACK0_BASE_URL`.
    ///
    /// Returns `None` if any required var is missing — callers fail-fast
    /// rather than silently degrading to local storage, since the wrong
    /// backend means surprise 400s downstream.
    pub fn from_env() -> Option<Self> {
        let api_key = stack0_env("API_KEY", "STACK0_API_KEY")?;
        let project_slug = stack0_env("PROJECT_SLUG", "STACK0_PROJECT")?;
        let mut s = Self::new(api_key, project_slug);
        if let Ok(folder) = std::env::var("PYLON_STACK0_FOLDER") {
            s = s.with_folder(folder);
        }
        if let Ok(base) = std::env::var("PYLON_STACK0_BASE_URL") {
            s = s.with_base_url(base);
        }
        Some(s)
    }

    /// JSON body for the `/cdn/upload` and `/cdn/private/upload` init
    /// calls. Pulled out so tests can pin the wire shape without exercising
    /// the network.
    ///
    /// `projectSlug` is REQUIRED by Stack0's API — emitting a body
    /// without it produces a `400 Bad Request` with no explanation
    /// from the upload URL minting step. Pre-0.3.89 pylon omitted
    /// it; every Stack0 upload silently 400'd.
    pub fn build_upload_init_body(
        &self,
        filename: &str,
        content_type: &str,
        size: usize,
    ) -> serde_json::Value {
        let mut body = serde_json::json!({
            "projectSlug": self.project_slug,
            "filename": filename,
            "mimeType": content_type,
            "size": size,
        });
        if let Some(folder) = &self.folder {
            body["folder"] = serde_json::Value::String(folder.clone());
        }
        body
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.api_key)
    }

    fn post(
        &self,
        url: &str,
        body: serde_json::Value,
        code: &str,
    ) -> Result<serde_json::Value, FileStorageError> {
        // `send_json` matters even for an empty body: Stack0 requires
        // `Content-Type: application/json` on every POST and 415s without
        // it. Pre-0.3.90 pylon confirmed with a bodiless `.call()`, so
        // the bytes landed but the asset stayed half-confirmed.
        self.agent
            .post(url)
            .set("Authorization", &self.auth())
            .send_json(body)
            .map_err(|e| stack0_err(code, e))?
            .into_json()
            .map_err(|e| stack0_err(code, e))
    }

    /// A file's record, or `None` when Stack0 has no such file. A deleted
    /// private file keeps its record with `status: "deleted"`, and an
    /// unknown private id answers `null`: both read as absent.
    fn record(&self, file: Stack0Ref<'_>) -> Result<Option<serde_json::Value>, FileStorageError> {
        let resp = match self
            .agent
            .get(&self.record_url(file))
            .set("Authorization", &self.auth())
            .call()
        {
            Ok(r) => r,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            // Stack0 refused or failed for now: not an answer about the file.
            Err(e @ ureq::Error::Status(429 | 500..=599, _))
            | Err(e @ ureq::Error::Transport(_)) => return Err(stack0_err(STORAGE_UNAVAILABLE, e)),
            Err(e) => return Err(stack0_err("STACK0_GET_FAILED", e)),
        };
        let record: serde_json::Value = resp
            .into_json()
            .map_err(|e| stack0_err("STACK0_GET_PARSE", e))?;
        if record.is_null() || record["status"] == "deleted" {
            return Ok(None);
        }
        Ok(Some(record))
    }

    /// A presigned download URL for a private file, valid for `ttl_secs`
    /// (clamped to what Stack0 allows), or `None` when it does not exist.
    fn private_download_url(
        &self,
        id: &str,
        ttl_secs: u64,
    ) -> Result<Option<String>, FileStorageError> {
        let ttl = ttl_secs.clamp(STACK0_DOWNLOAD_MIN_SECS, STACK0_DOWNLOAD_MAX_SECS);
        let resp = self
            .agent
            .post(&format!("{}/cdn/private/{}/download", self.base_url, id))
            .set("Authorization", &self.auth())
            .send_json(serde_json::json!({ "expiresIn": ttl }));
        let body: serde_json::Value = match resp {
            Ok(r) => r
                .into_json()
                .map_err(|e| stack0_err("STACK0_DOWNLOAD_PARSE", e))?,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(e @ ureq::Error::Status(429 | 500..=599, _))
            | Err(e @ ureq::Error::Transport(_)) => return Err(stack0_err(STORAGE_UNAVAILABLE, e)),
            Err(e) => return Err(stack0_err("STACK0_DOWNLOAD_FAILED", e)),
        };
        body["downloadUrl"]
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| stack0_err("STACK0_DOWNLOAD_BAD_RESPONSE", "missing downloadUrl"))
    }

    /// Where the file's bytes can be fetched now, or `None` when it does
    /// not exist.
    fn fetch_url(
        &self,
        file: Stack0Ref<'_>,
        ttl_secs: u64,
    ) -> Result<Option<String>, FileStorageError> {
        match file {
            Stack0Ref::Asset(_) => Ok(self
                .record(file)?
                .and_then(|r| r["cdnUrl"].as_str().map(str::to_string))),
            Stack0Ref::Private(id) => self.private_download_url(id, ttl_secs),
        }
    }

    /// PUT `body` to a presigned upload URL.
    fn put(
        &self,
        upload_url: &str,
        content_type: &str,
        size: u64,
        body: &mut dyn Read,
    ) -> Result<(), FileStorageError> {
        let mut exact = ExactReader::new(body, size);
        self.agent
            .put(upload_url)
            .set("Content-Type", content_type)
            .set("Content-Length", &size.to_string())
            .send(&mut exact)
            .map_err(|e| match exact.mismatch() {
                Some(err) => err,
                None => stack0_err("STACK0_UPLOAD_PUT_FAILED", e),
            })?;
        Ok(())
    }

    /// Init, PUT and confirm in one call, for bytes the server holds.
    fn upload(
        &self,
        name: &str,
        content: &mut dyn Read,
        size: u64,
        content_type: &str,
        visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        let init = self.init_upload(name, content_type, size as usize, visibility)?;
        if let Err(e) = self.put(&init.upload_url, content_type, size, content) {
            // The record would stay pending forever.
            let _ = self.delete(&init.asset_id);
            return Err(e);
        }
        let mut stored = self.confirm_upload(&init.asset_id)?;
        // The confirm response may not carry the size.
        if stored.size == 0 {
            stored.size = size as usize;
        }
        Ok(stored)
    }
}

fn stack0_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(std::time::Duration::from_secs(30))
        .timeout_write(std::time::Duration::from_secs(120))
        .user_agent("pylon-storage/0.1")
        .build()
}

fn stack0_err(code: &str, e: impl std::fmt::Display) -> FileStorageError {
    FileStorageError {
        code: code.into(),
        message: e.to_string(),
    }
}

/// Seconds since the epoch of a Stack0 `expiresAt`: a number, or an
/// RFC 3339 time. An hour from now when it has neither shape.
fn stack0_expires_at(value: &serde_json::Value) -> i64 {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.timestamp())
        })
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600)
}

impl FileStorage for Stack0FileStorage {
    fn init_upload(
        &self,
        name: &str,
        content_type: &str,
        size: usize,
        visibility: Visibility,
    ) -> Result<UploadInit, FileStorageError> {
        // Step 1 of the 3-step flow. Returns the S3 presigned URL the
        // client PUTs bytes to directly; pylon never sees the body.
        // Public files go to the public CDN; private files to Stack0's
        // private bucket, readable only through presigned URLs.
        let body = self.build_upload_init_body(name, content_type, size);
        let bad = |field: &str| {
            stack0_err(
                "STACK0_UPLOAD_INIT_BAD_RESPONSE",
                format!("missing {field}"),
            )
        };
        match visibility {
            Visibility::Public => {
                let resp = self.post(
                    &format!("{}/cdn/upload", self.base_url),
                    body,
                    "STACK0_UPLOAD_INIT_FAILED",
                )?;
                Ok(UploadInit {
                    asset_id: resp["assetId"]
                        .as_str()
                        .ok_or_else(|| bad("assetId"))?
                        .to_string(),
                    upload_url: resp["uploadUrl"]
                        .as_str()
                        .ok_or_else(|| bad("uploadUrl"))?
                        .to_string(),
                    cdn_url: resp["cdnUrl"]
                        .as_str()
                        .ok_or_else(|| bad("cdnUrl"))?
                        .to_string(),
                    expires_at: stack0_expires_at(&resp["expiresAt"]),
                })
            }
            Visibility::Private => {
                let resp = self.post(
                    &format!("{}/cdn/private/upload", self.base_url),
                    body,
                    "STACK0_UPLOAD_INIT_FAILED",
                )?;
                let file_id = resp["fileId"].as_str().ok_or_else(|| bad("fileId"))?;
                Self::validate_asset_id(file_id)?;
                Ok(UploadInit {
                    asset_id: format!("{STACK0_PRIVATE_PREFIX}{file_id}"),
                    upload_url: resp["uploadUrl"]
                        .as_str()
                        .ok_or_else(|| bad("uploadUrl"))?
                        .to_string(),
                    cdn_url: Self::private_served_url(file_id),
                    expires_at: stack0_expires_at(&resp["expiresAt"]),
                })
            }
        }
    }

    fn confirm_upload(&self, asset_id: &str) -> Result<StoredFile, FileStorageError> {
        // Step 3: Stack0 checks the bytes landed and marks the file ready.
        let file = Self::parse_id(asset_id)?;
        let (url, served) = match file {
            Stack0Ref::Asset(id) => (format!("{}/cdn/upload/{}/confirm", self.base_url, id), None),
            Stack0Ref::Private(id) => (
                format!("{}/cdn/private/upload/{}/confirm", self.base_url, id),
                Some(Self::private_served_url(id)),
            ),
        };
        let resp = self.post(&url, serde_json::json!({}), "STACK0_UPLOAD_CONFIRM_FAILED")?;
        let url = match served {
            Some(url) => url,
            None => resp["cdnUrl"]
                .as_str()
                .ok_or_else(|| stack0_err("STACK0_CONFIRM_BAD_RESPONSE", "missing cdnUrl"))?
                .to_string(),
        };
        Ok(StoredFile {
            id: asset_id.to_string(),
            url,
            size: resp["size"].as_u64().unwrap_or(0) as usize,
        })
    }

    fn store(
        &self,
        name: &str,
        content: &[u8],
        content_type: &str,
        visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        // Server-side path (jobs, fixtures, ctx.files.store). The HTTP
        // layer uses init_upload + confirm_upload with the bytes going
        // straight to S3.
        let mut reader = content;
        self.upload(
            name,
            &mut reader,
            content.len() as u64,
            content_type,
            visibility,
        )
    }

    fn store_reader(
        &self,
        name: &str,
        content: &mut dyn Read,
        size: u64,
        content_type: &str,
        visibility: Visibility,
    ) -> Result<StoredFile, FileStorageError> {
        self.upload(name, content, size, content_type, visibility)
    }

    fn get(&self, id: &str) -> Result<Vec<u8>, FileStorageError> {
        // Server-side retrieval. The HTTP layer redirects to `direct_url`
        // instead, so bytes go from the CDN to the client.
        self.get_limited(id, usize::MAX)
    }

    fn get_limited(&self, id: &str, max: usize) -> Result<Vec<u8>, FileStorageError> {
        let file = Self::parse_id(id)?;
        let url = self
            .fetch_url(file, STACK0_DOWNLOAD_MIN_SECS)?
            .ok_or_else(|| stack0_err("NOT_FOUND", "File not found"))?;
        let reader = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| stack0_err("STACK0_FETCH_FAILED", e))?
            .into_reader();
        read_limited(reader, max)
            .map_err(|e| stack0_err("STACK0_FETCH_READ", e))?
            .ok_or_else(|| file_too_large(max))
    }

    fn delete(&self, id: &str) -> Result<bool, FileStorageError> {
        let file = Self::parse_id(id)?;
        self.forget(id);
        let result = (|| {
            let resp = match file {
                Stack0Ref::Asset(_) => self
                    .agent
                    .delete(&self.record_url(file))
                    .set("Authorization", &self.auth())
                    .call(),
                Stack0Ref::Private(file_id) => {
                    // A deleted private file answers 200 to a second delete:
                    // check first so `false` still means "was not there".
                    if self.record(file)?.is_none() {
                        return Ok(false);
                    }
                    self.agent
                        .delete(&self.record_url(file))
                        .set("Authorization", &self.auth())
                        .send_json(serde_json::json!({ "fileId": file_id }))
                }
            };
            match resp {
                Ok(_) => Ok(true),
                Err(ureq::Error::Status(404, _)) => Ok(false),
                Err(e) => Err(stack0_err("STACK0_DELETE_FAILED", e)),
            }
        })();
        // A read during the request may have cached the old owner and URL.
        self.forget(id);
        result
    }

    fn direct_url(&self, id: &str) -> Result<Option<String>, FileStorageError> {
        // The HTTP layer 302s here after its owner check: the CDN URL of a
        // public asset, a presigned URL for a private file. Apps that store
        // a public asset's cdnUrl can link it directly and skip pylon.
        let file = Self::parse_id(id)?;
        if let Some(url) = cached(&self.cache().urls, id, STACK0_URL_CACHE) {
            return Ok(Some(url));
        }
        let url = self.fetch_url(file, STACK0_DOWNLOAD_MIN_SECS)?;
        if let Some(url) = &url {
            keep(&mut self.cache().urls, id, url.clone(), STACK0_URL_CACHE);
        }
        Ok(url)
    }

    fn external_url(&self, id: &str, ttl_secs: u64) -> Result<Option<String>, FileStorageError> {
        self.fetch_url(Self::parse_id(id)?, ttl_secs)
    }

    fn record_owner(&self, id: &str, owner: &FileOwner) -> Result<(), FileStorageError> {
        // Kept in the file's Stack0 metadata. Pylon creates every file it
        // records, so the metadata is Pylon's alone; PATCH replaces it.
        let file = Self::parse_id(id)?;
        self.forget(id);
        let owner =
            serde_json::to_value(owner).map_err(|e| stack0_err("OWNERSHIP_ENCODE_FAILED", e))?;
        let written = self
            .agent
            .request("PATCH", &self.record_url(file))
            .set("Authorization", &self.auth())
            .send_json(serde_json::json!({ "metadata": { STACK0_OWNER_KEY: owner } }));
        // A read during the request may have cached the old owner.
        self.forget(id);
        written.map_err(|e| stack0_err("STACK0_OWNER_WRITE_FAILED", e))?;
        Ok(())
    }

    /// The type declared at upload, from the Stack0 record. One API call:
    /// `GET /api/files/<id>` redirects to Stack0 first and never asks.
    fn content_type(&self, id: &str) -> Option<String> {
        let record = self.record(Self::parse_id(id).ok()?).ok()??;
        record["mimeType"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    }

    fn owner_of(&self, id: &str) -> Result<Option<FileOwner>, FileStorageError> {
        let file = Self::parse_id(id)?;
        if let Some(owner) = cached(&self.cache().owners, id, STACK0_OWNER_CACHE) {
            return Ok(Some(owner));
        }
        let owner = self.read_owner(file)?;
        if let Some(owner) = &owner {
            keep(
                &mut self.cache().owners,
                id,
                owner.clone(),
                STACK0_OWNER_CACHE,
            );
        }
        Ok(owner)
    }

    fn requires_owner_check(&self) -> bool {
        true
    }
}

impl Stack0FileStorage {
    /// The file's owner, read from its Stack0 record.
    fn read_owner(&self, file: Stack0Ref<'_>) -> Result<Option<FileOwner>, FileStorageError> {
        let Some(record) = self.record(file)? else {
            return Ok(None);
        };
        let recorded = &record["metadata"][STACK0_OWNER_KEY];
        let owner = if recorded.is_null() {
            None
        } else {
            Some(
                serde_json::from_value::<FileOwner>(recorded.clone())
                    .map_err(|e| stack0_err("OWNERSHIP_DECODE_FAILED", e))?,
            )
        };
        Ok(match file {
            // A public asset is on the public CDN whatever its record says.
            // One stored before Pylon recorded owners has no owner: anyone
            // reads it, and only an unscoped admin or server code deletes it.
            Stack0Ref::Asset(_) => Some(match owner {
                Some(owner) => FileOwner {
                    public: true,
                    ..owner
                },
                None => FileOwner {
                    user_id: String::new(),
                    tenant_id: None,
                    public: true,
                },
            }),
            // A private file is served only through presigned URLs. One
            // without a recorded owner was not stored by Pylon: fail closed.
            Stack0Ref::Private(_) => owner.map(|owner| FileOwner {
                public: false,
                ..owner
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn media_types_are_normalized_or_refused() {
        use super::normalize_media_type as n;
        assert_eq!(n("image/PNG").as_deref(), Some("image/png"));
        assert_eq!(n("text/html; charset=utf-8").as_deref(), Some("text/html"));
        assert_eq!(
            n("application/vnd.api+json").as_deref(),
            Some("application/vnd.api+json")
        );
        for bad in [
            "",
            "text",
            "text/",
            "/plain",
            "text/plain\r\nSet-Cookie: a=1",
            "text/plain; x=\"\n\"",
            "image/pngé",
            "a b/c",
        ] {
            assert_eq!(n(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_types_that_cannot_run_script_display_inline() {
        use super::displays_inline as inline;
        for ok in [
            "image/png",
            "image/jpeg",
            "video/mp4",
            "audio/mpeg",
            "application/pdf",
            "text/plain",
        ] {
            assert!(inline(ok), "{ok}");
        }
        for no in [
            "text/html",
            "image/svg+xml",
            "application/xhtml+xml",
            "text/xml",
            "application/xml",
            "application/javascript",
            "text/javascript",
            "application/octet-stream",
            "multipart/x-mixed-replace",
        ] {
            assert!(!inline(no), "{no}");
        }
    }

    use super::*;

    #[test]
    fn stack0_reuses_connections_without_forwarding_api_credentials_to_cdn() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let cdn_url = format!("{base}/content");
        let response_url = cdn_url.clone();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            // The second `direct_url` comes from the cache.
            for path in [
                "/cdn/assets/asset",
                "/cdn/assets/asset",
                "/content",
                "/cdn/assets/missing",
            ] {
                let mut request = String::new();
                assert!(reader.read_line(&mut request).unwrap() > 0);
                assert_eq!(request, format!("GET {path} HTTP/1.1\r\n"));
                let mut authorized = false;
                loop {
                    let mut header = String::new();
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                    if header == "\r\n" {
                        break;
                    }
                    if header.to_ascii_lowercase().starts_with("authorization:") {
                        assert_eq!(
                            header.trim().split_once(':').unwrap().1.trim(),
                            "Bearer test-key"
                        );
                        authorized = true;
                    }
                }
                assert_eq!(authorized, path != "/content");
                let (status, body) = if path == "/content" {
                    ("200 OK", "file bytes".to_owned())
                } else if path.ends_with("missing") {
                    ("404 Not Found", String::new())
                } else {
                    (
                        "200 OK",
                        serde_json::json!({"cdnUrl": response_url}).to_string(),
                    )
                };
                write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
                reader.get_mut().flush().unwrap();
            }
        });
        let storage = Stack0FileStorage::new("test-key", "test-project").with_base_url(base);
        for _ in 0..2 {
            assert_eq!(storage.direct_url("asset").unwrap(), Some(cdn_url.clone()));
        }
        assert_eq!(storage.get("asset").unwrap(), b"file bytes");
        assert_eq!(storage.direct_url("missing").unwrap(), None);
        server.join().unwrap();
    }

    #[test]
    fn stack0_owner_lookup_tells_busy_storage_from_a_missing_file() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            for status in [
                "429 Too Many Requests",
                "500 Internal Server Error",
                "404 Not Found",
            ] {
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
                reader.get_mut().flush().unwrap();
            }
        });
        let storage = Stack0FileStorage::new("k", "p").with_base_url(base);
        for _ in 0..2 {
            let busy = storage.owner_of("asset").unwrap_err();
            assert!(busy.is_unavailable(), "{busy}");
        }
        assert!(storage.owner_of("asset").unwrap().is_none());
        server.join().unwrap();
        // No connection at all: unavailable too.
        let closed = Stack0FileStorage::new("k", "p").with_base_url("http://127.0.0.1:9");
        assert!(closed.owner_of("asset").unwrap_err().is_unavailable());
    }

    #[test]
    fn stack0_forgets_what_a_read_cached_while_a_delete_or_owner_write_ran() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let storage = Arc::new(Stack0FileStorage::new("k", "p").with_base_url(base));
        let during = Arc::clone(&storage);
        let server = std::thread::spawn(move || {
            // The asset DELETE, then the owner PATCH. Before answering
            // each, a read on this instance refills the cache.
            for _ in 0..2 {
                let (socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(socket);
                let mut length = 0;
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                std::io::Read::read_exact(&mut reader, &mut body).unwrap();
                {
                    let mut cache = during.cache();
                    let owner = FileOwner {
                        user_id: "old".into(),
                        tenant_id: None,
                        public: false,
                    };
                    keep(&mut cache.owners, "asset", owner, STACK0_OWNER_CACHE);
                    keep(
                        &mut cache.urls,
                        "asset",
                        "https://cdn.test/old".into(),
                        STACK0_URL_CACHE,
                    );
                }
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
            }
        });
        let empty = |s: &Stack0FileStorage| {
            let cache = s.cache();
            !cache.owners.contains_key("asset") && !cache.urls.contains_key("asset")
        };
        assert!(storage.delete("asset").unwrap());
        assert!(empty(&storage), "delete left the refilled entry");
        let owner = FileOwner {
            user_id: "new".into(),
            tenant_id: None,
            public: false,
        };
        storage.record_owner("asset", &owner).unwrap();
        assert!(empty(&storage), "record_owner left the refilled entry");
        server.join().unwrap();
    }

    #[test]
    fn stack0_asks_once_for_an_owner_and_a_url_until_the_file_is_deleted() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            // Owner, URL, then after the delete: the delete's check, the
            // delete, and the owner again. Each answer closes its connection,
            // so the count does not depend on the client reusing connections.
            for _ in 0..5 {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let mut request = String::new();
                assert!(reader.read_line(&mut request).unwrap() > 0);
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                std::io::Read::read_exact(&mut reader, &mut body).unwrap();
                let line = request.trim().to_string();
                let body = if line.starts_with("POST") {
                    serde_json::json!({ "downloadUrl": "https://cdn.test/f" }).to_string()
                } else if line.starts_with("DELETE") {
                    "{}".to_string()
                } else {
                    serde_json::json!({
                        "status": "ready",
                        "metadata": { "pylonOwner": { "user_id": "u1" } }
                    })
                    .to_string()
                };
                seen.push(line);
                write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                reader.get_mut().flush().unwrap();
            }
            seen
        });
        let storage = Stack0FileStorage::new("k", "p").with_base_url(base);
        for _ in 0..3 {
            assert_eq!(
                storage.owner_of("private_f").unwrap().unwrap().user_id,
                "u1"
            );
            assert_eq!(
                storage.direct_url("private_f").unwrap().as_deref(),
                Some("https://cdn.test/f")
            );
        }
        assert!(storage.delete("private_f").unwrap());
        assert_eq!(
            storage.owner_of("private_f").unwrap().unwrap().user_id,
            "u1"
        );
        let seen = server.join().unwrap();
        assert_eq!(
            seen,
            [
                "GET /cdn/private/f HTTP/1.1",
                "POST /cdn/private/f/download HTTP/1.1",
                "GET /cdn/private/f HTTP/1.1",
                "DELETE /cdn/private/f HTTP/1.1",
                "GET /cdn/private/f HTTP/1.1",
            ]
        );
    }

    #[test]
    fn stack0_refuses_ids_that_would_change_the_request_url() {
        // Base URL on a closed port: a refused id never reaches it.
        let storage = Stack0FileStorage::new("k", "p").with_base_url("http://127.0.0.1:9");
        for id in ["asset#x", "a/b", "a?b", "..", ""] {
            assert_eq!(storage.delete(id).unwrap_err().code, "INVALID_ID", "{id:?}");
            assert_eq!(storage.get(id).unwrap_err().code, "INVALID_ID", "{id:?}");
            assert_eq!(
                storage.direct_url(id).unwrap_err().code,
                "INVALID_ID",
                "{id:?}"
            );
            assert_eq!(
                storage.confirm_upload(id).unwrap_err().code,
                "INVALID_ID",
                "{id:?}"
            );
        }
        assert!(Stack0FileStorage::parse_id("0b8e5f2a-1c3d-4e5f-9a8b-7c6d5e4f3a2b").is_ok());
        assert!(
            Stack0FileStorage::parse_id("private_0b8e5f2a-1c3d-4e5f-9a8b-7c6d5e4f3a2b").is_ok()
        );
        for id in ["private_", "private_a/b", "private_.."] {
            assert_eq!(
                Stack0FileStorage::parse_id(id).unwrap_err().code,
                "INVALID_ID",
                "{id:?}"
            );
        }
    }

    #[test]
    fn local_get_limited_stops_at_the_limit() {
        let dir = std::env::temp_dir().join(format!("pylon_get_limited_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");
        let stored = storage
            .store("a.txt", b"0123456789", "text/plain", Visibility::Private)
            .unwrap();
        assert_eq!(storage.get_limited(&stored.id, 10).unwrap(), b"0123456789");
        assert_eq!(
            storage.get_limited(&stored.id, 9).unwrap_err().code,
            "FILE_TOO_LARGE"
        );
        assert_eq!(
            storage.get_limited("missing", 9).unwrap_err().code,
            "NOT_FOUND"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn local_store_and_get() {
        let dir = std::env::temp_dir().join(format!("pylon_files_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let stored = storage
            .store(
                "test.txt",
                b"hello world",
                "text/plain",
                Visibility::Private,
            )
            .unwrap();
        assert_eq!(stored.size, 11);
        assert!(stored.url.starts_with("/api/files/"));

        let content = storage.get(&stored.id).unwrap();
        assert_eq!(content, b"hello world");

        let deleted = storage.delete(&stored.id).unwrap();
        assert!(deleted);

        let not_found = storage.get(&stored.id);
        assert!(not_found.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_records_and_returns_the_declared_content_type() {
        // Serving audio as application/octet-stream makes it unplayable in
        // mobile browsers, which do not sniff the bytes the way desktop does.
        let dir = std::env::temp_dir().join(format!("pylon_files_ct_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let stored = storage
            .store(
                "episode.mp3",
                b"\xff\xfbaudio",
                "audio/mpeg",
                Visibility::Private,
            )
            .unwrap();
        assert_eq!(
            storage.content_type(&stored.id).as_deref(),
            Some("audio/mpeg")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_records_the_content_type_declared_at_init() {
        // The PUT that follows init carries only bytes, and confirm sees only
        // a path, so init is the one place the type is known.
        let dir = std::env::temp_dir().join(format!("pylon_files_ct2_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let init = storage
            .init_upload("scene.webp", "image/webp", 9, Visibility::Private)
            .unwrap();
        assert_eq!(
            storage.content_type(&init.asset_id).as_deref(),
            Some("image/webp")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_content_type_is_none_when_never_declared() {
        let dir = std::env::temp_dir().join(format!("pylon_files_ct3_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        assert_eq!(storage.content_type("file_never_uploaded"), None);
        // An empty declaration is not a content type.
        let stored = storage
            .store("blob.bin", b"x", "", Visibility::Private)
            .unwrap();
        assert_eq!(storage.content_type(&stored.id), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_content_type_sidecar_does_not_outlive_the_file() {
        let dir = std::env::temp_dir().join(format!("pylon_files_ct4_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let stored = storage
            .store("gone.mp3", b"bytes", "audio/mpeg", Visibility::Private)
            .unwrap();
        assert!(storage.delete(&stored.id).unwrap());
        assert_eq!(storage.content_type(&stored.id), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_entity_tag_changes_with_the_bytes_and_ends_with_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalFileStorage::new(dir.path().to_str().unwrap(), "/api/files");
        let stored = storage
            .store("a.webp", b"first", "image/webp", Visibility::Private)
            .unwrap();
        let first = storage.entity_tag(&stored.id).unwrap();
        assert!(first.starts_with('"') && first.ends_with('"'), "{first}");
        assert_eq!(storage.entity_tag(&stored.id).unwrap(), first);

        storage
            .receive(&stored.id, &mut &b"second, longer"[..], None, 100, true)
            .unwrap();
        assert_ne!(storage.entity_tag(&stored.id).unwrap(), first);

        storage.delete(&stored.id).unwrap();
        assert_eq!(storage.entity_tag(&stored.id), None);
        assert_eq!(storage.entity_tag("../escape"), None);
    }

    #[test]
    fn local_open_returns_a_handle_and_the_length() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalFileStorage::new(dir.path().to_str().unwrap(), "/api/files");
        let stored = storage
            .store(
                "a.bin",
                b"twelve bytes",
                "application/octet-stream",
                Visibility::Private,
            )
            .unwrap();
        let (mut file, length) = storage.open(&stored.id).unwrap().unwrap();
        assert_eq!(length, 12);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"twelve bytes");

        assert_eq!(
            storage.open("missing").unwrap().unwrap_err().code,
            "NOT_FOUND"
        );
        assert_eq!(
            storage.open("../escape").unwrap().unwrap_err().code,
            "INVALID_ID"
        );
        // A directory inside the storage dir is not a file.
        assert_eq!(
            storage.open(".ownership").unwrap().unwrap_err().code,
            "NOT_FOUND"
        );
    }

    #[test]
    fn local_content_type_rejects_traversal_ids() {
        let dir = std::env::temp_dir().join(format!("pylon_files_ct5_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        assert_eq!(storage.content_type("../../etc/passwd"), None);
        storage.record_content_type("../escape", "text/plain");
        assert!(!dir.join("..").join("escape").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack0_accepts_the_names_pylon_cloud_provisions() {
        // Pylon Cloud injects STACK0_API_KEY / STACK0_PROJECT into every
        // project. Without the fallback, switching a cloud project to the
        // stack0 backend fails boot validation with the credentials already
        // present under another name.
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("PYLON_FILES_PROVIDER", "stack0");
        for k in ["PYLON_STACK0_API_KEY", "PYLON_STACK0_PROJECT_SLUG"] {
            std::env::remove_var(k);
        }
        std::env::set_var("STACK0_API_KEY", "sk_test");
        std::env::set_var("STACK0_PROJECT", "peli");

        assert!(validate_provider_env().is_ok());

        for k in ["PYLON_FILES_PROVIDER", "STACK0_API_KEY", "STACK0_PROJECT"] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn stack0_still_reports_what_is_missing() {
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("PYLON_FILES_PROVIDER", "stack0");
        for k in [
            "PYLON_STACK0_API_KEY",
            "PYLON_STACK0_PROJECT_SLUG",
            "STACK0_API_KEY",
            "STACK0_PROJECT",
        ] {
            std::env::remove_var(k);
        }

        let err = validate_provider_env().unwrap_err();
        // Both names are named, so the operator can set whichever they have.
        assert!(err.contains("PYLON_STACK0_API_KEY"), "{err}");
        assert!(err.contains("STACK0_API_KEY"), "{err}");
        assert!(err.contains("PYLON_STACK0_PROJECT_SLUG"), "{err}");

        std::env::remove_var("PYLON_FILES_PROVIDER");
    }

    #[test]
    fn stack0_prefixed_name_beats_the_cloud_alias() {
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("PYLON_STACK0_API_KEY", "explicit");
        std::env::set_var("STACK0_API_KEY", "platform");
        assert_eq!(
            stack0_env("API_KEY", "STACK0_API_KEY").as_deref(),
            Some("explicit"),
        );
        // A blank value is not a value.
        std::env::set_var("PYLON_STACK0_API_KEY", "   ");
        assert_eq!(
            stack0_env("API_KEY", "STACK0_API_KEY").as_deref(),
            Some("platform"),
        );
        for k in ["PYLON_STACK0_API_KEY", "STACK0_API_KEY"] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn local_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!("pylon_files2_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        assert!(storage.get("../etc/passwd").is_err());
        assert!(storage.delete("../etc/passwd").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_owner_round_trip() {
        let dir = std::env::temp_dir().join(format!("pylon_files_owner_{}", std::process::id()));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let stored = storage
            .store("a.txt", b"hi", "text/plain", Visibility::Private)
            .unwrap();
        assert!(storage.requires_owner_check());
        assert!(storage.owner_of(&stored.id).unwrap().is_none());

        storage
            .record_owner(
                &stored.id,
                &FileOwner {
                    user_id: "u-alice".into(),
                    tenant_id: Some("t-1".into()),
                    public: false,
                },
            )
            .unwrap();

        let owner = storage.owner_of(&stored.id).unwrap().unwrap();
        assert_eq!(owner.user_id, "u-alice");
        assert_eq!(owner.tenant_id.as_deref(), Some("t-1"));

        // Deleting the file also clears the sidecar.
        storage.delete(&stored.id).unwrap();
        assert!(storage.owner_of(&stored.id).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_owner_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "pylon_files_owner_traversal_{}",
            std::process::id()
        ));
        let storage = LocalFileStorage::new(dir.to_str().unwrap(), "/api/files");

        let bad_owner = FileOwner {
            user_id: "u".into(),
            tenant_id: None,
            public: false,
        };
        assert!(storage.record_owner("../escape", &bad_owner).is_err());
        assert!(storage.owner_of("../escape").is_err());
        assert!(storage.owner_of("foo/bar").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack0_upload_init_body_shape() {
        let storage = Stack0FileStorage::new("sk_test_123", "yapless");
        let body = storage.build_upload_init_body("photo.jpg", "image/jpeg", 4096);
        assert_eq!(body["projectSlug"], "yapless");
        assert_eq!(body["filename"], "photo.jpg");
        assert_eq!(body["mimeType"], "image/jpeg");
        assert_eq!(body["size"], 4096);
        assert!(body.get("folder").is_none());
    }

    #[test]
    fn stack0_upload_init_body_always_includes_project_slug() {
        // Regression: pre-0.3.89 the wire shape omitted projectSlug,
        // which Stack0's API requires. Every upload 400'd. Lock the
        // field into the body so a future edit can't silently drop it.
        let storage = Stack0FileStorage::new("sk_test_123", "yapless");
        let body = storage.build_upload_init_body("photo.jpg", "image/jpeg", 4096);
        assert_eq!(
            body["projectSlug"], "yapless",
            "Stack0 /cdn/upload requires projectSlug; pre-0.3.89 pylon omitted it"
        );
        // Same assertion with a folder set — folder must not displace
        // projectSlug.
        let with_folder = Stack0FileStorage::new("sk_test_123", "yapless").with_folder("avatars");
        let body = with_folder.build_upload_init_body("photo.jpg", "image/jpeg", 4096);
        assert_eq!(body["projectSlug"], "yapless");
        assert_eq!(body["folder"], "avatars");
    }

    #[test]
    fn stack0_upload_init_body_includes_folder() {
        let storage = Stack0FileStorage::new("sk_test_123", "yapless").with_folder("avatars");
        let body = storage.build_upload_init_body("photo.jpg", "image/jpeg", 4096);
        assert_eq!(body["folder"], "avatars");
    }

    #[test]
    fn stack0_default_base_url() {
        let storage = Stack0FileStorage::new("sk_test_123", "yapless");
        assert_eq!(storage.base_url, "https://api.stack0.dev/v1");
    }

    #[test]
    fn stack0_base_url_includes_v1_prefix() {
        // Regression: pre-0.3.88 the base_url was `https://api.stack0.dev`
        // without `/v1`, so every `/cdn/*` request 404'd. This test
        // locks the prefix in so an accidental edit can't drift back.
        // Both the bare default AND any `from_env` path that doesn't
        // override PYLON_STACK0_BASE_URL must end up under `/v1`.
        let s = Stack0FileStorage::new("sk_test", "yapless");
        assert!(
            s.base_url.ends_with("/v1"),
            "default Stack0 base URL must end with `/v1` (was {:?})",
            s.base_url
        );
    }

    #[test]
    fn stack0_with_base_url_override() {
        let storage =
            Stack0FileStorage::new("sk_test_123", "yapless").with_base_url("http://localhost:9999");
        assert_eq!(storage.base_url, "http://localhost:9999");
    }

    // ---- select_from_env: regression coverage for the v0.3.86 bug ----

    /// Process-wide lock serialising every env-mutating test. `std::env`
    /// is global, so without this the provider tests race each other when
    /// cargo runs the suite multi-threaded (one test's `PYLON_FILES_PROVIDER`
    /// bleeds into another's read). `EnvGuard` holds this for its lifetime.
    fn env_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }

    /// Helper to set/clear several env vars for the duration of a test.
    /// Acquires [`env_lock`] on construction so env-mutating tests can't
    /// interleave, and reverts every touched var on drop.
    struct EnvGuard {
        saved: Vec<(String, Option<String>)>,
        // Held for the guard's lifetime; recovers from a poisoned lock so a
        // panicking test doesn't wedge the rest of the suite.
        _lock: std::sync::MutexGuard<'static, ()>,
    }
    impl EnvGuard {
        fn new(keys: &[&str]) -> Self {
            let lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
            let saved = keys
                .iter()
                .map(|k| (k.to_string(), std::env::var(k).ok()))
                .collect();
            for k in keys {
                std::env::remove_var(k);
            }
            Self { saved, _lock: lock }
        }
        fn set(&self, key: &str, value: &str) {
            std::env::set_var(key, value);
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.saved {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn select_from_env_defaults_to_local() {
        let tmp = tempfile::tempdir().unwrap();
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_FILES_DIR",
            "PYLON_FILES_URL_PREFIX",
            "PYLON_STACK0_API_KEY",
        ]);
        g.set("PYLON_FILES_DIR", tmp.path().to_str().unwrap());
        let storage = select_from_env();
        // Local backend persists a real file when called. Stack0 would
        // hit the network and fail. A round-trip through store→get
        // confirms the local backend got picked.
        let stored = storage
            .store("a.txt", b"hello", "text/plain", Visibility::Private)
            .unwrap();
        let bytes = storage.get(&stored.id).unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn select_from_env_stack0_without_key_falls_back_to_local() {
        // Set provider=stack0 but no API key — should warn and use
        // local storage rather than failing. Critical for users who
        // misconfigure prod env: a missing key shouldn't 500 every
        // upload, just log and degrade. Pre-0.3.87 the runtime
        // hardcoded local storage AND never hit this branch — the
        // bug was silent. With select_from_env routing both paths,
        // this fallback contract becomes worth testing.
        let tmp = tempfile::tempdir().unwrap();
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_FILES_DIR",
            "PYLON_FILES_URL_PREFIX",
            "PYLON_STACK0_API_KEY",
        ]);
        g.set("PYLON_FILES_PROVIDER", "stack0");
        g.set("PYLON_FILES_DIR", tmp.path().to_str().unwrap());
        let storage = select_from_env();
        // If this had picked Stack0 the store call would attempt a
        // network request and fail. Local store always succeeds.
        let stored = storage
            .store("a.txt", b"hello", "text/plain", Visibility::Private)
            .unwrap();
        assert!(storage.get(&stored.id).is_ok());
    }

    #[test]
    fn select_from_env_unknown_provider_defaults_to_local() {
        // At run time anything unknown falls into the local arm. Boot
        // refuses it first (validate_provider_env_refuses_unknown_providers),
        // so a server never runs this way.
        let tmp = tempfile::tempdir().unwrap();
        let g = EnvGuard::new(&["PYLON_FILES_PROVIDER", "PYLON_FILES_DIR"]);
        g.set("PYLON_FILES_PROVIDER", "Stack0"); // mis-cased
        g.set("PYLON_FILES_DIR", tmp.path().to_str().unwrap());
        let storage = select_from_env();
        let stored = storage
            .store("a.txt", b"hi", "text/plain", Visibility::Private)
            .unwrap();
        assert!(storage.get(&stored.id).is_ok());
    }

    // ---- validate_provider_env: boot-time validation (v0.3.89) ----

    #[test]
    fn validate_provider_env_refuses_unknown_providers() {
        let g = EnvGuard::new(&["PYLON_FILES_PROVIDER"]);
        // Mis-cased, and a provider glued to the next line of a .env file.
        for value in ["Stack0", "stack0PYLON_STACK0_PROJECT_SLUG=films", "gcs"] {
            g.set("PYLON_FILES_PROVIDER", value);
            let err = validate_provider_env().unwrap_err();
            assert!(
                err.contains("not a file storage provider"),
                "{value}: {err}"
            );
        }
        g.set("PYLON_FILES_PROVIDER", "local");
        assert!(validate_provider_env().is_ok());
    }

    #[test]
    fn validate_provider_env_refuses_a_quota_that_has_no_effect() {
        let g = EnvGuard::new(&["PYLON_FILES_PROVIDER", "PYLON_FILES_MAX_BYTES_PER_USER"]);
        g.set("PYLON_FILES_MAX_BYTES_PER_USER", "1000000");
        assert!(validate_provider_env().is_ok());
        g.set("PYLON_FILES_MAX_BYTES_PER_USER", "1 GB");
        assert!(validate_provider_env().is_err());
        g.set("PYLON_FILES_MAX_BYTES_PER_USER", "1000000");
        g.set("PYLON_FILES_PROVIDER", "s3");
        let err = validate_provider_env().unwrap_err();
        assert!(err.contains("PYLON_FILES_MAX_BYTES_PER_USER"), "{err}");
    }

    #[test]
    fn validate_provider_env_local_default_ok() {
        let _g = EnvGuard::new(&["PYLON_FILES_PROVIDER", "PYLON_STACK0_API_KEY"]);
        assert!(validate_provider_env().is_ok());
    }

    #[test]
    fn validate_provider_env_stack0_missing_api_key_errs() {
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_STACK0_API_KEY",
            "PYLON_STACK0_PROJECT_SLUG",
        ]);
        g.set("PYLON_FILES_PROVIDER", "stack0");
        g.set("PYLON_STACK0_PROJECT_SLUG", "yapless");
        let err = validate_provider_env().unwrap_err();
        assert!(err.contains("PYLON_STACK0_API_KEY"), "got: {err}");
        assert!(!err.contains("PYLON_STACK0_PROJECT_SLUG"), "got: {err}");
    }

    #[test]
    fn validate_provider_env_stack0_missing_project_slug_errs() {
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_STACK0_API_KEY",
            "PYLON_STACK0_PROJECT_SLUG",
        ]);
        g.set("PYLON_FILES_PROVIDER", "stack0");
        g.set("PYLON_STACK0_API_KEY", "sk_test_123");
        let err = validate_provider_env().unwrap_err();
        assert!(err.contains("PYLON_STACK0_PROJECT_SLUG"), "got: {err}");
    }

    #[test]
    fn validate_provider_env_stack0_both_set_ok() {
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_STACK0_API_KEY",
            "PYLON_STACK0_PROJECT_SLUG",
        ]);
        g.set("PYLON_FILES_PROVIDER", "stack0");
        g.set("PYLON_STACK0_API_KEY", "sk_test_123");
        g.set("PYLON_STACK0_PROJECT_SLUG", "yapless");
        assert!(validate_provider_env().is_ok());
    }

    #[test]
    fn validate_provider_env_stack0_empty_string_treated_as_missing() {
        // Setting a var to "" is the same as not setting it for our
        // purposes — a literal empty string in env is operator error,
        // and validate must catch it the same as omission.
        let g = EnvGuard::new(&[
            "PYLON_FILES_PROVIDER",
            "PYLON_STACK0_API_KEY",
            "PYLON_STACK0_PROJECT_SLUG",
        ]);
        g.set("PYLON_FILES_PROVIDER", "stack0");
        g.set("PYLON_STACK0_API_KEY", "sk_test_123");
        g.set("PYLON_STACK0_PROJECT_SLUG", "");
        let err = validate_provider_env().unwrap_err();
        assert!(err.contains("PYLON_STACK0_PROJECT_SLUG"), "got: {err}");
    }
}
