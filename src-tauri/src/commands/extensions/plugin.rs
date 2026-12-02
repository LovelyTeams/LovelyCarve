//! IPC to list plugin packages, inspect and install .lcpkg packages, uninstall packages, and read
//! descriptions.
//!
//! Installation has two steps. `plugin_inspect` reads package metadata and `plugin_install` uses
//! the inspected SHA-256 to install the same bytes. File, system, and evidence analyzers run as
//! tasks from `sched_task_create` and publish to the analysis results tree.

use std::sync::Arc;

use serde::Serialize;

use crate::host::State;
use crate::{
    app::error::AppError,
    core::{
        analysis::results::{models::RecordColumn, record_query},
        extensions::plugin::{
            AnalyzerScope, InstalledPackage, Locales, PackageInspection, PluginError,
            PluginManager, PluginPermission, RejectedPackage, TaskTrigger,
        },
    },
    state::AppState,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginListResponse {
    pub packages: Vec<PluginPackageInfo>,
    /// Packages that failed to load, with the reason.
    pub rejected: Vec<RejectedPackage>,
    /// Where installed packages go.
    pub install_directory: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPackageInfo {
    id: String,
    name: String,
    /// The plugin's icon, an SVG document compiled into its library.
    icon: String,
    version: String,
    description: Option<String>,
    publisher: Option<String>,
    license: Option<String>,
    /// The package ships a `README.md` (`plugin_readme`).
    has_readme: bool,
    directory: String,
    /// The library file for this platform.
    library: String,
    library_present: bool,
    /// Installed by the user (can be uninstalled), not bundled.
    removable: bool,
    memory_limit: u64,
    fingerprint: String,
    permissions: Vec<PluginPermission>,
    /// SDK the library was built with.
    sdk: String,
    /// The descriptor hash every handshake checks (`plugin.json`).
    schema_hash: String,
    analyzers: Vec<AnalyzerInfo>,
    /// Packages whose records the analyzers read, with what is installed.
    requires: Vec<crate::core::extensions::plugin::RequiredPlugin>,
    /// Host services the package calls.
    services: Vec<String>,
    /// The targets the package's detectors find.
    detectors: Vec<DetectorInfo>,
    records: Vec<RecordTypeInfo>,
    /// Translations by locale and key (`record.linux.user`).
    locales: Locales,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectorInfo {
    /// The kind of the targets found (`app.chrome`).
    kind: String,
    /// Where it looks (`evidence`, `os.*`, `os.windows`).
    on: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzerInfo {
    id: String,
    name: String,
    /// The declared target (`os.linux`, `os.*`, `app.chrome`, `evidence`,
    /// `file`).
    target: String,
    scope: AnalyzerScope,
    category: String,
    trigger: TaskTrigger,
    /// The record types the analyzer emits (profile facts left out).
    emits: Vec<String>,
    provides: Vec<String>,
    requires: Vec<String>,
    /// The record types or `@traits` it reads.
    reads: Vec<String>,
    /// Why it cannot be scheduled: a missing producer, mismatching fields
    /// or a cycle of reads.
    unavailable: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordTypeInfo {
    record_type: String,
    label: String,
    /// The record type's icon (an SVG document).
    icon: Option<String>,
    fields: Vec<RecordColumn>,
    properties: Option<crate::core::analysis::results::models::PropertyLayout>,
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_list(state: State<'_, AppState>) -> Result<PluginListResponse, AppError> {
    let manager = plugin_manager(&state)?;
    // Fingerprints hash the package directory on first listing.
    tokio::task::spawn_blocking(move || {
        let definitions = manager.definitions();
        let registry = crate::core::extensions::task_scheduler::FunctionRegistry::from_definitions(
            &definitions,
        );
        let packages = definitions
            .iter()
            .map(|definition| {
                let manifest = &definition.manifest;
                let library = manifest.library_path(&definition.directory);
                PluginPackageInfo {
                    id: manifest.id.clone(),
                    name: manifest.name.clone(),
                    icon: definition.icon().to_owned(),
                    version: manifest.version.clone(),
                    description: manifest.description.clone(),
                    publisher: manifest.publisher.clone(),
                    license: manifest.license.clone(),
                    has_readme: definition.has_readme(),
                    directory: definition.directory.to_string_lossy().into_owned(),
                    library_present: library.is_file(),
                    library: library.to_string_lossy().into_owned(),
                    removable: definition.removable,
                    memory_limit: manifest.memory_limit().unwrap_or_default(),
                    fingerprint: definition.fingerprint(),
                    permissions: manifest.permissions.clone(),
                    sdk: manifest.sdk.clone(),
                    schema_hash: manifest.hash.clone(),
                    analyzers: manifest
                        .analyzers
                        .iter()
                        .map(|analyzer| AnalyzerInfo {
                            id: analyzer.id.clone(),
                            name: analyzer.name.clone(),
                            target: analyzer.target.clone(),
                            scope: analyzer.scope,
                            category: analyzer.category.clone(),
                            trigger: analyzer.trigger,
                            emits: analyzer.result_types().map(str::to_owned).collect(),
                            provides: analyzer.provides.clone(),
                            requires: analyzer.requires.clone(),
                            reads: analyzer
                                .reads
                                .iter()
                                .map(|read| read.source.clone())
                                .collect(),
                            unavailable: registry
                                .get(&crate::core::extensions::task_scheduler::function_name(
                                    &manifest.id,
                                    &analyzer.id,
                                ))
                                .and_then(|function| function.unavailable.clone()),
                        })
                        .collect(),
                    requires: manager.required_plugins(manifest),
                    services: manifest.requires_services.clone(),
                    detectors: manifest
                        .detectors
                        .iter()
                        .map(|detector| DetectorInfo {
                            kind: detector.kind.clone(),
                            on: detector.on.clone(),
                        })
                        .collect(),
                    records: definition
                        .record_schemas()
                        .iter()
                        .filter(|schema| schema.record_type != record_query::PROFILE_FACT)
                        .map(|schema| RecordTypeInfo {
                            record_type: schema.record_type.clone(),
                            label: schema.label.clone(),
                            icon: schema.icon.clone(),
                            fields: record_query::columns(schema),
                            properties: schema.properties.clone(),
                        })
                        .collect(),
                    locales: definition.locales.as_ref().clone(),
                }
            })
            .collect();
        PluginListResponse {
            packages,
            rejected: manager.rejected(),
            install_directory: manager
                .install_root()
                .map(|root| root.to_string_lossy().into_owned()),
        }
    })
    .await
    .map_err(|err| AppError::task_panicked("plugin_list", err))
}

/// What a package archive (`.lcpkg`) would install, read without running
/// anything from it: identity, declarations, digests and the relation to the
/// installed version.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_inspect(
    state: State<'_, AppState>,
    archive: String,
) -> Result<PackageInspection, AppError> {
    plugin_manager(&state)?
        .inspect(archive.into())
        .await
        .map_err(plugin_app_error)
}

/// Installs the package archive whose SHA-256 is `sha256` (the one
/// `plugin_inspect` reported), replacing an installed version of the same
/// plugin once the staged library passed its start check.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_install(
    state: State<'_, AppState>,
    archive: String,
    sha256: String,
) -> Result<InstalledPackage, AppError> {
    plugin_manager(&state)?
        .install(archive.into(), &sha256)
        .await
        .map_err(plugin_app_error)
}

/// The package's `README.md`, or `null` without one.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_readme(
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<Option<String>, AppError> {
    let definition = plugin_manager(&state)?
        .definition(&plugin_id)
        .map_err(plugin_app_error)?;
    tokio::task::spawn_blocking(move || definition.readme())
        .await
        .map_err(|err| AppError::task_panicked("plugin_readme", err))?
        .map_err(plugin_app_error)
}

/// Removes an installed package. Its published results stay in the cases.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_uninstall(
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<(), AppError> {
    plugin_manager(&state)?
        .uninstall(&plugin_id)
        .await
        .map_err(plugin_app_error)
}

pub(crate) fn plugin_manager(state: &AppState) -> Result<Arc<PluginManager>, AppError> {
    state
        .plugins
        .read()
        .clone()
        .ok_or_else(|| AppError::not_found("插件运行时尚未初始化"))
}

fn plugin_app_error(error: PluginError) -> AppError {
    match error {
        // The manifest's own explanation, without the variant's prefix.
        PluginError::Manifest(message) => AppError::invalid_input(message),
        error => AppError::from(error),
    }
}
