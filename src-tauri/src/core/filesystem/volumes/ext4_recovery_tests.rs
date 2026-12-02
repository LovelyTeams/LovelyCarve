use super::*;

const FILE: u16 = 0o100_644;
const DIR: u16 = 0o040_755;

/// A raw inode with `links` links, `dtime`, `generation`, a creation time and,
/// when `extent` names a block, a one-extent tree mapping `size` bytes.
fn inode(
    mode: u16,
    size: u32,
    links: u16,
    dtime: u32,
    generation: u32,
    extent: Option<u32>,
) -> RawInode {
    let mut bytes = [0u8; 256];
    bytes[0..2].copy_from_slice(&mode.to_le_bytes());
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    bytes[20..24].copy_from_slice(&dtime.to_le_bytes());
    bytes[26..28].copy_from_slice(&links.to_le_bytes());
    bytes[32..36].copy_from_slice(&0x8_0000u32.to_le_bytes());
    bytes[40..42].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
    bytes[44..46].copy_from_slice(&4u16.to_le_bytes());
    if let Some(block) = extent {
        bytes[42..44].copy_from_slice(&1u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        bytes[60..64].copy_from_slice(&block.to_le_bytes());
    }
    bytes[100..104].copy_from_slice(&generation.to_le_bytes());
    bytes[128..130].copy_from_slice(&32u16.to_le_bytes());
    bytes[144..148].copy_from_slice(&(1_700_000_000 + generation).to_le_bytes());
    RawInode::parse(12, &bytes).unwrap()
}

fn version(order: u32, inode: RawInode) -> InodeVersion {
    InodeVersion {
        order,
        journal_block: 100 + order,
        inode,
    }
}

fn seen(order: u32, name: &str) -> Sighting {
    Sighting {
        order,
        name: name.to_string(),
        file_type: 1,
    }
}

/// `(name, chosen order, chosen size)` of each deleted file.
fn summary(files: &[DeletedFile]) -> Vec<(String, u32, u64)> {
    files
        .iter()
        .map(|file| {
            (
                file.name.clone(),
                file.version.order,
                file.version.inode.size,
            )
        })
        .collect()
}

fn record(inode: u32, name: &[u8], file_type: u8, length: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&inode.to_le_bytes());
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.push(name.len() as u8);
    bytes.push(file_type);
    bytes.extend_from_slice(name);
    bytes.resize(usize::from(length), 0);
    bytes
}

#[test]
fn directory_records_follow_the_chain_and_skip_wiped_and_tail_records() {
    let mut block = [
        record(2, b".", 2, 12),
        record(2, b"..", 2, 12),
        // The wiped entry after `notes.txt` left 16 zero bytes in its length.
        record(14, b"notes.txt", 1, 36),
        record(0, b"", 0, 1024 - 60 - 12),
        record(0, b"", 0xde, 12),
    ]
    .concat();
    assert_eq!(block.len(), 1024);
    assert_eq!(
        directory_records(&block),
        Some(vec![
            DirectoryRecord {
                inode: 2,
                name: ".".into(),
                file_type: 2
            },
            DirectoryRecord {
                inode: 2,
                name: "..".into(),
                file_type: 2
            },
            DirectoryRecord {
                inode: 14,
                name: "notes.txt".into(),
                file_type: 1
            },
        ])
    );
    // A record length that runs past the block, or one that is not a
    // multiple of four, means the bytes are not a directory block.
    block[28..30].copy_from_slice(&2000u16.to_le_bytes());
    assert_eq!(directory_records(&block), None);
    block[28..30].copy_from_slice(&38u16.to_le_bytes());
    assert_eq!(directory_records(&block), None);
    assert_eq!(directory_records(&[0u8; 1024]), None);
    let mut named = record(9, b"bad/name", 1, 1024);
    assert_eq!(directory_records(&named), None);
    named[8..16].copy_from_slice(b"goodname");
    assert_eq!(
        directory_records(&named).map(|records| records.len()),
        Some(1)
    );
}

