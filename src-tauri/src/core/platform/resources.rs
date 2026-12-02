//! Locate external resources such as models. Installed packages use `bundle.resources` to place
//! them in `resources/` next to the executable. Portable 7z packages use the same layout and
//! development builds use `src-tauri/resources/`. Search both directory names while walking up from
//! the executable directory and current working directory, as `core::platform::ffi` does for DLLs
//! through `dll_search_path`. Models ship as files in those locations.

use std::path::{Path, PathBuf};

use crate::core::common::error::Failure;

/// Resolve a path relative to `resources/`, such as `ocr/pp-ocrv6_tiny_det.onnx`, to the first
/// existing candidate. If none exists, return an error that explains the search.
pub fn resource_path(rel: &str) -> anyhow::Result<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            push_roots(dir, &mut roots);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_roots(&cwd, &mut roots);
    }
    for root in &roots {
        let candidate = root.join(rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    anyhow::bail!(Failure::not_found(format!(
        "找不到外置资源 `resources/{rel}`：请确保 `resources/` 目录在可执行文件旁\
         （安装 / 便携版）或仓库 `src-tauri/` 下（开发）。已查找 {} 个候选位置。",
        roots.len()
    )))
}

/// Walk up seven levels from `start`, collecting `resources/` and `src-tauri/resources/` at each
/// level.
fn push_roots(start: &Path, roots: &mut Vec<PathBuf>) {
    let mut here: Option<&Path> = Some(start);
    for _ in 0..7 {
        let Some(dir) = here else { break };
        roots.push(dir.join("resources"));
        roots.push(dir.join("src-tauri").join("resources"));
        here = dir.parent();
    }
}
