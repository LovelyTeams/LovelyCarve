//! Application-level content/metadata regressions for the ext capability audit.

use super::ext4::{canonical_ext4_id, open_ext4_in_session, Ext4Source, Ext4Volume};
use crate::core::catalog::snapshot::volume_snapshot::test_support::walk;
use crate::core::evidence::image::{BadRegion, DiskImage, PartitionKind};
use crate::core::evidence::partitions::{Partition, SectorSource};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{children_for_image, FsSession, NodeKind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{io::Write, sync::Arc, time::Duration};

const FIXTURE: &[u8] = include_bytes!("../../../../vendor/ext4-view/test_data/audit_ext.bin");
const JOURNAL_FIXTURE: &[u8] =
    include_bytes!("../../../../vendor/ext4-view/test_data/journal_ext.bin");
/// A volume that lost power.
const UNCLEAN_FIXTURE: &[u8] =
    include_bytes!("../../../../vendor/ext4-view/test_data/unclean_ext.bin");

fn fixture_volume(bytes: &[u8]) -> (tempfile::NamedTempFile, Ext4Volume) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    let image = Arc::new(DiskImage::open(file.path()).unwrap());
    let volume = Ext4Volume::open(
        image,
        Ext4Source::Partition(0),
        0,
        bytes.len() as u64,
        "part:0".into(),
    )
    .unwrap();
    (file, volume)
}

fn journal_volume() -> (tempfile::NamedTempFile, Ext4Volume) {
    fixture_volume(JOURNAL_FIXTURE)
}

/// `(name, deleted, size)` of each listed entry, in listing order.
fn listing(nodes: &[crate::core::filesystem::tree::fs_tree::FsNode]) -> Vec<(&str, bool, u64)> {
    nodes
        .iter()
        .map(|node| (node.name.as_str(), node.deleted, node.size))
        .collect()
}

#[test]
fn journal_copies_list_wiped_entries_and_read_their_old_versions() {
    let (_file, volume) = journal_volume();
    let docs = volume.children(12, true).unwrap();
    // `tmp.txt` → `final.txt` is one file; `draft.txt` is an old name of the
    // live `notes.txt`; the uncommitted `ghost.txt` and the `foreign.txt` of a
    // directory that owned the block before `docs` are not entries of `docs`.
    assert_eq!(
        listing(&docs),
        [
            ("final.txt", true, 12),
            ("notes.txt", false, 6),
            ("old.log", true, 13),
            ("secret.key", true, 25),
        ]
    );
    for (name, expected) in [
        ("secret.key", &b"journal-recovered secret\n"[..]),
        ("old.log", b"old log line\n"),
        ("final.txt", b"final draft\n"),
    ] {
        let node = docs.iter().find(|node| node.name == name).unwrap();
        assert!(node.id.starts_with("recover:ext4:part:0:"), "{}", node.id);
        let inode = volume.node_inode(&node.id).unwrap();
        assert_eq!(
            volume.read_inode_data(&inode, usize::MAX).unwrap(),
            expected
        );
        let mut streamed = Vec::new();
        volume
            .stream_inode_data(&inode, 5, |bytes| {
                streamed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(streamed, expected);
        assert_eq!(
            volume.read_inode_range(&inode, 4, 3).unwrap(),
            expected[4..7]
        );
    }
    // Inode 15 now belongs to `/fresh.txt`: the deleted `old.log` reads its
    // own version, the live file its own content.
    let old_log = docs.iter().find(|node| node.name == "old.log").unwrap();
    assert_eq!(old_log.inode, Some(15));
    let fresh = volume.read_inode(15).unwrap();
    assert_eq!(volume.read_inode_data(&fresh, 64).unwrap(), b"fresh file\n");

    let root = volume.children(2, true).unwrap();
    assert_eq!(
        listing(&root),
        [
            ("docs", false, 4096),
            ("foreign", true, 4096),
            ("fresh.txt", false, 11),
            ("kept.txt", false, 5),
        ]
    );
    // A journal block that holds nothing, or a copy of another block than the
    // inode's table, is refused.
    let history = volume.read_journal_history().unwrap();
    let directory_copy = history.copies(11)[0].journal_block;
    let secret = &docs
        .iter()
        .find(|node| node.name == "secret.key")
        .unwrap()
        .id;
    let (stem, _) = secret.rsplit_once(":j").unwrap();
    assert!(volume.node_inode(&format!("{stem}:j9999")).is_err());
    assert!(volume
        .node_inode(&format!("{stem}:j{directory_copy}"))
        .is_err());

    // The superblock of a 4 KiB-block volume lies inside block 0.
    assert_eq!(volume.journal_inode().unwrap(), Some(8));
    let journal = history.journal();
    assert_eq!(journal.transactions, 12);
    assert_eq!(journal.revoked, [11, 12]);
}

/// The entry named `name` among `nodes`.
fn named<'a>(
    nodes: &'a [crate::core::filesystem::tree::fs_tree::FsNode],
    name: &str,
) -> &'a crate::core::filesystem::tree::fs_tree::FsNode {
    nodes.iter().find(|node| node.name == name).unwrap()
}

