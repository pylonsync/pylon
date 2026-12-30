//! Client uploads to local disk: from `POST /api/files/init` to
//! `POST /api/files/confirm`.
//!
//! An upload has a pending record, `.pending/<user>/<id>`, from init until
//! confirm. While it exists, the client may send the bytes again. After
//! confirm the file does not change. A record says that nobody confirmed the
//! upload on a server that keeps records. Another server on the same directory
//! may confirm without removing it, so a file with bytes is never deleted for
//! being unconfirmed. The bytes go to a temporary file in
//! `.incoming` and then replace the file in one step, so a reader never sees
//! half of a file.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::files::{validate_local_id, FileOwner, FileStorage, FileStorageError, LocalFileStorage};

/// How long after init a client may start to send the bytes.
pub(crate) const UPLOAD_START_LIMIT: Duration = Duration::from_secs(3600);

/// An upload is closed after this: with no bytes it goes away, and a file with
/// bytes stays and no longer changes.
const UNCONFIRMED_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// A temporary file that did not change for this long has no writer.
const STALE_PART: Duration = Duration::from_secs(3600);

/// Uploads one user may have open.
const MAX_PENDING_PER_USER: usize = 1_000;

/// How often old uploads are removed.
const SWEEP_EVERY: Duration = Duration::from_secs(600);

/// How often a running upload checks the free space, in bytes.
const SPACE_CHECK_BYTES: u64 = 16 * 1024 * 1024;

const MIB: u64 = 1024 * 1024;

const MIN_FREE_ENV: &str = "PYLON_FILES_MIN_FREE_BYTES";
const USER_QUOTA_ENV: &str = "PYLON_FILES_MAX_BYTES_PER_USER";

/// Too many uploads of this user are open.
pub const TOO_MANY_UPLOADS: &str = "TOO_MANY_UPLOADS";
/// The disk has no room.
pub const STORAGE_FULL: &str = "STORAGE_FULL";
/// The user's files are at `PYLON_FILES_MAX_BYTES_PER_USER`.
pub const USER_STORAGE_FULL: &str = "USER_STORAGE_FULL";
/// The upload was confirmed: its file does not change.
pub const ALREADY_STORED: &str = "ALREADY_STORED";
/// The client started to send the bytes too late.
pub const UPLOAD_EXPIRED: &str = "UPLOAD_EXPIRED";

/// Why the bytes of an upload were not stored.
#[derive(Debug)]
pub enum UploadError {
    /// The client's bytes could not be read.
    Read(std::io::Error),
    /// More bytes than allowed.
    TooLarge,
    Storage(FileStorageError),
}

impl From<FileStorageError> for UploadError {
    fn from(e: FileStorageError) -> Self {
        Self::Storage(e)
    }
}

fn error(code: &str, message: impl Into<String>) -> FileStorageError {
    FileStorageError {
        code: code.into(),
        message: message.into(),
    }
}

fn io_error(what: &str) -> impl Fn(std::io::Error) -> FileStorageError + '_ {
    move |e| error("WRITE_FAILED", format!("Failed to {what}: {e}"))
}

/// One lock for the steps that change which files are pending.
fn state_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn user_dir_name(user_id: &str) -> String {
    let digest = Sha256::digest(user_id.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn age(path: &Path) -> Option<Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default(),
    )
}

fn env_bytes(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

/// Refuse settings that would have no effect.
pub(crate) fn validate_env(provider: &str) -> Result<(), String> {
    for name in [MIN_FREE_ENV, USER_QUOTA_ENV] {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        if value.trim().parse::<u64>().is_err() {
            return Err(format!("{name}={value:?} is not a number of bytes."));
        }
        if provider != "local" {
            return Err(format!(
                "{name} works only with local file storage, and PYLON_FILES_PROVIDER is {provider}. \
                 Remove {name}."
            ));
        }
    }
    Ok(())
}

/// The bytes that uploads leave free on a volume of `total` bytes: a tenth,
/// between 256 MiB and 1 GiB. The database is often on the same volume, and
/// it cannot save when the volume is full.
fn default_reserve(total: u64) -> u64 {
    (total / 10).clamp(256 * MIB, 1024 * MIB)
}

/// The free and the total bytes of the volume that holds `path`.
#[cfg(unix)]
fn volume_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `path` is a C string and `stat` has room for the result.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: the call succeeded, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let block = stat.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    Some((
        (stat.f_bavail as u64).saturating_mul(block),
        (stat.f_blocks as u64).saturating_mul(block),
    ))
}

