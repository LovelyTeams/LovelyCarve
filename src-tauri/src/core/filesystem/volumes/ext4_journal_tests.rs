use super::*;

const BS: usize = 1024;

const BLOCK_DESCRIPTOR: u32 = 1;
const BLOCK_COMMIT: u32 = 2;
const BLOCK_SUPERBLOCK_V2: u32 = 4;
const BLOCK_REVOKE: u32 = 5;

const FEATURE_64BIT: u32 = 0x2;
const FEATURE_CSUM_V2: u32 = 0x8;
const FEATURE_CSUM_V3: u32 = 0x10;
const FEATURE_FAST_COMMIT: u32 = 0x20;

const TAG_ESCAPED: u16 = 0x1;
const TAG_SAME_UUID: u16 = 0x2;
const TAG_LAST: u16 = 0x8;

fn put_be32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_be_bytes());
}

/// A journal of `blocks` blocks with a version-2 superblock: log blocks
/// `1..blocks`, the given features and `s_sequence`, `s_start` = 0 (clean).
fn journal(blocks: usize, incompat: u32, sequence: u32) -> Vec<u8> {
    let mut raw = vec![0u8; BS * blocks];
    raw[..4].copy_from_slice(&JournalLayout::MAGIC);
    put_be32(&mut raw, 4, BLOCK_SUPERBLOCK_V2);
    put_be32(&mut raw, 0x0c, BS as u32);
    put_be32(&mut raw, 0x10, blocks as u32);
    put_be32(&mut raw, 0x14, 1);
    put_be32(&mut raw, 0x18, sequence);
    put_be32(&mut raw, 0x28, incompat);
    raw
}

fn header(raw: &mut [u8], position: usize, kind: u32, sequence: u32) -> usize {
    let start = position * BS;
    raw[start..start + 4].copy_from_slice(&JournalLayout::MAGIC);
    put_be32(raw, start + 4, kind);
    put_be32(raw, start + 8, sequence);
    start
}

/// A descriptor block at `position` with one tag per `(fs block, flags)`,
/// laid out for `incompat`. A tag without `TAG_SAME_UUID` carries a UUID.
fn descriptor(raw: &mut [u8], position: usize, sequence: u32, incompat: u32, tags: &[(u64, u16)]) {
    let start = header(raw, position, BLOCK_DESCRIPTOR, sequence);
    let has = |feature| incompat & feature != 0;
    let tag_bytes = match (has(FEATURE_CSUM_V3), has(FEATURE_CSUM_V2)) {
        (true, _) => 16,
        (false, true) => 10 + if has(FEATURE_64BIT) { 4 } else { 0 },
        (false, false) => 8 + if has(FEATURE_64BIT) { 4 } else { 0 },
    };
    let mut offset = start + 12;
    for (index, &(block, mut flags)) in tags.iter().enumerate() {
        if index + 1 == tags.len() {
            flags |= TAG_LAST;
        }
        put_be32(raw, offset, block as u32);
        if has(FEATURE_CSUM_V3) {
            put_be32(raw, offset + 4, u32::from(flags));
        } else {
            raw[offset + 6..offset + 8].copy_from_slice(&flags.to_be_bytes());
        }
        if has(FEATURE_64BIT) {
            put_be32(raw, offset + 8, (block >> 32) as u32);
        }
        offset += tag_bytes;
        if flags & TAG_SAME_UUID == 0 {
            raw[offset..offset + 16].fill(0x5a);
            offset += 16;
        }
    }
}

fn commit(raw: &mut [u8], position: usize, sequence: u32) {
    header(raw, position, BLOCK_COMMIT, sequence);
}

fn data(raw: &mut [u8], position: usize, byte: u8) {
    raw[position * BS..(position + 1) * BS].fill(byte);
}

fn layout(raw: &[u8]) -> JournalLayout {
    journal_layout(&raw[..BS], (raw.len() / BS) as u64).unwrap()
}

fn parse(raw: &[u8]) -> Vec<JournalTransaction> {
    scan(&layout(raw), &|index, buffer| {
        let start = index as usize * BS;
        buffer.copy_from_slice(&raw[start..start + buffer.len()]);
        Ok(())
    })
    .unwrap()
}

fn logged(fs_block: u64, journal_block: u32) -> LoggedBlock {
    LoggedBlock {
        fs_block,
        journal_block,
        escaped: false,
    }
}

fn transaction(sequence: u32, blocks: Vec<LoggedBlock>) -> JournalTransaction {
    JournalTransaction {
        sequence,
        blocks,
        revoked: Vec::new(),
    }
}

