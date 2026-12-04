//! Unified filesystem dispatch: a real `Volume` trait + a `&'static`
//! `FsAdapter` registry, mirroring the `PARSERS` table in
//! [`crate::core::evidence::partitions`].
//!
//! Before this module, `fs_tree` carried five hand-written `parse_<fs>_id`
//! ladders (one per operation: children / read / stat / stream, plus the
//! `FsSession` fast path) that every new filesystem had to be threaded
//! through. Here each filesystem is one [`FsAdapter`] that knows how to open a
//! [`Volume`] for a node id, and one boxed [`Volume`] that serves the four
//! operations. The free dispatchers in `fs_tree` collapse to "front-guards +
//! [`dispatch`]".
//!
//! Behaviour is intentionally identical to the old ladders: each adapter wraps
//! the very same `open_<fs>_source` + per-volume methods, in the same order
//! (`ADAPTERS`), with the same kind-checks and error strings. `lvm:` /
//! `part:` ids are routing/synthetic and stay as explicit
//! orchestration in `fs_tree`, never reaching the registry.

mod ntfs;
use ntfs::*;
mod ext4;
use ext4::*;
mod btrfs;
use btrfs::*;
mod zfs;
use zfs::*;
mod refs;
use refs::*;
mod yaffs2;
use yaffs2::Yaffs2Adapter;

use std::sync::Arc;

use anyhow::Result;

use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{
    detect_mime_bytes, ntfs_deleted_snapshot_for_listing, open_ntfs_for_source, shannon_entropy,
    ChildrenOptions, FsDataRun, FsNode, FsStat, NodeKind,
};
use crate::core::filesystem::volumes::apfs::{open_apfs_source, parse_apfs_id};
use crate::core::filesystem::volumes::btrfs::{open_btrfs_source, parse_btrfs_id};
use crate::core::filesystem::volumes::cdfs::{open_cdfs_source, parse_cdfs_id};
use crate::core::filesystem::volumes::exfat::{open_exfat_source, parse_exfat_id};
use crate::core::filesystem::volumes::ext4::{canonical_ext4_id, parse_ext4_id};
use crate::core::filesystem::volumes::fat::{open_fat_source, parse_fat_id};
use crate::core::filesystem::volumes::hfsplus::{open_hfsplus_source, parse_hfsplus_id};
use crate::core::filesystem::volumes::jffs2::{open_jffs2_source, parse_jffs2_id};
use crate::core::filesystem::volumes::minifs::{open_minifs_source, parse_minifs_id};
use crate::core::filesystem::volumes::ntfs::NtfsSource;
use crate::core::filesystem::volumes::ntfs::{parse_ntfs_ads_id, parse_ntfs_id, NtfsVolume};
use crate::core::filesystem::volumes::refs::{parse_refs_id, parse_refs_snap_id};
use crate::core::filesystem::volumes::rom_images::{
    open_aix_jfs_source, open_hpfs_source, open_vxfs_source, parse_aix_jfs_id, parse_hpfs_id,
    parse_vxfs_id,
};
use crate::core::filesystem::volumes::rom_images::{
    open_amiga_source, open_bcachefs_source, open_befs_source, open_cramfs_source,
    open_erofs_source, open_f2fs_source, open_gfs1_source, open_gfs2_source, open_hfs_source,
    open_jfs_source, open_minix_source, open_nilfs2_source, open_ocfs1_source, open_ocfs2_source,
    open_qnx4_source, open_qnx6_source, open_qnxefs_source, open_qnxetfs_source,
    open_reiser4_source, open_reiserfs_source, open_romfs_source, open_udf_source, parse_amiga_id,
    parse_bcachefs_id, parse_befs_id, parse_cramfs_id, parse_erofs_id, parse_f2fs_id,
    parse_gfs1_id, parse_gfs2_id, parse_hfs_id, parse_jfs_id, parse_minix_id, parse_nilfs2_id,
    parse_ocfs1_id, parse_ocfs2_id, parse_qnx4_id, parse_qnx6_id, parse_qnxefs_id,
    parse_qnxetfs_id, parse_reiser4_id, parse_reiserfs_id, parse_romfs_id, parse_udf_id,
};
use crate::core::filesystem::volumes::rom_images::{
    open_fatx_source, open_hammer2_source, open_hammer_source, open_littlefs_source,
    open_mfs_source, open_spiffs_source, open_unixware_bfs_source, open_xdvdfs_source,
    parse_fatx_id, parse_hammer2_id, parse_hammer_id, parse_littlefs_id, parse_mfs_id,
    parse_spiffs_id, parse_unixware_bfs_id, parse_xdvdfs_id,
};
use crate::core::filesystem::volumes::squashfs::{open_squashfs_source, parse_squashfs_id};
use crate::core::filesystem::volumes::ubi::{open_ubi_source, parse_ubi_id};
use crate::core::filesystem::volumes::ubifs::{open_ubifs_source, parse_ubifs_id};
use crate::core::filesystem::volumes::ufs::{open_ufs_source, parse_ufs_id};
use crate::core::filesystem::volumes::vmfs::{open_vmfs_source, parse_vmfs_id};
use crate::core::filesystem::volumes::xfs::{open_xfs_source, parse_xfs_id};
use crate::core::filesystem::volumes::yaffs2::parse_yaffs2_id;
use crate::core::filesystem::volumes::zfs::{open_zfs_source, parse_zfs_id, ZfsPath};

