//! Detect an evidence item's platform and backup type.
//!
//! Use one of three detection paths based on the evidence type.
//!
//! 1. **Disk images.** Expand LVM to logical volumes and check every partition against filesystem
//!    type gates and marker files. Strict matches identify system partitions, then the four
//!    platform checks assign a platform identifier
//!    ([`fstype`]);
//! 2. **Archives and backups.** Inspect entry names, markers, and ADB or Xiaomi backup magic to
//!    detect vendor phone backups and forensic tool exports. See [`backup`]. Keep a computer,
//!    server, or drone platform already identified from the synthetic root.
//! 3. **Phone images.** For images that themselves represent a phone, such as Xiaomi firmware
//!    containers and LDPlayer backups, fall back to Android after scanning partitions.
//!
//! The command layer writes detection results to `evidence.platform`, `evidence.type`,
//! `evidence.extra_info` (vendor, display name, backup markers), and `evidence.partitions`. A run
//! completes with those fields empty if no platform matches.

pub mod backup;
pub mod fstype;

use std::collections::VecDeque;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::core::analysis::identify::os_detect::{self, OsFamily, SYSTEM_VERSION_PLIST};
use crate::core::analysis::identify::os_detect_adapters::{
    apfs_roots, kind_str, supports_os_detect, Fingerprint, MAX_NESTED_SYSTEM_ROOTS,
};
use crate::core::evidence::image::{ImageFormat, Partition, PartitionKind};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{self, NodeKind};
use crate::core::filesystem::volumes::lvm::{LvmLogicalVolume, LvmVolume};

pub use backup::BackupConclusion;
pub use fstype::MarkerCheck;

/// Platform vocabulary stored in `evidence.platform`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidencePlatform {
    Android,
    Ios,
    Windows,
    MacOs,
    Linux,
    Harmony,
    HuaweiHmos,
    OtherMobile,
    Drone,
}

impl EvidencePlatform {
    /// All supported platform names in display order.
    pub const ALL: [Self; 9] = [
        Self::Android,
        Self::Ios,
        Self::Windows,
        Self::MacOs,
        Self::Linux,
        Self::Harmony,
        Self::HuaweiHmos,
        Self::OtherMobile,
        Self::Drone,
    ];

    /// Map a platform name to its enum value. Return `None` for unknown names.
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|platform| platform.as_str() == word)
    }

    /// Phone platforms. Backup detection refines the result only among these platforms.
    pub fn is_phone(self) -> bool {
        match self {
            Self::Android | Self::Ios | Self::Harmony | Self::HuaweiHmos | Self::OtherMobile => {
                true
            }
            Self::Windows | Self::MacOs | Self::Linux | Self::Drone => false,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Harmony => "harmony",
            Self::HuaweiHmos => "huaweihmos",
            Self::OtherMobile => "othermobile",
            Self::Drone => "drone",
        }
    }
}

/// Detection path selected for the evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectRoute {
    DiskImage,
    Archive,
    PhoneImage,
}

/// `evidence.type` for disk and phone images.
pub const EVIDENCE_TYPE_DISK: &str = "disk";
/// `evidence.type` for non-backup archives and directories.
pub const EVIDENCE_TYPE_ARCHIVE: &str = "compressfile";

/// Bound archive walks by depth and entry count. Backup markers are normally at the root or within
/// the first two levels.
const ARCHIVE_WALK_MAX_DEPTH: usize = 3;
const ARCHIVE_WALK_MAX_ENTRIES: usize = backup::KEYWORD_SCAN_LIMIT;
/// File header bytes required to detect backup magic, including the Xiaomi `.bak` prefix.
const BACKUP_MAGIC_HEAD_BYTES: usize = 64 * 1024;
/// Read cap for `huaweicheck.json`. The bundled file is only 38 bytes.
const HUAWEI_CHECK_READ_CAP: usize = 4096;

/// Platform finding for a partition, LVM logical volume, or synthetic archive root.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PartitionPlatform {
    pub partition_id: u8,
    pub label: String,
    pub kind: String,
    /// Filesystem type code used for platform detection, or `None` if the type has no matching
    /// gate.
    pub ftype: Option<u64>,
    /// Result of strict matching, which identifies a system partition.
    pub native_platform: Option<EvidencePlatform>,
    pub native_markers: Vec<MarkerCheck>,
    /// Result of the platform-specific check.
    pub platform: Option<EvidencePlatform>,
    pub go_markers: Vec<MarkerCheck>,
    pub filesystem_opened: bool,
    pub bitlocker_locked: bool,
    pub error: Option<String>,
}

