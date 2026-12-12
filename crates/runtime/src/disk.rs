//! Free space on the filesystem that holds the SQLite database.
//!
//! When that filesystem is full, every write fails with "database or disk
//! is full". The change-log persister checks it after each prune and logs
//! a warning above [`WARN_RATIO`] and an error above [`ERROR_RATIO`].
//! `/metrics` reports the same reading.
//!
//! Unix reads `statvfs`. Other platforms return `None`, and Postgres or
//! in-memory runtimes have no local file to check.

use std::path::{Path, PathBuf};

use crate::change_log_persister::PruneOutcome;

/// Used share of the filesystem above which the check logs a warning.
pub const WARN_RATIO: f64 = 0.80;
/// Used share of the filesystem above which the check logs an error.
pub const ERROR_RATIO: f64 = 0.90;

/// One reading of the filesystem that holds `path`, in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskUsage {
    /// The database file the reading is for.
    pub path: PathBuf,
    /// Size of the filesystem.
    pub total_bytes: u64,
    /// Space in use.
    pub used_bytes: u64,
    /// Space a non-root process can still write.
    pub available_bytes: u64,
}

/// How full the filesystem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskLevel {
    Ok,
    Warn,
    Error,
}

impl DiskUsage {
    /// Used share of the space a non-root process can see, as `df`
    /// computes it: `used / (used + available)`. The blocks reserved for
    /// root are not counted, so a full disk reads 1.0.
    pub fn used_ratio(&self) -> f64 {
        let visible = self.used_bytes.saturating_add(self.available_bytes);
        if visible == 0 {
            return 0.0;
        }
        self.used_bytes as f64 / visible as f64
    }

    pub fn level(&self) -> DiskLevel {
        let ratio = self.used_ratio();
        if ratio > ERROR_RATIO {
            DiskLevel::Error
        } else if ratio > WARN_RATIO {
            DiskLevel::Warn
        } else {
            DiskLevel::Ok
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "path": self.path.display().to_string(),
            "total_bytes": self.total_bytes,
            "used_bytes": self.used_bytes,
            "available_bytes": self.available_bytes,
            "used_percent": (self.used_ratio() * 1000.0).round() / 10.0,
        })
    }

    pub fn prometheus(&self) -> String {
        format!(
            "# HELP pylon_disk_total_bytes Size of the filesystem that holds the database.\n\
             # TYPE pylon_disk_total_bytes gauge\n\
             pylon_disk_total_bytes {}\n\
             # HELP pylon_disk_used_bytes Used space on the filesystem that holds the database.\n\
             # TYPE pylon_disk_used_bytes gauge\n\
             pylon_disk_used_bytes {}\n\
             # HELP pylon_disk_available_bytes Space the pylon process can still write on the filesystem that holds the database.\n\
             # TYPE pylon_disk_available_bytes gauge\n\
             pylon_disk_available_bytes {}\n",
            self.total_bytes, self.used_bytes, self.available_bytes,
        )
    }
}

