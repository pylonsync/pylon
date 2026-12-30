//! Restrict a file on disk to its owner.
//!
//! Several files Pylon writes are secrets: the OIDC provider's RSA signing
//! key, the CLI's cloud credentials, the signed-file-URL MAC secret. On unix
//! these are chmod 0600. This module is the same guarantee expressed once,
//! so the Windows build does not quietly ship the weaker default.
//!
//! On Windows the equivalent of 0600 is a DACL holding a single access-allowed
//! entry for the current user, with inheritance from the parent directory
//! switched off. Inheritance is the part that matters: a file created under a
//! directory whose ACL grants `Users` read access — anything under `C:\` that
//! is not inside a user profile, and any mapped share — inherits that grant,
//! so writing the key and stopping there leaves it readable by every account
//! on the machine.

//!
//! A new secret goes through [`load_or_create`] or [`replace`]: the file has
//! its final permissions before the first byte is in it, and appears under its
//! name complete. [`restrict_to_owner`] is for a file that already exists.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A secret read from a file.
#[derive(Debug)]
pub struct StoredSecret {
    pub secret: Vec<u8>,
    /// Why other users of the machine may still be able to read the file. Its
    /// permissions cannot change on a read-only mount or when somebody else
    /// owns it. The caller logs this.
    pub not_private: Option<io::Error>,
}

impl StoredSecret {
    fn private(secret: Vec<u8>) -> Self {
        Self {
            secret,
            not_private: None,
        }
    }
}

