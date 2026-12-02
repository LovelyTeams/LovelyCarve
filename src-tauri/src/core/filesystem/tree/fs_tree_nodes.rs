use std::sync::Arc;

use crate::core::evidence::image::{Partition, PartitionKind};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};
use crate::core::filesystem::unalloc::{self, VolumeFree};
use crate::core::filesystem::volumes::ext4::{Ext4Source, Ext4Volume};
use crate::core::filesystem::volumes::fat::FatVolume;
use crate::core::filesystem::volumes::fat_deleted::open_geom;
use crate::core::filesystem::volumes::hfsplus::HfsPlusVolume;
use crate::core::filesystem::volumes::ufs::UfsVolume;

/// FAT on-disk metadata structures surfaced as readable virtual files at the
/// partition root: `$DBR` (the
/// boot sector / DOS Boot Record at sector 0), `$FAT1`, and `$FAT2` (the FAT
/// tables). Backed by the `sysfile:` byte-range scheme so reads / hex / stat
/// land straight on the image. Empty for non-FAT partitions or when the
/// geometry cannot be parsed.
pub(crate) fn fat_system_nodes(image: &Arc<EvidenceSession>, partition: &Partition) -> Vec<FsNode> {
    if !matches!(
        partition.kind,
        PartitionKind::Fat32 | PartitionKind::Fat12 | PartitionKind::Fat16
    ) {
        return Vec::new();
    }
    let base = partition.start_lba * image.sector_size as u64;
    let Ok(geom) = open_geom(image, base) else {
        return Vec::new();
    };
    let bps = u64::from(geom.bytes_per_sector);
    let fat_len = u64::from(geom.sectors_per_fat) * bps;
    let fat1_off = base + u64::from(geom.reserved_sectors) * bps;
    let part_id = partition.id;
    let make = |name: &str, offset: u64, len: u64| FsNode {
        id: format!("sysfile:part:{part_id}:0x{offset:x}:0x{len:x}"),
        name: name.to_string(),
        parent_id: Some(format!("part:{part_id}")),
        kind: NodeKind::File,
        size: len,
        deleted: false,
        inode: None,
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    };
    let mut nodes = vec![make("$DBR", base, bps), make("$FAT1", fat1_off, fat_len)];
    if geom.num_fats >= 2 {
        nodes.push(make("$FAT2", fat1_off + fat_len, fat_len));
    }
    nodes
}