/// Unknown here, so an upload is not refused for want of space.
#[cfg(not(unix))]
fn volume_space(_: &Path) -> Option<(u64, u64)> {
    None
}

/// Refuse `more` bytes that would leave less than the reserve free.
fn check_space(space: Option<(u64, u64)>, more: u64) -> Result<(), FileStorageError> {
    let Some((free, total)) = space else {
        return Ok(());
    };
    let reserve = env_bytes(MIN_FREE_ENV).unwrap_or_else(|| default_reserve(total));
    if free.saturating_sub(more) < reserve {
        return Err(error(
            STORAGE_FULL,
            format!(
                "The server has too little free disk space for this file. It keeps {} MB free. \
                 The setting {MIN_FREE_ENV} changes it.",
                reserve / MIB
            ),
        ));
    }
    Ok(())
}

/// The bytes that each user's files use, read from the owner records once.
#[derive(Default)]
struct Usage {
    files: HashMap<String, (String, u64)>,
    users: HashMap<String, u64>,
}

impl Usage {
    fn set(&mut self, id: &str, user: &str, size: u64) {
        self.remove(id);
        self.files.insert(id.to_string(), (user.to_string(), size));
        *self.users.entry(user.to_string()).or_default() += size;
    }

    fn remove(&mut self, id: &str) {
        if let Some((user, size)) = self.files.remove(id) {
            if let Some(used) = self.users.get_mut(&user) {
                *used -= size;
            }
        }
    }

    /// The bytes of the files of `user`, without the file `id`.
    fn used_besides(&self, user: &str, id: &str) -> u64 {
        let used = self.users.get(user).copied().unwrap_or(0);
        used.saturating_sub(self.files.get(id).map_or(0, |(_, size)| *size))
    }

    /// Read the sizes of the known files of `user` again. `size_of` has no
    /// size for a file that is gone.
    fn refresh(&mut self, user: &str, size_of: impl Fn(&str) -> Option<u64>) {
        let known: Vec<String> = self
            .files
            .iter()
            .filter(|(_, (owner, _))| owner == user)
            .map(|(id, _)| id.clone())
            .collect();
        for id in known {
            match size_of(&id) {
                Some(size) => self.set(&id, user, size),
                None => self.remove(&id),
            }
        }
    }
}

type UsageByDir = HashMap<PathBuf, Usage>;

fn usages() -> MutexGuard<'static, UsageByDir> {
    static USAGES: OnceLock<Mutex<UsageByDir>> = OnceLock::new();
    USAGES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

impl LocalFileStorage {
    fn pending_path(&self, id: &str, user_id: &str) -> PathBuf {
        self.dir
            .join(".pending")
            .join(user_dir_name(user_id))
            .join(id)
    }

    /// Start the upload of `size` bytes to the asset `id` that
    /// [`FileStorage::init_upload`] made: record its owner, and that its
    /// bytes may come.
    pub(crate) fn begin(
        &self,
        id: &str,
        owner: &FileOwner,
        size: u64,
    ) -> Result<(), FileStorageError> {
        validate_local_id(id)?;
        self.sweep_when_due();
        check_space(volume_space(&self.dir), size)?;
        self.check_quota(&owner.user_id, id, size)?;
        let record = self.pending_path(id, &owner.user_id);
        let dir = record.parent().expect("a record is in a directory");
        std::fs::create_dir_all(dir).map_err(io_error("record the upload"))?;
        let _lock = state_lock();
        let open = std::fs::read_dir(dir).map_or(0, |entries| entries.count());
        if open >= MAX_PENDING_PER_USER {
            return Err(error(
                TOO_MANY_UPLOADS,
                format!(
                    "You have {open} uploads that are not complete, which is the limit. \
                     Complete them, or try again later."
                ),
            ));
        }
        self.record_owner(id, owner)?;
        std::fs::write(&record, b"").map_err(io_error("record the upload"))
    }