/// Autodetection result, returned as-is to the frontend and used to update the evidence row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoDetectReport {
    pub image_id: String,
    pub route: DetectRoute,
    /// Primary platform persisted as `evidence.platform`.
    pub platform: Option<EvidencePlatform>,
    /// Distinct platforms found across all partitions.
    pub platforms: Vec<EvidencePlatform>,
    /// Persist as `evidence.type`: `disk`, `compressfile`, or a backup type enum value.
    pub evidence_type: String,
    pub is_backup: bool,
    pub manufactor: Option<String>,
    /// Platform display name including the vendor and backup tool.
    pub display_platform_name: String,
    /// Human-readable short platform name.
    pub friend_platform_name: String,
    pub partitions: Vec<PartitionPlatform>,
    pub backup: Option<BackupConclusion>,
    /// Warnings retained for troubleshooting without stopping detection.
    pub warnings: Vec<String>,
}

/// Cancellation from unloading evidence or `task_cancel` aborts detection without a partial report.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("自动识别已取消")]
pub struct DetectCancelled;

/// Check cancellation between partitions, logical volumes, and archive directories. Each individual
/// probe is already bounded.
fn ensure_active(cancel: &CancellationToken) -> Result<(), DetectCancelled> {
    if cancel.is_cancelled() {
        Err(DetectCancelled)
    } else {
        Ok(())
    }
}

/// Run full detection on an open image.
pub fn detect_image(
    image: &Arc<EvidenceSession>,
    cancel: &CancellationToken,
) -> Result<AutoDetectReport, DetectCancelled> {
    ensure_active(cancel)?;
    let format = image.info().source_format;
    let mut warnings = Vec::new();

    // Check byte signatures first. ADB `.ab` and Xiaomi `.bak` keep their original backup headers
    // even after the file tree is decoded.
    let header_backup = if image.folder.is_some() {
        None
    } else {
        probe_backup_magic(image, &mut warnings)
    };
    if header_backup.is_some() {
        return Ok(finish(
            image,
            DetectRoute::Archive,
            Vec::new(),
            header_backup,
            None,
            warnings,
        ));
    }

    if is_archive_like(image) {
        return detect_archive(image, format, warnings, cancel);
    }
    let route = match format {
        ImageFormat::XiaomiFirmware | ImageFormat::Ldplayer => DetectRoute::PhoneImage,
        ImageFormat::Raw
        | ImageFormat::Ewf
        | ImageFormat::Vmdk
        | ImageFormat::Qcow2
        | ImageFormat::Phdi
        | ImageFormat::Vdi
        | ImageFormat::Vhd
        | ImageFormat::Vhdx
        | ImageFormat::Dmg
        | ImageFormat::Pmfx
        | ImageFormat::Docker
        | ImageFormat::Tar
        | ImageFormat::AndroidBackup
        | ImageFormat::Zip
        | ImageFormat::Sevenz
        | ImageFormat::Ad1
        | ImageFormat::PhysicalDisk
        | ImageFormat::Folder
        | ImageFormat::Decrypted
        | ImageFormat::ShadowCopy
        | ImageFormat::Assembled
        | ImageFormat::Firmware => DetectRoute::DiskImage,
    };
    let partitions = walk_partitions(image, cancel)?;
    if partitions.is_empty() {
        // Log diagnostic information when no platform matches.
        warnings.push("dont know what's the image type".to_owned());
    }
    let phone_manufactor = match format {
        ImageFormat::XiaomiFirmware => Some("xiaomi".to_owned()),
        _ => None,
    };
    Ok(finish(
        image,
        route,
        partitions,
        None,
        phone_manufactor,
        warnings,
    ))
}

fn is_archive_like(image: &EvidenceSession) -> bool {
    image.tar.is_some()
        || image.zip.is_some()
        || image.sevenz.is_some()
        || image.ad1.is_some()
        || image.docker.is_some()
        || image.folder.is_some()
}

/// Compare the ADB file header against `ANDROID BACKUP`.
fn probe_backup_magic(
    image: &Arc<EvidenceSession>,
    warnings: &mut Vec<String>,
) -> Option<BackupConclusion> {
    let len = usize::try_from(image.len().min(BACKUP_MAGIC_HEAD_BYTES as u64)).unwrap_or(0);
    if len == 0 {
        return None;
    }
    match image.read_range(0, len) {
        Ok(head) => backup::detect_android_backup_header(&head),
        Err(err) => {
            warnings.push(format!("open img failed: {err}"));
            None
        }
    }
}

// ----- Disk image detection -----------------------------------------------------

