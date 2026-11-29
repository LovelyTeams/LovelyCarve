//! Discovered packages. Every analyzer run gets a worker of its own
//! ([`super::TaskWorker`]); there is no long-lived plugin instance. Packages
//! are trusted on discovery. The package list can be re-read at runtime
//! (after installing or removing a package); running workers keep the
//! definition they started with.

#[cfg(test)]
use std::collections::HashMap;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::RwLock;
use serde::Serialize;

use super::{package::is_package_directory, PluginDefinition, PluginError, PluginLogStore, Result};

/// A package that could not be loaded, shown so the user can fix it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedPackage {
    pub directory: String,
    pub error: String,
}

pub struct PluginManager {
    roots: Vec<PathBuf>,
    install_root: Option<PathBuf>,
    definitions: RwLock<Arc<Vec<PluginDefinition>>>,
    rejected: RwLock<Vec<RejectedPackage>>,
    log_store: RwLock<Option<Arc<PluginLogStore>>>,
    /// Entry points served in this process instead of `lc-plugin-host`.
    #[cfg(test)]
    loopback: RwLock<HashMap<String, lovelycarve_plugin::abi::EntryFn>>,
}

impl PluginManager {
    /// Discovers the packages under `roots`: each root is a package
    /// directory itself or holds package directories. On duplicate ids the
    /// first root wins. `install_root` (also scanned) is where installed
    /// packages go; only those can be uninstalled.
    pub fn discover(roots: &[PathBuf], install_root: Option<PathBuf>) -> Result<Self> {
        if let Some(install_root) = &install_root {
            super::package_install::sweep_abandoned(install_root, std::time::SystemTime::now());
        }
        let mut all_roots: Vec<PathBuf> = install_root.iter().cloned().collect();
        for root in roots {
            if !all_roots.contains(root) {
                all_roots.push(root.clone());
            }
        }
        let manager = Self {
            roots: all_roots,
            install_root,
            definitions: RwLock::default(),
            rejected: RwLock::default(),
            log_store: RwLock::new(None),
            #[cfg(test)]
            loopback: RwLock::default(),
        };
        manager.rediscover();
        Ok(manager)
    }

    /// Serves `plugin_id`'s workers from `entry` over in-memory LPP pipes
    /// (tests): the same frames, client and host services as a process.
    #[cfg(test)]
    pub(crate) fn serve_in_process(
        &self,
        plugin_id: &str,
        entry: lovelycarve_plugin::abi::EntryFn,
    ) {
        self.loopback.write().insert(plugin_id.to_owned(), entry);
    }

    #[cfg(test)]
    pub(super) fn loopback_entry(
        &self,
        plugin_id: &str,
    ) -> Option<lovelycarve_plugin::abi::EntryFn> {
        self.loopback.read().get(plugin_id).copied()
    }

