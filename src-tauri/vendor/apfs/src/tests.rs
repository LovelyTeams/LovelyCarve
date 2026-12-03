use super::*;
use std::io::{Cursor, Read, Seek, SeekFrom};

const BASIC: &[u8] = include_bytes!("../tests/data/basic.apfs");
const CASE_SENSITIVE: &[u8] = include_bytes!("../tests/data/case-sensitive.apfs");
const COMPRESSED: &[u8] = include_bytes!("../tests/data/compressed.apfs");
const FUSION_MAIN: &[u8] = include_bytes!("../tests/data/fusion-main.apfs");
const FUSION_TIER2: &[u8] = include_bytes!("../tests/data/fusion-tier2.apfs");

#[test]
fn fusion_reads_tier2_metadata_data_and_dirty_cache_bytes() {
    let mut volume = ApfsVolume::open_sources(
        Cursor::new(FUSION_MAIN),
        Some(Cursor::new(FUSION_TIER2)),
        Some(0),
    )
    .unwrap();
    let mut expected = vec![b'A'; 4096];
    expected.extend([b'B'; 904]);
    assert_eq!(volume.read_file("/plain.bin").unwrap(), expected);
    let mut streamed = Vec::new();
    volume.read_file_to("/clone.bin", &mut streamed).unwrap();
    assert_eq!(streamed, expected);
    assert_eq!(
        volume.read_file_range("/plain.bin", 4095, 3).unwrap(),
        b"ABB"
    );
    let tag = fusion::TIER2_OFFSET / 4096;
    assert_eq!(
        volume.extent_source_spans(tag + 3, 5000).unwrap(),
        [
            SourceSpan {
                tier: FusionTier::Secondary,
                offset: 3 * 4096,
                length: 4096
            },
            SourceSpan {
                tier: FusionTier::Main,
                offset: 13 * 4096,
                length: 904
            },
        ]
    );
    assert!(volume.extent_source_spans(tag + 7, 4097).is_err());
    assert!(volume.extent_source_spans(23, 4097).is_err());
}

#[test]
fn fusion_rejects_a_mixed_pair_truncated_member_or_pending_write_back() {
    let stamp = |block: &mut [u8]| {
        let sum = fletcher::fletcher64(&block[8..]).to_le_bytes();
        block[..8].copy_from_slice(&sum);
    };
    let mut unrelated = FUSION_TIER2.to_vec();
    unrelated[0x500] ^= 1;
    stamp(&mut unrelated[..4096]);
    assert!(
        ApfsVolume::list_source_volumes(
            Cursor::new(FUSION_MAIN),
            Some(Cursor::new(unrelated.as_slice()))
        )
        .is_err()
    );

    let mut padded_main = FUSION_MAIN.to_vec();
    padded_main.extend([0; 4096]);
    assert!(
        ApfsVolume::list_source_volumes(
            Cursor::new(padded_main.as_slice()),
            Some(Cursor::new(&FUSION_TIER2[..7 * 4096]))
        )
        .is_err()
    );

    let mut pending = FUSION_MAIN.to_vec();
    let wbc = &mut pending[21 * 4096..22 * 4096];
    wbc[72] = 1;
    stamp(wbc);
    let result = ApfsVolume::list_source_volumes(
        Cursor::new(pending.as_slice()),
        Some(Cursor::new(FUSION_TIER2)),
    );
    assert!(
        matches!(result, Err(ApfsError::Unsupported(message)) if message.contains("write-back"))
    );
}