fn walk_partitions(
    image: &Arc<EvidenceSession>,
    cancel: &CancellationToken,
) -> Result<Vec<PartitionPlatform>, DetectCancelled> {
    let mut out = Vec::new();
    // The session's partition view exposes the plaintext filesystem type for unlocked LUKS,
    // FileVault, and VeraCrypt partitions, just as the file tree does.
    let partitions = image.info().partitions;
    for partition in &partitions {
        ensure_active(cancel)?;
        // List all member devices here. The first member partition opens the multi-device
        // filesystem.
        if !partition.opens_volume() {
            out.push(unsupported_partition(partition));
            continue;
        }
        match partition.kind {
            PartitionKind::ApfsContainer => {
                let root_id = format!("part:{}", partition.id);
                match apfs_roots(image, &root_id) {
                    Ok(nodes) if nodes.is_empty() => out.push(unsupported_partition(partition)),
                    Ok(nodes) => {
                        for node in nodes {
                            ensure_active(cancel)?;
                            out.push(probe_root(
                                image,
                                node.id,
                                partition.id,
                                node.name,
                                kind_str(partition.kind).to_owned(),
                                fstype::partition_ftype(partition.kind),
                            ));
                        }
                    }
                    Err(error) => {
                        let mut entry = unsupported_partition(partition);
                        entry.error = Some(error.to_string());
                        out.push(entry);
                    }
                }
            }
            PartitionKind::Lvm => {
                // Read LVM from the unlocked partition's plaintext view.
                let reader = image.filesystem_session(&format!("part:{}", partition.id));
                let container = reader
                    .partitions
                    .iter()
                    .find(|candidate| candidate.id == partition.id)
                    .unwrap_or(partition);
                match LvmVolume::open(reader, container) {
                    Ok(lvm) if lvm.logical_volumes.is_empty() => {
                        out.push(unsupported_partition(partition));
                    }
                    Ok(lvm) => {
                        for logical_volume in &lvm.logical_volumes {
                            ensure_active(cancel)?;
                            out.push(probe_logical_volume(image, partition, logical_volume));
                        }
                    }
                    Err(err) => {
                        // Keep the partition and error details when reading an LVM volume group
                        // fails.
                        let mut entry = unsupported_partition(partition);
                        entry.error = Some(format!("get LVM VG failed: {err}"));
                        out.push(entry);
                    }
                }
            }
            // Unlocked, a partition reports its plaintext filesystem instead.
            PartitionKind::Bitlocker => {
                let mut entry = unsupported_partition(partition);
                entry.bitlocker_locked = true;
                out.push(entry);
            }
            kind if supports_os_detect(kind) => {
                out.push(probe_root(
                    image,
                    format!("part:{}", partition.id),
                    partition.id,
                    partition_label(partition),
                    kind_str(kind).to_owned(),
                    fstype::partition_ftype(kind),
                ));
            }
            _ => out.push(unsupported_partition(partition)),
        }
    }
    Ok(out)
}

fn probe_logical_volume(
    image: &Arc<EvidenceSession>,
    partition: &Partition,
    logical_volume: &LvmLogicalVolume,
) -> PartitionPlatform {
    let label = format!(
        "LV {}/{} · {}",
        partition.id, logical_volume.index, logical_volume.name
    );
    let kind = format!("lvm:{}", kind_str(logical_volume.kind));
    if !supports_os_detect(logical_volume.kind) {
        return PartitionPlatform {
            partition_id: partition.id,
            label,
            kind,
            ftype: fstype::partition_ftype(logical_volume.kind),
            native_platform: None,
            native_markers: Vec::new(),
            platform: None,
            go_markers: Vec::new(),
            filesystem_opened: false,
            bitlocker_locked: false,
            error: None,
        };
    }
    probe_root(
        image,
        format!("lvm:{}:{}", partition.id, logical_volume.index),
        partition.id,
        label,
        kind,
        fstype::partition_ftype(logical_volume.kind),
    )
}

