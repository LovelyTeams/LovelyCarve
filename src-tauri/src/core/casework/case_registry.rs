//! Local registry of recent cases.
//!
//! Register cases on creation or open so the case list can enumerate them. The registry is
//! `case_index.json` in the application data directory, outside all cases. It records the
//! directory, number, name, and last opened time.
//!
//! Every LovelyCarve process of the user changes this file. A change holds the lock file from
//! reading the list until the new one is in place, so no process drops what another one wrote.
//! Readers take no lock: the file is replaced in one step.

use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::core::common::error::{code_of, ErrorCode, Failure};

/// Registry file name in the application data directory.
pub const REGISTRY_FILE: &str = "case_index.json";

/// Empty file beside the registry, locked while a process changes the list.
const LOCK_FILE: &str = "case_index.lock";

/// One registered case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryCase {
    /// Case directory.
    pub dir: String,
    /// Case number from the ledger profile.
    pub case_number: String,
    /// Case name from the ledger profile.
    pub name: String,
    /// First registration time.
    pub created_at: String,
    /// Most recent open time. Sort the list newest first by this value.
    pub opened_at: String,
}

pub fn registry_path(app_data: &Path) -> PathBuf {
    app_data.join(REGISTRY_FILE)
}

#[derive(Debug, Serialize, Deserialize)]
struct RegistryFile {
    schema_version: u32,
    cases: Vec<RegistryCase>,
}

const REGISTRY_SCHEMA: u32 = 1;