/// Filesystem-level unallocated-clusters virtual files for `partition`. The clusters
/// the filesystem does not allocate to any file, surfaced as sibling nodes to
/// the real files.
///
/// The per-kind decision is exhaustive so a new [`PartitionKind`] forces a
/// choice here: produce nodes (and how precisely) or skip. Kinds with no
/// physical unallocated concept (LVM — handled at VG level; BitLocker — locked
/// container; read-only SquashFS/CDFS; logical Extended/aggregate; the
/// non-filesystem markers) return an empty list.
///
/// A member device of a multi-device filesystem has none of its own: the
/// volume that opens the filesystem lists one node per member device.
pub(crate) fn fs_unalloc_nodes(image: &Arc<EvidenceSession>, partition: &Partition) -> Vec<FsNode> {
    if !partition.opens_volume() {
        return Vec::new();
    }
    let sector_size = image.sector_size as u64;
    let part_offset = partition.start_lba * sector_size;
    let part_len = partition.length_lba * sector_size;

    // Per-kind precision: filesystems whose free count / allocation map we can
    // read cheaply report it exactly; the rest fall back to `WholeVolume` (one
    // approximate node spanning the partition). Kinds that should never carry
    // an FS-level unallocated node return `None`. A volume that fails to open
    // or report degrades to `WholeVolume` rather than vanishing.
    let free: Option<VolumeFree> = match partition.kind {
        PartitionKind::HfsPlus | PartitionKind::HfsX => Some(
            HfsPlusVolume::open(Arc::clone(image), partition)
                .and_then(|vol| vol.free_bytes())
                .map(VolumeFree::FreeBytes)
                .unwrap_or(VolumeFree::WholeVolume),
        ),
        PartitionKind::Ufs => Some(
            UfsVolume::open(Arc::clone(image), partition)
                .and_then(|vol| vol.free_bytes())
                .map(VolumeFree::FreeBytes)
                .unwrap_or(VolumeFree::WholeVolume),
        ),
        PartitionKind::Fat32 | PartitionKind::Fat12 | PartitionKind::Fat16 => Some(
            FatVolume::open(Arc::clone(image), partition)
                .and_then(|vol| vol.free_bytes())
                .map(VolumeFree::FreeBytes)
                .unwrap_or(VolumeFree::WholeVolume),
        ),
        PartitionKind::Ext4 => Some(
            Ext4Volume::open(
                Arc::clone(image),
                Ext4Source::Partition(partition.id),
                part_offset,
                part_len,
                format!("part:{}", partition.id),
            )
            .and_then(|vol| vol.free_bytes())
            .map(VolumeFree::FreeBytes)
            .unwrap_or(VolumeFree::WholeVolume),
        ),
        // Still approximate (no cheap free map exposed yet — phase 3 continues):
        PartitionKind::Btrfs
        | PartitionKind::ExFat
        | PartitionKind::ApfsContainer
        | PartitionKind::Xfs
        | PartitionKind::Zfs
        | PartitionKind::Ntfs
        | PartitionKind::Refs => Some(VolumeFree::WholeVolume),
        // No FS-level unallocated node:
        // - Lvm: free PE space is surfaced at the VG level (`vg_unalloc_nodes`)
        // - Bitlocker: locked container; unlocked, its plaintext view handles its own
        // - Cdfs / Squashfs: read-only packed images, no allocation pool
        // - Extended / Apm / Bsd / Mdadm / Luks / Swap / BiosBoot: containers /
        //   non-filesystem regions with no per-file allocation to complement
        // - Unknown: unrecognised, nothing reliable to compute
        PartitionKind::Lvm
        | PartitionKind::Bitlocker
        | PartitionKind::Cdfs
        | PartitionKind::Squashfs
        | PartitionKind::Cramfs
        | PartitionKind::Ubifs
        | PartitionKind::Jffs2
        | PartitionKind::Yaffs2
        | PartitionKind::Yaffs1
        | PartitionKind::Erofs
        | PartitionKind::F2fs
        | PartitionKind::Qnx4
        | PartitionKind::Qnx6
        | PartitionKind::QnxEtfs
        | PartitionKind::QnxEfs
        | PartitionKind::Udf
        | PartitionKind::Hfs
        | PartitionKind::Mfs
        | PartitionKind::Littlefs
        | PartitionKind::Spiffs
        | PartitionKind::Hammer
        | PartitionKind::Hammer2
        | PartitionKind::Jfs
        | PartitionKind::Reiserfs
        | PartitionKind::Reiser4
        | PartitionKind::Amiga
        | PartitionKind::Befs
        | PartitionKind::Gfs1
        | PartitionKind::Gfs2
        | PartitionKind::Ocfs1
        | PartitionKind::Ocfs2
        | PartitionKind::Nilfs2
        | PartitionKind::Bcachefs
        | PartitionKind::Vmfs
        | PartitionKind::Hpfs
        | PartitionKind::Vxfs
        | PartitionKind::AixJfs
        | PartitionKind::UnixwareBfs
        | PartitionKind::Xdvdfs
        | PartitionKind::Fatx
        | PartitionKind::Minix
        | PartitionKind::Minifs
        | PartitionKind::Romfs
        | PartitionKind::Ubi
        | PartitionKind::Extended
        | PartitionKind::Apm
        | PartitionKind::Bsd
        | PartitionKind::Mdadm
        | PartitionKind::Filevault
        | PartitionKind::Luks
        | PartitionKind::Swap
        | PartitionKind::BiosBoot
        | PartitionKind::Unknown => None,
    };

    let Some(free) = free else {
        return Vec::new();
    };
    let members: Vec<(u64, u64)> = image
        .partitions
        .iter()
        .filter(|member| member.member_of == Some(partition.id))
        .map(|member| {
            (
                member.start_lba * sector_size,
                member.length_lba * sector_size,
            )
        })
        .collect();
    fs_unalloc_nodes_from_free(partition.id, part_offset, part_len, &members, free)
}

/// Turn a [`VolumeFree`] report into one or more unallocated-clusters nodes. Exact
/// (`Allocated`) reports yield one node per free segment; coarse reports yield
/// a single node spanning the partition with the best `size` available, and
/// a whole-volume report covers each `members` device range as well.
fn fs_unalloc_nodes_from_free(
    part_id: u8,
    part_offset: u64,
    part_len: u64,
    members: &[(u64, u64)],
    free: VolumeFree,
) -> Vec<FsNode> {
    let make = |offset: u64, len: u64, size: u64, multi: Option<usize>| {
        let name = match multi {
            Some(idx) => format!("$未分配簇{}", idx + 1),
            None => "$未分配簇".to_string(),
        };
        FsNode {
            id: format!("unalloc:part:{part_id}:0x{offset:x}:0x{len:x}"),
            name,
            parent_id: Some(format!("part:{part_id}")),
            kind: NodeKind::File,
            size,
            deleted: false,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        }
    };

    match free {
        VolumeFree::Allocated(occupied) => {
            let segments =
                unalloc::free_intervals(part_offset, part_len, &occupied, unalloc::MIN_DISK_GAP);
            let multi = segments.len() > 1;
            segments
                .into_iter()
                .enumerate()
                .map(|(idx, (offset, len))| make(offset, len, len, multi.then_some(idx)))
                .collect()
        }
        // Exact free total, unknown layout: one node over the whole partition,
        // but `size` reports the true free byte count.
        VolumeFree::FreeBytes(free_bytes) => {
            vec![make(part_offset, part_len, free_bytes, None)]
        }
        // No bitmap: one node over the whole partition; `size` is the whole
        // volume (an upper bound — the name is left plain, the size is honest
        // about being the partition span rather than a measured free count).
        // A multi-device filesystem spans every member device.
        VolumeFree::WholeVolume => {
            let multi = !members.is_empty();
            std::iter::once((part_offset, part_len))
                .chain(members.iter().copied())
                .enumerate()
                .map(|(idx, (offset, len))| make(offset, len, len, multi.then_some(idx)))
                .collect()
        }
    }
}

