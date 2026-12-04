// Copyright 2024 Google LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use crate::Ext4;
use crate::block_index::FsBlockIndex;
use crate::checksum::Checksum;
use crate::dir_block::DirBlock;
use crate::dir_entry::{DirEntry, RawDirEntry};
use crate::error::{CorruptKind, Ext4Error};
use crate::inode::{Inode, InodeFlags, InodeIndex};
use crate::iters::file_blocks::FileBlocks;
use crate::path::PathBuf;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Debug, Formatter};

/// The blocks of a directory, read and verified one at a time.
///
/// The entries of a block borrow their names from it, and what lies
/// between them can be looked at as well: listing a directory and
/// searching it for removed entries read each block once.
///
/// A directory whose entries are stored in its inode has no blocks.
pub struct DirBlocks {
    fs: Ext4,

    /// Iterator over the blocks of the directory.
    file_blocks: FileBlocks,

    /// Absolute index of the current block.
    block_index: FsBlockIndex,

    /// Whether the next block is the first one of the directory.
    is_first_block: bool,

    /// The current block's data.
    block: Vec<u8>,

    /// Whether the directory has an htree for fast lookups. The htree is
    /// not used here, but it affects which blocks have checksums.
    has_htree: bool,

    /// Initial checksum using values from the directory's inode. This
    /// serves as the seed for directory block checksums.
    checksum_base: Checksum,

    /// Inode of the directory.
    inode: InodeIndex,
}

impl DirBlocks {
    pub(crate) fn new(fs: &Ext4, inode: &Inode) -> Result<Self, Ext4Error> {
        if inode.flags.contains(InodeFlags::DIRECTORY_ENCRYPTED) {
            return Err(Ext4Error::Encrypted);
        }
        Ok(Self {
            fs: fs.clone(),
            file_blocks: FileBlocks::new(fs.clone(), inode)?,
            block_index: 0,
            is_first_block: true,
            block: vec![0; fs.0.superblock.block_size.to_usize()],
            has_htree: inode.flags.contains(InodeFlags::DIRECTORY_HTREE),
            checksum_base: inode.checksum_base.clone(),
            inode: inode.index,
        })
    }

    /// Read the next block and verify its checksum. Returns false after
    /// the last block of the directory.
    pub fn read_next(&mut self) -> Result<bool, Ext4Error> {
        let Some(block_index) = self.file_blocks.next() else {
            return Ok(false);
        };
        self.block_index = block_index?;
        let is_first = core::mem::replace(&mut self.is_first_block, false);
        DirBlock {
            fs: &self.fs,
            dir_inode: self.inode,
            block_index: self.block_index,
            is_first,
            has_htree: self.has_htree,
            checksum_base: self.checksum_base.clone(),
        }
        .read(&mut self.block)?;
        Ok(true)
    }

    /// Absolute index of the current block within the filesystem.
    #[must_use]
    pub fn block_index(&self) -> u64 {
        self.block_index
    }

    /// Whether the current block was read from the journal. Its place in
    /// the filesystem still holds an earlier version then.
    #[must_use]
    pub fn is_replayed(&self) -> bool {
        self.fs.0.journal.map_block_index(self.block_index) != self.block_index
    }

    /// Data of the current block.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.block
    }

    /// Entries of the current block.
    #[must_use]
    pub fn entries(&self) -> DirBlockEntries<'_> {
        DirBlockEntries {
            blocks: self,
            offset_within_block: 0,
            is_done: false,
        }
    }
}

impl Debug for DirBlocks {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirBlocks")
            .field("inode", &self.inode)
            .field("block_index", &self.block_index)
            .finish_non_exhaustive()
    }
}

/// Iterator over the entries of one directory block.
pub struct DirBlockEntries<'a> {
    blocks: &'a DirBlocks,

    /// The current byte offset within the block data.
    offset_within_block: usize,

    /// Whether the iterator is done (calls to `Iterator::next` will
    /// return `None`).
    is_done: bool,
}

