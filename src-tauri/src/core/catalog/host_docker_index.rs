//! Case-owned directory and source indexes for individual host Docker containers.
//! Only an explicit prepare builds an index; cold reads can restore source
//! mappings without walking OverlayFS again. Incomplete writes are never ready.
//!
//! The source mapping lives in the evidence cache (`evidence/<uid>/cache/docker`).
//! The container's index is built in the case staging directory outside the
//! case lock and published through [`CaseState`] like any other volume
//! ([`publish`]).

use crate::core::common::error::Failure;
use crate::core::filesystem::docker::mapping_cache::{load_mapping, mapping_path, save_mapping};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, ensure, Context, Result};
use serde::Deserialize;

use crate::core::casework::case::{CaseState, VolumePublish};
use crate::core::casework::case_ledger_volumes::{VolumePublication, VolumeRecord};
use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
use crate::core::catalog::volume_index::{self, IndexSource};
use crate::core::filesystem::docker::host_docker::{self, HostDockerNodeId};
use crate::core::filesystem::docker::host_docker_overlay::MergedContainerFs;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::{casework::case_paths, filesystem::fs_all};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrepareMode {
    Status,
    Build,
}

/// The container volume as currently published in the case.
#[derive(Debug, Clone)]
pub struct PublishedVolume {
    pub record: VolumeRecord,
    pub index_path: PathBuf,
}

/// The case side of a prepare, captured under the case lock so that the build
/// itself runs outside it.
#[derive(Debug, Clone)]
pub struct CaseTarget {
    /// Source mapping cache, `evidence/<uid>/cache/docker`.
    pub cache_dir: PathBuf,
    /// Where a new index is built before publication.
    pub staging_dir: PathBuf,
    pub published: Option<PublishedVolume>,
}

impl CaseTarget {
    pub fn of(case: &CaseState, image_id: &str, root: &str) -> Self {
        let published = case.volume(image_id, root).map(|record| PublishedVolume {
            index_path: case.index_path(record),
            record: record.clone(),
        });
        Self {
            cache_dir: cache_directory(&case.dir, image_id),
            staging_dir: case.staging_dir(),
            published,
        }
    }
}

/// A freshly built index in the case staging directory, waiting for
/// [`publish`]. Dropping it unpublished removes the file.
#[derive(Debug)]
pub struct StagedContainer {
    index: PathBuf,
    publication: VolumePublication,
}

impl Drop for StagedContainer {
    fn drop(&mut self) {
        // A published file has been moved away; only a leftover remains here.
        if let Err(error) = case_paths::remove_database_files(&self.index) {
            tracing::debug!(
                "Docker staging cleanup of {} deferred: {error}",
                self.index.display()
            );
        }
    }
}

pub struct PreparedContainer {
    pub ready: bool,
    pub entry_count: u64,
    /// The case already serves a current index of the container.
    pub persisted: bool,
    /// A new index to [`publish`].
    pub staged: Option<StagedContainer>,
}

pub fn cache_directory(case_dir: &Path, image_id: &str) -> PathBuf {
    case_paths::cache_dir(case_dir, image_id).join("docker")
}

/// The published volume still describes this container: a complete index of
/// the same evidence with a matching entry count, whose file says it is the
/// walk on record.
fn published_is_current(
    published: &PublishedVolume,
    image: &EvidenceSession,
    root: &str,
    vol_id: i64,
    entry_count: u64,
) -> bool {
    let record = &published.record;
    if record.truncated
        || record.entry_count != entry_count
        || record.vol_id != vol_id
        || record.source_size != image.len()
        || record.fingerprint != image.evidence_fingerprint()
        || !published.index_path.is_file()
    {
        return false;
    }
    let identity =
        volume_index::open(&published.index_path).and_then(|index| volume_index::meta(&index));
    match identity {
        Ok(identity) => {
            identity.image_id == image.id
                && identity.volume_key == root
                && identity.built_at == record.built_at
        }
        Err(error) => {
            tracing::warn!("Docker container index for {root} will be rebuilt: {error:#}");
            false
        }
    }
}