impl Default for RegistryFile {
    fn default() -> Self {
        Self {
            schema_version: REGISTRY_SCHEMA,
            cases: Vec::new(),
        }
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The stored list, empty before the first case. A list that cannot be read is an error: taken for
/// an empty one, it would be lost with the next change.
fn load(app_data: &Path) -> anyhow::Result<RegistryFile> {
    let path = registry_path(app_data);
    let bytes = match std::fs::read(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(RegistryFile::default()),
        read => read.with_context(|| format!("read case list {}", path.display()))?,
    };
    serde_json::from_slice(&bytes)
        .with_context(|| Failure::corrupt(format!("case list {} is damaged", path.display())))
}

/// Replaces the registry in one step. The new file is on disk before it takes the place of the old
/// one, so a power failure leaves one of the two.
fn store(app_data: &Path, registry: &RegistryFile) -> anyhow::Result<()> {
    let new_path = app_data.join(format!("{REGISTRY_FILE}.new"));
    let mut file = File::create(&new_path)?;
    file.write_all(&serde_json::to_vec_pretty(registry)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new_path, registry_path(app_data))?;
    Ok(())
}

/// Changes the list, waiting for another process that is changing it. A damaged list is kept
/// beside the new one.
fn update(app_data: &Path, change: impl FnOnce(&mut Vec<RegistryCase>)) -> anyhow::Result<()> {
    std::fs::create_dir_all(app_data)
        .with_context(|| format!("create data directory {}", app_data.display()))?;
    let lock_path = app_data.join(LOCK_FILE);
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open case list lock {}", lock_path.display()))?;
    // Closing the file releases the lock.
    lock.lock()
        .with_context(|| format!("lock case list {}", lock_path.display()))?;

    let mut registry = match load(app_data) {
        Err(error) if code_of(&error) == Some(ErrorCode::CorruptData) => {
            let kept = app_data.join(format!(
                "case_index.damaged-{}.json",
                chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
            ));
            std::fs::rename(registry_path(app_data), &kept)
                .with_context(|| format!("keep damaged case list as {}", kept.display()))?;
            tracing::error!("{error:#}; kept as {}", kept.display());
            RegistryFile::default()
        }
        loaded => loaded?,
    };
    change(&mut registry.cases);
    store(app_data, &registry)
        .with_context(|| format!("write case list {}", registry_path(app_data).display()))
}

/// List registered cases with the most recently opened first.
pub fn list(app_data: &Path) -> anyhow::Result<Vec<RegistryCase>> {
    let mut cases = load(app_data)?.cases;
    cases.sort_by(|a, b| b.opened_at.cmp(&a.opened_at));
    Ok(cases)
}

/// Register or refresh a case directory. Read the current number and name from the ledger and
/// update the open time.
pub fn record(app_data: &Path, dir: &str, case_number: &str, name: &str) -> anyhow::Result<()> {
    update(app_data, |cases| {
        let now = now_rfc3339();
        match cases.iter_mut().find(|entry| entry.dir == dir) {
            Some(entry) => {
                entry.case_number = case_number.to_string();
                entry.name = name.to_string();
                entry.opened_at = now;
            }
            None => cases.push(RegistryCase {
                dir: dir.to_string(),
                case_number: case_number.to_string(),
                name: name.to_string(),
                created_at: now.clone(),
                opened_at: now,
            }),
        }
    })
}

/// Remove a case directory from the registry as part of deleting the case.
pub fn remove(app_data: &Path, dir: &str) -> anyhow::Result<()> {
    update(app_data, |cases| cases.retain(|entry| entry.dir != dir))
}

/// Update the registry when a case is renamed.
pub fn rename(app_data: &Path, dir: &str, name: &str) -> anyhow::Result<()> {
    update(app_data, |cases| {
        if let Some(entry) = cases.iter_mut().find(|entry| entry.dir == dir) {
            entry.name = name.to_string();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_lists_renames_and_removes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app_data = dir.path();

        record(app_data, "/c/a", "AW-1", "案件一").expect("record");
        record(app_data, "/c/b", "AW-2", "案件二").expect("record");
        record(app_data, "/c/a", "AW-1", "案件一改").expect("refresh");

        let cases = list(app_data).expect("list");
        assert_eq!(cases.len(), 2);
        // Most recently opened/refreshed first.
        assert_eq!(cases[0].dir, "/c/a");
        assert_eq!(cases[0].name, "案件一改");
        assert_eq!(cases[1].case_number, "AW-2");

        rename(app_data, "/c/b", "案件二改").expect("rename");
        assert_eq!(list(app_data).expect("list")[1].name, "案件二改");

        remove(app_data, "/c/b").expect("remove");
        let cases = list(app_data).expect("list");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].dir, "/c/a");
        // Removing an unknown dir is a no-op.
        remove(app_data, "/c/missing").expect("remove unknown");
        assert_eq!(list(app_data).expect("list").len(), 1);
    }

    #[test]
    fn concurrent_changes_are_all_kept() {
        let directory = tempfile::tempdir().expect("tempdir");
        let app_data = directory.path();
        std::thread::scope(|scope| {
            for writer in 0..8 {
                scope.spawn(move || {
                    for case in 0..8 {
                        record(app_data, &format!("/c/{writer}-{case}"), "", "").expect("record");
                        // Others replace the list while this thread reads it.
                        list(app_data).expect("list");
                    }
                });
            }
        });
        assert_eq!(list(app_data).expect("list").len(), 64);
    }

    #[test]
    fn a_damaged_list_is_reported_and_kept_beside_the_new_one() {
        let directory = tempfile::tempdir().expect("tempdir");
        let app_data = directory.path();
        let damaged = br#"{"schema_version":1,"cases":[{"dir":"/c/a""#;
        std::fs::write(registry_path(app_data), damaged).expect("damaged list");

        let error = list(app_data).expect_err("damaged");
        assert_eq!(code_of(&error), Some(ErrorCode::CorruptData));

        record(app_data, "/c/b", "AW-2", "案件二").expect("record");
        assert_eq!(list(app_data).expect("list").len(), 1);
        let kept: Vec<Vec<u8>> = std::fs::read_dir(app_data)
            .expect("data directory")
            .map(|entry| entry.expect("entry"))
            .filter(|entry| entry.file_name().to_string_lossy().contains(".damaged-"))
            .map(|entry| std::fs::read(entry.path()).expect("kept list"))
            .collect();
        assert_eq!(kept, [damaged.to_vec()]);
    }

    #[test]
    fn a_list_that_cannot_be_read_is_left_as_it_is() {
        let directory = tempfile::tempdir().expect("tempdir");
        let app_data = directory.path();
        // Reading a directory fails on every platform.
        std::fs::create_dir(registry_path(app_data)).expect("unreadable list");

        assert!(list(app_data).is_err());
        assert!(record(app_data, "/c/a", "AW-1", "案件一").is_err());
        assert!(registry_path(app_data).is_dir());
    }
}