#[test]
#[ignore = "requires a paired mkapfs Fusion fixture"]
fn independently_formatted_fusion_pair_opens() {
    let folder = std::path::PathBuf::from(
        std::env::var_os("LOVELYCARVE_APFS_FUSION_ORACLE").expect("Fusion sample directory"),
    );
    let devices = || {
        (
            std::fs::File::open(folder.join("first-tier.img")).unwrap(),
            std::fs::File::open(folder.join("second-tier.img")).unwrap(),
        )
    };
    let (main, tier2) = devices();
    let info = ApfsVolume::container_source_info(main, Some(tier2)).unwrap();
    assert_ne!(
        info.incompatible_features & superblock::NX_INCOMPAT_FUSION,
        0
    );
    let (main, tier2) = devices();
    let volumes = ApfsVolume::list_source_volumes(main, Some(tier2)).unwrap();
    assert_eq!(volumes[0].name, "LovelyCarveFusion");
    let (main, tier2) = devices();
    let mut volume = ApfsVolume::open_sources(main, Some(tier2), None).unwrap();
    volume.list_directory("/").unwrap();
    let (main, _) = devices();
    assert!(matches!(
        ApfsVolume::open(main),
        Err(ApfsError::Unsupported(_))
    ));
    let (main, tier2) = devices();
    assert!(ApfsVolume::open_sources(tier2, Some(main), None).is_err());
}

#[test]
#[ignore = "requires four APFS software encryption fixtures"]
fn native_software_encryption_matches_plaintext_oracles() {
    use std::fs::File;

    struct Source {
        file: File,
        base: u64,
    }
    impl Read for Source {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            self.file.read(bytes)
        }
    }
    impl Seek for Source {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            let position = match position {
                SeekFrom::Start(offset) => SeekFrom::Start(self.base + offset),
                other => other,
            };
            Ok(self.file.seek(position)? - self.base)
        }
    }

    let folder = std::path::PathBuf::from(
        std::env::var_os("LOVELYCARVE_APFS_ENCRYPTION_ORACLE")
            .expect("APFS software encryption fixture directory"),
    );
    let pattern: Vec<u8> = (0..262144)
        .map(|index| ((index * 131 + 17) % 253) as u8)
        .collect();
    for (image, base, index, password, path, expected) in [
        (
            "dfvfs-apfs-encrypted.img",
            20480,
            0,
            "apfs-TEST",
            "/a_directory/another_file",
            b"This is another file.\n".as_slice(),
        ),
        (
            "macos-apfs-native-filevault.img",
            0,
            0,
            "apfs-FV-TEST-2026",
            "/marker.txt",
            b"APFS-FILEVAULT-GROUND-TRUTH-MARKER-0123456789\n".as_slice(),
        ),
        (
            "qnxprobe/apfs-encrypted.img",
            20480,
            1,
            "qnxprobe-apfs-test",
            "/docs/pattern.bin",
            &pattern,
        ),
        (
            "qnxprobe/apfs-converted.img",
            20480,
            0,
            "qnxprobe-apfs-convert",
            "/docs/pattern.bin",
            &pattern,
        ),
    ] {
        let source = || Source {
            file: File::open(folder.join(image)).unwrap(),
            base,
        };
        let listed = ApfsVolume::list_volumes(source()).unwrap();
        assert!(
            listed
                .iter()
                .any(|volume| volume.index == index && volume.encrypted)
        );
        assert!(
            matches!(
                ApfsVolume::open_index(source(), index),
                Err(ApfsError::Locked)
            ),
            "{image}"
        );
        assert!(
            matches!(
                ApfsVolume::unlock_sources(source(), None, index, b"wrong"),
                Err(ApfsError::InvalidCredential)
            ),
            "{image}"
        );
        let mut volume = ApfsVolume::unlock_sources(source(), None, index, password.as_bytes())
            .unwrap_or_else(|error| panic!("{image}: {error}"));
        let key = volume.unlocked_key().unwrap();
        assert!(!volume.list_directory("/").unwrap().is_empty(), "{image}");
        assert!(volume.list_snapshots().unwrap().is_empty(), "{image}");
        assert_eq!(volume.read_file(path).unwrap(), expected, "{image}");
        let mut streamed = Vec::new();
        volume.read_file_to(path, &mut streamed).unwrap();
        assert_eq!(streamed, expected, "{image}");
        let start = (expected.len() / 2).min(511);
        let end = (start + 1053).min(expected.len());
        assert_eq!(
            volume
                .read_file_range(path, start as u64, end - start)
                .unwrap(),
            &expected[start..end],
            "{image}"
        );
        let mut count = 0;
        assert!(
            volume
                .walk_catalog(&mut |_| {
                    count += 1;
                    true
                })
                .unwrap()
        );
        assert!(count > 0, "{image}");
        let mut reopened = ApfsVolume::open_with_key(source(), None, index, &key).unwrap();
        assert_eq!(reopened.read_file(path).unwrap(), expected, "{image}");
        if index == 1 {
            let mut plain = ApfsVolume::open_index(source(), 0).unwrap();
            assert_eq!(plain.read_file(path).unwrap(), expected, "{image}");
            assert!(ApfsVolume::open_with_key(source(), None, 0, &key).is_err());
        }
    }
}

