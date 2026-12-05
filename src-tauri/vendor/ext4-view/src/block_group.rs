// Copyright 2024 Google LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use crate::Ext4Read;
use crate::block_index::FsBlockIndex;
use crate::checksum::Checksum;
use crate::error::{CorruptKind, Ext4Error};
use crate::features::{IncompatibleFeatures, ReadOnlyCompatibleFeatures};
use crate::superblock::Superblock;
use crate::util::{read_u16le, read_u32le, u32_from_hilo, u64_from_hilo, usize_from_u32};
use alloc::vec::Vec;

pub(crate) type BlockGroupIndex = u32;

#[derive(Debug)]
pub(crate) struct BlockGroupDescriptor {
    pub(crate) inode_table_first_block: FsBlockIndex,

    /// Number of free blocks, or of free clusters.
    pub(crate) num_free_blocks: u32,

    pub(crate) num_free_inodes: u32,

    checksum: u16,
}

impl BlockGroupDescriptor {
    const BG_CHECKSUM_OFFSET: usize = 0x1e;

    fn from_bytes(superblock: &Superblock, bytes: &[u8]) -> Self {
        const BG_INODE_TABLE_HI_OFFSET: usize = 0x28;
        const BG_FREE_BLOCKS_COUNT_HI_OFFSET: usize = 0x2c;
        const BG_FREE_INODES_COUNT_HI_OFFSET: usize = 0x2e;

        let bg_inode_table_lo = read_u32le(bytes, 0x8);
        let bg_free_blocks_count_lo = read_u16le(bytes, 0xc);
        let bg_free_inodes_count_lo = read_u16le(bytes, 0xe);
        let bg_checksum = read_u16le(bytes, Self::BG_CHECKSUM_OFFSET);

        // Get the high bits of the inode table block and the counts.
        let (bg_inode_table_hi, bg_free_blocks_count_hi, bg_free_inodes_count_hi) = if superblock
            .incompatible_features
            .contains(IncompatibleFeatures::IS_64BIT)
        {
            (
                read_u32le(bytes, BG_INODE_TABLE_HI_OFFSET),
                read_u16le(bytes, BG_FREE_BLOCKS_COUNT_HI_OFFSET),
                read_u16le(bytes, BG_FREE_INODES_COUNT_HI_OFFSET),
            )
        } else {
            (0, 0, 0)
        };

        Self {
            inode_table_first_block: u64_from_hilo(bg_inode_table_hi, bg_inode_table_lo),
            num_free_blocks: u32_from_hilo(bg_free_blocks_count_hi, bg_free_blocks_count_lo),
            num_free_inodes: u32_from_hilo(bg_free_inodes_count_hi, bg_free_inodes_count_lo),
            checksum: bg_checksum,
        }
    }

    /// Map from a block group descriptor index to the absolute byte
    /// within the file where the descriptor starts.
    fn get_start_byte(sb: &Superblock, bgd_index: BlockGroupIndex) -> Option<u64> {
        let bgd_start_block: u32 = if sb.block_size == 1024 { 2 } else { 1 };
        let bgd_per_block = sb
            .block_size
            .to_u32()
            .checked_div(u32::from(sb.block_group_descriptor_size))?;
        let descriptor_block = bgd_index.checked_div(bgd_per_block)?;
        let block_index = if sb
            .incompatible_features
            .contains(IncompatibleFeatures::META_BLOCK_GROUPS)
            && descriptor_block >= sb.first_meta_bg
        {
            let first_group = descriptor_block.checked_mul(bgd_per_block)?;
            let has_super = if first_group == 0 {
                true
            } else if sb.sparse_super2 {
                sb.backup_bgs.contains(&first_group)
            } else if !sb
                .read_only_compatible_features
                .contains(ReadOnlyCompatibleFeatures::SPARSE_SUPERBLOCKS)
            {
                true
            } else {
                first_group == 1
                    || [3u32, 5, 7].into_iter().any(|base| {
                        let mut group = first_group;
                        while group > 1 && group % base == 0 {
                            group /= base;
                        }
                        group == 1
                    })
            };
            u64::from(first_group)
                .checked_mul(u64::from(sb.blocks_per_group))?
                .checked_add(u64::from(sb.first_data_block))?
                .checked_add(u64::from(has_super))?
        } else {
            u64::from(bgd_start_block.checked_add(descriptor_block)?)
        };

        let offset_within_block = (bgd_index.checked_rem(bgd_per_block)?)
            .checked_mul(u32::from(sb.block_group_descriptor_size))?;

        block_index
            .checked_mul(sb.block_size.to_u64())?
            .checked_add(u64::from(offset_within_block))
    }

