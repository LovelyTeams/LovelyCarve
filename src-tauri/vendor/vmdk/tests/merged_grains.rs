//! Grains stored one after another are read with one call: a monolithic sparse
//! extent whose grains are partly in guest order, partly reversed, with a
//! sparse grain between, read in single calls of every shape.
use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use vmdk::header::{MAGIC, SECTOR_SIZE, VERSION};
use vmdk::VmdkReader;

const GRAIN_SECTORS: u64 = 8;
const GRAIN: usize = (GRAIN_SECTORS * SECTOR_SIZE) as usize;
const GRAINS: u64 = 20;
const DESCRIPTOR_SECTORS: u64 = 20;
const GD_SECTOR: u64 = 1 + DESCRIPTOR_SECTORS;
const GT_SECTOR: u64 = GD_SECTOR + 2;
const GT_SECTORS: u64 = 4;
const FIRST_GRAIN_SECTOR: u64 = GT_SECTOR + GT_SECTORS;

/// The file slot of guest grain `index`, or `None` for a sparse grain:
/// 0–9 in order, 10–14 reversed, 15 sparse, 16–19 in order again.
fn slot(index: u64) -> Option<u64> {
    match index {
        0..=9 => Some(index),
        10..=14 => Some(24 - index),
        15 => None,
        _ => Some(index - 1),
    }
}

fn grain_bytes(index: u64) -> Vec<u8> {
    (0..GRAIN)
        .map(|offset| (index as usize * 37 + offset / 3) as u8)
        .collect()
}

/// The extent and the guest bytes it holds.
fn fixture() -> (Vec<u8>, Vec<u8>) {
    let mut header = vec![0u8; SECTOR_SIZE as usize];
    header[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    header[4..8].copy_from_slice(&VERSION.to_le_bytes());
    header[12..20].copy_from_slice(&(GRAINS * GRAIN_SECTORS).to_le_bytes());
    header[20..28].copy_from_slice(&GRAIN_SECTORS.to_le_bytes());
    header[28..36].copy_from_slice(&1u64.to_le_bytes());
    header[36..44].copy_from_slice(&DESCRIPTOR_SECTORS.to_le_bytes());
    header[44..48].copy_from_slice(&512u32.to_le_bytes());
    header[48..56].copy_from_slice(&(GD_SECTOR + 1).to_le_bytes());
    header[56..64].copy_from_slice(&GD_SECTOR.to_le_bytes());
    header[64..72].copy_from_slice(&FIRST_GRAIN_SECTOR.to_le_bytes());
    header[73..77].copy_from_slice(b"\n \r\n");
    let mut descriptor = vec![0u8; (DESCRIPTOR_SECTORS * SECTOR_SIZE) as usize];
    let text = "# Disk DescriptorFile\nversion=1\nCID=fffffffe\nparentCID=ffffffff\ncreateType=\"monolithicSparse\"\n";
    descriptor[..text.len()].copy_from_slice(text.as_bytes());
    let mut directory = vec![0u8; SECTOR_SIZE as usize];
    directory[0..4].copy_from_slice(&(GT_SECTOR as u32).to_le_bytes());
    let mut table = vec![0u8; (GT_SECTORS * SECTOR_SIZE) as usize];
    let mut grains = vec![0u8; (GRAINS as usize - 1) * GRAIN];
    let mut guest = vec![0u8; GRAINS as usize * GRAIN];
    for index in 0..GRAINS {
        let Some(slot) = slot(index) else { continue };
        let sector = FIRST_GRAIN_SECTOR + slot * GRAIN_SECTORS;
        let entry = index as usize * 4;
        table[entry..entry + 4].copy_from_slice(&(sector as u32).to_le_bytes());
        let bytes = grain_bytes(index);
        grains[slot as usize * GRAIN..(slot as usize + 1) * GRAIN].copy_from_slice(&bytes);
        guest[index as usize * GRAIN..(index as usize + 1) * GRAIN].copy_from_slice(&bytes);
    }
    let mut image = header;
    image.extend_from_slice(&descriptor);
    image.extend_from_slice(&directory);
    image.extend_from_slice(&directory);
    image.extend_from_slice(&table);
    image.extend_from_slice(&grains);
    (image, guest)
}

/// A cursor whose reads are counted.
struct Counted {
    inner: Cursor<Vec<u8>>,
    reads: Rc<Cell<usize>>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads.set(self.reads.get() + 1);
        self.inner.read(buffer)
    }
}

impl Seek for Counted {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[test]
fn reads_of_every_shape_match_the_guest_bytes() {
    let (image, guest) = fixture();
    let mut reader = VmdkReader::open(Cursor::new(image)).unwrap();
    let mut positions = vec![0, 1, guest.len() - 1];
    for boundary in [1, 9, 10, 11, 14, 15, 16, 19] {
        positions.extend([boundary * GRAIN - 1, boundary * GRAIN, boundary * GRAIN + 5]);
    }
    for position in positions {
        for length in [1, GRAIN - 1, GRAIN, GRAIN + 1, 3 * GRAIN + 7, guest.len()] {
            let end = (position + length).min(guest.len());
            let mut bytes = vec![0xA5; end - position];
            reader.seek(SeekFrom::Start(position as u64)).unwrap();
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(
                bytes,
                &guest[position..end],
                "position {position} length {length}"
            );
        }
    }
}

#[test]
fn grains_stored_in_order_are_read_with_one_call() {
    let (image, guest) = fixture();
    let reads = Rc::new(Cell::new(0));
    let mut reader = VmdkReader::open(Counted {
        inner: Cursor::new(image),
        reads: Rc::clone(&reads),
    })
    .unwrap();
    // Load the grain table first.
    let mut first = [0u8; 1];
    reader.read_exact(&mut first).unwrap();
    reader.seek(SeekFrom::Start(0)).unwrap();
    let before = reads.get();
    let mut bytes = vec![0u8; guest.len()];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, guest);
    // Grains 0–9 and 16–19 each in one read, the five reversed grains one each.
    assert_eq!(reads.get() - before, 1 + 5 + 1);
}
