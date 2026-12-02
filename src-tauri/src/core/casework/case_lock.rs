//! Process lock allowing one LovelyCarve process to open a case at a time.
//!
//! Take an exclusive OS file lock on `case.lock` through `File::try_lock`. This uses LockFileEx on
//! Windows and flock elsewhere. Hold the handle while the case is open. The OS releases it on close
//! or crash without manual cleanup. The lock is per handle, so a second open in the same process is
//! also refused.
//!
//! The user's logical case lock is stored separately in the ledger's case profile.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::core::casework::case_paths;

/// Held case process lock, released on `Drop`.
pub struct CaseLock {
    file: File,
    path: PathBuf,
}

impl CaseLock {
    /// Lock the case directory. Fail immediately if another process or another open in this process
    /// already holds it.
    pub fn acquire(case_dir: &Path) -> anyhow::Result<Self> {
        let path = case_paths::lock_path(case_dir);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open case lock {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file, path }),
            Err(TryLockError::WouldBlock) => anyhow::bail!(
                "case {} is already open in another LovelyCarve window or process",
                case_dir.display()
            ),
            Err(TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("lock case {}", path.display()))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CaseLock {
    fn drop(&mut self) {
        // Closing the handle releases the lock. Explicit unlocking shortens the release window.
        if let Err(error) = self.file.unlock() {
            tracing::debug!("case lock: unlock {} failed: {error}", self.path.display());
        }
    }
}

impl std::fmt::Debug for CaseLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CaseLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_is_refused_until_release() {
        let directory = tempfile::tempdir().expect("tempdir");
        let first = CaseLock::acquire(directory.path()).expect("first lock");
        let error = CaseLock::acquire(directory.path()).expect_err("held");
        assert!(format!("{error:#}").contains("already open"));
        drop(first);
        let second = CaseLock::acquire(directory.path()).expect("relock after release");
        assert!(second.path().ends_with(case_paths::LOCK_FILE));
    }
}
