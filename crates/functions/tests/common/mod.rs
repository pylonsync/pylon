//! Starts the real Bun runtime (`packages/functions`) on a throwaway app.
#![allow(dead_code)] // each test file uses a part of it

use std::path::{Path, PathBuf};

use pylon_functions::protocol::AuthInfo;
use pylon_functions::runner::FnRunner;
use pylon_http::{DataError, DataStore};

pub fn bun_available() -> bool {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn runtime_ts() -> PathBuf {
    without_verbatim_prefix(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/functions/src/runtime.ts")
            .canonicalize()
            .expect("packages/functions/src/runtime.ts"),
    )
}

/// `canonicalize` returns a `\\?\` verbatim path on Windows, which bun
/// cannot resolve as a module path. Drop the prefix; other platforms are
/// unchanged.
fn without_verbatim_prefix(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

/// A runner over an app whose `functions/` holds `files` (name, source).
pub fn start_runner(label: &str, files: &[(&str, &str)]) -> FnRunner {
    let dir = std::env::temp_dir().join(format!(
        "pylon-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("functions")).unwrap();
    for (name, source) in files {
        std::fs::write(dir.join("functions").join(name), source).unwrap();
    }
    let runner = FnRunner::new(16);
    let script = format!(
        "cd '{}' && exec bun '{}' functions",
        dir.display(),
        runtime_ts().display()
    );
    runner
        .start("sh", &["-c", &script])
        .expect("bun runtime starts");
    runner
}

pub fn user() -> AuthInfo {
    AuthInfo {
        user_id: Some("u1".into()),
        is_admin: false,
        tenant_id: None,
        roles: vec![],
        is_guest: false,
        elevated: false,
    }
}

/// The functions under test never touch `ctx.db`.
pub struct NullStore;

impl DataStore for NullStore {
    fn manifest(&self) -> &pylon_kernel::AppManifest {
        static M: std::sync::OnceLock<pylon_kernel::AppManifest> = std::sync::OnceLock::new();
        M.get_or_init(pylon_kernel::AppManifest::default)
    }
    fn insert(&self, _: &str, _: &serde_json::Value) -> Result<String, DataError> {
        unreachable!()
    }
    fn get_by_id(&self, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
        Ok(None)
    }
    fn list(&self, _: &str) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn list_after(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn update(&self, _: &str, _: &str, _: &serde_json::Value) -> Result<bool, DataError> {
        unreachable!()
    }
    fn delete(&self, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn lookup(&self, _: &str, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
        Ok(None)
    }
    fn link(&self, _: &str, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn unlink(&self, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn query_filtered(
        &self,
        _: &str,
        _: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn query_graph(&self, _: &serde_json::Value) -> Result<serde_json::Value, DataError> {
        Ok(serde_json::json!({}))
    }
    fn transact(
        &self,
        _: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
        unreachable!()
    }
}
