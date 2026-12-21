//! Test support: a scratch directory under the system temp directory that is removed when the guard drops, also
//! when the test panics (unwinding runs Drop). Shared by the unit tests and the integration tests.

use std::ops::Deref;
use std::path::{Path, PathBuf};

pub struct TmpDir {
    path: PathBuf,
}

fn fresh(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("skim-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

impl TmpDir {
    /// A fresh empty `<temp>/skim-<label>-<pid>`; `label` must be unique per test within one process.
    pub fn new(label: &str) -> TmpDir {
        TmpDir { path: fresh(label) }
    }

    /// Like `new`, with the symlinks of the path resolved (the temp directory is one on macOS).
    pub fn canonical(label: &str) -> TmpDir {
        TmpDir {
            path: std::fs::canonicalize(fresh(label)).unwrap(),
        }
    }

    /// The path as a string.
    pub fn str(&self) -> &str {
        self.path.to_str().unwrap()
    }
}

impl Deref for TmpDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TmpDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