/// Build virtual nodes for gaps between detected partitions (and the image
/// tail). Pure interval arithmetic over the partition table — no filesystem
/// parsing — so it works on every image format. Gaps shorter than
/// [`unalloc::MIN_DISK_GAP`] are dropped so partition-alignment slivers and the
/// GPT backup header don't add noise nodes.
pub(crate) fn disk_gap_nodes(image: &Arc<EvidenceSession>) -> Vec<FsNode> {
    let sector_size = image.sector_size as u64;
    let occupied: Vec<(u64, u64)> = image
        .partitions
        .iter()
        .map(|partition| {
            (
                partition.start_lba * sector_size,
                partition.length_lba * sector_size,
            )
        })
        .collect();
    unalloc::free_intervals(0, image.len(), &occupied, unalloc::MIN_DISK_GAP)
        .into_iter()
        .enumerate()
        .map(|(idx, (offset, len))| FsNode {
            id: format!("diskgap:0x{offset:x}:0x{len:x}"),
            name: format!("未使用空间{}", idx + 1),
            parent_id: None,
            kind: NodeKind::File,
            size: len,
            deleted: false,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        })
        .collect()
}

/// The evidence-root entry of `partition`: a browsable `part:N` volume, or an
/// `unsupported:N` leaf for kinds without a reader and for member devices of
/// a filesystem another partition opens.
pub(crate) fn partition_node(image: &Arc<EvidenceSession>, partition: &Partition) -> FsNode {
    let supported = partition.opens_volume()
        && matches!(
            partition.kind,
            PartitionKind::Ext4
            | PartitionKind::Btrfs
            | PartitionKind::Fat32
            | PartitionKind::Fat12
            | PartitionKind::Fat16
            | PartitionKind::ExFat
            | PartitionKind::Cdfs
            | PartitionKind::Squashfs
            | PartitionKind::Cramfs
            | PartitionKind::Ubifs
            | PartitionKind::Jffs2
            | PartitionKind::Yaffs2
            | PartitionKind::Yaffs1
            | PartitionKind::Erofs
            | PartitionKind::F2fs
            | PartitionKind::Qnx4
            | PartitionKind::Qnx6
            | PartitionKind::QnxEtfs
            | PartitionKind::QnxEfs
            | PartitionKind::Udf
            | PartitionKind::Hfs
            | PartitionKind::Mfs
            | PartitionKind::Littlefs
            | PartitionKind::Spiffs
            | PartitionKind::Hammer
            | PartitionKind::Hammer2
            | PartitionKind::Jfs
            | PartitionKind::Reiserfs
            | PartitionKind::Reiser4
            | PartitionKind::Amiga
            | PartitionKind::Befs
            | PartitionKind::Gfs1
            | PartitionKind::Gfs2
            | PartitionKind::Ocfs1
            | PartitionKind::Ocfs2
            | PartitionKind::Nilfs2
            | PartitionKind::Bcachefs
            | PartitionKind::Vmfs
            | PartitionKind::Hpfs
            | PartitionKind::Vxfs
            | PartitionKind::AixJfs
            | PartitionKind::UnixwareBfs
            | PartitionKind::Xdvdfs
            | PartitionKind::Fatx
            | PartitionKind::Minix
            | PartitionKind::Minifs
            | PartitionKind::Romfs
            | PartitionKind::Ubi
            | PartitionKind::ApfsContainer
            | PartitionKind::HfsPlus
            | PartitionKind::HfsX
            | PartitionKind::Lvm
            | PartitionKind::Ntfs
            | PartitionKind::Refs
            | PartitionKind::Ufs
            | PartitionKind::Xfs
            | PartitionKind::Zfs
            // Unknown volumes remain expandable so the LPP manager can lazily
            // probe external filesystem parsers when the user opens them.
            | PartitionKind::Unknown
        );
    FsNode {
        id: if supported {
            format!("part:{}", partition.id)
        } else {
            format!("unsupported:{}", partition.id)
        },
        name: crate::core::common::navigation_name::volume_name(
            &partition
                .label
                .clone()
                .unwrap_or_else(|| partition_name(partition)),
        ),
        parent_id: None,
        kind: if supported {
            NodeKind::Dir
        } else {
            NodeKind::Unallocated
        },
        size: partition.length_lba * image.sector_size as u64,
        deleted: false,
        inode: None,
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    }
}

fn partition_name(partition: &Partition) -> String {
    // Keep only the number in the navigation name. Partition cards and details already show
    // filesystem type and geometry, such as starting LBA, and repeating them would lengthen paths
    // and breadcrumbs. Prefer a GPT volume label when available. See partition_node.
    format!("分区{}", partition.id)
}