#[test]
fn a_removed_directory_lists_what_the_journal_kept_of_it() {
    let (_file, volume) = journal_volume();
    let root = volume.children(2, true).unwrap();
    let foreign = named(&root, "foreign");
    // `docs` has the block of `foreign` now; only the copy from before the
    // removal names what `foreign` held.
    let entries = volume.removed_directory_children(&foreign.id).unwrap();
    assert_eq!(
        listing(&entries),
        [("inner", true, 4096), ("foreign.txt", true, 8)]
    );
    assert!(entries
        .iter()
        .all(|node| node.parent_id.as_deref() == Some(foreign.id.as_str())));
    let read = |id: &str| content(&volume, &volume.node_inode(id).unwrap());
    assert_eq!(read(&named(&entries, "foreign.txt").id), b"foreign\n");
    let inner = volume
        .removed_directory_children(&named(&entries, "inner").id)
        .unwrap();
    assert_eq!(listing(&inner), [("deep.txt", true, 23)]);
    assert_eq!(read(&inner[0].id), b"deep in a removed tree\n");
    // A file that is no directory lists nothing.
    assert!(volume
        .removed_directory_children(&inner[0].id)
        .unwrap()
        .is_empty());
}

#[test]
fn walks_go_into_removed_directories_and_volume_indexes_do_not() {
    let (_source, session) = fixture_session(JOURNAL_FIXTURE, None);
    let foreign = named(&children_for_image(&session, "part:0").unwrap(), "foreign")
        .id
        .clone();
    assert_eq!(
        listing(&children_for_image(&session, &foreign).unwrap()),
        [("inner", true, 4096), ("foreign.txt", true, 8)]
    );
    let mut paths = Vec::new();
    let unreadable = FsSession::new(&session)
        .walk_visit_from("part:0", &mut |entry| {
            paths.push(entry.path.clone());
            Ok(true)
        })
        .unwrap();
    assert!(unreadable.is_empty());
    assert!(paths.iter().any(|path| path == "/foreign/inner/deep.txt"));
    let (listings, _) = walk(&session, "part:0", 1000).unwrap();
    assert!(listings.children("ext4:part:0:12").is_some());
    assert!(listings.children(&foreign).is_none());
}

#[test]
fn a_removed_directory_never_holds_itself_or_the_one_it_is_in() {
    let (_file, volume) = journal_volume();
    // The copy of the block of `inner` that `mkdir` left: `deep.txt` follows
    // `.` and `..`.
    let copy = volume.read_journal_history().unwrap().copies(12)[0].journal_block;
    let record = (40 + copy as usize) * 4096 + 24;
    for (inode, name) in [(21u32, "itself"), (18, "the one it is in")] {
        let mut bytes = JOURNAL_FIXTURE.to_vec();
        bytes[record..record + 4].copy_from_slice(&inode.to_le_bytes());
        bytes[record + 7] = 2;
        let (_file, volume) = fixture_volume(&bytes);
        let root = volume.children(2, true).unwrap();
        let foreign = volume
            .removed_directory_children(&named(&root, "foreign").id)
            .unwrap();
        let inner = volume
            .removed_directory_children(&named(&foreign, "inner").id)
            .unwrap();
        assert!(inner.is_empty(), "{name}: {:?}", listing(&inner));
    }
}