impl<'a> Iterator for DirBlockEntries<'a> {
    type Item = Result<RawDirEntry<'a>, Ext4Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let DirBlocks {
            fs, block, inode, ..
        } = self.blocks;
        while !self.is_done && self.offset_within_block < block.len() {
            match RawDirEntry::from_bytes(fs, &block[self.offset_within_block..], *inode) {
                Ok((entry, entry_size)) => {
                    // The entry lies within the block.
                    self.offset_within_block =
                        self.offset_within_block.saturating_add(entry_size.get());
                    if let Some(entry) = entry {
                        return Some(Ok(entry));
                    }
                }
                Err(err) => {
                    self.is_done = true;
                    return Some(Err(err));
                }
            }
        }
        None
    }
}

/// Iterator over each [`DirEntry`] in a directory inode.
pub struct ReadDir {
    fs: Ext4,
    inline_entries: Option<alloc::vec::IntoIter<DirEntry>>,

    /// Path of the directory. This is stored in an `Rc` so that it can
    /// be shared with each `DirEntry` without cloning the path data.
    ///
    /// Note that this path may be empty, e.g. if `read_dir` was called
    /// with an inode rather than a path.
    path: Rc<PathBuf>,

    /// The blocks of the directory.
    blocks: DirBlocks,

    /// The current byte offset within the current block, or `None` if
    /// the next block needs to be read.
    offset_within_block: Option<usize>,

    /// Whether the iterator is done (calls to `Iterator::next` will
    /// return `None`).
    is_done: bool,

    /// Inode of the directory. Just used for error reporting.
    inode: InodeIndex,
}

impl ReadDir {
    pub(crate) fn new(fs: Ext4, inode: &Inode, path: PathBuf) -> Result<Self, Ext4Error> {
        let blocks = DirBlocks::new(&fs, inode)?;
        let path = Rc::new(path);
        let inline_entries = if inode.flags.contains(InodeFlags::INLINE_DATA) {
            let data = crate::xattr::inline_payload(&fs, inode)?;
            let parent = crate::util::read_u32le(&data, 0);
            if parent == 0 {
                return Err(CorruptKind::InlineData(inode.index).into());
            }
            let mut entries = Vec::new();
            for (number, name) in [
                (inode.index.get(), b".".as_slice()),
                (parent, b"..".as_slice()),
            ] {
                let mut bytes = vec![0; 12];
                bytes[..4].copy_from_slice(&number.to_le_bytes());
                bytes[4..6].copy_from_slice(&12u16.to_le_bytes());
                bytes[6] = name.len() as u8;
                if fs
                    .0
                    .superblock
                    .incompatible_features
                    .contains(crate::features::IncompatibleFeatures::FILE_TYPE_IN_DIR_ENTRY)
                {
                    bytes[7] = 2;
                }
                bytes[8..8 + name.len()].copy_from_slice(name);
                if let Some(entry) =
                    DirEntry::from_bytes(fs.clone(), &bytes, inode.index, path.clone())?.0
                {
                    entries.push(entry);
                }
            }
            // Each resident region has its own record boundary; a dirent cannot span them.
            for region in [&data[4..60], &data[60..]] {
                let mut offset = 0;
                while offset < region.len() {
                    let (entry, length) = DirEntry::from_bytes(
                        fs.clone(),
                        &region[offset..],
                        inode.index,
                        path.clone(),
                    )?;
                    if let Some(entry) = entry {
                        entries.push(entry);
                    }
                    offset += length.get();
                }
            }
            Some(entries.into_iter())
        } else {
            None
        };
        Ok(Self {
            inline_entries,
            fs,
            path,
            blocks,
            offset_within_block: None,
            is_done: false,
            inode: inode.index,
        })
    }

