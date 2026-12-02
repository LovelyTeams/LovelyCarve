//! Marketplace IPC to list the official index, download and inspect a version, release a download,
//! and build an `index-v2.json` from a directory of packages.
//!
//! Read the marketplace index from the official plugin release page. Install downloaded packages
//! through `plugin_install` using the inspected SHA-256, then remove temporary downloads through
//! `plugin_market_release` after installation or cancellation.

use super::plugin::plugin_manager;
use crate::host::State;
use crate::{
    app::error::AppError,
    core::extensions::plugin_market::{
        generate_index, GeneratedIndex, MarketCatalog, MarketDownload, PluginMarket,
    },
    state::AppState,
};

fn plugin_market(state: &AppState) -> Result<&PluginMarket, AppError> {
    state
        .plugin_market
        .get()
        .ok_or_else(|| AppError::not_found("插件市场尚未初始化"))
}

/// The official index's packages against the installed plugins; `refresh`
/// reads the index again instead of using the one read in the last ten
/// minutes.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_market_list(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<MarketCatalog, AppError> {
    let manager = plugin_manager(&state)?;
    Ok(plugin_market(&state)?
        .catalog(&manager, refresh.unwrap_or(false))
        .await?)
}

/// Downloads `plugin_id` `version` for this platform from the official
/// index, checks its size and SHA-256 against the index and inspects it.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_market_download(
    state: State<'_, AppState>,
    plugin_id: String,
    version: String,
) -> Result<MarketDownload, AppError> {
    let manager = plugin_manager(&state)?;
    Ok(plugin_market(&state)?
        .download(&manager, &plugin_id, &version)
        .await?)
}

/// Removes a download once it was installed or declined.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_market_release(
    state: State<'_, AppState>,
    sha256: String,
) -> Result<(), AppError> {
    Ok(plugin_market(&state)?.release(&sha256)?)
}

/// Writes `<directory>/index-v2.json` for the `.lcpkg` files in `directory`.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_market_index(
    directory: String,
    title: String,
    description: Option<String>,
) -> Result<GeneratedIndex, AppError> {
    tokio::task::spawn_blocking(move || {
        generate_index(
            std::path::Path::new(&directory),
            &title,
            description.as_deref(),
        )
    })
    .await
    .map_err(|err| AppError::task_panicked("plugin_market_index", err))?
    .map_err(AppError::from)
}
