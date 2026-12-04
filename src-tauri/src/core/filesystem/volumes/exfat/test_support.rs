//! exFAT volumes with directories that cannot be read, for tests elsewhere.

use std::sync::Arc;

use super::fixture_tests::{entry_set, fixture, HEAP};
use crate::core::filesystem::evidence_session::EvidenceSession;

fn set_fat(bytes: &mut [u8], cluster: usize, next: u32) {
    let offset = 24 * 512 + cluster * 4;
    bytes[offset..offset + 4].copy_from_slice(&next.to_le_bytes());
}

fn cluster(bytes: &mut [u8], cluster: usize) -> &mut [u8] {
    &mut bytes[(HEAP + cluster - 2) * 512..(HEAP + cluster - 1) * 512]
}

/// A volume with `/kept.txt`, `/fine/inner.txt` and the directory `/broken`,
/// whose cluster chain leads to a free cluster.
pub(crate) fn damaged_volume() -> Vec<u8> {
    let mut bytes = fixture(true, 1100);
    let mut broken = entry_set("broken", 0x10, 20, 512);
    // Its clusters are found through the FAT, where the first one is free.
    broken[33] = 1;
    let entries = [
        entry_set("kept.txt", 0x20, 5, 4),
        broken,
        entry_set("fine", 0x10, 21, 512),
    ]
    .concat();
    let root = cluster(&mut bytes, 2);
    root[64..].fill(0);
    root[64..64 + entries.len()].copy_from_slice(&entries);
    let inner = entry_set("inner.txt", 0x20, 6, 4);
    cluster(&mut bytes, 21)[..inner.len()].copy_from_slice(&inner);
    set_fat(&mut bytes, 20, 0);
    bytes
}

/// [`damaged_volume`] with `/broken` readable again: it holds `found.txt`.
pub(crate) fn repaired_volume() -> Vec<u8> {
    let mut bytes = damaged_volume();
    set_fat(&mut bytes, 20, u32::MAX);
    let found = entry_set("found.txt", 0x20, 7, 4);
    cluster(&mut bytes, 20)[..found.len()].copy_from_slice(&found);
    bytes
}

/// [`damaged_volume`] whose root directory cannot be read either.
pub(crate) fn volume_without_root() -> Vec<u8> {
    let mut bytes = damaged_volume();
    set_fat(&mut bytes, 2, 0);
    bytes
}

/// Opens `bytes` as the evidence `image-1`; the volume is `part:0`.
pub(crate) fn evidence(bytes: &[u8]) -> (tempfile::TempDir, Arc<EvidenceSession>) {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("volume.img");
    std::fs::write(&path, bytes).expect("write image");
    let image = Arc::new(EvidenceSession::open_with_id("image-1", &path).expect("open image"));
    (directory, image)
}