    fn next_impl(&mut self) -> Result<Option<DirEntry>, Ext4Error> {
        if let Some(entries) = &mut self.inline_entries {
            let entry = entries.next();
            self.is_done = entry.is_none();
            return Ok(entry);
        }

        // Get the offset within the block, or read the next block if not
        // set.
        let offset_within_block = match self.offset_within_block {
            Some(offset_within_block) => offset_within_block,
            None => {
                if !self.blocks.read_next()? {
                    self.is_done = true;
                    return Ok(None);
                }
                0
            }
        };

        let (entry, entry_size) = DirEntry::from_bytes(
            self.fs.clone(),
            &self.blocks.data()[offset_within_block..],
            self.inode,
            self.path.clone(),
        )?;

        // If the block has been fully processed, move to the next block
        // on the next iteration.
        let next_offset = offset_within_block
            .checked_add(entry_size.get())
            .ok_or(CorruptKind::DirEntry(self.inode))?;
        self.offset_within_block = (next_offset < self.blocks.data().len()).then_some(next_offset);

        Ok(entry)
    }
}

impl Debug for ReadDir {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        // Only include the path field. This matches the Debug impl for
        // `std::fs::ReadDir`.
        write!(f, r#"ReadDir("{:?}")"#, self.path)
    }
}

// In pseudocode, here's what the iterator is doing:
//
// for block in file {
//   verify_checksum(block);
//   for dir_entry in block {
//     yield dir_entry;
//   }
// }
impl_result_iter!(ReadDir, DirEntry);

#[cfg(feature = "std")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::load_test_disk1;

    #[test]
    fn test_read_dir() {
        let fs = load_test_disk1();
        let root_inode = fs.read_root_inode().unwrap();
        let root_path = crate::PathBuf::new("/");

        // Use the iterator to get all DirEntries in the root directory.
        let entries: Vec<_> = ReadDir::new(fs, &root_inode, root_path)
            .unwrap()
            .map(|e| e.unwrap())
            .collect();

        // Check for a few expected entries.
        assert!(entries.iter().any(|e| e.file_name() == "."));
        assert!(entries.iter().any(|e| e.file_name() == ".."));
        assert!(entries.iter().any(|e| e.file_name() == "empty_file"));
        assert!(entries.iter().any(|e| e.file_name() == "empty_dir"));

        // Check for something that does not exist.
        assert!(!entries.iter().any(|e| e.file_name() == "does_not_exist"));
    }

    /// Reading block by block gives the same entries, with and without
    /// an htree.
    #[test]
    fn test_dir_blocks() {
        let fs = load_test_disk1();
        for path in ["/", "/empty_dir", "/big_dir"] {
            let inode = fs.metadata(path).unwrap();
            assert!(inode.is_dir());
            let path = crate::Path::new(path);
            let inode = fs.path_to_inode(path, crate::FollowSymlinks::All).unwrap();
            let expected: Vec<(u32, Vec<u8>, crate::FileType)> =
                ReadDir::new(fs.clone(), &inode, path.into())
                    .unwrap()
                    .map(|entry| {
                        let entry = entry.unwrap();
                        let name = entry.file_name().as_ref().to_vec();
                        (entry.inode_index(), name, entry.file_type().unwrap())
                    })
                    .collect();

            let mut entries = Vec::new();
            let mut blocks = fs.dir_blocks_inode(inode.index.get()).unwrap();
            let mut num_blocks = 0;
            while blocks.read_next().unwrap() {
                num_blocks += 1;
                assert!(!blocks.is_replayed());
                assert_ne!(blocks.block_index(), 0);
                for entry in blocks.entries() {
                    let entry = entry.unwrap();
                    let name = entry.file_name().as_ref().to_vec();
                    entries.push((entry.inode_index(), name, entry.file_type()));
                }
            }
            assert_eq!(entries, expected);
            assert_eq!(num_blocks, inode.file_size_in_blocks());
        }
        assert!(matches!(
            fs.dir_blocks_inode(
                fs.path_to_inode(crate::Path::new("/empty_file"), crate::FollowSymlinks::All)
                    .unwrap()
                    .index
                    .get()
            ),
            Err(Ext4Error::NotADirectory)
        ));
    }
}
