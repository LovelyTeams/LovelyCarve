//! An invented single-disk pool, written field by field: its root dataset holds
//! one directory of files, each in 16 KiB records below one indirect block.

use sha2::{Digest, Sha256};

use crate::core::evidence::partitions::zfs::tests::{build_zfs_leaf, sign};

const BLOCK: usize = 16 * 1024;
const DATA_START: usize = 4 * 1024 * 1024;
const LABEL: usize = 256 * 1024;

/// A file whose records are each stored as it says.
pub struct File {
    pub name: &'static str,
    pub records: Vec<Record>,
    /// Length of the file; the last record may go past it.
    pub size: usize,
}

pub enum Record {
    /// Stored as it is.
    Plain(Vec<u8>),
    /// One byte, repeated, in an LZ4 block.
    Packed(u8),
    /// Not stored.
    Hole,
}

impl File {
    pub fn content(&self) -> Vec<u8> {
        let mut content = Vec::new();
        for record in &self.records {
            match record {
                Record::Plain(bytes) => content.extend_from_slice(bytes),
                Record::Packed(byte) => content.extend([*byte; BLOCK]),
                Record::Hole => content.extend([0; BLOCK]),
            }
        }
        content.truncate(self.size);
        content
    }
}

/// The disk image of the pool.
pub fn image(files: &[File]) -> Vec<u8> {
    let mut pool = Pool(vec![0; DATA_START]);
    let mut entries = Vec::new();
    let mut dnodes = vec![
        [0; 512],
        pool.object(21, &zap(&[("ROOT", 5), ("SA_ATTRS", 2)]), &[]),
        pool.object(45, &zap(&[("REGISTRY", 3), ("LAYOUTS", 4)]), &[]),
        pool.object(
            46,
            &zap(&[("ZPL_MODE", 5 | 8 << 24), ("ZPL_SIZE", 6 | 8 << 24)]),
            &[],
        ),
        pool.object(47, &layouts(), &[]),
        [0; 512],
    ];
    for file in files {
        let pointers = file.records.iter().map(|record| match record {
            Record::Plain(bytes) => pool.store(bytes, BLOCK, 2),
            Record::Packed(byte) => pool.store(&lz4_run(*byte), BLOCK, 15),
            Record::Hole => [0; 128],
        });
        let mut indirect = pointers.collect::<Vec<_>>().concat();
        indirect.resize(BLOCK, 0);
        let indirect = pool.store(&indirect, BLOCK, 2);
        entries.push((file.name, 8 << 60 | dnodes.len() as u64));
        let attributes = attributes(0o100644, file.size);
        dnodes.push(dnode(19, 2, file.records.len(), &indirect, &attributes));
    }
    dnodes[5] = pool.object(20, &zap(&entries), &attributes(0o040755, 2));
    let filesystem = pool.object_set(&dnodes, 2);

    let mut directory = [0; 256];
    directory[8..16].copy_from_slice(&3u64.to_le_bytes()); // head dataset
    directory[32..40].copy_from_slice(&4u64.to_le_bytes()); // child directories
    let mut dataset = [0; 320];
    dataset[128..256].copy_from_slice(&filesystem);
    let dnodes = [
        [0; 512],
        pool.object(1, &zap(&[("root_dataset", 2)]), &[]),
        dnode(12, 1, 0, &[0; 128], &directory),
        dnode(16, 1, 0, &[0; 128], &dataset),
        pool.object(13, &zap(&[]), &[]),
    ];
    let root = pool.object_set(&dnodes, 1);

    let mut image = pool.0;
    let end = image.len().next_multiple_of(LABEL) + 2 * LABEL;
    image.resize(end, 0);
    let mut label = build_zfs_leaf(0, 1024, false, 41, 43);
    label.truncate(LABEL);
    let slot = LABEL / 2 + 3 * 1024;
    label[slot + 40..slot + 168].copy_from_slice(&root);
    sign(&mut label[slot..slot + 1024], slot, false);
    image[..LABEL].copy_from_slice(&label);
    image
}

struct Pool(Vec<u8>);

impl Pool {
    /// Stores a block and returns the pointer to it.
    fn store(&mut self, physical: &[u8], logical: usize, compression: u8) -> [u8; 128] {
        let offset = (self.0.len() - DATA_START) / 512;
        let sectors = physical.len().div_ceil(512);
        let start = self.0.len();
        self.0.extend_from_slice(physical);
        self.0.resize(start + sectors * 512, 0);
        let mut pointer = [0; 128];
        pointer[..3].copy_from_slice(&(sectors as u32).to_le_bytes()[..3]);
        pointer[8..16].copy_from_slice(&(offset as u64).to_le_bytes());
        pointer[48..50].copy_from_slice(&((logical / 512 - 1) as u16).to_le_bytes());
        pointer[50..52].copy_from_slice(&((sectors - 1) as u16).to_le_bytes());
        pointer[52] = compression;
        pointer[53] = 8; // SHA-256
        let digest = Sha256::digest(&self.0[start..]);
        for (slot, word) in pointer[96..].chunks_exact_mut(8).zip(digest.chunks(8)) {
            let word = u64::from_be_bytes(word.try_into().unwrap());
            slot.copy_from_slice(&word.to_le_bytes());
        }
        pointer
    }

