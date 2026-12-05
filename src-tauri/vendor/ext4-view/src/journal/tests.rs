//! Replaying the journals of two generated filesystems, see
//! `test_data/README.md`.

use crate::error::{CorruptKind, Ext4Error};
use crate::test_util::load_compressed_filesystem;
use crate::{Ext4, JournalControlBlock, JournalLayout};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

/// Lost power. Its blocks are 1 KiB.
const UNCLEAN: &[u8] = include_bytes!("../../test_data/unclean_ext.bin");

/// Was unmounted. Its blocks are 4 KiB.
const UNMOUNTED: &[u8] = include_bytes!("../../test_data/journal_ext.bin");

fn load(data: &[u8]) -> Ext4 {
    Ext4::load(Box::new(data.to_vec())).unwrap()
}

fn names(fs: &Ext4, path: &str) -> Vec<String> {
    fs.read_dir(path)
        .unwrap()
        .map(|entry| String::from_utf8(entry.unwrap().file_name().as_ref().to_vec()).unwrap())
        .filter(|name| !matches!(name.as_str(), "." | ".."))
        .collect()
}

/// Byte range of the data's block `index`, counted from the block `first`.
fn block_range(first: usize, index: u32, block_size: usize) -> Range<usize> {
    let start = (first + usize::try_from(index).unwrap()) * block_size;
    start..start + block_size
}

/// Byte range of the commit block of a transaction in the journal of `UNCLEAN`.
fn commit_block(sequence: u32) -> Range<usize> {
    let journal = &UNCLEAN[64 * 1024..128 * 1024];
    let layout = JournalLayout::from_superblock(&journal[..1024], 64).unwrap();
    layout
        .log_blocks()
        .map(|index| block_range(64, index, 1024))
        .find(|range| {
            layout.control_block(&UNCLEAN[range.clone()])
                == Some(JournalControlBlock::Commit { sequence })
        })
        .unwrap()
}

/// A filesystem that the kernel left unclean.
#[test]
fn test_journal() {
    let mut fs = load_compressed_filesystem("test_disk_4k_block_journal.bin.zst");

    let test_dir = "/dir500";

    // With the journal in place, this directory exists.
    assert!(fs.exists(test_dir).unwrap());

    // Clear the journal, and verify that the directory no longer exists.
    let layout = &mut Rc::get_mut(&mut fs.0).unwrap().layout;
    Arc::get_mut(layout).unwrap().journal.blocks.clear();
    assert!(!fs.exists(test_dir).unwrap());
}

#[test]
fn test_unclean_filesystem() {
    let fs = load(UNCLEAN);
    assert!(fs.layout().journal_problem().is_none());
    assert_eq!(
        names(&fs, "/"),
        [
            "notes.txt",
            "fragments.bin",
            "pointers.bin",
            "quiet",
            "reused.bin",
            "again",
            "journaled.bin",
            "link",
            "new.txt"
        ]
    );
    assert!(names(&fs, "/again").is_empty());
    assert!(names(&fs, "/quiet").is_empty());

    let notes = fs.metadata("/notes.txt").unwrap();
    assert_eq!(
        (notes.len(), notes.modified().seconds()),
        (36, 1_700_000_508)
    );

    // The blocks that tell where these files are.
    for (path, first_block, content) in [
        ("/fragments.bin", 0, "new fragment 0"),
        ("/fragments.bin", 4, "new fragment 4"),
        ("/pointers.bin", 0, "\0"),
        ("/pointers.bin", 12, "new thirteenth"),
        ("/pointers.bin", 13, "new fourteenth"),
    ] {
        let data = fs.read(path).unwrap();
        assert!(data[first_block * 1024..].starts_with(content.as_bytes()));
    }

    // The block was metadata, and then revoked.
    assert_eq!(
        fs.read("/reused.bin").unwrap(),
        b"data in the block of a removed directory"
    );

    // Data that the journal has, and that it had to escape.
    let data = fs.read("/journaled.bin").unwrap();
    assert!(data.starts_with(&JournalLayout::MAGIC));
    assert!(data[12..].starts_with(b" is how a commit block starts"));
    assert_eq!(&data[1024..], b"and ends in the next");
    assert_eq!(fs.read_link("/link").unwrap().as_ref().len(), 80);

    // The inode and the data are in a block group that was added.
    assert_eq!(fs.read("/new.txt").unwrap(), b"in the added group");
    assert_eq!(fs.label().to_str().unwrap(), "after");
    // The superblock has outdated counts of what is free.
    let info = fs.volume_info().unwrap();
    assert_eq!(
        (
            info.block_count,
            info.free_block_count,
            info.free_inode_count
        ),
        (145, 47, 44)
    );
}