#[test]
fn checkpoint_transaction_and_volume_slots_are_preserved() {
    let info = ApfsVolume::container_info(Cursor::new(BASIC)).unwrap();
    assert_eq!(info.transaction_id, 10);
    assert_eq!(info.size, 18 * 4096);
    assert_eq!(info.volume_slots, [(0, 100), (2, 101)]);
    let volumes = ApfsVolume::list_volumes(Cursor::new(BASIC)).unwrap();
    assert_eq!(volumes.len(), 2);
    assert_eq!(volumes[1].index, 2);
    assert!(volumes[1].encrypted);
    assert_eq!(volumes[0].role, 64);
    assert_eq!(
        volumes[0].uuid,
        core::array::from_fn(|index| 16 + index as u8)
    );
    assert!(matches!(
        ApfsVolume::open_index(Cursor::new(BASIC), 2),
        Err(ApfsError::Unsupported(_))
    ));
    assert!(matches!(
        ApfsVolume::open_index(Cursor::new(BASIC), 1),
        Err(ApfsError::NoVolume)
    ));
}

#[test]
fn full_streamed_and_seekable_reads_agree_for_clones_sparse_and_compressed_files() {
    let mut volume = ApfsVolume::open(Cursor::new(BASIC)).unwrap();
    let entries = volume.list_directory("/").unwrap();
    assert_eq!(entries.len(), 5);
    assert!(entries.iter().any(|entry| entry.name == "plain.bin"));
    assert!(
        !entries
            .iter()
            .any(|entry| entry.name == "old.bin" || entry.name == "future.bin")
    );
    assert_eq!(
        entries
            .iter()
            .find(|entry| entry.name == "link")
            .unwrap()
            .link_target
            .as_deref(),
        Some("../plain.bin")
    );
    for name in [
        "plain.bin",
        "clone.bin",
        "hole.bin",
        "compressed.txt",
        "link",
    ] {
        let path = format!("/{name}");
        let complete = volume.read_file(&path).unwrap();
        let stat = volume.stat(&path).unwrap();
        assert_eq!(stat.size, complete.len() as u64);
        let mut streamed = Vec::new();
        assert_eq!(
            volume.read_file_to(&path, &mut streamed).unwrap(),
            stat.size
        );
        assert_eq!(streamed, complete);
        for offset in [0, 1, 8, 4095, 4096, 4999, 5000, 8192, u64::MAX] {
            let actual = volume.read_file_range(&path, offset, 30).unwrap();
            let expected = complete.get(offset as usize..).unwrap_or_default();
            assert_eq!(
                actual,
                expected[..expected.len().min(30)],
                "{path} offset={offset}"
            );
        }
        let mut by_id = Vec::new();
        volume
            .open_file_by_id(stat.oid)
            .unwrap()
            .read_to_end(&mut by_id)
            .unwrap();
        assert_eq!(by_id, complete);
        assert_eq!(volume.stat_by_id(stat.oid).unwrap().size, stat.size);
    }
    assert_eq!(
        volume.read_file("/clone.bin").unwrap(),
        volume.read_file("/plain.bin").unwrap()
    );
    assert_eq!(
        volume.read_file("/compressed.txt").unwrap(),
        b"hello compressed"
    );
    assert_eq!(volume.read_file("/hole.bin").unwrap(), vec![0; 8192]);
    let stat = volume.stat("/plain.bin").unwrap();
    assert_eq!(
        (stat.parent_oid, stat.private_id, stat.uid, stat.gid),
        (2, 70, 501, 20)
    );
    assert_eq!(stat.create_time, -1);
    assert!(volume.open_file("/").is_err());
}