    /// Whether the bytes of `id` may come now. A file with no bytes yet may
    /// get them.
    fn check_open(&self, id: &str, user_id: &str, starting: bool) -> Result<(), FileStorageError> {
        match age(&self.pending_path(id, user_id)) {
            Some(age) if starting && age > UPLOAD_START_LIMIT => Err(error(
                UPLOAD_EXPIRED,
                "The upload started too late. Start a new upload.",
            )),
            Some(_) => Ok(()),
            None if self.dir.join(id).exists() => Err(error(
                ALREADY_STORED,
                "The upload is complete, and its file does not change. Start a new upload.",
            )),
            None => Ok(()),
        }
    }

    /// Store the bytes a client sends for its upload `id`. At most `max`.
    /// `declared` is the length the client announced. `replace` also
    /// replaces the bytes of a complete upload.
    pub fn receive(
        &self,
        id: &str,
        bytes: &mut dyn Read,
        declared: Option<u64>,
        max: u64,
        replace: bool,
    ) -> Result<u64, UploadError> {
        validate_local_id(id)?;
        let user_id = self.owner_of(id)?.map(|o| o.user_id).unwrap_or_default();
        if !replace {
            self.check_open(id, &user_id, true)?;
        }
        check_space(volume_space(&self.dir), declared.unwrap_or(0))?;
        self.check_quota(&user_id, id, declared.unwrap_or(0))?;

        let parts = self.dir.join(".incoming");
        std::fs::create_dir_all(&parts).map_err(io_error("write the file"))?;
        let part = Part(parts.join(format!("{:032x}", rand::random::<u128>())));
        let mut file = std::fs::File::create(&part.0).map_err(io_error("write the file"))?;
        let mut size = 0u64;
        let mut check_at = SPACE_CHECK_BYTES;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match bytes.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(UploadError::Read(e)),
            };
            size += n as u64;
            if size > max {
                return Err(UploadError::TooLarge);
            }
            if size >= check_at {
                check_space(volume_space(&self.dir), 0)?;
                check_at = size + SPACE_CHECK_BYTES;
            }
            file.write_all(&buf[..n])
                .map_err(io_error("write the file"))?;
        }
        file.sync_all().map_err(io_error("write the file"))?;
        drop(file);

        let _lock = state_lock();
        // The upload may be complete, or removed, since the check above.
        if self.owner_of(id)?.map(|o| o.user_id).unwrap_or_default() != user_id {
            return Err(error("NOT_FOUND", "File not found").into());
        }
        if !replace {
            self.check_open(id, &user_id, false)?;
        }
        self.check_quota(&user_id, id, size)?;
        std::fs::rename(&part.0, self.dir.join(id)).map_err(io_error("write the file"))?;
        self.note_size(id, &user_id, size);
        Ok(size)
    }

    /// The upload is complete.
    pub(crate) fn complete(&self, id: &str) -> Result<u64, FileStorageError> {
        let _lock = state_lock();
        let meta = std::fs::metadata(self.dir.join(id)).map_err(|_| {
            error(
                "NOT_FOUND",
                "Upload did not complete — no bytes at the expected path",
            )
        })?;
        if let Some(owner) = self.owner_of(id)? {
            match std::fs::remove_file(self.pending_path(id, &owner.user_id)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_error("complete the upload")(e));
                }
                _ => {}
            }
        }
        Ok(meta.len())
    }

    /// Forget the upload `id` of `owner`, before its owner record goes.
    pub(crate) fn forget_upload(&self, id: &str) {
        if let Ok(Some(owner)) = self.owner_of(id) {
            let _ = std::fs::remove_file(self.pending_path(id, &owner.user_id));
        }
        if let Some(usage) = usages().get_mut(&self.dir) {
            usage.remove(id);
        }
    }

    /// Count a file toward its owner's quota.
    pub(crate) fn note_size(&self, id: &str, user_id: &str, size: u64) {
        if let Some(usage) = usages().get_mut(&self.dir) {
            usage.set(id, user_id, size);
        }
    }

    /// Refuse a file of `size` bytes for `id` that would put the user over
    /// `PYLON_FILES_MAX_BYTES_PER_USER`. No limit when it is not set.
    fn check_quota(&self, user_id: &str, id: &str, size: u64) -> Result<(), FileStorageError> {
        match env_bytes(USER_QUOTA_ENV) {
            Some(max) => self.check_quota_of(max, user_id, id, size),
            None => Ok(()),
        }
    }

    fn check_quota_of(
        &self,
        max: u64,
        user_id: &str,
        id: &str,
        size: u64,
    ) -> Result<(), FileStorageError> {
        let mut usages = usages();
        let usage = usages
            .entry(self.dir.clone())
            .or_insert_with(|| self.read_usage());
        let mut used = usage.used_besides(user_id, id);
        if used.saturating_add(size) > max {
            // Another server on this directory can have deleted files.
            usage.refresh(user_id, |id| {
                Some(std::fs::metadata(self.dir.join(id)).ok()?.len())
            });
            used = usage.used_besides(user_id, id);
        }
        if used.saturating_add(size) > max {
            let used = usage.users.get(user_id).copied().unwrap_or(0);
            return Err(error(
                USER_STORAGE_FULL,
                format!(
                    "Your files use {} MB of {} MB. Delete a file first.",
                    used / MIB,
                    max / MIB
                ),
            ));
        }
        Ok(())
    }

    fn read_usage(&self) -> Usage {
        let mut usage = Usage::default();
        let Ok(entries) = std::fs::read_dir(self.dir.join(".ownership")) else {
            return usage;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            if let (Ok(Some(owner)), Ok(meta)) =
                (self.owner_of(id), std::fs::metadata(self.dir.join(id)))
            {
                usage.set(id, &owner.user_id, meta.len());
            }
        }
        usage
    }

    /// [`Self::sweep`], at most every [`SWEEP_EVERY`].
    fn sweep_when_due(&self) {
        static LAST: Mutex<Option<HashMap<PathBuf, SystemTime>>> = Mutex::new(None);
        let now = SystemTime::now();
        {
            let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
            let last = last.get_or_insert_with(HashMap::new);
            let recent = last
                .get(&self.dir)
                .and_then(|at| now.duration_since(*at).ok())
                .is_some_and(|since| since < SWEEP_EVERY);
            if recent {
                return;
            }
            last.insert(self.dir.clone(), now);
        }
        self.sweep(UNCONFIRMED_LIMIT, STALE_PART);
    }

    /// Close the uploads that are open for `unconfirmed`, and remove
    /// temporary files that did not change for `stale`.
    fn sweep(&self, unconfirmed: Duration, stale: Duration) {
        let list = |dir: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir).map_or(Vec::new(), |entries| {
                entries.flatten().map(|e| e.path()).collect()
            })
        };
        for part in list(&self.dir.join(".incoming")) {
            if age(&part).is_some_and(|age| age >= stale) {
                let _ = std::fs::remove_file(part);
            }
        }
        for user in list(&self.dir.join(".pending")) {
            for record in list(&user) {
                let Some(id) = record.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let _lock = state_lock();
                // Read under the lock: a confirm removes the record.
                if age(&record).is_none_or(|age| age < unconfirmed) {
                    continue;
                }
                if std::fs::exists(self.dir.join(id)).is_ok_and(|exists| !exists) {
                    self.remove_sidecars(id);
                }
                let _ = std::fs::remove_file(&record);
            }
        }
    }
}