/// The log ends with the last transaction that has a valid commit block.
#[test]
fn test_incomplete_transaction() {
    for (sequence, offset) in [(506, 900), (507, 16), (508, 8)] {
        let mut data = UNCLEAN.to_vec();
        data[commit_block(sequence)][offset] ^= 1;
        let fs = load(&data);
        assert!(fs.layout().journal_problem().is_none());
        // A commit block counts without its last sectors.
        let last = if offset < 512 { sequence - 1 } else { 508 };
        assert_eq!(names(&fs, "/quiet").is_empty(), last >= 506);
        let label = if last >= 507 { "after" } else { "before" };
        assert_eq!(fs.label().to_str().unwrap(), label);
        assert_eq!(fs.exists("/new.txt").unwrap(), last >= 508);
    }
}

/// If the newest copy of a block is damaged, the one before it counts.
#[test]
fn test_damaged_copies() {
    let mut data = UNCLEAN.to_vec();
    let mut directories = Vec::new();
    loop {
        let fs = load(&data);
        directories.push(names(&fs, "/").len());
        // The directory itself.
        let Some(copy) = fs.layout().replayed_blocks(13..14).first() else {
            break;
        };
        let copy_index = u32::try_from(copy.copy_index).unwrap();
        data[block_range(0, copy_index, 1024)][1000] ^= 1;
    }
    // Transactions 508, 505, 503, 502 and 501, and the directory in its place.
    assert_eq!(directories, [9, 8, 6, 4, 6, 4]);
    assert_eq!(
        *load(&data).layout().journal_problem().unwrap(),
        CorruptKind::JournalDataBlock
    );
}

/// What can't be replayed does not keep the rest from being read.
#[test]
fn test_unusable_journal() {
    let in_place = ["notes.txt", "fragments.bin", "pointers.bin", "quiet"];
    let check = |data: &[u8]| {
        let fs = load(data);
        assert_eq!(names(&fs, "/"), in_place);
        assert!(fs.layout().replayed_blocks(0..u64::MAX).is_empty());
        fs.layout().journal_problem().map(|problem| match problem {
            Ext4Error::Corrupt(_) => "corrupt",
            Ext4Error::Incompatible(_) => "incompatible",
            _ => "other",
        })
    };
    let superblock = 64 * 1024;
    for (offset, problem) in [(0, "corrupt"), (4, "incompatible"), (0xfc, "corrupt")] {
        let mut data = UNCLEAN.to_vec();
        data[superblock + offset] ^= 1;
        assert_eq!(check(&data), Some(problem));
    }
    // The source ends in front of the journal, in front of the first
    // transaction, and within it.
    for num_blocks in [64, 100, 110] {
        assert_eq!(check(&UNCLEAN[..num_blocks * 1024]), Some("corrupt"));
    }
}

/// `UNMOUNTED` as if it had not been, with nothing in place of what its
/// journal holds.
fn make_unclean() -> Vec<u8> {
    let mut data = UNMOUNTED.to_vec();
    data[1024 + 0x60] |= 0x4;
    let superblock = 40 * 4096;
    data[superblock + 0x18..superblock + 0x1c].copy_from_slice(&100_u32.to_be_bytes());
    data[superblock + 0x1c..superblock + 0x20].copy_from_slice(&41_u32.to_be_bytes());
    data[10 * 4096..12 * 4096].fill(0);
    let journal_inode = 8;
    for inode in (1..=32).filter(|inode| *inode != journal_inode) {
        data[4 * 4096 + (inode - 1) * 256..][..256].fill(0);
    }
    data
}

fn assert_same_files(fs: &Ext4, expected: &Ext4) {
    for path in ["/", "/docs"] {
        assert_eq!(names(fs, path), names(expected, path));
    }
    for path in ["/kept.txt", "/fresh.txt", "/docs/notes.txt"] {
        assert_eq!(fs.read(path).unwrap(), expected.read(path).unwrap());
        assert_eq!(
            fs.metadata(path).unwrap().modified(),
            expected.metadata(path).unwrap().modified()
        );
    }
}