#[test]
fn files_compressed_into_a_resource_fork_read_alike_from_any_offset() {
    let mut volume = ApfsVolume::open(Cursor::new(COMPRESSED)).unwrap();
    let path = "/forked.bin";
    let content = [vec![b'A'; 65_536], vec![b'B'; 65_536], vec![b'C'; 5000]].concat();
    assert_eq!(volume.stat(path).unwrap().size, content.len() as u64);
    assert_eq!(volume.read_file(path).unwrap(), content);
    for offset in [0, 65_530, 65_536, 131_070, 136_070, 136_072, 200_000] {
        let expected = content.get(offset..).unwrap_or_default();
        assert_eq!(
            volume.read_file_range(path, offset as u64, 20).unwrap(),
            expected[..expected.len().min(20)]
        );
    }
}

#[test]
fn attributes_are_independent_seekable_streams() {
    let mut volume = ApfsVolume::open(Cursor::new(BASIC)).unwrap();
    assert_eq!(
        volume
            .get_xattr("/plain.bin", "user.small")
            .unwrap()
            .unwrap(),
        b"value"
    );
    assert_eq!(
        volume
            .get_xattr("/plain.bin", "user.stream")
            .unwrap()
            .unwrap(),
        b"ATTR!!"
    );
    assert!(volume.get_xattr("/plain.bin", "absent").unwrap().is_none());
    let info = volume
        .xattr_info("/plain.bin", "user.stream")
        .unwrap()
        .unwrap();
    assert_eq!(info.stream_id, Some(80));
    assert_eq!(info.size, 6);
    assert_eq!(info.extents[0].value.phys_block_num, 14);
    let mut attribute = volume
        .open_xattr("/plain.bin", "user.stream")
        .unwrap()
        .unwrap();
    attribute.seek(SeekFrom::Start(2)).unwrap();
    let mut bytes = Vec::new();
    attribute.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"TR!!");
}

#[test]
fn both_directory_key_layouts_and_volume_name_policies_work() {
    let mut insensitive = ApfsVolume::open(Cursor::new(BASIC)).unwrap();
    assert_eq!(insensitive.read_file("/PLAIN.BIN").unwrap().len(), 5000);
    let mut sensitive = ApfsVolume::open(Cursor::new(CASE_SENSITIVE)).unwrap();
    assert_eq!(sensitive.list_directory("/").unwrap().len(), 5);
    assert_eq!(sensitive.read_file("/plain.bin").unwrap().len(), 5000);
    assert!(sensitive.read_file("/PLAIN.BIN").is_err());
}

#[test]
fn omap_cache_and_lookup_obey_the_same_transaction_and_tombstone_rules() {
    let mut source = Cursor::new(BASIC.to_vec());
    for (xid, expected) in [(5, 9), (10, 10), (11, 11)] {
        let tree = omap::OmapTree { root: 8, xid };
        assert_eq!(
            omap::omap_lookup(&mut source, tree, 4096, 200).unwrap(),
            expected
        );
        assert_eq!(
            omap::load_omap(&mut source, tree, 4096).unwrap().get(&200),
            Some(&expected)
        );
    }
    // The first value grows down from the end; xid=11 is the third value.
    let block = &mut source.get_mut()[8 * 4096..9 * 4096];
    let start = 4096 - 40 - 3 * 16;
    block[start..start + 4].copy_from_slice(&1u32.to_le_bytes());
    let sum = fletcher::fletcher64(&block[8..]);
    block[..8].copy_from_slice(&sum.to_le_bytes());
    let tree = omap::OmapTree { root: 8, xid: 11 };
    assert!(omap::omap_lookup(&mut source, tree, 4096, 200).is_err());
    assert!(
        !omap::load_omap(&mut source, tree, 4096)
            .unwrap()
            .contains_key(&200)
    );
}