#[test]
fn a_shredded_file_is_one_entry_named_before_the_renames() {
    // `shred -u flag.txt`: the content grows to a full block, is truncated,
    // the name walks through 00000000 … 0 and is unlinked; then a new file
    // takes the inode number.
    let versions = [
        version(0, inode(FILE, 0, 1, 0, 7, None)),
        version(1, inode(FILE, 57, 1, 0, 7, Some(500))),
        version(2, inode(FILE, 4096, 1, 0, 7, Some(500))),
        version(3, inode(FILE, 0, 1, 0, 7, None)),
        version(6, inode(FILE, 0, 0, 0, 7, None)),
        version(7, inode(FILE, 0, 0, 1_700_000_100, 7, None)),
        version(8, inode(FILE, 15, 1, 0, 9, Some(600))),
    ];
    let sightings = [
        seen(0, "flag.txt"),
        seen(2, "flag.txt"),
        seen(3, "00000000"),
        seen(4, "0000000"),
        seen(5, "0"),
    ];
    let live = inode(FILE, 15, 1, 0, 9, Some(600));
    assert_eq!(
        summary(&deleted_files(&sightings, &versions, Some(&live))),
        [("flag.txt".to_string(), 2, 4096)]
    );
}

#[test]
fn a_file_unlinked_before_truncation_reads_its_unlinked_version() {
    let versions = [
        version(0, inode(FILE, 0, 1, 0, 3, None)),
        version(1, inode(FILE, 65, 1, 0, 3, Some(700))),
        version(6, inode(FILE, 65, 0, 0, 3, Some(700))),
        version(7, inode(FILE, 0, 0, 1_700_000_200, 3, None)),
    ];
    let sightings = [
        seen(0, "secret.key"),
        seen(1, "secret.key"),
        seen(5, "secret.key"),
    ];
    let live = inode(FILE, 0, 0, 1_700_000_200, 3, None);
    assert_eq!(
        summary(&deleted_files(&sightings, &versions, Some(&live))),
        [("secret.key".to_string(), 6, 65)]
    );
}

#[test]
fn an_old_name_of_a_linked_file_is_not_a_deleted_file() {
    let versions = [version(0, inode(FILE, 9, 1, 0, 4, Some(800)))];
    let live = inode(FILE, 9, 1, 0, 4, Some(800));
    assert!(deleted_files(&[seen(0, "draft.txt")], &versions, Some(&live)).is_empty());
}

#[test]
fn a_reused_inode_number_keeps_the_old_file_apart() {
    // `old.log` (generation 5) was deleted; generation 6 is a live file that
    // took the number. The old name reads the old content only.
    let versions = [
        version(0, inode(FILE, 10, 1, 0, 5, Some(900))),
        version(2, inode(FILE, 0, 0, 1_700_000_300, 5, None)),
        version(3, inode(FILE, 6, 1, 0, 6, Some(901))),
    ];
    let live = inode(FILE, 6, 1, 0, 6, Some(901));
    assert_eq!(
        summary(&deleted_files(
            &[seen(1, "old.log")],
            &versions,
            Some(&live)
        )),
        [("old.log".to_string(), 0, 10)]
    );
    // Without a version at or before the sighting, the next version decides.
    assert_eq!(
        summary(&deleted_files(
            &[seen(1, "late.log")],
            &versions[1..],
            Some(&live)
        )),
        [("late.log".to_string(), 2, 0)]
    );
}

#[test]
fn hard_links_stay_separate_and_mismatched_types_are_dropped() {
    let versions = [
        version(0, inode(FILE, 4, 2, 0, 8, Some(910))),
        version(1, inode(FILE, 0, 0, 1_700_000_400, 8, None)),
    ];
    let mut directory = seen(0, "dir-looking");
    directory.file_type = 2;
    let files = deleted_files(
        &[seen(0, "a"), seen(0, "b"), directory],
        &versions,
        Some(&inode(FILE, 0, 0, 1_700_000_400, 8, None)),
    );
    assert_eq!(
        summary(&files),
        [("a".to_string(), 0, 4), ("b".to_string(), 0, 4)]
    );
    // A directory version matches a directory record.
    let directory_versions = [version(0, inode(DIR, 1024, 2, 0, 1, Some(920)))];
    let mut subdirectory = seen(0, "sub");
    subdirectory.file_type = 2;
    assert_eq!(
        summary(&deleted_files(&[subdirectory], &directory_versions, None)),
        [("sub".to_string(), 0, 1024)]
    );
}

#[test]
fn content_needs_a_size_and_a_mapped_block() {
    assert!(!has_content(&inode(FILE, 0, 1, 0, 1, Some(5))));
    assert!(!has_content(&inode(FILE, 10, 1, 0, 1, None)));
    assert!(has_content(&inode(FILE, 10, 1, 0, 1, Some(5))));
}