/// Journals without checksums are replayed as well.
#[test]
fn test_journal_without_checksums() {
    let fs = load(&make_unclean());
    assert_same_files(&fs, &load(UNMOUNTED));
    let blocks = fs.layout().replayed_blocks(0..u64::MAX);
    let blocks: Vec<u64> = blocks.iter().map(|block| block.block_index).collect();
    assert_eq!(blocks, [4, 5, 10, 11]);
    assert_eq!(fs.layout().replayed_blocks(5..11).len(), 2);
    assert!(fs.layout().replayed_blocks(6..10).is_empty());
}

/// A journal that claims a block outside of the filesystem.
#[test]
fn test_missing_journal_block() {
    let mut data = make_unclean();
    let fs = load(&data);
    assert_eq!(names(&fs, "/"), ["kept.txt", "docs", "fresh.txt"]);
    // The newest copy of the root directory.
    let copy_index = fs.layout().replayed_blocks(10..11)[0].copy_index;
    let position = u32::try_from(copy_index).unwrap() - 40;

    // Extents of the journal: up to there, that block, and the rest.
    let extents = &mut data[4 * 4096 + 7 * 256 + 40..][..60];
    extents[2] = 3;
    for (index, (first, num_blocks, block_index)) in [
        (0, position, 40),
        (position, 1, 1_000_000),
        (position + 1, 71 - position, 41 + position),
    ]
    .into_iter()
    .enumerate()
    {
        let extent = &mut extents[12 + index * 12..][..12];
        extent[..4].copy_from_slice(&first.to_le_bytes());
        extent[4..8].copy_from_slice(&num_blocks.to_le_bytes());
        extent[8..].copy_from_slice(&u32::to_le_bytes(block_index));
    }
    let fs = load(&data);
    assert_eq!(names(&fs, "/"), ["kept.txt", "docs"]);
    assert_eq!(
        *fs.layout().journal_problem().unwrap(),
        CorruptKind::JournalDataBlock
    );
}

/// Journals with one checksum per transaction.
#[test]
fn test_transaction_checksums() {
    let mut data = make_unclean();
    let layout = JournalLayout::from_superblock(&data[40 * 4096..41 * 4096], 72).unwrap();
    data[40 * 4096 + 0x27] = 1; // the feature
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_MPEG_2);
    let mut checksum = crc.digest();
    let mut position = 41;
    let mut last_data = 0..0;
    while let Some(control) = layout.control_block(&data[block_range(40, position, 4096)]) {
        match &control {
            JournalControlBlock::Descriptor { .. } => {
                for step in 0..control.span() {
                    let range = block_range(40, layout.advance(position, step), 4096);
                    checksum.update(&data[range.clone()]);
                    last_data = range;
                }
            }
            JournalControlBlock::Revocation { .. } => {}
            JournalControlBlock::Commit { sequence } => {
                let block = &mut data[block_range(40, position, 4096)];
                // A commit block can do without.
                if *sequence != 105 {
                    block[12..14].copy_from_slice(&[1, 4]);
                    block[16..20].copy_from_slice(&checksum.finalize().to_be_bytes());
                }
                checksum = crc.digest();
                if *sequence == 110 {
                    break;
                }
            }
        }
        position = layout.advance(position, control.span());
    }
    let expected = load(UNMOUNTED);
    assert_same_files(&load(&data), &expected);

    // The last one of these transactions removed two files.
    data[last_data][4095] ^= 1;
    let fs = load(&data);
    assert_eq!(names(&expected, "/docs"), ["notes.txt"]);
    assert_eq!(
        names(&fs, "/docs"),
        ["notes.txt", "secret.key", "final.txt"]
    );
}

/// A log without end is not followed forever.
#[test]
fn test_endless_log() {
    let mut data = make_unclean();
    for index in 1..72 {
        let block = &mut data[block_range(40, index, 4096)];
        block.fill(0);
        block[..4].copy_from_slice(&JournalLayout::MAGIC);
        block[7] = 1;
        block[11] = 100;
        block[19] = 0xa;
    }
    let fs = load(&data);
    assert!(fs.layout().replayed_blocks(0..u64::MAX).is_empty());
}
