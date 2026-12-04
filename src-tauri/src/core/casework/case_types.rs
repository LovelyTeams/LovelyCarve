//! Convert between ledger rows and case transport models for evidence, volume publication, and the
//! case view.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::casework::case_ledger_evidence::EvidenceRecord;
use crate::core::casework::case_ledger_volumes::VolumeRecord;
use crate::core::casework::case_paths;
use crate::core::catalog::volume_index::{self, VolumeIndex};
use crate::core::evidence::image::ImageFormat;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
/// Evidence item as sent to the frontend. `evidence_type` comes from autodetection. `platform` is
/// the effective platform: the examiner's manual selection if present, otherwise the detected
/// value. The loader reads only these three fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub image_id: String,
    pub path: String,
    pub source_format: ImageFormat,
    pub size_bytes: u64,
    pub added_at: String,
    #[serde(default)]
    pub platform: Option<String>,
    /// Examiner's manual platform selection. When it is `None`, `platform` comes from
    /// autodetection.
    #[serde(default)]
    pub manual_platform: Option<String>,
    #[serde(default)]
    pub evidence_type: Option<String>,
    /// Parent evidence for an image opened through a `nested://` path. Derive it from the path
    /// rather than storing it in the ledger.
    #[serde(default)]
    pub parent_image_id: Option<String>,
}

/// The state of one walked volume (wire form). `indexed` says its index is
/// published as a file; `false` is a volume whose index could not be written
/// and is served from memory until the case closes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotRef {
    pub image_id: String,
    pub volume_key: String,
    pub entry_count: u64,
    pub truncated: bool,
    pub built_at: String,
    pub source_volume_size: u64,
    pub indexed: bool,
    /// The directories whose contents the index lacks.
    #[serde(default, skip_serializing_if = "UnreadableDirectories::is_empty")]
    pub unreadable: UnreadableDirectories,
}

/// Volume publication with a freshness flag. The command layer computes `stale` because it can see
/// the loaded image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfo {
    #[serde(flatten)]
    pub snapshot: SnapshotRef,
    pub stale: bool,
}

/// Complete active-case view sent to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaseInfo {
    /// Case UID generated at creation and retained when the directory is moved.
    pub id: String,
    pub case_number: String,
    pub name: String,
    pub dir: String,
    pub examiner: String,
    pub description: String,
    /// A locked case rejects renames, evidence removal, and snapshot rebuilds.
    pub locked: bool,
    /// Ledger schema version.
    pub schema_version: i32,
    pub created_at: String,
    pub updated_at: String,
    pub evidence: Vec<EvidenceRef>,
    pub snapshots: Vec<SnapshotRef>,
}

/// New case parameters. Use defaults if the number or examiner is omitted.
#[derive(Debug, Clone, Default)]
pub struct CreateCaseOptions {
    pub name: String,
    pub case_number: Option<String>,
    pub description: Option<String>,
    pub examiner: Option<String>,
}

/// Outcome of [`CaseState::register_evidence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceRegistration {
    /// First registration. The caller starts autodetection and the initial background task when the
    /// evidence comes online.
    Added,
    /// Already registered. Source attributes were refreshed if they changed.
    Known,
    /// Skip registration because the source belongs to a different evidence item.
    SourceTaken { existing_image_id: String },
}

/// What [`CaseState::publish_volume`](super::CaseState::publish_volume) did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumePublish {
    Published(VolumeRecord),
    /// The case already holds a newer walk of the volume, or the evidence
    /// left the case; the staged file was removed.
    Discarded,
}

/// The directories `index` says its walk could not read.
fn unreadable_in(index: &VolumeIndex) -> UnreadableDirectories {
    volume_index::unreadable(index, None).map_or_else(
        |error| {
            tracing::warn!("case: unreadable directories of an index: {error:#}");
            UnreadableDirectories::default()
        },
        UnreadableDirectories::from_iter,
    )
}

/// The wire form of a volume whose index is kept in memory because its file
/// could not be written: listed, but not `indexed`.
pub fn memory_snapshot_ref(index: &VolumeIndex) -> SnapshotRef {
    let identity = index.identity();
    let summary = index.summary();
    SnapshotRef {
        image_id: identity.image_id.clone(),
        volume_key: identity.volume_key.clone(),
        entry_count: summary.entry_count,
        truncated: summary.truncated,
        built_at: identity.built_at.clone(),
        source_volume_size: identity.source_volume_size,
        indexed: false,
        unreadable: unreadable_in(index),
    }
}

/// File cleanup after evidence removal. Run on a blocking thread outside the case lock.
pub struct EvidenceRemovalCleanup {
    pub(super) evidence_dir: PathBuf,
}

impl EvidenceRemovalCleanup {
    /// Delete the evidence directory. On Windows, retry briefly if files are open. The next case
    /// open cleans up any leftovers.
    pub fn run(self) {
        for attempt in 0..3 {
            match case_paths::remove_dir_if_exists(&self.evidence_dir) {
                Ok(()) => return,
                Err(error) if attempt < 2 => {
                    tracing::debug!(
                        "case: remove {} (attempt {}): {error}",
                        self.evidence_dir.display(),
                        attempt + 1
                    );
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                Err(error) => tracing::warn!(
                    "case: remove evidence directory {} failed, will retry on next open: {error}",
                    self.evidence_dir.display()
                ),
            }
        }
    }
}

pub(super) fn source_format_name(format: ImageFormat) -> String {
    match serde_json::to_value(format) {
        Ok(serde_json::Value::String(name)) => name,
        Ok(_) | Err(_) => "raw".to_string(),
    }
}

fn parse_source_format(name: &str) -> Option<ImageFormat> {
    serde_json::from_value(serde_json::Value::String(name.to_string())).ok()
}

pub(super) fn evidence_ref_from_record(record: &EvidenceRecord) -> Option<EvidenceRef> {
    Some(EvidenceRef {
        image_id: record.uid.clone(),
        path: record.path.clone(),
        source_format: parse_source_format(&record.format)?,
        size_bytes: record.size_bytes,
        added_at: record.added_at.clone(),
        platform: record
            .manual_platform
            .clone()
            .or_else(|| record.platform.clone()),
        manual_platform: record.manual_platform.clone(),
        evidence_type: record.kind.clone(),
        parent_image_id: crate::core::evidence::nested::NestedOrigin::is_locator(&record.path)
            .then(|| crate::core::evidence::nested::NestedOrigin::parse(&record.path).ok())
            .flatten()
            .map(|origin| origin.parent_image_id.to_string()),
    })
}

/// The wire form of a volume record whose index file is at `index_path`. A
/// record is the publication of an index, so every one of them is `indexed`.
pub fn snapshot_ref(record: &VolumeRecord, index_path: &Path) -> SnapshotRef {
    let unreadable = volume_index::open(index_path).map_or_else(
        |error| {
            // A missing file shows as a stale volume.
            tracing::debug!("case: {error:#}");
            UnreadableDirectories::default()
        },
        |index| unreadable_in(&index),
    );
    SnapshotRef {
        image_id: record.image_id.clone(),
        volume_key: record.volume_key.clone(),
        entry_count: record.entry_count,
        truncated: record.truncated,
        built_at: record.built_at.clone(),
        source_volume_size: record.source_size,
        indexed: true,
        unreadable,
    }
}