#[test]
fn parses_descriptor_and_commit() {
    let mut raw = journal(8, 0, 43);
    descriptor(&mut raw, 1, 42, 0, &[(100, TAG_SAME_UUID)]);
    data(&mut raw, 2, 0xab);
    commit(&mut raw, 3, 42);
    let journal = Ext4Journal::from_transactions(BS as u32, &parse(&raw));
    assert_eq!(journal.block_size, BS as u32);
    assert_eq!(journal.transactions, 1);
    assert_eq!(journal.blocks.len(), 1);
    assert_eq!(journal.blocks[0].fs_block, 100);
    assert_eq!(journal.blocks[0].sequence, 42);
    assert_eq!(journal.blocks[0].journal_offset, 2 * BS as u64);
    assert_eq!(raw[journal.blocks[0].journal_offset as usize], 0xab);
}

#[test]
fn every_tag_format_maps_its_data_blocks() {
    for incompat in [
        0,
        FEATURE_64BIT,
        FEATURE_CSUM_V2,
        FEATURE_CSUM_V2 | FEATURE_64BIT,
        FEATURE_CSUM_V3,
        FEATURE_CSUM_V3 | FEATURE_64BIT,
    ] {
        let high = if incompat & FEATURE_64BIT != 0 {
            7 << 32
        } else {
            0
        };
        let mut raw = journal(16, incompat, 10);
        descriptor(
            &mut raw,
            1,
            9,
            incompat,
            &[
                (high | 20, TAG_SAME_UUID),
                (high | 21, 0),
                (high | 22, TAG_SAME_UUID),
            ],
        );
        commit(&mut raw, 5, 9);
        assert_eq!(
            parse(&raw),
            [transaction(
                9,
                vec![
                    logged(high | 20, 2),
                    logged(high | 21, 3),
                    logged(high | 22, 4)
                ]
            )],
            "incompat {incompat:#x}"
        );
    }
}

#[test]
fn a_transaction_wraps_around_the_end_of_the_log() {
    // Log blocks 1..8: the newest transaction starts at 6, its data wraps to
    // 1 and 2, and its commit block is 3. Block 4 starts an older one.
    let mut raw = journal(8, 0, 13);
    descriptor(
        &mut raw,
        6,
        12,
        0,
        &[
            (30, TAG_SAME_UUID),
            (31, TAG_SAME_UUID),
            (32, TAG_SAME_UUID),
        ],
    );
    commit(&mut raw, 3, 12);
    descriptor(&mut raw, 4, 11, 0, &[(40, TAG_SAME_UUID)]);
    // Block 5 is the data of transaction 11; its commit block was overwritten
    // by the descriptor at 6, so that transaction is incomplete.
    assert_eq!(
        parse(&raw),
        [transaction(
            12,
            vec![logged(30, 7), logged(31, 1), logged(32, 2)]
        )]
    );
}

#[test]
fn an_uncommitted_transaction_does_not_hide_older_ones() {
    // The newest descriptor (sequence 20) announces three blocks but its log
    // ended after one: blocks 3 and 4 still hold transaction 15 of the
    // previous pass through the log, whose commit block is 5.
    let mut raw = journal(10, 0, 21);
    descriptor(
        &mut raw,
        1,
        20,
        0,
        &[
            (50, TAG_SAME_UUID),
            (51, TAG_SAME_UUID),
            (52, TAG_SAME_UUID),
        ],
    );
    data(&mut raw, 2, 0x11);
    descriptor(&mut raw, 3, 15, 0, &[(60, TAG_SAME_UUID)]);
    data(&mut raw, 4, 0x22);
    commit(&mut raw, 5, 15);
    assert_eq!(parse(&raw), [transaction(15, vec![logged(60, 4)])]);
}

#[test]
fn escaped_blocks_revokes_and_several_descriptors_join_one_transaction() {
    let incompat = FEATURE_64BIT;
    let mut raw = journal(16, incompat, 31);
    let revoke = header(&mut raw, 1, BLOCK_REVOKE, 30);
    put_be32(&mut raw, revoke + 12, 16 + 16);
    put_be32(&mut raw, revoke + 16, 0);
    put_be32(&mut raw, revoke + 20, 77);
    put_be32(&mut raw, revoke + 24, 1);
    put_be32(&mut raw, revoke + 28, 5);
    descriptor(
        &mut raw,
        2,
        30,
        incompat,
        &[(70, TAG_SAME_UUID | TAG_ESCAPED)],
    );
    descriptor(&mut raw, 4, 30, incompat, &[(71, TAG_SAME_UUID)]);
    commit(&mut raw, 6, 30);
    assert_eq!(
        parse(&raw),
        [JournalTransaction {
            sequence: 30,
            blocks: vec![
                LoggedBlock {
                    fs_block: 70,
                    journal_block: 3,
                    escaped: true,
                },
                logged(71, 5),
            ],
            revoked: vec![77, (1 << 32) | 5],
        }]
    );
}