/// Read the filesystem that holds `path`. `None` on a platform without
/// `statvfs` or when the call fails.
pub fn usage(path: &Path) -> Option<DiskUsage> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` writes into the zeroed struct and reads the
        // NUL-terminated path, which outlives the call.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return None;
        }
        // Field widths differ by platform (u32 block counts on macOS,
        // u64 on Linux), so a `u64::from` is a no-op on some targets.
        #[allow(clippy::useless_conversion)]
        let fragment = u64::from(stat.f_frsize);
        #[allow(clippy::useless_conversion)]
        let blocks = u64::from(stat.f_blocks);
        #[allow(clippy::useless_conversion)]
        let free = u64::from(stat.f_bfree);
        #[allow(clippy::useless_conversion)]
        let available = u64::from(stat.f_bavail);
        Some(DiskUsage {
            path: path.to_path_buf(),
            total_bytes: blocks.saturating_mul(fragment),
            used_bytes: blocks.saturating_sub(free).saturating_mul(fragment),
            available_bytes: available.saturating_mul(fragment),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Log `usage` when the filesystem is above [`WARN_RATIO`]. `change_log`
/// is the last prune's result; `db_pages` is `(file_bytes, free_bytes)`
/// of the database file (see `Runtime::sqlite_page_usage`). Returns the
/// level it logged at.
pub fn log_if_full(
    usage: &DiskUsage,
    change_log: Option<&PruneOutcome>,
    db_pages: Option<(u64, u64)>,
) -> DiskLevel {
    let level = usage.level();
    if level == DiskLevel::Ok {
        return level;
    }
    let path = usage.path.display().to_string();
    let used_percent = (usage.used_ratio() * 1000.0).round() / 10.0;
    let change_log_events = change_log.map(|c| c.kept_events);
    let change_log_bytes = change_log.map(|c| c.kept_bytes);
    let db_file_bytes = db_pages.map(|(file, _)| file);
    let db_free_bytes = db_pages.map(|(_, free)| free);
    macro_rules! emit {
        ($log:ident, $msg:literal) => {
            tracing::$log!(
                path = %path,
                used_percent,
                used_bytes = usage.used_bytes,
                total_bytes = usage.total_bytes,
                available_bytes = usage.available_bytes,
                change_log_events,
                change_log_bytes,
                db_file_bytes,
                db_free_bytes,
                $msg
            )
        };
    }
    match level {
        DiskLevel::Error => emit!(
            error,
            "[disk] the database filesystem is more than 90% full; writes fail when it is full"
        ),
        DiskLevel::Warn => emit!(warn, "[disk] the database filesystem is more than 80% full"),
        DiskLevel::Ok => {}
    }
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(used: u64, available: u64) -> DiskUsage {
        DiskUsage {
            path: PathBuf::from("/data/pylon.db"),
            total_bytes: used + available,
            used_bytes: used,
            available_bytes: available,
        }
    }

    #[test]
    fn level_follows_the_thresholds() {
        assert_eq!(reading(50, 50).level(), DiskLevel::Ok);
        assert_eq!(reading(80, 20).level(), DiskLevel::Ok);
        assert_eq!(reading(81, 19).level(), DiskLevel::Warn);
        assert_eq!(reading(90, 10).level(), DiskLevel::Warn);
        assert_eq!(reading(91, 9).level(), DiskLevel::Error);
        assert_eq!(reading(100, 0).level(), DiskLevel::Error);
        assert_eq!(reading(0, 0).level(), DiskLevel::Ok);
    }

    #[test]
    fn log_if_full_reports_the_level() {
        let log = PruneOutcome {
            deleted: 0,
            kept_events: 10,
            kept_bytes: 1_000,
        };
        assert_eq!(
            log_if_full(&reading(10, 90), Some(&log), None),
            DiskLevel::Ok
        );
        assert_eq!(
            log_if_full(&reading(85, 15), Some(&log), Some((4096, 0))),
            DiskLevel::Warn
        );
        assert_eq!(log_if_full(&reading(95, 5), None, None), DiskLevel::Error);
    }

    #[test]
    fn json_and_prometheus_carry_the_reading() {
        let r = reading(75, 25);
        let json = r.to_json();
        assert_eq!(json["used_bytes"], 75);
        assert_eq!(json["available_bytes"], 25);
        assert_eq!(json["total_bytes"], 100);
        assert_eq!(json["used_percent"], 75.0);
        assert_eq!(json["path"], "/data/pylon.db");
        let text = r.prometheus();
        assert!(text.contains("pylon_disk_used_bytes 75\n"));
        assert!(text.contains("pylon_disk_available_bytes 25\n"));
    }

    #[cfg(unix)]
    #[test]
    fn usage_reads_the_filesystem_of_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app.db");
        std::fs::write(&file, b"x").unwrap();
        let u = usage(&file).expect("statvfs on a temp file");
        assert!(u.total_bytes > 0);
        assert!(u.used_bytes <= u.total_bytes);
        assert!(u.available_bytes <= u.total_bytes);
        assert_eq!(u.path, file);
        assert!(usage(&dir.path().join("missing").join("app.db")).is_none());
    }
}