    /// Number of descriptors, starting with `first`, that lie back to
    /// back on disk. At most `limit`, and at least one.
    fn num_adjacent(sb: &Superblock, first: BlockGroupIndex, limit: u32) -> u32 {
        let size = u64::from(sb.block_group_descriptor_size);
        let Some(start) = Self::get_start_byte(sb, first) else {
            return 1;
        };
        let limit = limit.min(sb.num_block_groups.saturating_sub(first));
        (1..limit)
            .find(|&count| {
                let expected = u64::from(count)
                    .checked_mul(size)
                    .and_then(|offset| start.checked_add(offset));
                let descriptor = first.saturating_add(count);
                Self::get_start_byte(sb, descriptor) != expected
            })
            .unwrap_or(limit.max(1))
    }

    /// Parse the block group descriptor `data` and verify its checksum.
    fn parse(sb: &Superblock, bgd_index: BlockGroupIndex, data: &[u8]) -> Result<Self, Ext4Error> {
        let block_group_descriptor = Self::from_bytes(sb, data);

        let has_metadata_checksums = sb
            .read_only_compatible_features
            .contains(ReadOnlyCompatibleFeatures::METADATA_CHECKSUMS);

        // Verify the descriptor checksum.
        if has_metadata_checksums {
            let mut checksum = Checksum::with_seed(sb.checksum_seed);
            checksum.update_u32_le(bgd_index);
            // Up to the checksum field.
            checksum.update(&data[..Self::BG_CHECKSUM_OFFSET]);
            // Zero'd checksum field.
            checksum.update_u16_le(0);
            // Rest of the block group descriptor.
            checksum.update(&data[Self::BG_CHECKSUM_OFFSET + 2..]);
            // Truncate to the lower 16 bits.
            let checksum = u16::try_from(checksum.finalize() & 0xffff).unwrap();

            if checksum != block_group_descriptor.checksum {
                return Err(CorruptKind::BlockGroupDescriptorChecksum(bgd_index).into());
            }
        } else if sb
            .read_only_compatible_features
            .contains(ReadOnlyCompatibleFeatures::GROUP_DESCRIPTOR_CHECKSUMS)
        {
            const ALGORITHM: crc::Algorithm<u16> = crc::Algorithm {
                init: 0xffff,
                ..crc::CRC_16_ARC
            };
            static CRC16: crc::Crc<u16> = crc::Crc::<u16>::new(&ALGORITHM);
            let mut checksum = CRC16.digest();
            checksum.update(&sb.uuid.0);
            checksum.update(&bgd_index.to_le_bytes());
            checksum.update(&data[..Self::BG_CHECKSUM_OFFSET]);
            // Legacy CRC16 skips, rather than zeroes, the checksum field.
            checksum.update(&data[Self::BG_CHECKSUM_OFFSET + 2..]);
            if checksum.finalize() != block_group_descriptor.checksum {
                return Err(CorruptKind::BlockGroupDescriptorChecksum(bgd_index).into());
            }
        }

        Ok(block_group_descriptor)
    }