#[test]
fn geometry_checksum_and_checkpoint_identity_are_validated() {
    for (offset, value) in [(36, 0u32), (36, u32::MAX), (180, 101)] {
        let mut bytes = BASIC.to_vec();
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        let checksum = fletcher::fletcher64(&bytes[8..4096]);
        bytes[..8].copy_from_slice(&checksum.to_le_bytes());
        assert!(superblock::read_nxsb(&mut Cursor::new(bytes)).is_err());
    }
    assert!(ApfsVolume::open(Cursor::new(&BASIC[..BASIC.len() - 1])).is_err());
    let mut bytes = BASIC.to_vec();
    bytes[4096 + 72] ^= 1;
    let checksum = fletcher::fletcher64(&bytes[4096 + 8..8192]);
    bytes[4096..4104].copy_from_slice(&checksum.to_le_bytes());
    assert_eq!(
        ApfsVolume::container_info(Cursor::new(bytes))
            .unwrap()
            .transaction_id,
        5
    );

    let mut bytes = BASIC.to_vec();
    bytes[36..40].copy_from_slice(&8192u32.to_le_bytes());
    bytes[40..48].copy_from_slice(&8u64.to_le_bytes());
    bytes[4096..8192].fill(0);
    let checksum = fletcher::fletcher64(&bytes[8..8192]);
    bytes[..8].copy_from_slice(&checksum.to_le_bytes());
    assert_eq!(
        superblock::read_nxsb(&mut Cursor::new(bytes))
            .unwrap()
            .block_size,
        8192
    );
}

#[test]
fn malformed_btree_offsets_and_counts_return_errors_without_panics() {
    let valid = &BASIC[10 * 4096..11 * 4096];
    for (offset, payload) in [
        (36, u32::MAX.to_le_bytes().to_vec()),
        (42, u16::MAX.to_le_bytes().to_vec()),
        (60, u16::MAX.to_le_bytes().to_vec()),
    ] {
        let mut block = valid.to_vec();
        block[offset..offset + payload.len()].copy_from_slice(&payload);
        if let Ok(node) = btree::BTreeNode::parse(&block) {
            assert!(node.value(0, 0).is_err());
        }
    }
}

#[test]
fn unicode_lookup_policy_preserves_case_and_canonical_equivalence() {
    let context = catalog::CatalogContext {
        cipher: None,
        omap: 0.into(),
        incompatible_features: 9,
    };
    assert_eq!(context.name_key("CAFÉ"), context.name_key("cafe\u{301}"));
    assert_eq!(context.name_key("Straße"), context.name_key("STRASSE"));
    let sensitive = catalog::CatalogContext {
        incompatible_features: 8,
        ..context
    };
    assert_ne!(
        sensitive.name_key("CAFÉ"),
        sensitive.name_key("cafe\u{301}")
    );
}

#[test]
fn snapshot_metadata_keeps_identity_times_and_superblock_provenance() {
    let mut volume = ApfsVolume::open(Cursor::new(BASIC)).unwrap();
    let snapshots = volume.list_snapshots().unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].name, "snap-one");
    assert_eq!(snapshots[0].transaction_id, 5);
    assert_eq!(snapshots[0].superblock_block, 16);
    assert_eq!(snapshots[0].create_time, -1);
    assert_eq!(snapshots[0].change_time, 123456789);
}

#[test]
fn historical_snapshot_uses_its_own_catalog_and_old_extents() {
    let mut live = ApfsVolume::open(Cursor::new(BASIC)).unwrap();
    let mut historical = ApfsVolume::open_index(Cursor::new(BASIC), 0)
        .unwrap()
        .into_snapshot(5)
        .unwrap();
    assert_eq!(historical.volume_info().transaction_id, 5);
    assert_eq!(live.volume_info().transaction_id, 10);
    assert!(historical.stat("/plain.bin").is_err());
    assert!(live.stat("/old.bin").is_err());
    assert_eq!(
        &live.read_file("/clone.bin").unwrap()[..4096],
        &[b'A'; 4096]
    );
    assert_eq!(
        &historical.read_file("/clone.bin").unwrap()[..4096],
        &[b'P'; 4096]
    );
    let bytes = historical.read_file("/old.bin").unwrap();
    assert_eq!(bytes.len(), 5000);
    assert_eq!(&bytes[4092..4100], b"PPPPBBBB");
    assert!(historical.list_snapshots().unwrap().is_empty());
    assert!(matches!(
        live.into_snapshot(6),
        Err(ApfsError::FileNotFound(_))
    ));
}

