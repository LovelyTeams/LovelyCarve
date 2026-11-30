//! Apple disk images (UDIF / DMG), read on demand.
//!
//! The main HFS+ / HFSX / APFS partition (or else the largest) is served by
//! `udif::PartitionReader` from the block map: nothing is decompressed at open
//! and no temporary file is written. Opening still checks the data fork and
//! master checksums.
use super::*;
use crate::core::evidence::nested::NestedFile;

/// The bytes of a DMG file: mapped from the host, or read in place from a file
/// inside other evidence.
pub(super) enum DmgBytes {
    Mapped(Mmap),
    Nested(Arc<dyn NestedFile>),
}

impl udif::ReadAt for DmgBytes {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Mapped(mmap) => udif::ReadAt::read_at(&mmap[..], offset, buf),
            Self::Nested(file) => file.read_at(offset, buf).map_err(std::io::Error::other),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::Mapped(mmap) => mmap.len() as u64,
            Self::Nested(file) => file.len(),
        }
    }
}

pub(super) type DmgPartition = udif::PartitionReader<DmgBytes>;

/// Open the DMG at `path` for on-demand reads of its main partition.
pub(super) fn open_dmg(path: &Path) -> anyhow::Result<ImageSource> {
    let file =
        File::open(path).with_context(|| format!("failed to open DMG: {}", path.display()))?;
    let mmap = unsafe { Mmap::map(&file)? };
    dmg_source(DmgBytes::Mapped(mmap), &path.display().to_string())
}

/// Open a DMG inside other evidence in place, as [`open_dmg`] does for host files.
pub(super) fn open_nested_dmg(file: Arc<dyn NestedFile>) -> anyhow::Result<ImageSource> {
    let name = file.name().to_owned();
    dmg_source(DmgBytes::Nested(file), &name)
}

fn dmg_source(bytes: DmgBytes, name: &str) -> anyhow::Result<ImageSource> {
    let reader = udif::PartitionReader::open_main(bytes)
        .with_context(|| format!("failed to open DMG: {name}"))?;
    anyhow::ensure!(!reader.is_empty(), "DMG main partition is empty: {name}");
    Ok(ImageSource::Dmg {
        reader: Box::new(reader),
    })
}