/// Synchronous worker, serialized per container. A status probe never composes
/// layers. The mapping and a current published index must both exist before
/// reuse; a failed build can reuse its already saved mapping on retry.
pub fn prepare(
    image: &Arc<EvidenceSession>,
    root: &str,
    case: Option<&CaseTarget>,
    mode: PrepareMode,
    built_at: String,
) -> Result<PreparedContainer> {
    let Some(HostDockerNodeId::Container { container_id, path }) =
        host_docker::parse_host_docker_id(root)
    else {
        return Err(anyhow!("请选择一个 Docker 容器"));
    };
    ensure!(path.is_empty(), "Docker 索引必须从容器根目录开始");
    image.validate_source_file_stable()?;
    let catalog = host_docker::catalog(image)
        .ok_or_else(|| anyhow!(Failure::not_found("未找到 Docker 容器")))?;
    let container = catalog.container(&container_id)?;
    let _guard = container.index_lock.lock();
    let mut merged = container.merged.lock().clone();
    let mut saved_mapping = false;
    if let Some(case) = case {
        // Cold loads validate the serialized mapping; warm loads retain the
        // immutable image's verified mapping, but still detect a removed file.
        saved_mapping = mapping_path(&case.cache_dir, &container_id).is_file();
        if merged.is_none() {
            merged = load_mapping(&case.cache_dir, image, &container_id).map(Arc::new);
            saved_mapping = merged.is_some();
            if let Some(merged) = merged.as_ref() {
                *container.merged.lock() = Some(Arc::clone(merged));
            }
        }
    }
    let vol_id = fs_all::vol_id_for_key(image, root)?;
    if let Some(tree) = merged.as_ref() {
        let entry_count = tree.entry_count();
        let Some(case) = case else {
            return Ok(PreparedContainer {
                ready: true,
                entry_count,
                persisted: false,
                staged: None,
            });
        };
        let reusable = saved_mapping
            && case.published.as_ref().is_some_and(|published| {
                published_is_current(published, image, root, vol_id, entry_count)
            });
        if reusable {
            return Ok(PreparedContainer {
                ready: true,
                entry_count,
                persisted: true,
                staged: None,
            });
        }
    }
    if matches!(mode, PrepareMode::Status) {
        return Ok(PreparedContainer {
            ready: false,
            entry_count: 0,
            persisted: false,
            staged: None,
        });
    }
    let tree = container.merged(image)?;
    let Some(case) = case else {
        return Ok(PreparedContainer {
            ready: true,
            entry_count: tree.entry_count(),
            persisted: false,
            staged: None,
        });
    };
    save_mapping(
        &case.cache_dir,
        &image.id,
        &container_id,
        &image.evidence_fingerprint(),
        &tree,
    )
    .context("保存 Docker 文件来源索引失败")?;
    let staged = stage_volume(image, root, &container_id, vol_id, &tree, case, built_at)?;
    Ok(PreparedContainer {
        ready: true,
        entry_count: tree.entry_count(),
        persisted: false,
        staged: Some(staged),
    })
}

/// Lays the container's merged tree out as an index and writes it into the
/// staging directory.
fn stage_volume(
    image: &EvidenceSession,
    root: &str,
    container_id: &str,
    vol_id: i64,
    tree: &MergedContainerFs,
    case: &CaseTarget,
    built_at: String,
) -> Result<StagedContainer> {
    std::fs::create_dir_all(&case.staging_dir)?;
    let fingerprint = image.evidence_fingerprint();
    let built = volume_index::index_entries(
        tree.walk_entries(container_id)
            .map(|(parent, path, node)| SnapshotEntry { parent, node, path }),
        &IndexSource {
            image_id: &image.id,
            volume_key: root,
            vol_id,
            built_at: &built_at,
            fingerprint: &fingerprint,
            truncated: false,
        },
        image.len(),
    )
    .context("保存 Docker 查询索引失败")?;
    image.validate_source_file_stable()?;
    // Declared before the write, so a failed write leaves nothing behind.
    let staged = StagedContainer {
        index: volume_index::staged_index_path(&case.staging_dir, root),
        publication: VolumePublication {
            image_id: image.id.to_string(),
            volume_key: root.to_string(),
            vol_id,
            source_size: image.len(),
            fingerprint,
            index_file: String::new(),
            built_at,
            entry_count: tree.entry_count(),
            truncated: false,
        },
    };
    volume_index::write_verified(&built, &staged.index).context("保存 Docker 查询索引失败")?;
    Ok(staged)
}

/// Publishes a staged container index. Returns `false` when the case already
/// holds a newer walk or the evidence left the case; the staged file is
/// removed either way.
pub fn publish(case: &mut CaseState, staged: StagedContainer) -> Result<bool> {
    match case.publish_volume(&staged.index, staged.publication.clone())? {
        VolumePublish::Published(_) => Ok(true),
        VolumePublish::Discarded => Ok(false),
    }
}