/// Run strict matching and platform checks on a filesystem root such as `part:N`, `lvm:N:M`, or a
/// synthetic archive root.
fn probe_root(
    image: &Arc<EvidenceSession>,
    root_id: String,
    partition_id: u8,
    label: String,
    kind: String,
    ftype: Option<u64>,
) -> PartitionPlatform {
    // List the root first so a filesystem-open error can be distinguished from a readable root with
    // no matching markers.
    if let Err(err) = fs_tree::children_for_image(image, &root_id) {
        return PartitionPlatform {
            partition_id,
            label,
            kind,
            ftype,
            native_platform: None,
            native_markers: Vec::new(),
            platform: None,
            go_markers: Vec::new(),
            filesystem_opened: false,
            bitlocker_locked: false,
            error: Some(format!("open filesystem with img failed: {err}")),
        };
    }
    tracing::debug!("autodetect: {root_id} fstype: {ftype:#x?}");
    let fingerprint = Fingerprint::new(Arc::clone(image), root_id);
    match super::dji::detect(&fingerprint) {
        Ok(Some(hit)) => {
            let markers: Vec<MarkerCheck> = hit
                .markers
                .into_iter()
                .map(|path| MarkerCheck {
                    path: path.to_owned(),
                    present: true,
                })
                .collect();
            return PartitionPlatform {
                partition_id,
                label,
                kind,
                ftype,
                native_platform: Some(EvidencePlatform::Drone),
                native_markers: markers.clone(),
                platform: Some(EvidencePlatform::Drone),
                go_markers: markers,
                filesystem_opened: true,
                bitlocker_locked: false,
                error: None,
            };
        }
        Ok(None) => {}
        Err(error) => tracing::debug!("autodetect: DJI fingerprint: {error}"),
    }
    let (native_platform, native_markers) = match ftype {
        Some(code) => fstype::native_detect(code, &fingerprint),
        None => (None, Vec::new()),
    };
    let (platform, go_markers) = fstype::go_detect(ftype, &fingerprint);
    PartitionPlatform {
        partition_id,
        label,
        kind,
        ftype,
        native_platform,
        native_markers,
        platform,
        go_markers,
        filesystem_opened: true,
        bitlocker_locked: false,
        error: None,
    }
}

fn unsupported_partition(partition: &Partition) -> PartitionPlatform {
    PartitionPlatform {
        partition_id: partition.id,
        label: partition_label(partition),
        kind: kind_str(partition.kind).to_owned(),
        ftype: fstype::partition_ftype(partition.kind),
        native_platform: None,
        native_markers: Vec::new(),
        platform: None,
        go_markers: Vec::new(),
        filesystem_opened: false,
        bitlocker_locked: false,
        error: None,
    }
}

fn partition_label(partition: &Partition) -> String {
    partition
        .label
        .clone()
        .unwrap_or_else(|| format!("分区{}", partition.id))
}

// ----- Archive and backup detection ----------------------------------------------

fn detect_archive(
    image: &Arc<EvidenceSession>,
    format: ImageFormat,
    mut warnings: Vec<String>,
    cancel: &CancellationToken,
) -> Result<AutoDetectReport, DetectCancelled> {
    if let Some(info) = image.folder.as_ref().and_then(|folder| folder.ios_info()) {
        ensure_active(cancel)?;
        return Ok(finish(
            image,
            DetectRoute::Archive,
            Vec::new(),
            Some(BackupConclusion {
                backup_type: "iosbackup".into(),
                tool: "iTunes/Finder/MobileSync 备份".into(),
                platform: EvidencePlatform::Ios,
                manufactor: Some("apple".into()),
                features: vec!["Manifest.plist + Manifest.db".into()],
                needs_password: info.locked,
            }),
            Some("apple".into()),
            warnings,
        ));
    }
    let roots = match fs_tree::children_for_image(image, "root") {
        Ok(roots) => roots,
        Err(err) => {
            warnings.push(format!("open img failed: {err}"));
            Vec::new()
        }
    };
    let kind = match serde_json::to_value(format) {
        Ok(serde_json::Value::String(name)) => name,
        _ => "archive".to_owned(),
    };
    // Run ungated platform checks on the synthetic root. Tar or ZIP phone extractions often contain
    // data/system.
    let mut partitions = Vec::new();
    let mut entries = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        ensure_active(cancel)?;
        let partition_id = u8::try_from(index).unwrap_or(u8::MAX);
        if let Some(path) = archive_ios_marker(image, &root.id, cancel)? {
            ensure_active(cancel)?;
            return Ok(finish(
                image,
                DetectRoute::Archive,
                vec![PartitionPlatform {
                    partition_id,
                    label: root.name.clone(),
                    kind,
                    ftype: None,
                    native_platform: None,
                    native_markers: Vec::new(),
                    platform: Some(EvidencePlatform::Ios),
                    go_markers: vec![MarkerCheck {
                        path,
                        present: true,
                    }],
                    filesystem_opened: true,
                    bitlocker_locked: false,
                    error: None,
                }],
                None,
                Some("apple".into()),
                warnings,
            ));
        }
        partitions.push(probe_root(
            image,
            root.id.clone(),
            partition_id,
            root.name.clone(),
            kind.clone(),
            None,
        ));
        collect_entries(image, &root.id, &mut entries, &mut warnings, cancel)?;
    }
    let huaweicheck = read_huaweicheck(image, &entries);
    let relative: Vec<String> = entries.into_iter().map(|(_, path)| path).collect();
    let backup = backup::detect_archive_backup(&relative, huaweicheck.as_deref());
    Ok(finish(
        image,
        DetectRoute::Archive,
        partitions,
        backup,
        None,
        warnings,
    ))
}

