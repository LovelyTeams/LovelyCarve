//! Bounded read and seek adapters for NTFS partitions.
use super::*;
use crate::core::common::error::Failure;

/// Backing source for an NTFS volume: a partition slice of a `DiskImage`, or
/// an LVM2 logical volume mapped over one. An unlocked encrypted volume is a
/// partition of its plaintext image.
#[derive(Clone)]
pub(super) struct PartitionBacking<'a> {
    pub(super) image: &'a DiskImage,
    pub(super) base_offset: u64,
    pub(super) length_bytes: u64,
    pub(super) layout: Option<crate::core::evidence::partitions::lvm2::layout::LinearLayout>,
}

impl<'a> PartitionBacking<'a> {
    pub(super) fn length(&self) -> u64 {
        self.length_bytes
    }

    pub(super) fn physical_ranges(&self, position: u64, length: u64) -> Result<Vec<(u64, u64)>> {
        match &self.layout {
            Some(layout) => Ok(layout
                .ranges(position, length)?
                .into_iter()
                .map(|range| (range.physical_offset, range.size))
                .collect()),
            None => Ok(vec![(
                self.base_offset
                    .checked_add(position)
                    .ok_or_else(|| anyhow!(Failure::corrupt("NTFS source offset overflow")))?,
                length,
            )]),
        }
    }

    /// Fill `buf` from the partition at `position`, straight into the
    /// caller's buffer.
    pub(super) fn read_into(&self, position: u64, buf: &mut [u8]) -> io::Result<usize> {
        crate::core::filesystem::volumes::lvm::read_backing_into(
            self.image,
            self.layout.as_ref(),
            self.base_offset + position,
            buf,
        )
        .map_err(|err| io::Error::other(err.to_string()))
    }

    /// [`Self::read_into`] for file content: the read bypasses the image's
    /// block cache whatever its size (see [`DiskImage::read_into_direct`]).
    pub(super) fn read_into_direct(&self, position: u64, buf: &mut [u8]) -> io::Result<usize> {
        crate::core::filesystem::volumes::lvm::read_backing_into_direct(
            self.image,
            self.layout.as_ref(),
            self.base_offset + position,
            buf,
        )
        .map_err(|err| io::Error::other(err.to_string()))
    }

    pub(super) fn reader(&self) -> PartitionReader<'a> {
        PartitionReader {
            backing: self.clone(),
            position: 0,
            direct: false,
        }
    }
}

pub(super) struct PartitionReader<'a> {
    pub(super) backing: PartitionBacking<'a>,
    pub(super) position: u64,
    /// Reads bypass the image's block cache. Set once a file's data stream is
    /// open and only its content is left to read: record and index reads keep
    /// going through the cache, where neighbouring reads reuse the block.
    pub(super) direct: bool,
}

impl Read for PartitionReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let length = self.backing.length();
        if self.position >= length || buf.is_empty() {
            return Ok(0);
        }
        let remaining = length - self.position;
        let want = (buf.len() as u64).min(remaining) as usize;
        let copied = if self.direct {
            self.backing
                .read_into_direct(self.position, &mut buf[..want])?
        } else {
            self.backing.read_into(self.position, &mut buf[..want])?
        };
        self.position += copied as u64;
        Ok(copied)
    }
}

impl Seek for PartitionReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let length = self.backing.length();
        let target = match pos {
            SeekFrom::Start(offset) => offset as i128,
            SeekFrom::Current(delta) => self.position as i128 + delta as i128,
            SeekFrom::End(delta) => length as i128 + delta as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NTFS partition seek before start",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}