/// A [`Volume`] read asked for a data stream the file does not have: NTFS
/// metadata files keep only named streams or indexes (`$Secure`,
/// `$Extend\$ObjId`, ...), and an image captured mid-update can hold records
/// left with nothing but their names. Content scans treat the file as empty;
/// readers that must deliver its bytes (preview, hash, export) report it.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct MissingDataStream {
    pub(crate) message: String,
}

/// A positioned reader over one open file: `read_at(offset, buffer)` fills
/// `buffer` from logical `offset` and returns the bytes read, fewer than
/// `buffer.len()` only at end of file. Holes and unwritten ranges read as
/// zeroes; the buffer may hold stale bytes on entry.
pub type RangeRead<'r> = &'r mut dyn FnMut(u64, &mut [u8]) -> Result<usize>;

/// A read-only filesystem volume, addressed by node-id strings. Each method
/// re-parses the id internally so the trait surface stays uniform across the
/// heterogeneous on-disk addressing (NTFS record, ext4 inode, btrfs
/// (subvol,inode), ZFS dataset/file path, plain path). `image` is threaded
/// into `children` because the NTFS deleted-records snapshot needs it and
/// because passing it sidesteps the `&mut self`-vs-`&'a image` borrow conflict
/// in [`crate::core::filesystem::tree::fs_tree::FsSession`].
pub(crate) trait Volume {
    fn children(
        &self,
        image: &Arc<EvidenceSession>,
        id: &str,
        opts: ChildrenOptions,
    ) -> Result<Vec<FsNode>>;
    fn read_file(&self, id: &str, max_bytes: usize) -> Result<Vec<u8>>;
    /// Random-access read of `length` bytes at logical `offset`.
    /// `Ok(None)` means the filesystem has no seekable reader yet and the
    /// caller must fall back to [`Volume::stream_file`] (which costs
    /// O(offset)). Implement this for a filesystem whenever its data map
    /// (extents / runs / cluster chain) allows seeking.
    fn read_range(&self, _id: &str, _offset: u64, _length: usize) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Open the file once and run `run` with a positioned reader over it (see
    /// [`RangeRead`]). `Ok(false)` means the filesystem has no reader that
    /// fills a caller-owned buffer in place, and `run` was not called; the
    /// caller then uses [`Volume::read_range`] or [`Volume::stream_file`].
    /// An error opening the file is returned before `run` is called.
    /// Implement it where the reader can write straight into the buffer, so
    /// a scan that reuses one buffer resolves the file once and neither
    /// allocates nor copies per read.
    fn with_range_reader(
        &self,
        _id: &str,
        _run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<bool> {
        Ok(false)
    }
    /// The byte ranges `(offset, length)` of the file that hold stored data,
    /// ascending and non-overlapping. Every byte outside them reads as zero
    /// without touching the image (holes, unwritten tails). `Ok(None)` means
    /// the filesystem does not report its zero ranges; the whole file is then
    /// read. A scan uses this to leave large sparse ranges unread.
    fn data_ranges(&self, _id: &str) -> Result<Option<Vec<(u64, u64)>>> {
        Ok(None)
    }
    fn file_stat(&self, id: &str, node_id: &str) -> Result<FsStat>;
    fn stream_file(
        &self,
        id: &str,
        chunk_size: usize,
        visitor: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64>;
}

/// A filesystem adapter: claims node ids it recognises and opens a [`Volume`]
/// for them. `Sync` so the static registry can be shared across threads.
pub(crate) trait FsAdapter: Sync {
    /// The filesystem's stable name (matches the node-id prefix), for logs.
    fn name(&self) -> &'static str;

    /// `Ok(Some(vol))` — this adapter owns `id`, volume opened.
    /// `Ok(None)`      — not this filesystem, try the next adapter.
    /// `Err(e)`        — `id` is ours but opening failed (propagate).
    fn open<'a>(
        &self,
        image: &'a Arc<EvidenceSession>,
        id: &str,
    ) -> Result<Option<Box<dyn Volume + 'a>>>;
}

/// The dispatch order. Must mirror the old `parse_<fs>_id` ladders exactly:
/// NTFS first, ext4 last (ext4 alone canonicalises `recover:` ids). `lvm:` /
/// `part:` is deliberately absent — it is handled before
/// `dispatch` is ever called.
static ADAPTERS: &[&dyn FsAdapter] = &[
    &NtfsAdapter,
    &FatAdapter,
    &ExfatAdapter,
    &RefsAdapter,
    &CdfsAdapter,
    &SquashfsAdapter,
    &CramfsAdapter,
    &RomfsAdapter,
    &MinifsAdapter,
    &ErofsAdapter,
    &F2fsAdapter,
    &Qnx4Adapter,
    &Qnx6Adapter,
    &QnxEtfsAdapter,
    &QnxEfsAdapter,
    &UdfAdapter,
    &HfsAdapter,
    &MfsAdapter,
    &LittlefsAdapter,
    &SpiffsAdapter,
    &HammerAdapter,
    &Hammer2Adapter,
    &JfsAdapter,
    &ReiserFsAdapter,
    &Reiser4Adapter,
    &AmigaAdapter,
    &BeFsAdapter,
    &Gfs1Adapter,
    &Gfs2Adapter,
    &Ocfs1Adapter,
    &Ocfs2Adapter,
    &Nilfs2Adapter,
    &BcachefsAdapter,
    &VmfsAdapter,
    &HpfsAdapter,
    &VxfsAdapter,
    &AixJfsAdapter,
    &UnixwareBfsAdapter,
    &XdvdfsAdapter,
    &FatxAdapter,
    &MinixAdapter,
    &UbifsAdapter,
    &Jffs2Adapter,
    &Yaffs2Adapter,
    &UbiAdapter,
    &ApfsAdapter,
    &HfsPlusAdapter,
    &UfsAdapter,
    &XfsAdapter,
    &ZfsAdapter,
    &BtrfsAdapter,
    &Ext4Adapter,
];

/// Open a [`Volume`] for `id`, or `Ok(None)` if no filesystem adapter claims
/// it. Front-guards (docker / folder / virtual-unalloc / deleted ranges) are
/// the caller's responsibility and must run before this.
pub(crate) fn dispatch<'a>(
    image: &'a Arc<EvidenceSession>,
    id: &str,
) -> Result<Option<Box<dyn Volume + 'a>>> {
    let image = image.filesystem_session(id);
    image.require_source()?;
    for adapter in ADAPTERS {
        if let Some(volume) = adapter.open(image, id)? {
            tracing::trace!("fs_dispatch: {} claims {id}", adapter.name());
            return Ok(Some(volume));
        }
    }
    Ok(None)
}