/// Extractors may place the filesystem below one directory alongside their own metadata.
fn archive_ios_marker(
    image: &Arc<EvidenceSession>,
    root_id: &str,
    cancel: &CancellationToken,
) -> Result<Option<String>, DetectCancelled> {
    let is_ios_root = |node_id: &str| {
        let fs = Fingerprint::new(Arc::clone(image), node_id.to_owned());
        match os_detect::detect_apple_system(&fs) {
            Ok(detected) => detected.is_some_and(|os| os.family == OsFamily::Ios),
            Err(error) => {
                tracing::debug!(node_id, "iOS filesystem probe: {error:#}");
                false
            }
        }
    };
    if is_ios_root(root_id) {
        return Ok(Some(SYSTEM_VERSION_PLIST.to_owned()));
    }
    let children = match fs_tree::children_for_image(image, root_id) {
        Ok(children) => children,
        Err(_) => return Ok(None), // The ordinary root probe reports listing errors.
    };
    for child in children
        .into_iter()
        .filter(|child| child.kind == NodeKind::Dir && !child.deleted)
        .take(MAX_NESTED_SYSTEM_ROOTS)
    {
        ensure_active(cancel)?;
        if is_ios_root(&child.id) {
            return Ok(Some(format!("/{}{SYSTEM_VERSION_PLIST}", child.name)));
        }
    }
    Ok(None)
}

/// Walk archive entries breadth first, retaining the root ID so marker files can be read back.
fn collect_entries(
    image: &Arc<EvidenceSession>,
    root_id: &str,
    entries: &mut Vec<(String, String)>,
    warnings: &mut Vec<String>,
    cancel: &CancellationToken,
) -> Result<(), DetectCancelled> {
    let mut queue: VecDeque<(String, String, usize)> = VecDeque::new();
    queue.push_back((root_id.to_owned(), String::new(), 0));
    while let Some((node_id, prefix, depth)) = queue.pop_front() {
        ensure_active(cancel)?;
        if entries.len() >= ARCHIVE_WALK_MAX_ENTRIES {
            warnings.push(format!(
                "archive walk truncated at {ARCHIVE_WALK_MAX_ENTRIES} entries"
            ));
            return Ok(());
        }
        let children = match fs_tree::children_for_image(image, &node_id) {
            Ok(children) => children,
            Err(err) => {
                warnings.push(format!("list {node_id}: {err}"));
                continue;
            }
        };
        for child in children {
            let path = if prefix.is_empty() {
                child.name.clone()
            } else {
                format!("{prefix}/{}", child.name)
            };
            if child.kind == NodeKind::Dir && depth + 1 < ARCHIVE_WALK_MAX_DEPTH {
                queue.push_back((child.id.clone(), path.clone(), depth + 1));
            }
            entries.push((root_id.to_owned(), path));
            if entries.len() >= ARCHIVE_WALK_MAX_ENTRIES {
                break;
            }
        }
    }
    Ok(())
}

/// Read the text of `huaweicheck.json` if it is present in the package.
fn read_huaweicheck(image: &Arc<EvidenceSession>, entries: &[(String, String)]) -> Option<String> {
    let (root_id, path) = entries
        .iter()
        .find(|(_, path)| path.rsplit('/').next() == Some("huaweicheck.json"))?;
    let fingerprint = Fingerprint::new(Arc::clone(image), root_id.clone());
    match fingerprint.read_limited(path, HUAWEI_CHECK_READ_CAP) {
        Ok(Some(bytes)) => Some(String::from_utf8_lossy_owned(bytes)),
        Ok(None) => None,
        Err(err) => {
            tracing::debug!("autodetect: read huaweicheck.json: {err}");
            None
        }
    }
}

// ----- Aggregation and completion ------------------------------------------------

/// Choose the primary platform and build the platform list. Prefer a partition where strict
/// matching and platform checks agree, then the first platform-check match, then the first strict
/// match.
pub fn aggregate_platforms(
    partitions: &[PartitionPlatform],
) -> (Option<EvidencePlatform>, Vec<EvidencePlatform>) {
    let mut platforms = Vec::new();
    for partition in partitions {
        for candidate in [partition.platform, partition.native_platform]
            .into_iter()
            .flatten()
        {
            if !platforms.contains(&candidate) {
                platforms.push(candidate);
            }
        }
    }
    let anchored = partitions
        .iter()
        .find(|partition| {
            partition.native_platform.is_some() && partition.platform == partition.native_platform
        })
        .and_then(|partition| partition.platform);
    let go_first = partitions.iter().find_map(|partition| partition.platform);
    let native_first = partitions
        .iter()
        .find_map(|partition| partition.native_platform);
    (anchored.or(go_first).or(native_first), platforms)
}

