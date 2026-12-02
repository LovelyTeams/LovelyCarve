//! Local registry of recent cases.
//!
//! Register cases on creation or open so the case list can enumerate them. The registry is
//! `case_index.json` in the application data directory, outside all cases. It records the
//! directory, number, name, and last opened time. Write to a temporary file and rename atomically.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Registry file name in the application data directory.
pub const REGISTRY_FILE: &str = "case_index.json";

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

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    schema_version: u32,
    cases: Vec<RegistryCase>,
}

const REGISTRY_SCHEMA: u32 = 1;

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn load(app_data: &Path) -> RegistryFile {
    match std::fs::read(registry_path(app_data)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            tracing::warn!("case registry: unreadable, starting fresh: {err}");
            RegistryFile::default()
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => RegistryFile {
            schema_version: REGISTRY_SCHEMA,
            cases: Vec::new(),
        },
        Err(err) => {
            tracing::warn!("case registry: read failed, starting fresh: {err}");
            RegistryFile::default()
        }
    }
}

fn store(app_data: &Path, registry: &RegistryFile) -> anyhow::Result<()> {
    std::fs::create_dir_all(app_data)?;
    let path = registry_path(app_data);
    let new_path = app_data.join(format!("{REGISTRY_FILE}.new"));
    let json = serde_json::to_string_pretty(registry)?;
    std::fs::write(&new_path, json.as_bytes())?;
    std::fs::rename(&new_path, &path)?;
    Ok(())
}

/// List registered cases with the most recently opened first.
pub fn list(app_data: &Path) -> Vec<RegistryCase> {
    let mut cases = load(app_data).cases;
    cases.sort_by(|a, b| b.opened_at.cmp(&a.opened_at));
    cases
}

/// Register or refresh a case directory. Read the current number and name from the ledger and
/// update the open time.
pub fn record(app_data: &Path, dir: &str, case_number: &str, name: &str) {
    let mut registry = load(app_data);
    let now = now_rfc3339();
    match registry.cases.iter_mut().find(|entry| entry.dir == dir) {
        Some(entry) => {
            entry.case_number = case_number.to_string();
            entry.name = name.to_string();
            entry.opened_at = now;
        }
        None => registry.cases.push(RegistryCase {
            dir: dir.to_string(),
            case_number: case_number.to_string(),
            name: name.to_string(),
            created_at: now.clone(),
            opened_at: now,
        }),
    }
    if let Err(err) = store(app_data, &registry) {
        tracing::warn!("case registry: record {} failed: {err}", dir);
    }
}

/// Remove a case directory from the registry as part of deleting the case.
pub fn remove(app_data: &Path, dir: &str) {
    let mut registry = load(app_data);
    let before = registry.cases.len();
    registry.cases.retain(|entry| entry.dir != dir);
    if registry.cases.len() == before {
        return;
    }
    if let Err(err) = store(app_data, &registry) {
        tracing::warn!("case registry: remove {} failed: {err}", dir);
    }
}

/// Update the registry when a case is renamed.
pub fn rename(app_data: &Path, dir: &str, name: &str) {
    let mut registry = load(app_data);
    if let Some(entry) = registry.cases.iter_mut().find(|entry| entry.dir == dir) {
        entry.name = name.to_string();
        if let Err(err) = store(app_data, &registry) {
            tracing::warn!("case registry: rename {} failed: {err}", dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_lists_renames_and_removes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app_data = dir.path();

        record(app_data, "/c/a", "AW-1", "案件一");
        record(app_data, "/c/b", "AW-2", "案件二");
        record(app_data, "/c/a", "AW-1", "案件一改");

        let cases = list(app_data);
        assert_eq!(cases.len(), 2);
        // Most recently opened/refreshed first.
        assert_eq!(cases[0].dir, "/c/a");
        assert_eq!(cases[0].name, "案件一改");
        assert_eq!(cases[1].case_number, "AW-2");

        rename(app_data, "/c/b", "案件二改");
        assert_eq!(list(app_data)[1].name, "案件二改");

        remove(app_data, "/c/b");
        let cases = list(app_data);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].dir, "/c/a");
        // Removing an unknown dir is a no-op.
        remove(app_data, "/c/missing");
        assert_eq!(list(app_data).len(), 1);
    }
}