/// The cache key identifying the volume that owns `id`, for the
/// [`crate::core::filesystem::tree::fs_tree::FsSession`] handle cache. Returns `None` for
/// node ids outside a filesystem volume (archives, folders, partition roots),
/// so the walker falls back to the per-call open path. Every adapter has a key.
/// Btrfs joined the cached set: its per-open cost (superblock read + a full
/// chunk-tree and root-tree iteration to map chunks and enumerate subvolumes)
/// made the historical open-per-directory walk the dominant cost of any
/// whole-volume enumeration, especially through E01/RAID-assembled backends.
pub(crate) fn volume_root_key(id: &str) -> Option<String> {
    if let Some((partition, _)) = parse_erofs_id(id) {
        return Some(format!("erofs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_qnx4_id(id) {
        return Some(format!("qnx4:part:{partition}"));
    }
    if let Some((partition, _)) = parse_mfs_id(id) {
        return Some(format!("mfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_littlefs_id(id) {
        return Some(format!("littlefs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_spiffs_id(id) {
        return Some(format!("spiffs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_hammer_id(id) {
        return Some(format!("hammer:part:{partition}"));
    }
    if let Some((partition, _)) = parse_hammer2_id(id) {
        return Some(format!("hammer2:part:{partition}"));
    }
    if let Some((partition, _)) = parse_hfs_id(id) {
        return Some(format!("hfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_jfs_id(id) {
        return Some(format!("jfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_reiser4_id(id) {
        return Some(format!("reiser4:part:{partition}"));
    }
    if let Some((partition, _)) = parse_reiserfs_id(id) {
        return Some(format!("reiserfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_amiga_id(id) {
        return Some(format!("amiga:part:{partition}"));
    }
    if let Some((partition, _)) = parse_befs_id(id) {
        return Some(format!("befs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_gfs1_id(id) {
        return Some(format!("gfs1:part:{partition}"));
    }
    if let Some((partition, _)) = parse_gfs2_id(id) {
        return Some(format!("gfs2:part:{partition}"));
    }
    if let Some((partition, _)) = parse_ocfs1_id(id) {
        return Some(format!("ocfs1:part:{partition}"));
    }
    if let Some((partition, _)) = parse_ocfs2_id(id) {
        return Some(format!("ocfs2:part:{partition}"));
    }
    if let Some((partition, _)) = parse_nilfs2_id(id) {
        return Some(format!("nilfs2:part:{partition}"));
    }
    if let Some((partition, _)) = parse_fatx_id(id) {
        return Some(format!("fatx:part:{partition}"));
    }
    if let Some((partition, _)) = parse_xdvdfs_id(id) {
        return Some(format!("xdvdfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_unixware_bfs_id(id) {
        return Some(format!("unixwarebfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_aix_jfs_id(id) {
        return Some(format!("aixjfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_vxfs_id(id) {
        return Some(format!("vxfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_hpfs_id(id) {
        return Some(format!("hpfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_vmfs_id(id) {
        return Some(format!("vmfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_bcachefs_id(id) {
        return Some(format!("bcachefs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_minix_id(id) {
        return Some(format!("minix:part:{partition}"));
    }
    if let Some((partition, _)) = parse_udf_id(id) {
        return Some(format!("udf:part:{partition}"));
    }
    if let Some((partition, _)) = parse_qnx6_id(id) {
        return Some(format!("qnx6:part:{partition}"));
    }
    if let Some((partition, _)) = parse_qnxetfs_id(id) {
        return Some(format!("qnxetfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_qnxefs_id(id) {
        return Some(format!("qnxefs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_f2fs_id(id) {
        return Some(format!("f2fs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_minifs_id(id) {
        return Some(format!("minifs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_cramfs_id(id) {
        return Some(format!("cramfs:part:{partition}"));
    }
    if let Some((partition, _)) = parse_romfs_id(id) {
        return Some(format!("romfs:part:{partition}"));
    }
    if let Some((source, _, _)) = parse_ntfs_stream(id) {
        return Some(ntfs_root_key(source));
    }
    if let Some((source, _)) = parse_ext4_id(canonical_ext4_id(id)) {
        return Some(ext4_root_key(&source));
    }
    if let Some((source, _, _)) = parse_btrfs_id(id) {
        return Some(btrfs_root_key(&source));
    }
    if let Some((source, _)) = parse_refs_id(id) {
        return Some(format!("refs:part:{}", refs_part_id(&source)));
    }
    if let Some((source, _, _)) = parse_refs_snap_id(id) {
        return Some(format!("refs:part:{}", refs_part_id(&source)));
    }
    if let Some((source, _)) = parse_ufs_id(id) {
        return Some(format!("ufs:part:{}", ufs_part_id(&source)));
    }
    if let Some((source, _)) = parse_xfs_id(id) {
        return Some(xfs_root_key(&source));
    }
    if let Some((source, _)) = parse_cdfs_id(id) {
        return Some(format!("cdfs:part:{}", cdfs_part_id(&source)));
    }
    if let Some((source, _)) = parse_squashfs_id(id) {
        return Some(source.cache_key());
    }
    if let Some((format, partition, _)) = parse_yaffs2_id(id) {
        let prefix = match format {
            yaffs2_reader::Format::Yaffs1 => "yaffs1",
            yaffs2_reader::Format::Yaffs2 => "yaffs2",
        };
        return Some(format!("{prefix}:part:{partition}"));
    }
    if let Some((partition, _)) = parse_jffs2_id(id) {
        return Some(format!("jffs2:part:{partition}"));
    }
    if let Some((source, _)) = parse_ubifs_id(id) {
        return Some(source.cache_key());
    }
    if let Some((partition_id, _)) = parse_ubi_id(id) {
        return Some(format!("ubi:part:{partition_id}"));
    }
    if let Some((source, _)) = parse_fat_id(id) {
        return Some(format!("fat:part:{}", fat_part_id(&source)));
    }
    if let Some((source, _)) = parse_exfat_id(id) {
        return Some(format!("exfat:part:{}", exfat_part_id(&source)));
    }
    if let Some((source, _)) = parse_apfs_id(id) {
        return Some(source.cache_key());
    }
    if let Some((source, _)) = parse_hfsplus_id(id) {
        return Some(format!("hfsplus:part:{}", hfsplus_part_id(&source)));
    }
    if let Some((source, _)) = parse_zfs_id(id) {
        return Some(format!("zfs:part:{}", zfs_part_id(&source)));
    }
    None
}

// ---- path-addressed volumes --------------------------------------------
//
// refs / cdfs / squashfs / apfs / hfsplus / ufs / xfs / fat / exfat all share
// the same shape: `parse_<fs>_id -> (Source, String path)`, `open_<fs>_source`,
// and per-path `children`/`read_file`/`stream_file`/`file_stat`. The macro
// stamps out one adapter + wrapper per filesystem. fat/exfat additionally have
// `children_with_deleted`, handled by the `deleted` variant below.

macro_rules! path_volume {
    ($adapter:ident, $vol:ident, $name:literal, $ty:ty, $parse:path, $open:path) => {
        path_volume!($adapter, $vol, $name, $ty, $parse, $open, String);
    };
    ($adapter:ident, $vol:ident, $name:literal, $ty:ty, $parse:path, $open:path, $path_type:ty) => {
        struct $adapter;
        struct $vol {
            volume: $ty,
        }
        impl FsAdapter for $adapter {
            fn name(&self) -> &'static str {
                $name
            }
            fn open<'a>(
                &self,
                image: &'a Arc<EvidenceSession>,
                id: &str,
            ) -> Result<Option<Box<dyn Volume + 'a>>> {
                let Some((source, _path)) = $parse(id) else {
                    return Ok(None);
                };
                Ok(Some(Box::new($vol {
                    volume: $open(image, source)?,
                })))
            }
        }
        impl $vol {
            fn path_of(&self, id: &str) -> Result<$path_type> {
                $parse(id).map(|(_, path)| path).ok_or_else(|| {
                    anyhow::anyhow!(crate::core::common::error::Failure::invalid_input(format!(
                        concat!($name, " id reparse failed: {}"),
                        id
                    )))
                })
            }
        }
    };
}

macro_rules! path_volume_impl {
    ($vol:ident, plain_range $(, $with_range_reader:ident)?) => {
        impl Volume for $vol {
            fn children(&self, _image: &Arc<EvidenceSession>, id: &str, _opts: ChildrenOptions) -> Result<Vec<FsNode>> {
                self.volume.children(&self.path_of(id)?)
            }
            fn read_range(&self, id: &str, offset: u64, length: usize) -> Result<Option<Vec<u8>>> {
                self.volume.read_file_range(&self.path_of(id)?, offset, length).map(Some)
            }
            $(path_volume_impl!(@in_place $with_range_reader);)?
            path_volume_impl!(@common $vol);
        }
    };
    ($vol:ident, deleted_range $(, $with_range_reader:ident)?) => {
        impl Volume for $vol {
            fn children(&self, _image: &Arc<EvidenceSession>, id: &str, opts: ChildrenOptions) -> Result<Vec<FsNode>> {
                let path = self.path_of(id)?;
                if opts.include_deleted_ntfs { self.volume.children_with_deleted(&path) }
                else { self.volume.children(&path) }
            }
            fn read_range(&self, id: &str, offset: u64, length: usize) -> Result<Option<Vec<u8>>> {
                self.volume.read_file_range(&self.path_of(id)?, offset, length).map(Some)
            }
            $(path_volume_impl!(@in_place $with_range_reader);)?
            path_volume_impl!(@common $vol);
        }
    };
    ($vol:ident, deleted) => {
        impl Volume for $vol {
            fn children(&self, _image: &Arc<EvidenceSession>, id: &str, opts: ChildrenOptions) -> Result<Vec<FsNode>> {
                let path = self.path_of(id)?;
                if opts.include_deleted_ntfs {
                    self.volume.children_with_deleted(&path)
                } else {
                    self.volume.children(&path)
                }
            }
            path_volume_impl!(@common $vol);
        }
    };
    (@in_place $with_range_reader:ident) => {
        fn with_range_reader(
            &self,
            id: &str,
            run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
        ) -> Result<bool> {
            self.volume.$with_range_reader(&self.path_of(id)?, run)?;
            Ok(true)
        }
    };
    (@common $vol:ident) => {
        fn read_file(&self, id: &str, max_bytes: usize) -> Result<Vec<u8>> {
            self.volume.read_file(&self.path_of(id)?, max_bytes)
        }
        fn file_stat(&self, id: &str, node_id: &str) -> Result<FsStat> {
            self.volume.file_stat(&self.path_of(id)?, node_id)
        }
        fn stream_file(
            &self,
            id: &str,
            chunk_size: usize,
            visitor: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<u64> {
            self.volume.stream_file(&self.path_of(id)?, chunk_size, visitor)
        }
    };
}

path_volume!(
    CdfsAdapter,
    CdfsVol,
    "cdfs",
    crate::core::filesystem::volumes::cdfs::CdfsVolume,
    parse_cdfs_id,
    open_cdfs_source
);
path_volume_impl!(CdfsVol, plain_range);
path_volume!(
    SquashfsAdapter,
    SquashfsVol,
    "squashfs",
    crate::core::filesystem::volumes::squashfs::SquashfsVolume,
    parse_squashfs_id,
    open_squashfs_source
);
path_volume_impl!(SquashfsVol, plain_range);
path_volume!(
    CramfsAdapter,
    CramfsVol,
    "cramfs",
    crate::core::filesystem::volumes::rom_images::CramfsVolume,
    parse_cramfs_id,
    open_cramfs_source
);
path_volume_impl!(CramfsVol, plain_range);
path_volume!(
    RomfsAdapter,
    RomfsVol,
    "romfs",
    crate::core::filesystem::volumes::rom_images::RomfsVolume,
    parse_romfs_id,
    open_romfs_source
);
path_volume_impl!(RomfsVol, plain_range);
path_volume!(
    ErofsAdapter,
    ErofsVol,
    "erofs",
    crate::core::filesystem::volumes::rom_images::ErofsVolume,
    parse_erofs_id,
    open_erofs_source
);
path_volume_impl!(ErofsVol, plain_range);
path_volume!(
    Qnx4Adapter,
    Qnx4Vol,
    "qnx4",
    crate::core::filesystem::volumes::rom_images::Qnx4Volume,
    parse_qnx4_id,
    open_qnx4_source
);
path_volume_impl!(Qnx4Vol, plain_range);
path_volume!(
    Qnx6Adapter,
    Qnx6Vol,
    "qnx6",
    crate::core::filesystem::volumes::rom_images::Qnx6Volume,
    parse_qnx6_id,
    open_qnx6_source
);
path_volume_impl!(Qnx6Vol, plain_range);
path_volume!(
    QnxEtfsAdapter,
    QnxEtfsVol,
    "qnxetfs",
    crate::core::filesystem::volumes::rom_images::QnxEtfsVolume,
    parse_qnxetfs_id,
    open_qnxetfs_source
);
path_volume_impl!(QnxEtfsVol, plain_range);
path_volume!(
    QnxEfsAdapter,
    QnxEfsVol,
    "qnxefs",
    crate::core::filesystem::volumes::rom_images::QnxEfsVolume,
    parse_qnxefs_id,
    open_qnxefs_source
);
path_volume_impl!(QnxEfsVol, plain_range);
path_volume!(
    UdfAdapter,
    UdfVol,
    "udf",
    crate::core::filesystem::volumes::rom_images::UdfVolume,
    parse_udf_id,
    open_udf_source
);
path_volume_impl!(UdfVol, plain_range);
path_volume!(
    HfsAdapter,
    HfsVol,
    "hfs",
    crate::core::filesystem::volumes::rom_images::HfsVolume,
    parse_hfs_id,
    open_hfs_source
);
path_volume_impl!(HfsVol, plain_range);
path_volume!(
    MfsAdapter,
    MfsVol,
    "mfs",
    crate::core::filesystem::volumes::rom_images::MfsVolume,
    parse_mfs_id,
    open_mfs_source
);
path_volume_impl!(MfsVol, plain_range);
path_volume!(
    LittlefsAdapter,
    LittlefsVol,
    "littlefs",
    crate::core::filesystem::volumes::rom_images::LittlefsVolume,
    parse_littlefs_id,
    open_littlefs_source
);
path_volume_impl!(LittlefsVol, plain_range);
path_volume!(
    SpiffsAdapter,
    SpiffsVol,
    "spiffs",
    crate::core::filesystem::volumes::rom_images::SpiffsVolume,
    parse_spiffs_id,
    open_spiffs_source
);
path_volume_impl!(SpiffsVol, plain_range);
path_volume!(
    HammerAdapter,
    HammerVol,
    "hammer",
    crate::core::filesystem::volumes::rom_images::HammerVolume,
    parse_hammer_id,
    open_hammer_source
);
path_volume_impl!(HammerVol, plain_range);
path_volume!(
    Hammer2Adapter,
    Hammer2Vol,
    "hammer2",
    crate::core::filesystem::volumes::rom_images::Hammer2Volume,
    parse_hammer2_id,
    open_hammer2_source
);
path_volume_impl!(Hammer2Vol, plain_range);
path_volume!(
    JfsAdapter,
    JfsVol,
    "jfs",
    crate::core::filesystem::volumes::rom_images::JfsVolume,
    parse_jfs_id,
    open_jfs_source
);
path_volume_impl!(JfsVol, plain_range);
path_volume!(
    ReiserFsAdapter,
    ReiserFsVol,
    "reiserfs",
    crate::core::filesystem::volumes::rom_images::ReiserFsVolume,
    parse_reiserfs_id,
    open_reiserfs_source
);
path_volume_impl!(ReiserFsVol, plain_range);
path_volume!(
    Reiser4Adapter,
    Reiser4Vol,
    "reiser4",
    crate::core::filesystem::volumes::rom_images::Reiser4Volume,
    parse_reiser4_id,
    open_reiser4_source
);
path_volume_impl!(Reiser4Vol, plain_range);
path_volume!(
    AmigaAdapter,
    AmigaVol,
    "amiga",
    crate::core::filesystem::volumes::rom_images::AmigaVolume,
    parse_amiga_id,
    open_amiga_source
);
path_volume_impl!(AmigaVol, plain_range);
path_volume!(
    BeFsAdapter,
    BeFsVol,
    "befs",
    crate::core::filesystem::volumes::rom_images::BeFsVolume,
    parse_befs_id,
    open_befs_source
);
path_volume_impl!(BeFsVol, plain_range);
path_volume!(
    Gfs1Adapter,
    Gfs1Vol,
    "gfs1",
    crate::core::filesystem::volumes::rom_images::Gfs1Volume,
    parse_gfs1_id,
    open_gfs1_source
);
path_volume_impl!(Gfs1Vol, plain_range);
path_volume!(
    Gfs2Adapter,
    Gfs2Vol,
    "gfs2",
    crate::core::filesystem::volumes::rom_images::Gfs2Volume,
    parse_gfs2_id,
    open_gfs2_source
);
path_volume_impl!(Gfs2Vol, plain_range);
path_volume!(
    Ocfs1Adapter,
    Ocfs1Vol,
    "ocfs1",
    crate::core::filesystem::volumes::rom_images::Ocfs1Volume,
    parse_ocfs1_id,
    open_ocfs1_source
);
path_volume_impl!(Ocfs1Vol, plain_range);
path_volume!(
    Ocfs2Adapter,
    Ocfs2Vol,
    "ocfs2",
    crate::core::filesystem::volumes::rom_images::Ocfs2Volume,
    parse_ocfs2_id,
    open_ocfs2_source
);
path_volume_impl!(Ocfs2Vol, plain_range);
path_volume!(
    Nilfs2Adapter,
    Nilfs2Vol,
    "nilfs2",
    crate::core::filesystem::volumes::rom_images::Nilfs2Volume,
    parse_nilfs2_id,
    open_nilfs2_source
);
path_volume_impl!(Nilfs2Vol, plain_range);
path_volume!(
    BcachefsAdapter,
    BcachefsVol,
    "bcachefs",
    crate::core::filesystem::volumes::rom_images::BcachefsVolume,
    parse_bcachefs_id,
    open_bcachefs_source
);
path_volume_impl!(BcachefsVol, plain_range);
path_volume!(
    VmfsAdapter,
    VmfsVol,
    "vmfs",
    crate::core::filesystem::volumes::vmfs::VmfsVolume,
    parse_vmfs_id,
    open_vmfs_source
);
path_volume_impl!(VmfsVol, plain_range);
path_volume!(
    HpfsAdapter,
    HpfsVol,
    "hpfs",
    crate::core::filesystem::volumes::rom_images::HpfsVolume,
    parse_hpfs_id,
    open_hpfs_source
);
path_volume_impl!(HpfsVol, plain_range);
path_volume!(
    VxfsAdapter,
    VxfsVol,
    "vxfs",
    crate::core::filesystem::volumes::rom_images::VxfsVolume,
    parse_vxfs_id,
    open_vxfs_source
);
path_volume_impl!(VxfsVol, plain_range);
path_volume!(
    AixJfsAdapter,
    AixJfsVol,
    "aixjfs",
    crate::core::filesystem::volumes::rom_images::AixJfsVolume,
    parse_aix_jfs_id,
    open_aix_jfs_source
);
path_volume_impl!(AixJfsVol, plain_range);
path_volume!(
    UnixwareBfsAdapter,
    UnixwareBfsVol,
    "unixwarebfs",
    crate::core::filesystem::volumes::rom_images::UnixwareBfsVolume,
    parse_unixware_bfs_id,
    open_unixware_bfs_source
);
path_volume_impl!(UnixwareBfsVol, plain_range);
path_volume!(
    XdvdfsAdapter,
    XdvdfsVol,
    "xdvdfs",
    crate::core::filesystem::volumes::rom_images::XdvdfsVolume,
    parse_xdvdfs_id,
    open_xdvdfs_source
);
path_volume_impl!(XdvdfsVol, plain_range);
path_volume!(
    FatxAdapter,
    FatxVol,
    "fatx",
    crate::core::filesystem::volumes::rom_images::FatxVolume,
    parse_fatx_id,
    open_fatx_source
);
path_volume_impl!(FatxVol, plain_range);
path_volume!(
    MinixAdapter,
    MinixVol,
    "minix",
    crate::core::filesystem::volumes::rom_images::MinixVolume,
    parse_minix_id,
    open_minix_source
);
path_volume_impl!(MinixVol, plain_range);
path_volume!(
    F2fsAdapter,
    F2fsVol,
    "f2fs",
    crate::core::filesystem::volumes::rom_images::F2fsVolume,
    parse_f2fs_id,
    open_f2fs_source
);
path_volume_impl!(F2fsVol, plain_range);
path_volume!(
    MinifsAdapter,
    MinifsVol,
    "minifs",
    crate::core::filesystem::volumes::minifs::MinifsVolume,
    parse_minifs_id,
    open_minifs_source
);
path_volume_impl!(MinifsVol, plain_range);
path_volume!(
    UbifsAdapter,
    UbifsVol,
    "ubifs",
    crate::core::filesystem::volumes::ubifs::UbifsVolume,
    parse_ubifs_id,
    open_ubifs_source
);
path_volume_impl!(UbifsVol, plain_range);
path_volume!(
    Jffs2Adapter,
    Jffs2Vol,
    "jffs2",
    crate::core::filesystem::volumes::jffs2::Jffs2Volume,
    parse_jffs2_id,
    open_jffs2_source
);
path_volume_impl!(Jffs2Vol, plain_range);
path_volume!(
    UbiAdapter,
    UbiVol,
    "ubi",
    crate::core::filesystem::volumes::ubi::UbiVolume,
    parse_ubi_id,
    open_ubi_source,
    u32
);
path_volume_impl!(UbiVol, plain_range);
path_volume!(
    ApfsAdapter,
    ApfsVol,
    "apfs",
    crate::core::filesystem::volumes::apfs::ApfsVolume,
    parse_apfs_id,
    open_apfs_source
);
path_volume_impl!(ApfsVol, plain_range, with_range_reader);
path_volume!(
    HfsPlusAdapter,
    HfsPlusVol,
    "hfsplus",
    crate::core::filesystem::volumes::hfsplus::HfsPlusVolume,
    parse_hfsplus_id,
    open_hfsplus_source
);
path_volume_impl!(HfsPlusVol, plain_range, with_range_reader);
path_volume!(
    UfsAdapter,
    UfsVol,
    "ufs",
    crate::core::filesystem::volumes::ufs::UfsVolume,
    parse_ufs_id,
    open_ufs_source
);
path_volume_impl!(UfsVol, plain_range);
path_volume!(
    XfsAdapter,
    XfsVol,
    "xfs",
    crate::core::filesystem::volumes::xfs::XfsVolume,
    parse_xfs_id,
    open_xfs_source,
    Vec<u8>
);
path_volume_impl!(XfsVol, plain_range);
path_volume!(
    FatAdapter,
    FatVol,
    "fat",
    crate::core::filesystem::volumes::fat::FatVolume,
    parse_fat_id,
    open_fat_source
);
path_volume_impl!(FatVol, deleted_range, with_range_reader);
path_volume!(
    ExfatAdapter,
    ExfatVol,
    "exfat",
    crate::core::filesystem::volumes::exfat::ExfatVolume,
    parse_exfat_id,
    open_exfat_source
);
path_volume_impl!(ExfatVol, deleted_range, with_range_reader);

// ---- shared helpers -----------------------------------------------------

/// Builds an [`FsStat`] from a sampled prefix, identical to the inline blocks
/// the ext4 / btrfs dispatchers used before the refactor (mime sniff, 16-byte
/// magic, Shannon entropy — all skipped for an empty sample).
pub(crate) fn build_stat(
    node_id: &str,
    size: u64,
    inode: Option<u64>,
    mode: Option<u16>,
    sample: &[u8],
    data_runs: Vec<FsDataRun>,
) -> FsStat {
    FsStat {
        node_id: node_id.to_string(),
        size,
        inode,
        mode,
        mime: detect_mime_bytes(sample).to_string(),
        magic_hex: if sample.is_empty() {
            None
        } else {
            Some(
                sample
                    .iter()
                    .take(16)
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        },
        entropy: if sample.is_empty() {
            None
        } else {
            Some(shannon_entropy(sample))
        },
        data_runs,
    }
}

// Cache-key part-id extractors. These mirror the old `*_root_key` helpers in
// `fs_tree`; each filesystem's Source carries the partition id we key on.
fn refs_part_id(source: &crate::core::filesystem::volumes::refs::RefsSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::refs::RefsSource::Partition(part_id) => *part_id,
    }
}
fn ufs_part_id(source: &crate::core::filesystem::volumes::ufs::UfsSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::ufs::UfsSource::Partition(part_id) => *part_id,
    }
}
fn cdfs_part_id(source: &crate::core::filesystem::volumes::cdfs::CdfsSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::cdfs::CdfsSource::Partition(part_id) => *part_id,
    }
}
fn fat_part_id(source: &crate::core::filesystem::volumes::fat::FatSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::fat::FatSource::Partition(part_id) => *part_id,
    }
}
fn exfat_part_id(source: &crate::core::filesystem::volumes::exfat::ExfatSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::exfat::ExfatSource::Partition(part_id) => *part_id,
    }
}
fn hfsplus_part_id(source: &crate::core::filesystem::volumes::hfsplus::HfsPlusSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::hfsplus::HfsPlusSource::Partition(part_id) => *part_id,
    }
}
fn zfs_part_id(source: &crate::core::filesystem::volumes::zfs::ZfsSource) -> u8 {
    match source {
        crate::core::filesystem::volumes::zfs::ZfsSource::Partition(part_id) => *part_id,
    }
}
fn xfs_root_key(source: &crate::core::filesystem::volumes::xfs::XfsSource) -> String {
    match source {
        crate::core::filesystem::volumes::xfs::XfsSource::Partition(part_id) => {
            format!("xfs:part:{part_id}")
        }
        crate::core::filesystem::volumes::xfs::XfsSource::Lvm { part_id, lv_index } => {
            format!("xfs:lvm:{part_id}:{lv_index}")
        }
    }
}
fn ext4_root_key(source: &crate::core::filesystem::volumes::ext4::Ext4Source) -> String {
    match source {
        crate::core::filesystem::volumes::ext4::Ext4Source::Partition(part_id) => {
            format!("part:{part_id}")
        }
        crate::core::filesystem::volumes::ext4::Ext4Source::Lvm { part_id, lv_index } => {
            format!("lvm:{part_id}:{lv_index}")
        }
    }
}
fn btrfs_root_key(source: &crate::core::filesystem::volumes::btrfs::BtrfsSource) -> String {
    match source {
        crate::core::filesystem::volumes::btrfs::BtrfsSource::Partition(part_id) => {
            format!("btrfs:part:{part_id}")
        }
        crate::core::filesystem::volumes::btrfs::BtrfsSource::Lvm { part_id, lv_index } => {
            format!("btrfs:lvm:{part_id}:{lv_index}")
        }
    }
}