#[test]
fn historical_snapshot_fails_when_frozen_identity_is_wrong() {
    for (offset, value) in [(8, 23u8), (16, 9), (36, 2), (128, 7), (240, 1)] {
        let mut broken = BASIC.to_vec();
        let snapshot = &mut broken[16 * 4096..17 * 4096];
        snapshot[offset] = value;
        let checksum = fletcher::fletcher64(&snapshot[8..]);
        snapshot[..8].copy_from_slice(&checksum.to_le_bytes());
        let live = ApfsVolume::open(Cursor::new(broken)).unwrap();
        assert!(live.into_snapshot(5).is_err());
    }
}

#[test]
fn file_extent_cannot_use_bytes_after_the_declared_container() {
    let mut source = BASIC.to_vec();
    source.extend_from_slice(&[b'X'; 8192]);
    let mut volume = ApfsVolume::open(Cursor::new(source)).unwrap();
    let records = vec![catalog::FileExtentRecord {
        logical_addr: 0,
        value: catalog::FileExtentVal {
            flags_and_length: 4096,
            phys_block_num: (BASIC.len() / 4096) as u64,
            crypto_id: 0,
        },
    }];
    assert!(extents::ApfsForkReader::new(&mut volume.reader, 4096, records, 4096).is_err());
}

#[test]
fn omap_predecessor_follows_the_correct_leaf_across_a_version_boundary() {
    fn node(level: u16, records: &[(u64, u64, u64)], root: bool) -> Vec<u8> {
        let mut block = vec![0u8; 4096];
        block[24..28].copy_from_slice(&object::OBJECT_TYPE_BTREE.to_le_bytes());
        let flags = btree::BTNODE_FIXED_KV_SIZE
            | if level == 0 { btree::BTNODE_LEAF } else { 0 }
            | if root { btree::BTNODE_ROOT } else { 0 };
        block[32..34].copy_from_slice(&flags.to_le_bytes());
        block[34..36].copy_from_slice(&level.to_le_bytes());
        block[36..40].copy_from_slice(&(records.len() as u32).to_le_bytes());
        block[42..44].copy_from_slice(&((records.len() * 4) as u16).to_le_bytes());
        let value_end = if root { 4056 } else { 4096 };
        let key_base = 56 + records.len() * 4;
        let value_size = if level == 0 { 16 } else { 8 };
        for (index, &(oid, xid, address)) in records.iter().enumerate() {
            block[56 + index * 4..58 + index * 4]
                .copy_from_slice(&((index * 16) as u16).to_le_bytes());
            block[58 + index * 4..60 + index * 4]
                .copy_from_slice(&(((index + 1) * value_size) as u16).to_le_bytes());
            let key = key_base + index * 16;
            block[key..key + 8].copy_from_slice(&oid.to_le_bytes());
            block[key + 8..key + 16].copy_from_slice(&xid.to_le_bytes());
            let value = value_end - (index + 1) * value_size;
            if level == 0 {
                block[value + 4..value + 8].copy_from_slice(&4096u32.to_le_bytes());
                block[value + 8..value + 16].copy_from_slice(&address.to_le_bytes());
            } else {
                block[value..value + 8].copy_from_slice(&address.to_le_bytes());
            }
        }
        if root {
            block[4060..4064].copy_from_slice(&4096u32.to_le_bytes());
            block[4064..4068].copy_from_slice(&16u32.to_le_bytes());
            block[4068..4072].copy_from_slice(&16u32.to_le_bytes());
        }
        let checksum = fletcher::fletcher64(&block[8..]);
        block[..8].copy_from_slice(&checksum.to_le_bytes());
        block
    }
    let mut source = Cursor::new(
        [
            node(1, &[(200, 5, 1), (200, 10, 2)], true),
            node(0, &[(200, 5, 9)], false),
            node(0, &[(200, 10, 10), (200, 11, 11)], false),
        ]
        .concat(),
    );
    for (xid, address) in [(5, 9), (9, 9), (10, 10), (11, 11)] {
        assert_eq!(
            omap::omap_lookup(&mut source, omap::OmapTree { root: 0, xid }, 4096, 200).unwrap(),
            address
        );
    }
}