    /// Read all block group descriptors.
    ///
    /// Descriptors that lie back to back are read together: a large
    /// filesystem has thousands of them.
    pub(crate) fn read_all(
        sb: &Superblock,
        reader: &mut dyn Ext4Read,
    ) -> Result<Vec<Self>, Ext4Error> {
        const MAX_PER_READ: u32 = 1024;

        let size = usize::from(sb.block_group_descriptor_size);
        // A corrupt superblock can claim any number of groups, so make
        // room only for descriptors that could be read.
        let mut block_group_descriptors = Vec::new();
        let mut data = Vec::new();
        let mut bgd_index = 0;
        while bgd_index < sb.num_block_groups {
            let start = Self::get_start_byte(sb, bgd_index)
                .ok_or(CorruptKind::BlockGroupDescriptor(bgd_index))?;
            let count = Self::num_adjacent(sb, bgd_index, MAX_PER_READ);
            // OK to unwrap: at most 1024 times a `u16`.
            data.resize(usize_from_u32(count).checked_mul(size).unwrap(), 0);
            if reader.read(start, &mut data).is_err() {
                // Check the descriptors up to the one that can't be read
                // before failing.
                data.truncate(size);
                reader.read(start, &mut data).map_err(Ext4Error::Io)?;
            }
            for data in data.chunks_exact(size) {
                block_group_descriptors.push(Self::parse(sb, bgd_index, data)?);
                // OK to unwrap: less than the number of block groups.
                bgd_index = bgd_index.checked_add(1).unwrap();
            }
        }

        Ok(block_group_descriptors)
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use crate::test_util::load_compressed_data;
    use alloc::boxed::Box;

    /// Source that counts its reads and can't read beyond a byte offset.
    struct Reader {
        data: Vec<u8>,
        end: u64,
        reads: usize,
    }

    impl Ext4Read for Reader {
        fn read(
            &mut self,
            start_byte: u64,
            dst: &mut [u8],
        ) -> Result<(), Box<dyn core::error::Error + Send + Sync + 'static>> {
            self.reads += 1;
            if start_byte + dst.len() as u64 > self.end {
                return Err("out of range".into());
            }
            self.data.read(start_byte, dst)
        }
    }

    /// Descriptors read together are the ones read one by one, and an
    /// unreadable descriptor does not hide an earlier corrupt one.
    #[test]
    fn test_read_all() {
        let data = load_compressed_data("test_disk1.bin.zst");
        let mut sb = Superblock::from_bytes(&data[1024..]).unwrap();
        let end = data.len() as u64;
        let mut reader = Reader {
            data,
            end,
            reads: 0,
        };
        let expected: Vec<(FsBlockIndex, u16)> = (0..sb.num_block_groups)
            .map(|index| {
                let size = usize::from(sb.block_group_descriptor_size);
                let start = BlockGroupDescriptor::get_start_byte(&sb, index).unwrap();
                let start = usize::try_from(start).unwrap();
                let descriptor =
                    BlockGroupDescriptor::parse(&sb, index, &reader.data[start..start + size])
                        .unwrap();
                (descriptor.inode_table_first_block, descriptor.checksum)
            })
            .collect();
        assert!(expected.len() > 1);
        let descriptors = BlockGroupDescriptor::read_all(&sb, &mut reader).unwrap();
        assert_eq!(
            descriptors
                .iter()
                .map(|descriptor| (descriptor.inode_table_first_block, descriptor.checksum))
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(reader.reads, 1);

        // The second descriptor can't be read.
        let second = BlockGroupDescriptor::get_start_byte(&sb, 1).unwrap();
        reader.end = second + 1;
        assert!(matches!(
            BlockGroupDescriptor::read_all(&sb, &mut reader),
            Err(Ext4Error::Io(_))
        ));
        let first = usize::try_from(BlockGroupDescriptor::get_start_byte(&sb, 0).unwrap()).unwrap();
        reader.data[first] ^= 1;
        assert_eq!(
            BlockGroupDescriptor::read_all(&sb, &mut reader).unwrap_err(),
            CorruptKind::BlockGroupDescriptorChecksum(0)
        );

        // A corrupt number of groups ends with the source.
        reader.data[first] ^= 1;
        reader.end = end;
        sb.num_block_groups = u32::MAX;
        assert!(BlockGroupDescriptor::read_all(&sb, &mut reader).is_err());
    }
}