#[test]
fn the_fast_commit_area_is_not_part_of_the_log() {
    let mut raw = journal(16, FEATURE_FAST_COMMIT, 5);
    put_be32(&mut raw, 0x54, 4);
    descriptor(&mut raw, 1, 4, 0, &[(9, TAG_SAME_UUID)]);
    commit(&mut raw, 3, 4);
    // Blocks 12..16 are fast-commit blocks; a stray commit-looking block
    // there is not a transaction.
    descriptor(&mut raw, 12, 3, 0, &[(8, TAG_SAME_UUID)]);
    commit(&mut raw, 14, 3);
    assert_eq!(layout(&raw).log_blocks(), 1..12);
    assert_eq!(parse(&raw), [transaction(4, vec![logged(9, 2)])]);
}

#[test]
fn transactions_are_in_commit_order_across_a_sequence_wrap() {
    let mut raw = journal(12, 0, 2);
    descriptor(&mut raw, 1, 0, 0, &[(1, TAG_SAME_UUID)]);
    commit(&mut raw, 3, 0);
    descriptor(&mut raw, 4, u32::MAX, 0, &[(2, TAG_SAME_UUID)]);
    commit(&mut raw, 6, u32::MAX);
    descriptor(&mut raw, 7, 1, 0, &[(3, TAG_SAME_UUID)]);
    commit(&mut raw, 9, 1);
    assert_eq!(
        parse(&raw)
            .iter()
            .map(|transaction| transaction.sequence)
            .collect::<Vec<_>>(),
        [u32::MAX, 0, 1]
    );
}

#[test]
fn a_log_read_on_several_threads_has_the_same_transactions() {
    // Twelve megabytes of small transactions, every eighth without its commit
    // block, some with a revoke block or with older log content behind them.
    const BLOCKS: usize = 12 * 1024;
    let mut raw = journal(BLOCKS, 0, 1);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % limit
    };
    let mut position = 1;
    let mut sequence = 1;
    while position + 40 < BLOCKS {
        if random(5) == 0 {
            let revoke = header(&mut raw, position, BLOCK_REVOKE, sequence);
            put_be32(&mut raw, revoke + 12, 16 + 4);
            put_be32(&mut raw, revoke + 16, sequence);
            position += 1;
        }
        let blocks = 1 + random(20);
        let tags: Vec<(u64, u16)> = (0..blocks)
            .map(|_| (random(500) as u64, TAG_SAME_UUID))
            .collect();
        descriptor(&mut raw, position, sequence, 0, &tags);
        for block in 1..=blocks {
            data(&mut raw, position + block, random(256) as u8);
        }
        position += 1 + blocks;
        if random(8) > 0 {
            commit(&mut raw, position, sequence);
        } else if blocks > 3 {
            descriptor(&mut raw, position - 2, sequence - 1, 0, &tags[..1]);
            commit(&mut raw, position, sequence - 1);
        }
        position += 1;
        sequence += 1;
    }

    let layout = layout(&raw);
    let read = |index: u32, buffer: &mut [u8]| {
        let start = index as usize * BS;
        buffer.copy_from_slice(&raw[start..start + buffer.len()]);
    };
    let together = std::sync::atomic::AtomicUsize::new(0);
    let transactions = scan(&layout, &|index, buffer| {
        if buffer.len() > BS {
            together.fetch_add(buffer.len(), std::sync::atomic::Ordering::Relaxed);
        }
        read(index, buffer);
        Ok(())
    })
    .unwrap();
    assert!(together.into_inner() > BLOCKS * BS / 2);
    let one_by_one = scan(&layout, &|index, buffer| {
        anyhow::ensure!(buffer.len() == BS, "unreadable sectors");
        read(index, buffer);
        Ok(())
    })
    .unwrap();
    assert!(transactions == one_by_one);
    assert!(transactions.len() > 800, "{}", transactions.len());
    assert!(transactions.len() < sequence as usize - 1);
}

#[test]
fn rejects_non_journal_and_empty_log_areas() {
    assert!(journal_layout(&[0u8; BS], 4).is_err());
    let mut raw = journal(4, 0, 1);
    put_be32(&mut raw, 0x14, 4);
    assert!(journal_layout(&raw[..BS], 4).is_err());
}