    /// Re-reads every package root. Workers already running keep going.
    pub fn rediscover(&self) {
        let mut definitions = Vec::new();
        let mut rejected = Vec::new();
        let mut plugin_ids = HashSet::new();
        for root in &self.roots {
            let directories = match package_directories(root) {
                Ok(directories) => directories,
                Err(error) => {
                    tracing::warn!(root = %root.display(), "plugin root cannot be inspected: {error}");
                    continue;
                }
            };
            for directory in directories {
                let removable = self
                    .install_root
                    .as_ref()
                    .is_some_and(|install_root| directory.starts_with(install_root));
                match PluginDefinition::load(&directory, removable) {
                    Ok(definition) => {
                        if plugin_ids.insert(definition.manifest.id.clone()) {
                            definitions.push(definition);
                        } else {
                            tracing::warn!(plugin_id = %definition.manifest.id, directory = %directory.display(), "duplicate plugin ignored");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(directory = %directory.display(), "plugin ignored: {error}");
                        rejected.push(RejectedPackage {
                            directory: directory.to_string_lossy().into_owned(),
                            error: error.to_string(),
                        });
                    }
                }
            }
        }
        definitions.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        *self.definitions.write() = Arc::new(definitions);
        *self.rejected.write() = rejected;
    }

    /// The packages as last discovered.
    pub fn definitions(&self) -> Arc<Vec<PluginDefinition>> {
        Arc::clone(&self.definitions.read())
    }

    /// Packages that failed to load.
    pub fn rejected(&self) -> Vec<RejectedPackage> {
        self.rejected.read().clone()
    }

    pub fn definition(&self, plugin_id: &str) -> Result<PluginDefinition> {
        self.definitions
            .read()
            .iter()
            .find(|definition| definition.manifest.id == plugin_id)
            .cloned()
            .ok_or_else(|| PluginError::Manifest(format!("plugin {plugin_id} is not installed")))
    }

    pub fn install_root(&self) -> Option<&Path> {
        self.install_root.as_deref()
    }

    /// Appends every plugin's log lines to its own file under the store's
    /// root. Without a store, plugin logs only reach `tracing`.
    pub fn set_log_store(&self, store: Arc<PluginLogStore>) {
        *self.log_store.write() = Some(store);
    }

    pub(super) fn log_store(&self) -> Option<Arc<PluginLogStore>> {
        self.log_store.read().clone()
    }

    /// Flushes the plugin logs (task workers end with their tasks).
    pub async fn shutdown(&self) {
        let store = self.log_store.write().take();
        if let Some(store) = store {
            if let Err(error) = tokio::task::spawn_blocking(move || store.shutdown()).await {
                tracing::warn!("plugin log shutdown failed: {error}");
            }
        }
    }
}

/// Package directories under `root`: `root` itself when it holds a
/// package, else its immediate subdirectories that do. Packages built
/// before SDK 0.4 count too, so they are reported instead of skipped.
/// Hidden directories (an interrupted installation's `.staging-*` /
/// `.old-*`) are skipped.
fn package_directories(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    if is_package_directory(root) {
        return Ok(vec![root.to_owned()]);
    }
    let mut directories = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if entry.file_type()?.is_dir() && is_package_directory(&entry.path()) {
            directories.push(entry.path());
        }
    }
    directories.sort();
    Ok(directories)
}

#[cfg(test)]
mod tests {
    use super::super::{manifest::test_descriptor, package::MANIFEST_FILE};
    use super::*;

    fn write_package(directory: &Path, id: &str) {
        fs::create_dir_all(directory).expect("package directory");
        fs::write(
            directory.join(MANIFEST_FILE),
            test_descriptor(serde_json::json!({"id": id})),
        )
        .expect("descriptor");
    }

    #[test]
    fn discovers_sorted_packages_and_reports_broken_ones() {
        let temporary = tempfile::tempdir().expect("roots");
        write_package(&temporary.path().join("z-last"), "org.test.z");
        write_package(&temporary.path().join("a-first"), "org.test.a");
        let broken = temporary.path().join("broken");
        fs::create_dir(&broken).expect("broken");
        fs::write(
            broken.join("plugin.toml"),
            "id = \"org.test.broken\"\nprotocol = 2\n",
        )
        .expect("old manifest");
        let manager =
            PluginManager::discover(&[temporary.path().to_owned()], None).expect("discover");
        assert_eq!(
            manager
                .definitions()
                .iter()
                .map(|definition| definition.manifest.id.as_str())
                .collect::<Vec<_>>(),
            vec!["org.test.a", "org.test.z"]
        );
        let rejected = manager.rejected();
        assert_eq!(rejected.len(), 1);
        assert!(
            rejected[0].error.contains("SDK 0.4"),
            "{}",
            rejected[0].error
        );
    }

    #[test]
    fn installed_packages_are_removable_and_rediscovered() {
        let install = tempfile::tempdir().expect("install root");
        let bundled = tempfile::tempdir().expect("bundled root");
        write_package(&bundled.path().join("bundled"), "org.test.bundled");
        let manager = PluginManager::discover(
            &[bundled.path().to_owned()],
            Some(install.path().to_owned()),
        )
        .expect("discover");
        assert_eq!(manager.definitions().len(), 1);
        assert!(
            !manager
                .definition("org.test.bundled")
                .expect("bundled")
                .removable
        );

        write_package(&install.path().join("org.test.added"), "org.test.added");
        manager.rediscover();
        assert!(
            manager
                .definition("org.test.added")
                .expect("added")
                .removable
        );
    }
}