/// The content of `inode`, which every way to read it has to agree on.
fn content(volume: &Ext4Volume, inode: &super::ext4::Ext4Inode) -> Vec<u8> {
    let content = volume.read_inode_data(inode, usize::MAX).unwrap();
    let mut streamed = Vec::new();
    volume
        .stream_inode_data(inode, 4096, |bytes| {
            streamed.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
    assert_eq!(streamed, content);
    for start in [0, 2, 1022, 1030, 12 * 1024 - 2] {
        let from = start.min(content.len());
        let to = (start + 8).min(content.len());
        let range = volume.read_inode_range(inode, start as u64, 8).unwrap();
        assert_eq!(range, content[from..to]);
    }
    content
}

#[test]
fn a_volume_that_lost_power_is_read_as_recovery_leaves_it() {
    let (_file, volume) = fixture_volume(UNCLEAN_FIXTURE);
    let root = volume.children(2, true).unwrap();
    // `ghost.txt` was never committed. The two removed directories are known
    // from the log alone.
    assert_eq!(
        listing(&root),
        [
            ("again", false, 1024),
            ("gone", true, 1024),
            ("once", true, 1024),
            ("quiet", false, 1024),
            ("fragments.bin", false, 5 * 1024),
            ("journaled.bin", false, 1044),
            ("link", false, 80),
            ("new.txt", false, 18),
            ("notes.txt", false, 36),
            ("pointers.bin", false, 14 * 1024),
            ("reused.bin", false, 40),
        ]
    );
    let node = |name: &str| root.iter().find(|node| node.name == name).unwrap();
    assert_eq!(
        node("notes.txt").timestamps.modified.as_deref(),
        Some("2023-11-14T22:21:48+00:00")
    );
    let target = format!("/quiet/{}", "x".repeat(73));
    assert_eq!(node("link").link_target, Some(target));

    let read = |name: &str| content(&volume, &volume.node_inode(&node(name).id).unwrap());
    // The blocks that map these two are in the journal.
    for (index, block) in read("fragments.bin").chunks(1024).enumerate() {
        assert!(block.starts_with(format!("new fragment {index}").as_bytes()));
    }
    let pointers = read("pointers.bin");
    assert_eq!(pointers[..12 * 1024], [0; 12 * 1024]);
    assert!(pointers[12 * 1024..].starts_with(b"new thirteenth"));
    assert!(pointers[13 * 1024..].starts_with(b"new fourteenth"));
    // This one took the block of a removed directory, which is in there too.
    assert_eq!(
        read("reused.bin"),
        b"data in the block of a removed directory"
    );
    // So is the data of this one. It starts like a block of the journal.
    let journaled = read("journaled.bin");
    assert_eq!(journaled[..4], ext4_view::JournalLayout::MAGIC);
    assert!(journaled[12..].starts_with(b" is how a commit block starts"));
    assert!(journaled.ends_with(b"and ends in the next"));
    // The block group with the inode and the data of this one was just added.
    assert_eq!(read("new.txt"), b"in the added group");
}

#[test]
fn a_file_removed_right_before_the_power_failed_is_recovered() {
    let (_file, volume) = fixture_volume(UNCLEAN_FIXTURE);
    // The journal has the directory and the inode only as they are without the
    // file. Their places still have them as they were.
    let quiet = volume.children(21, true).unwrap();
    assert_eq!(
        listing(&quiet),
        [("old", true, 1024), ("removed.txt", true, 37)]
    );
    let removed = named(&quiet, "removed.txt");
    assert_eq!(removed.id, "recover:ext4:part:0:25:21:j0");
    assert_eq!(
        content(&volume, &volume.node_inode(&removed.id).unwrap()),
        b"removed right before the power failed"
    );
    // The place of an inode that has its newest version is no other version.
    assert!(volume.node_inode("recover:ext4:part:0:7:21:j0").is_err());
}

#[test]
fn a_tree_removed_right_before_the_power_failed_is_listed_from_its_places() {
    let (_file, volume) = fixture_volume(UNCLEAN_FIXTURE);
    let quiet = volume.children(21, true).unwrap();
    // The journal has the blocks of the two directories only as the removal
    // left them, and `early.txt` went in a transaction before. The blocks were
    // revoked, so their places still have every name.
    let old = volume
        .removed_directory_children(&named(&quiet, "old").id)
        .unwrap();
    assert_eq!(
        listing(&old),
        [
            ("deeper", true, 1024),
            ("early.txt", true, 15),
            ("inner.txt", true, 9),
        ]
    );
    let read = |id: &str| content(&volume, &volume.node_inode(id).unwrap());
    assert_eq!(read(&named(&old, "early.txt").id), b"removed earlier");
    assert_eq!(read(&named(&old, "inner.txt").id), b"inner.txt");
    let deeper = volume
        .removed_directory_children(&named(&old, "deeper").id)
        .unwrap();
    assert_eq!(listing(&deeper), [("deepest.txt", true, 11)]);
    assert_eq!(read(&deeper[0].id), b"deepest.txt");

    // The blocks of these two went to a file and to another directory.
    let root = volume.children(2, true).unwrap();
    for name in ["gone", "once"] {
        let entries = volume
            .removed_directory_children(&named(&root, name).id)
            .unwrap();
        assert!(entries.is_empty(), "{name}: {:?}", listing(&entries));
    }
}

#[test]
fn listings_are_the_same_once_all_inode_versions_are_collected() {
    for (bytes, directories) in [
        (JOURNAL_FIXTURE, [2, 11, 12]),
        (UNCLEAN_FIXTURE, [2, 16, 21]),
    ] {
        let (_file, volume) = fixture_volume(bytes);
        let (_other_file, collecting) = fixture_volume(bytes);
        let history = collecting.journal_history();
        history.add_single_read(Duration::from_secs(1));
        let mut removed = Vec::new();
        for directory in directories {
            let expected = volume.children(directory, true).unwrap();
            let nodes = collecting.children(directory, true).unwrap();
            assert_eq!(format!("{nodes:?}"), format!("{expected:?}"));
            removed.extend(expected.into_iter().filter(|node| node.deleted));
        }
        // And what the removed directories among them hold.
        let mut opened = 0;
        while let Some(node) = removed.pop() {
            if node.kind != NodeKind::Dir {
                continue;
            }
            let expected = volume.removed_directory_children(&node.id).unwrap();
            let nodes = collecting.removed_directory_children(&node.id).unwrap();
            assert_eq!(format!("{nodes:?}"), format!("{expected:?}"));
            opened += usize::from(!expected.is_empty());
            removed.extend(expected);
        }
        assert_eq!(opened, 2);
        assert!(history
            .collected(|| panic!("no listing collected the versions"))
            .is_some());
    }
}

#[test]
fn ids_of_recovered_entries_name_the_inode_they_read() {
    for (id, inode) in [
        ("recover:ext4:part:0:15:2:120", "ext4:part:0:15"),
        ("recover:ext4:part:0:15:2:j77-1", "ext4:part:0:15"),
        ("recover:ext4:part:0:15", "ext4:part:0:15"),
        ("recover:ext4:lvm:2:1:15:2:j77", "ext4:lvm:2:1:15"),
        ("ext4:part:0:15", "ext4:part:0:15"),
        ("recover:ext4:part:0", "recover:ext4:part:0"),
        ("recover:ext4:lvm:2:1", "recover:ext4:lvm:2:1"),
        ("recover:fat:part:0:15", "recover:fat:part:0:15"),
    ] {
        assert_eq!(canonical_ext4_id(id), inode);
    }
}

/// A volume of which the bytes in `damaged`, if any, count as unreadable.
struct FixtureSource {
    bytes: &'static [u8],
    damaged: Option<BadRegion>,
    reads: AtomicUsize,
}

impl SectorSource for FixtureSource {
    fn read(&self, offset: u64, length: usize) -> anyhow::Result<Vec<u8>> {
        Ok(self.read_traced(offset, length)?.0)
    }

    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_traced(&self, offset: u64, length: usize) -> anyhow::Result<(Vec<u8>, Vec<BadRegion>)> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let end = (offset as usize + length).min(self.bytes.len());
        let touched = self
            .damaged
            .filter(|damaged| offset < damaged.offset + damaged.len && end as u64 > damaged.offset);
        Ok((
            self.bytes[offset as usize..end].to_vec(),
            touched.into_iter().collect(),
        ))
    }
}

/// A session of the volume `bytes`, which is partition 0.
fn fixture_session(
    bytes: &'static [u8],
    damaged: Option<BadRegion>,
) -> (Arc<FixtureSource>, Arc<EvidenceSession>) {
    let source = Arc::new(FixtureSource {
        bytes,
        damaged,
        reads: AtomicUsize::new(0),
    });
    let image = DiskImage::from_logical_source(
        "fixture",
        "fixture".into(),
        source.clone(),
        vec![Partition {
            id: 0,
            kind: PartitionKind::Ext4,
            start_lba: 0,
            length_lba: bytes.len() as u64 / 512,
            label: None,
            unique_guid: None,
            amiga_geometry: None,
            member_of: None,
        }],
        512,
    );
    (source, Arc::new(EvidenceSession::from(image)))
}

/// The journal fixture with 512 unreadable bytes at `offset`.
fn damaged_session(offset: u64) -> (Arc<FixtureSource>, Arc<EvidenceSession>) {
    fixture_session(JOURNAL_FIXTURE, Some(BadRegion { offset, len: 512 }))
}

#[test]
fn a_session_opens_a_volume_once_and_reports_its_damage_every_time() {
    // The group descriptors.
    let (source, session) = damaged_session(4096);
    let open = || {
        let (volume, faults) = session
            .collect_read_faults(|| open_ext4_in_session(&session, Ext4Source::Partition(0)));
        (volume.unwrap(), faults.bad_regions)
    };
    let (first, damage) = open();
    assert_eq!(damage.first().map(|region| region.offset), Some(4096));
    let reads = source.reads.load(Ordering::Relaxed);
    let (second, damage_again) = open();
    assert_eq!(damage_again, damage);
    assert_eq!(source.reads.load(Ordering::Relaxed), reads);
    assert_eq!(
        listing(&second.children(12, true).unwrap()),
        listing(&first.children(12, true).unwrap())
    );
    assert!(Arc::ptr_eq(
        &first.journal_history(),
        &second.journal_history()
    ));
}

#[test]
fn a_walk_reports_the_damage_met_by_the_threads_that_list_for_it() {
    let (_file, volume) = journal_volume();
    let docs = volume.data_runs(&volume.read_inode(12).unwrap()).unwrap()[0].physical_offset;
    let (_source, session) = damaged_session(docs);
    let (walked, faults) = session.collect_read_faults(|| walk(&session, "part:0", 1000));
    let (listings, outcome) = walked.unwrap();
    assert_eq!(outcome.unreadable, []);
    assert!(listings.children("ext4:part:0:12").is_some());
    assert_eq!(
        faults.bad_regions.first().map(|region| region.offset),
        Some(docs)
    );
}

#[test]
fn lvm_fragmented_ext4_navigation_full_range_stream_and_physical_runs() {
    use crate::core::evidence::partitions::lvm2::test_support::fragmented;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&fragmented(FIXTURE)).unwrap();
    let image = Arc::new(DiskImage::open(file.path()).unwrap());
    let source = Ext4Source::Lvm {
        part_id: 0,
        lv_index: 0,
    };
    let volume = super::ext4::open_ext4_source(&image, source).unwrap();
    assert!(!volume.children(2, true).unwrap().is_empty());
    for number in [12, 15, 19] {
        let inode = volume.read_inode(number).unwrap();
        let full = volume.read_inode_data(&inode, usize::MAX).unwrap();
        let mut streamed = Vec::new();
        volume
            .stream_inode_data(&inode, 4103, |bytes| {
                streamed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(streamed, full);
        for offset in [0, 60, 1020, 8190, full.len()] {
            let from = offset.min(full.len());
            let to = (offset + 4097).min(full.len());
            assert_eq!(
                volume
                    .read_inode_range(&inode, offset as u64, 4097)
                    .unwrap(),
                full[from..to]
            );
        }
        for run in volume.physical_data_runs(&inode).unwrap() {
            let count =
                run.length
                    .min(inode.size.saturating_sub(run.logical_offset)) as usize;
            if count > 0 {
                assert_eq!(
                    image.read_range(run.physical_offset, count).unwrap(),
                    full[run.logical_offset as usize..run.logical_offset as usize + count]
                );
            }
        }
    }
    assert_eq!(volume.extended_attributes(16).unwrap()[0].value.len(), 1024);
    assert_eq!(
        volume
            .symlink_target(&volume.read_inode(18).unwrap())
            .unwrap(),
        format!("/{}", "p".repeat(79))
    );
}

#[test]
fn ext4_all_read_paths_agree_for_inline_sparse_indirect_and_unwritten_data() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(FIXTURE).unwrap();
    let image = Arc::new(DiskImage::open(file.path()).unwrap());
    let volume = Ext4Volume::open(
        image,
        Ext4Source::Partition(0),
        0,
        FIXTURE.len() as u64,
        "part:0".into(),
    )
    .unwrap();
    for (number, expected) in [
        (12, (0..80).collect::<Vec<u8>>()),
        (
            15,
            (1..=12)
                .flat_map(|byte| vec![byte; 1024])
                .chain(vec![b'L'; 1024])
                .chain(vec![0; 1024])
                .collect(),
        ),
        (19, [vec![0; 1024], vec![b'W'; 1024]].concat()),
    ] {
        let inode = volume.read_inode(number).unwrap();
        assert_eq!(
            volume.read_inode_data(&inode, usize::MAX).unwrap(),
            expected
        );
        let mut streamed = Vec::new();
        assert_eq!(
            volume
                .stream_inode_data(&inode, 4096, |bytes| {
                    streamed.extend_from_slice(bytes);
                    Ok(())
                })
                .unwrap(),
            expected.len() as u64
        );
        assert_eq!(streamed, expected);
        for (start, length) in [
            (0, 0),
            (57, 10),
            (60, 40),
            (1020, 20),
            (12 * 1024 - 3, 1030),
            (expected.len(), 1),
        ] {
            let from = start.min(expected.len());
            let to = start.saturating_add(length).min(expected.len());
            assert_eq!(
                volume
                    .read_inode_range(&inode, start as u64, length)
                    .unwrap(),
                expected[from..to]
            );
        }
        assert_eq!(
            volume.read_inode_range(&inode, u64::MAX, 10).unwrap(),
            Vec::<u8>::new()
        );
        // The in-place reader fills a buffer that still holds other bytes:
        // forward in odd pieces, then back at an earlier offset.
        let mut in_place = Vec::new();
        volume
            .with_range_reader(&inode, &mut |read_at| {
                let mut buffer = [0xA5u8; 1500];
                let mut offset = 0u64;
                loop {
                    buffer.fill(0xA5);
                    let read = read_at(offset, &mut buffer)?;
                    in_place.extend_from_slice(&buffer[..read]);
                    offset += read as u64;
                    if read < buffer.len() {
                        break;
                    }
                }
                buffer.fill(0xA5);
                let read = read_at(3, &mut buffer[..40])?;
                assert_eq!(buffer[..read], expected[3..43]);
                Ok(())
            })
            .unwrap();
        assert_eq!(in_place, expected);
        // Every byte outside the reported data ranges is zero.
        let mut stored = vec![false; expected.len()];
        let mut previous_end = 0u64;
        for (start, len) in volume.data_ranges(&inode).unwrap() {
            assert!(start >= previous_end && len > 0, "inode {number}");
            previous_end = start + len;
            stored[start as usize..previous_end as usize].fill(true);
        }
        assert!(
            expected
                .iter()
                .zip(&stored)
                .all(|(byte, stored)| *stored || *byte == 0),
            "inode {number} has data outside its reported ranges"
        );
    }
    assert_eq!(
        volume.data_ranges(&volume.read_inode(12).unwrap()).unwrap(),
        vec![(0, 80)]
    );
    assert!(volume
        .data_runs(&volume.read_inode(12).unwrap())
        .unwrap()
        .is_empty());
    assert_eq!(
        volume
            .data_runs(&volume.read_inode(15).unwrap())
            .unwrap()
            .last()
            .unwrap()
            .logical_offset,
        12 * 1024
    );
    assert_eq!(
        volume
            .children(13, true)
            .unwrap()
            .into_iter()
            .map(|node| node.name)
            .collect::<Vec<_>>(),
        ["base", "tail"]
    );
    assert_eq!(volume.extended_attributes(16).unwrap()[0].value.len(), 1024);
    assert_eq!(
        volume
            .symlink_target(&volume.read_inode(18).unwrap())
            .unwrap(),
        format!("/{}", "p".repeat(79))
    );
}

#[test]
fn ext4_allocated_data_cannot_cross_the_evidence_volume() {
    let mut bytes = FIXTURE.to_vec();
    let inode = 4096 + 18 * 256;
    bytes[inode + 64 + 8..inode + 64 + 12].copy_from_slice(&64u32.to_le_bytes());
    bytes.extend(vec![b'X'; 1024]); // adjacent partition bytes are present but out of bounds
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&bytes).unwrap();
    let image = Arc::new(DiskImage::open(file.path()).unwrap());
    let volume = Ext4Volume::open(
        image,
        Ext4Source::Partition(0),
        0,
        FIXTURE.len() as u64,
        "part:0".into(),
    )
    .unwrap();
    let inode = volume.read_inode(19).unwrap();
    assert!(volume.read_inode_data(&inode, 2048).is_err());
    assert!(volume.stream_inode_data(&inode, 4096, |_| Ok(())).is_err());
}