fn finish(
    image: &EvidenceSession,
    route: DetectRoute,
    partitions: Vec<PartitionPlatform>,
    backup: Option<BackupConclusion>,
    route_manufactor: Option<String>,
    mut warnings: Vec<String>,
) -> AutoDetectReport {
    let (mut platform, mut platforms) = aggregate_platforms(&partitions);
    // If the root already identifies a computer, server, or drone, keep that platform. Linux
    // `var/backups`, an AOSP `SharedStorageBackup` under a DJI tree, and stray `info.xml` files in
    // system trees do not make them phone backups. Backup findings can still refine phone
    // platforms.
    let backup = match (backup, platform) {
        (Some(clues), Some(system)) if !system.is_phone() => {
            warnings.push(format!(
                "{} root: ignored backup clues of {}: {}",
                system.as_str(),
                clues.tool,
                clues.features.join("; ")
            ));
            None
        }
        (backup, _) => backup,
    };
    let mut manufactor = route_manufactor;
    // The drone platform currently requires the DJI aircraft fingerprint.
    if platform == Some(EvidencePlatform::Drone) {
        manufactor = Some("dji".to_owned());
    }
    let evidence_type = match (&backup, route) {
        (Some(backup), _) => {
            platform = Some(backup.platform);
            if !platforms.contains(&backup.platform) {
                platforms.insert(0, backup.platform);
            }
            manufactor = backup.manufactor.clone().or(manufactor);
            if backup.needs_password {
                warnings.push("未预填密码或密码错误".to_owned());
            }
            backup.backup_type.clone()
        }
        (None, DetectRoute::PhoneImage) => {
            if platform.is_none() {
                platform = Some(EvidencePlatform::Android);
                platforms.push(EvidencePlatform::Android);
            }
            EVIDENCE_TYPE_DISK.to_owned()
        }
        (None, DetectRoute::DiskImage) => EVIDENCE_TYPE_DISK.to_owned(),
        (None, DetectRoute::Archive) => EVIDENCE_TYPE_ARCHIVE.to_owned(),
    };
    if platform.is_none() {
        warnings.push("PlatformIsEmpty".to_owned());
    }
    AutoDetectReport {
        image_id: image.id.to_string(),
        route,
        platform,
        platforms,
        evidence_type,
        is_backup: backup.is_some(),
        display_platform_name: backup::gen_display_platform_name(
            platform,
            manufactor.as_deref(),
            backup.as_ref(),
        ),
        friend_platform_name: backup::gen_friend_platform_name(platform),
        manufactor,
        partitions,
        backup,
        warnings,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeSet;

    use crate::core::analysis::identify::os_detect::OsFingerprint;

    /// In-memory filesystem with paths normalized to a leading slash. Registering a file creates
    /// missing parent directories.
    #[derive(Default)]
    pub struct MockFs {
        files: BTreeSet<String>,
        dirs: BTreeSet<String>,
    }

    impl MockFs {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn with_dirs(mut self, paths: &[&str]) -> Self {
            for path in paths {
                let path = normalize(path);
                self.register_parents(&path);
                self.dirs.insert(path);
            }
            self
        }

        pub fn with_files(mut self, paths: &[&str]) -> Self {
            for path in paths {
                let path = normalize(path);
                self.register_parents(&path);
                self.files.insert(path);
            }
            self
        }

        fn register_parents(&mut self, path: &str) {
            let mut current = path;
            while let Some(index) = current.rfind('/') {
                if index == 0 {
                    break;
                }
                current = &current[..index];
                self.dirs.insert(current.to_owned());
            }
        }
    }

    impl OsFingerprint for MockFs {
        fn read(&self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(self.files.contains(&normalize(path)).then(Vec::new))
        }

        fn exists(&self, path: &str) -> anyhow::Result<bool> {
            let key = normalize(path);
            Ok(self.files.contains(&key) || self.dirs.contains(&key))
        }

        fn is_dir(&self, path: &str) -> anyhow::Result<bool> {
            Ok(self.dirs.contains(&normalize(path)))
        }
    }

    fn normalize(path: &str) -> String {
        format!("/{}", path.replace('\\', "/").trim_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_routes_preserve_ipc_and_stored_fact_values() {
        assert_eq!(
            serde_json::to_value([
                DetectRoute::DiskImage,
                DetectRoute::Archive,
                DetectRoute::PhoneImage,
            ])
            .expect("serialize detection routes"),
            serde_json::json!(["disk_image", "archive", "phone_image"])
        );
    }

    fn partition(
        id: u8,
        native: Option<EvidencePlatform>,
        go: Option<EvidencePlatform>,
    ) -> PartitionPlatform {
        PartitionPlatform {
            partition_id: id,
            label: format!("分区{id}"),
            kind: "ntfs".into(),
            ftype: Some(fstype::FTYPE_NTFS),
            native_platform: native,
            native_markers: Vec::new(),
            platform: go,
            go_markers: Vec::new(),
            filesystem_opened: true,
            bitlocker_locked: false,
            error: None,
        }
    }

    #[test]
    fn platform_serialises_to_reference_words() {
        for (platform, word) in [
            (EvidencePlatform::Android, "android"),
            (EvidencePlatform::Ios, "ios"),
            (EvidencePlatform::Windows, "windows"),
            (EvidencePlatform::MacOs, "macos"),
            (EvidencePlatform::Linux, "linux"),
            (EvidencePlatform::Harmony, "harmony"),
            (EvidencePlatform::HuaweiHmos, "huaweihmos"),
            (EvidencePlatform::OtherMobile, "othermobile"),
            (EvidencePlatform::Drone, "drone"),
        ] {
            assert_eq!(platform.as_str(), word);
            assert_eq!(
                serde_json::to_string(&platform).expect("serialize"),
                format!("\"{word}\"")
            );
        }
    }

    #[test]
    fn aggregate_prefers_system_partition_agreed_by_both_layers() {
        // Partition 1 is identified as Linux by platform checks alone, as a data disk with
        // etc/issue might be. Partition 2 is a Windows system disk confirmed by both the C++ strict
        // match and Go check.
        let partitions = vec![
            partition(1, None, Some(EvidencePlatform::Linux)),
            partition(
                2,
                Some(EvidencePlatform::Windows),
                Some(EvidencePlatform::Windows),
            ),
        ];
        let (platform, platforms) = aggregate_platforms(&partitions);
        assert_eq!(platform, Some(EvidencePlatform::Windows));
        assert_eq!(
            platforms,
            vec![EvidencePlatform::Linux, EvidencePlatform::Windows]
        );
    }

    #[test]
    fn folder_evidence_takes_the_archive_route_until_cancelled() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("notes.txt"), b"evidence").expect("write fixture");
        let image = Arc::new(EvidenceSession::open(temp.path()).expect("open folder evidence"));

        let report = detect_image(&image, &CancellationToken::new()).expect("detect folder");
        assert_eq!(
            (report.route, report.platform, report.evidence_type.as_str()),
            (DetectRoute::Archive, None, EVIDENCE_TYPE_ARCHIVE)
        );

        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(detect_image(&image, &cancel), Err(DetectCancelled));
    }

    fn folder_report(files: &[&str], directories: &[&str]) -> AutoDetectReport {
        let temp = tempfile::tempdir().expect("tempdir");
        for directory in directories {
            std::fs::create_dir_all(temp.path().join(directory)).expect("fixture directory");
        }
        for file in files {
            let path = temp.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture parent");
            std::fs::write(path, b"fixture").expect("fixture file");
        }
        let image = Arc::new(EvidenceSession::open(temp.path()).expect("open folder evidence"));
        detect_image(&image, &CancellationToken::new()).expect("detect folder")
    }

    #[test]
    fn archive_root_system_outranks_backup_clues() {
        // A Debian root filesystem contains `var/backups`. Detect Linux in this case.
        let report = folder_report(
            &["etc/issue", "boot/vmlinuz"],
            &["bin", "home", "usr/bin", "var/backups"],
        );
        assert_eq!(
            (
                report.platform,
                report.platforms.clone(),
                report.evidence_type.as_str(),
                report.is_backup,
                report.backup.is_none(),
            ),
            (
                Some(EvidencePlatform::Linux),
                vec![EvidencePlatform::Linux],
                EVIDENCE_TYPE_ARCHIVE,
                false,
                true,
            )
        );
        assert!(
            report.warnings.iter().any(|warning| warning
                .starts_with("linux root: ignored backup clues")
                && warning.contains("var/backups")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn backup_clues_still_decide_archives_without_a_system() {
        let report = folder_report(&["MIUI/backup/AllBackup/contacts.bak"], &[]);
        assert_eq!(
            (
                report.platform,
                report.is_backup,
                report.manufactor.as_deref(),
                report.evidence_type.as_str(),
            ),
            (
                Some(EvidencePlatform::Android),
                true,
                Some("xiaomi"),
                backup::BACKUP_TYPE_GENERIC,
            )
        );
    }

    #[test]
    fn ios_filesystem_zip_outranks_backup_keywords() {
        use std::{fs::File, io::Write};

        use zip::{write::SimpleFileOptions, ZipWriter};

        let temp = tempfile::tempdir().expect("tempdir");
        for (name, root, product, expected) in [
            (
                "wrapped",
                "filesystem1/",
                "iPhone OS",
                EvidencePlatform::Ios,
            ),
            ("direct", "", "iPadOS", EvidencePlatform::Ios),
            ("macos", "filesystem1/", "macOS", EvidencePlatform::Android),
        ] {
            let path = temp.path().join(format!("{name}.zip"));
            let mut zip = ZipWriter::new(File::create(&path).expect("create ZIP"));
            let options = SimpleFileOptions::default();
            zip.start_file(
                format!("{root}System/Library/CoreServices/SystemVersion.plist"),
                options,
            )
            .expect("version member");
            let mut version = plist::Dictionary::new();
            version.insert("ProductName".into(), product.into());
            version.insert("ProductVersion".into(), "26.0".into());
            version.insert("ProductBuildVersion".into(), "23A100".into());
            plist::Value::Dictionary(version)
                .to_writer_binary(&mut zip)
                .expect("write binary plist");
            zip.start_file("metadata1/metadata.msgpack", options)
                .expect("companion member");
            zip.start_file(
                format!("{root}Applications/ios-android-backup.txt"),
                options,
            )
            .expect("conflicting member");
            zip.write_all(b"fixture").expect("write conflicting member");
            zip.finish().expect("finish ZIP");

            let image = Arc::new(EvidenceSession::open(path).expect("open ZIP evidence"));
            let report = detect_image(&image, &CancellationToken::new()).expect("detect ZIP");
            assert_eq!(report.platform, Some(expected), "{name}");
            if expected == EvidencePlatform::Ios {
                assert_eq!(
                    (
                        report.route,
                        report.manufactor.as_deref(),
                        report.evidence_type.as_str(),
                        report.is_backup
                    ),
                    (
                        DetectRoute::Archive,
                        Some("apple"),
                        EVIDENCE_TYPE_ARCHIVE,
                        false
                    ),
                    "{name}"
                );

                let systems = super::super::systems::discover(&image);
                assert_eq!(systems.len(), 1, "{name}");
                assert_eq!(
                    (
                        systems[0].family.as_str(),
                        systems[0].product.as_str(),
                        systems[0].version.as_deref()
                    ),
                    ("ios", product, Some("26.0")),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn unlocked_container_is_probed_through_its_plaintext_view() {
        use crate::core::evidence::image::DiskImage;

        let fixture = |name: &str| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/encrypted")
                .join(name)
        };
        let image = Arc::new(EvidenceSession::from(
            DiskImage::open(fixture("luks1.img")).expect("open LUKS container"),
        ));
        let probed = |image: &Arc<EvidenceSession>| {
            detect_image(image, &CancellationToken::new())
                .expect("detect")
                .partitions
                .into_iter()
                .map(|partition| (partition.kind, partition.filesystem_opened))
                .collect::<Vec<_>>()
        };
        assert_eq!(probed(&image), vec![("luks".to_owned(), false)]);
        image
            .attach_decrypted_partition(
                0,
                DiskImage::open(fixture("plain.img")).expect("open plaintext"),
                crate::core::evidence::crypto::credential::EncryptionScheme::Luks,
                CancellationToken::new(),
            )
            .expect("attach plaintext view");
        assert_eq!(probed(&image), vec![("fat12".to_owned(), true)]);
    }

    #[test]
    fn platform_words_round_trip_and_phone_platforms_are_marked() {
        for platform in EvidencePlatform::ALL {
            assert_eq!(
                EvidencePlatform::from_word(platform.as_str()),
                Some(platform)
            );
        }
        assert_eq!(EvidencePlatform::from_word("auto"), None);
        let phones: Vec<EvidencePlatform> = EvidencePlatform::ALL
            .into_iter()
            .filter(|platform| platform.is_phone())
            .collect();
        assert_eq!(
            phones,
            vec![
                EvidencePlatform::Android,
                EvidencePlatform::Ios,
                EvidencePlatform::Harmony,
                EvidencePlatform::HuaweiHmos,
                EvidencePlatform::OtherMobile,
            ]
        );
    }

    #[test]
    fn aggregate_falls_back_to_first_go_then_native_hit() {
        let go_only = vec![
            partition(1, None, None),
            partition(2, None, Some(EvidencePlatform::Android)),
        ];
        assert_eq!(
            aggregate_platforms(&go_only).0,
            Some(EvidencePlatform::Android)
        );
        let native_only = vec![partition(1, Some(EvidencePlatform::Linux), None)];
        assert_eq!(
            aggregate_platforms(&native_only),
            (Some(EvidencePlatform::Linux), vec![EvidencePlatform::Linux])
        );
        assert_eq!(
            aggregate_platforms(&[partition(1, None, None)]),
            (None, Vec::new())
        );
    }
}