/// A temporary file, removed when it was not renamed.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Visibility;

    fn store() -> (tempfile::TempDir, LocalFileStorage) {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStorage::new(dir.path().to_str().unwrap(), "/api/files");
        (dir, store)
    }

    fn owner(user: &str) -> FileOwner {
        FileOwner {
            user_id: user.into(),
            tenant_id: None,
            public: false,
        }
    }

    fn begin(store: &LocalFileStorage, user: &str) -> String {
        let init = store
            .init_upload("a.txt", "text/plain", 3, Visibility::Private)
            .unwrap();
        store.begin_upload(&init.asset_id, &owner(user), 3).unwrap();
        init.asset_id
    }

    fn put(store: &LocalFileStorage, id: &str, bytes: &[u8]) -> Result<u64, UploadError> {
        store.receive(id, &mut &bytes[..], None, 1_000, false)
    }

    fn code(result: Result<u64, UploadError>) -> String {
        match result {
            Err(UploadError::Storage(e)) => e.code,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_file_does_not_change_after_confirm() {
        let (_dir, store) = store();
        let id = begin(&store, "u1");
        put(&store, &id, b"one").unwrap();
        // A retry before confirm is fine.
        put(&store, &id, b"two").unwrap();
        assert_eq!(store.confirm_upload(&id).unwrap().size, 3);
        assert_eq!(code(put(&store, &id, b"bad")), ALREADY_STORED);
        assert_eq!(store.get(&id).unwrap(), b"two");
        // A client that lost the answer confirms again.
        assert_eq!(store.confirm_upload(&id).unwrap().size, 3);
        assert_eq!(code(put(&store, &id, b"bad")), ALREADY_STORED);

        // A file the server stored and gave to a user.
        let stored = store
            .store(
                "invoice.pdf",
                b"100",
                "application/pdf",
                Visibility::Private,
            )
            .unwrap();
        store.record_owner(&stored.id, &owner("u1")).unwrap();
        assert_eq!(code(put(&store, &stored.id, b"001")), ALREADY_STORED);
        assert_eq!(store.get(&stored.id).unwrap(), b"100");
        // The operator can replace it.
        store
            .receive(&stored.id, &mut &b"new"[..], None, 1_000, true)
            .unwrap();
        assert_eq!(store.get(&stored.id).unwrap(), b"new");
    }

    #[test]
    fn an_upload_that_began_without_a_record_completes() {
        let (_dir, store) = store();
        let init = store
            .init_upload("a.txt", "text/plain", 3, Visibility::Private)
            .unwrap();
        store.record_owner(&init.asset_id, &owner("u1")).unwrap();
        put(&store, &init.asset_id, b"one").unwrap();
        store.confirm_upload(&init.asset_id).unwrap();
        assert_eq!(code(put(&store, &init.asset_id, b"bad")), ALREADY_STORED);
    }

    #[test]
    fn a_failed_upload_leaves_nothing_and_keeps_the_old_bytes() {
        struct Broken(u8);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                if self.0 > 3 {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                buf[0] = b'x';
                Ok(1)
            }
        }
        let (dir, store) = store();
        let id = begin(&store, "u1");
        put(&store, &id, b"one").unwrap();
        assert!(matches!(
            store.receive(&id, &mut Broken(0), None, 1_000, false),
            Err(UploadError::Read(_))
        ));
        assert!(matches!(
            store.receive(&id, &mut &[0u8; 1_001][..], None, 1_000, false),
            Err(UploadError::TooLarge)
        ));
        assert_eq!(store.get(&id).unwrap(), b"one");
        let parts = std::fs::read_dir(dir.path().join(".incoming")).unwrap();
        assert_eq!(parts.count(), 0);
    }

    #[test]
    fn an_old_upload_with_no_bytes_goes_away_and_one_with_bytes_stays() {
        let (dir, store) = store();
        let empty = begin(&store, "u1");
        // Its client may have confirmed it on a server that leaves the record.
        let open = begin(&store, "u1");
        put(&store, &open, b"one").unwrap();
        let done = begin(&store, "u1");
        put(&store, &done, b"one").unwrap();
        store.confirm_upload(&done).unwrap();
        std::fs::write(dir.path().join(".incoming/left"), b"x").unwrap();

        store.sweep(Duration::from_secs(60), Duration::from_secs(60));
        assert!(store.owner_of(&empty).unwrap().is_some());
        put(&store, &open, b"two").unwrap();
        store.sweep(Duration::ZERO, Duration::ZERO);
        assert!(store.owner_of(&empty).unwrap().is_none());
        assert_eq!(store.get(&open).unwrap(), b"two");
        assert_eq!(store.owner_of(&open).unwrap().unwrap().user_id, "u1");
        assert_eq!(code(put(&store, &open, b"bad")), ALREADY_STORED);
        assert_eq!(store.confirm_upload(&open).unwrap().size, 3);
        assert_eq!(
            std::fs::read_dir(dir.path().join(".pending"))
                .unwrap()
                .flatten()
                .map(|user| std::fs::read_dir(user.path()).unwrap().count())
                .sum::<usize>(),
            0
        );
        assert!(!dir.path().join(".incoming/left").exists());
        assert_eq!(store.get(&done).unwrap(), b"one");
    }

    #[test]
    fn one_user_has_a_limited_number_of_open_uploads() {
        let (dir, store) = store();
        let first = begin(&store, "u1");
        let records = dir.path().join(".pending").join(user_dir_name("u1"));
        for i in 1..MAX_PENDING_PER_USER {
            std::fs::write(records.join(format!("file_{i}")), b"").unwrap();
        }
        let refused = store.begin_upload("file_x", &owner("u1"), 1).unwrap_err();
        assert_eq!(refused.code, TOO_MANY_UPLOADS);
        begin(&store, "u2");
        put(&store, &first, b"one").unwrap();
        store.confirm_upload(&first).unwrap();
        store.begin_upload("file_x", &owner("u1"), 1).unwrap();
    }

    #[test]
    fn uploads_leave_room_for_the_database() {
        let gib = 1024 * MIB;
        assert_eq!(default_reserve(gib), 256 * MIB);
        assert_eq!(default_reserve(5 * gib), 512 * MIB);
        assert_eq!(default_reserve(1_000 * gib), gib);
        let full = check_space(Some((300 * MIB, gib)), 50 * MIB).unwrap_err();
        assert_eq!(full.code, STORAGE_FULL);
        assert!(full.message.contains(MIN_FREE_ENV));
        assert!(check_space(Some((300 * MIB, gib)), 10 * MIB).is_ok());
        assert!(check_space(None, u64::MAX).is_ok());
        #[cfg(unix)]
        assert!(volume_space(Path::new("/")).is_some_and(|(free, total)| free < total));
    }

    #[test]
    fn a_users_quota_counts_stored_files_and_deletes_free_it() {
        let (_dir, store) = store();
        let old = begin(&store, "u1");
        put(&store, &old, &[0; 600]).unwrap();
        let check = |id: &str, user: &str, size| store.check_quota_of(1_000, user, id, size);
        assert!(check("new", "u1", 400).is_ok());
        assert_eq!(check("new", "u1", 401).unwrap_err().code, USER_STORAGE_FULL);
        assert!(check("new", "u2", 1_000).is_ok());
        // The same upload again replaces its bytes.
        assert!(check(&old, "u1", 900).is_ok());
        let more = begin(&store, "u1");
        put(&store, &more, &[0; 300]).unwrap();
        assert!(check("new", "u1", 101).is_err());
        store.delete(&old).unwrap();
        assert!(check("new", "u1", 700).is_ok());
        // Another server on the same directory deletes a file.
        assert!(check("new", "u1", 701).is_err());
        std::fs::remove_file(store.dir.join(&more)).unwrap();
        assert!(check("new", "u1", 1_000).is_ok());
    }
}