/// Read the secret at `path`, or store the one `make` returns. The parent
/// directory is created. When another process creates the file at the same
/// time, one secret wins and both processes use it. A file that exists and
/// that others can open is restricted to its owner when that is possible.
pub fn load_or_create(
    path: &Path,
    make: impl FnOnce() -> io::Result<Vec<u8>>,
) -> io::Result<StoredSecret> {
    match fs::read(path) {
        Ok(secret) => {
            let not_private = if is_private(path) {
                None
            } else {
                restrict_to_owner(path).err()
            };
            return Ok(StoredSecret {
                secret,
                not_private,
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let secret = make()?;
    let tmp = write_temporary(path, &secret)?;
    // A link, not a rename: it never replaces a file that exists.
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(StoredSecret::private(secret)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            fs::read(path).map(StoredSecret::private)
        }
        // A file system without hard links.
        Err(_) => match write_private(path, &secret) {
            Ok(()) => Ok(StoredSecret::private(secret)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                fs::read(path).map(StoredSecret::private)
            }
            Err(e) => Err(e),
        },
    }
}

/// Whether the permissions already keep everybody but the owner out. Always
/// false where there is no mode to read.
fn is_private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Store `secret` at `path`, in place of what is there.
pub fn replace(path: &Path, secret: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = write_temporary(path, secret)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// A complete private file next to `path`, with a name of its own.
fn write_temporary(path: &Path, secret: &[u8]) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    name.push(format!(
        ".{}-{nanos}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(name);
    write_private(&tmp, secret)?;
    Ok(tmp)
}

/// Create `path`, which must not exist, readable by the owner only from the
/// start. Nothing stays behind after an error.
fn write_private(path: &Path, secret: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Nobody else can open the file until the handle closes.
        options.share_mode(0);
    }
    let file = options.open(path)?;
    let written = fill(file, path, secret);
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

fn fill(mut file: File, path: &Path, secret: &[u8]) -> io::Result<()> {
    restrict_to_owner(path)?;
    file.write_all(secret)?;
    file.sync_all()
}

/// Restrict `path` so only the current user can read or write it.
///
/// Returns an error if the permissions could not be applied. Callers holding
/// a secret should treat that as fatal rather than proceeding with a file
/// that may be world-readable.
pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    {
        windows_impl::restrict_to_owner(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "restricting a file to its owner is not implemented on this platform",
        ))
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE,
        SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Owner of a `LocalAlloc`'d pointer, so every early return frees it.
    struct LocalPtr(*mut core::ffi::c_void);

    impl Drop for LocalPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from an API documented to return
                // memory the caller frees with LocalFree, and is freed once.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// Owner of a process token handle.
    struct TokenHandle(HANDLE);

    impl Drop for TokenHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle came from OpenProcessToken and is closed once.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
        // The current user's SID, read out of this process's access token.
        // `TOKEN_USER` is a header pointing into the same allocation, so the
        // buffer has to outlive every use of the SID.
        let token = open_process_token()?;
        let user_buf = token_user(&token)?;
        // SAFETY: `token_user` returned a buffer sized by the API itself and
        // laid out as a TOKEN_USER, and `user_buf` keeps it alive here.
        let sid = unsafe { (*(user_buf.as_ptr() as *const TOKEN_USER)).User.Sid };

        // One access-allowed entry: this user, read + write + delete, not
        // inherited by anything and not inheriting anything.
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
            grfAccessMode: SET_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid as *mut u16,
            },
        };

        let mut acl: *mut ACL = ptr::null_mut();
        // SAFETY: one well-formed EXPLICIT_ACCESS_W in, an out-pointer the
        // API allocates. A non-zero return means nothing was allocated.
        let status = unsafe { SetEntriesInAclW(1, &access, ptr::null(), &mut acl) };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _acl_guard = LocalPtr(acl as *mut core::ffi::c_void);

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);

        // PROTECTED_DACL_SECURITY_INFORMATION is what drops the inherited
        // entries. Without it the new entry is merely added alongside
        // whatever the parent directory grants.
        //
        // SAFETY: a null-terminated path, an ACL from SetEntriesInAclW, and
        // null for the owner/group/SACL fields the flags do not select.
        let status = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl,
                ptr::null(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    fn open_process_token() -> io::Result<TokenHandle> {
        let mut handle: HANDLE = ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle needing no close;
        // `handle` is an out-parameter the call fills on success.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(TokenHandle(handle))
    }

    /// Read `TokenUser` into a caller-owned buffer. The first call is expected
    /// to fail with the required size; that is the documented protocol, not an
    /// error path.
    fn token_user(token: &TokenHandle) -> io::Result<Vec<u8>> {
        let mut needed: u32 = 0;
        // SAFETY: a null buffer with zero length asks only for the size.
        unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: the buffer is exactly the size the call just asked for.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pylon-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_secret_is_created_once_and_private() {
        let dir = scratch("create");
        let path = dir.join("nested").join("key");
        let secrets: Vec<StoredSecret> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..8u8)
                .map(|i| {
                    let path = &path;
                    scope.spawn(move || load_or_create(path, || Ok(vec![i; 32])).unwrap())
                })
                .collect();
            running.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let stored = fs::read(&path).unwrap();
        assert!(
            secrets.iter().all(|s| s.secret == stored),
            "one secret for all"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            // A file from before gets its permissions on the next read.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            load_or_create(&path, || unreachable!()).unwrap();
            assert_eq!(mode(&path), 0o600);
            // One that is private already keeps the mode it has.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
            load_or_create(&path, || unreachable!()).unwrap();
            assert_eq!(mode(&path), 0o400);
        }
        replace(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let left = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "no temporary file stays");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(dir.join("nested")).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    /// A mounted secret belongs to another user or is on a read-only mount.
    #[test]
    #[cfg(unix)]
    fn a_secret_whose_permissions_cannot_change_still_loads() {
        use std::os::unix::fs::MetadataExt;
        let dir = scratch("mounted");
        let me = fs::metadata(&dir).unwrap().uid();
        fs::remove_dir(&dir).unwrap();
        // Readable by everyone and owned by root, who could change it.
        let path = Path::new("/etc/hosts");
        if fs::metadata(path).unwrap().uid() == me {
            return;
        }
        let stored = load_or_create(path, || unreachable!()).unwrap();
        assert_eq!(stored.secret, fs::read(path).unwrap());
        assert!(stored.not_private.is_some());
    }

    #[test]
    fn a_secret_that_cannot_be_stored_is_an_error() {
        let dir = scratch("refused");
        let file = dir.join("file");
        fs::write(&file, b"x").unwrap();
        assert!(load_or_create(&file.join("key"), || Ok(vec![1])).is_err());
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    /// The file stays readable by the process that locked it down. A DACL
    /// that names the wrong trustee would still "succeed" at the API level
    /// and only show up as an unreadable secret later.
    #[test]
    fn owner_can_still_read_the_file() {
        let dir = std::env::temp_dir().join(format!("pylon-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret");
        std::fs::write(&path, b"shh").unwrap();

        restrict_to_owner(&path).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"shh");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn unix_mode_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pylon-secret-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret");
        std::fs::write(&path, b"shh").unwrap();

        restrict_to_owner(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600, got 0o{mode:o}");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