    /// Stores an object of one or two blocks and returns its dnode.
    fn object(&mut self, kind: u8, data: &[u8], bonus: &[u8]) -> [u8; 512] {
        let pointers: Vec<_> = data
            .chunks(BLOCK)
            .map(|block| self.store(block, BLOCK, 2))
            .collect();
        if let [pointer] = pointers.as_slice() {
            return dnode(kind, 1, 1, pointer, bonus);
        }
        let mut indirect = pointers.concat();
        indirect.resize(BLOCK, 0);
        let indirect = self.store(&indirect, BLOCK, 2);
        dnode(kind, 2, pointers.len(), &indirect, bonus)
    }

    fn object_set(&mut self, dnodes: &[[u8; 512]], kind: u64) -> [u8; 128] {
        let mut objects = dnodes.concat();
        objects.resize(BLOCK, 0);
        let mut set = vec![0; 1024];
        set[..512].copy_from_slice(&self.object(10, &objects, &[]));
        set[704..712].copy_from_slice(&kind.to_le_bytes());
        self.store(&set, 1024, 2)
    }
}

fn dnode(kind: u8, levels: u8, blocks: usize, pointer: &[u8; 128], bonus: &[u8]) -> [u8; 512] {
    let mut dnode = [0; 512];
    dnode[..4].copy_from_slice(&[kind, 14, levels, 1]);
    dnode[8..10].copy_from_slice(&((BLOCK / 512) as u16).to_le_bytes());
    dnode[10..12].copy_from_slice(&(bonus.len() as u16).to_le_bytes());
    dnode[16..24].copy_from_slice(&(blocks.saturating_sub(1) as u64).to_le_bytes());
    dnode[64..192].copy_from_slice(pointer);
    dnode[192..192 + bonus.len()].copy_from_slice(bonus);
    dnode
}

/// System attributes in the layout of [`layouts`]: mode, then size.
fn attributes(mode: u64, size: usize) -> Vec<u8> {
    let mut bonus = 0x2f_505au32.to_le_bytes().to_vec();
    bonus.extend((1u32 << 10 | 2).to_le_bytes());
    bonus.extend(mode.to_le_bytes());
    bonus.extend((size as u64).to_le_bytes());
    bonus
}

/// A micro ZAP.
fn zap(entries: &[(&str, u64)]) -> Vec<u8> {
    let mut block = vec![0; BLOCK];
    block[..8].copy_from_slice(&((1u64 << 63) + 3).to_le_bytes());
    for (entry, (name, value)) in block[64..].chunks_exact_mut(64).zip(entries) {
        entry[..8].copy_from_slice(&value.to_le_bytes());
        entry[14..14 + name.len()].copy_from_slice(name.as_bytes());
    }
    block
}

/// A fat ZAP with one entry: attribute layout `2` is attributes 5 and 6.
fn layouts() -> Vec<u8> {
    let mut zap = vec![0; 2 * BLOCK];
    let (header, leaf) = zap.split_at_mut(BLOCK);
    header[..8].copy_from_slice(&((1u64 << 63) + 1).to_le_bytes());
    header[32..40].copy_from_slice(&10u64.to_le_bytes()); // log2 of the pointer table
    for pointer in header[BLOCK / 2..].chunks_exact_mut(8) {
        pointer[0] = 1;
    }
    leaf[7] = 0x80;
    let hash_slots = BLOCK / 32;
    // Every hash slot leads to the one entry.
    let chunks = &mut leaf[48 + hash_slots * 2..];
    for chunk in chunks.chunks_exact_mut(24) {
        chunk[0] = 253;
    }
    chunks[..16].copy_from_slice(&[252, 2, 0xff, 0xff, 1, 0, 2, 0, 2, 0, 2, 0, 0, 0, 0, 0]);
    for (chunk, bytes) in [(1, &b"2\0"[..]), (2, &[0, 5, 0, 6][..])] {
        let chunk = &mut chunks[chunk * 24..chunk * 24 + 24];
        chunk[0] = 251;
        chunk[1..1 + bytes.len()].copy_from_slice(bytes);
        chunk[22..].fill(0xff);
    }
    zap
}

/// An LZ4 block of one repeated byte, framed as ZFS stores it: a literal, a
/// match one byte back, and the five literals a block ends with.
fn lz4_run(byte: u8) -> Vec<u8> {
    let extra = BLOCK - 1 - 19 - 5;
    let mut block = vec![0x1f, byte, 1, 0];
    block.extend(vec![255; extra / 255]);
    block.extend([(extra % 255) as u8, 0x50]);
    block.extend([byte; 5]);
    let mut framed = (block.len() as u32).to_be_bytes().to_vec();
    framed.extend(block);
    framed
}
