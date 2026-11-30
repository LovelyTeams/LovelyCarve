//! Bulk, piecewise and concurrent reads of unlocked volumes return the same
//! plaintext, across the parallel split of bulk reads.

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::MIN_JOB_BYTES;
use crate::core::evidence::crypto::encrypted_image::{
    unlock, EncryptionScheme, UnlockCredential, UnlockOptions,
};
use crate::core::evidence::image::DiskImage;

const MIB: usize = 1024 * 1024;

fn manifest_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn options(scheme: EncryptionScheme, credential: UnlockCredential) -> UnlockOptions {
    UnlockOptions {
        target: Default::default(),
        scheme,
        credential,
        logical_volume_index: None,
        encrypted_root_plist_path: None,
        partition_id: None,
        offset: None,
        length: None,
        header: Default::default(),
        prf: None,
        keyfiles: Vec::new(),
        pim: 0,
    }
}

/// Deterministic noise standing in for ciphertext past the fixture's sectors.
fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut bytes = vec![0; length];
    for chunk in bytes.chunks_exact_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    bytes
}

/// One read of the whole plaintext (split into parallel jobs) against 64 KiB
/// sequential reads, an unaligned two-job read, a read just under the split
/// size, and eight threads reading windows of their own.
fn check_read_shapes(plain: &Arc<DiskImage>) -> Vec<u8> {
    let length = plain.len() as usize;
    assert!(length >= 3 * MIN_JOB_BYTES);
    let whole = plain.read_range(0, length).unwrap();
    let mut pieces = Vec::with_capacity(length);
    for offset in (0..length).step_by(64 * 1024) {
        pieces.extend(plain.read_range(offset as u64, 64 * 1024).unwrap());
    }
    assert!(whole == pieces, "bulk and piecewise plaintext differ");
    for (offset, size) in [
        (4097, 2 * MIN_JOB_BYTES + 777),
        (511, 2 * MIN_JOB_BYTES - 1),
    ] {
        let window = plain.read_range(offset as u64, size).unwrap();
        assert!(
            window[..] == whole[offset..offset + size],
            "{offset}+{size}"
        );
    }
    std::thread::scope(|scope| {
        for thread in 0..8usize {
            let whole = &whole;
            scope.spawn(move || {
                for step in 0..16usize {
                    let window = 96 * 1024 + 13 * thread;
                    let offset =
                        (thread * 977 * 1024 + step * 131 * 1024 + step) % (length - window);
                    let bytes = plain.read_range(offset as u64, window).unwrap();
                    assert!(bytes[..] == whole[offset..offset + window]);
                }
            });
        }
    });
    whole
}

/// An independent BitLocker projection grown to 3 MiB, all of it inside the
/// encrypted size, so bulk reads decrypt across several parallel jobs.
fn grown_bitlocker(directory: &tempfile::TempDir, method: u16, sector: usize) -> Arc<DiskImage> {
    let projection = std::fs::read(manifest_path(&format!(
        "vendor/bitlocker/tests/data/parity-{method:04x}-{sector}.bin"
    )))
    .unwrap();
    let block = u32::from_le_bytes(projection[4..8].try_into().unwrap()) as usize;
    let total = 3 * MIB;
    let mut image = noise(total);
    image[..0x80000].fill(0);
    image[..512].copy_from_slice(&projection[8..520]);
    for offset in [0x20000, 0x30000, 0x40000] {
        image[offset..offset + block].copy_from_slice(&projection[520..520 + block]);
        // The encrypted-volume size of the FVE metadata block.
        image[offset + 16..offset + 24].copy_from_slice(&(total as u64).to_le_bytes());
    }
    let sectors = &projection[520 + block..];
    image[0x10000..0x10000 + sector].copy_from_slice(&sectors[..sector]);
    image[0x12000..0x12000 + sector].copy_from_slice(&sectors[sector..2 * sector]);
    let path = directory
        .path()
        .join(format!("grown-{method:04x}-{sector}.raw"));
    std::fs::write(&path, image).unwrap();
    Arc::new(DiskImage::open(&path).unwrap())
}

#[test]
fn bitlocker_bulk_piecewise_and_concurrent_reads_agree() {
    let directory = tempfile::tempdir().unwrap();
    for (method, sector) in [(0x8004, 512), (0x8000, 4096), (0x8003, 512)] {
        let source = grown_bitlocker(&directory, method, sector);
        let (plain, _) = unlock(
            &source,
            options(EncryptionScheme::Bitlocker, UnlockCredential::ClearKey),
            CancellationToken::new(),
        )
        .unwrap_or_else(|error| panic!("{method:04x}/{sector}: {error:#}"));
        let plain = Arc::new(plain);
        let whole = check_read_shapes(&plain);
        let mut expected: Vec<u8> = (0..sector).map(|index| (index * 7 + 19) as u8).collect();
        expected[3..11].copy_from_slice(b"NTFS    ");
        assert_eq!(whole[..sector], expected, "{method:04x}/{sector}");
        assert_eq!(
            whole[0x12000..0x12000 + sector],
            expected,
            "{method:04x}/{sector}"
        );
        assert!(whole[0x20000..0x30000].iter().all(|byte| *byte == 0));
    }
}

#[test]
fn luks_bulk_piecewise_and_concurrent_reads_agree() {
    let directory = tempfile::tempdir().unwrap();
    let expected = std::fs::read(manifest_path("tests/data/encrypted/plain.img")).unwrap();
    let mut container = std::fs::read(manifest_path("tests/data/encrypted/luks1.img")).unwrap();
    let payload_start = container.len() - expected.len();
    container.extend(noise(3 * MIB));
    let path = directory.path().join("grown-luks1.img");
    std::fs::write(&path, container).unwrap();
    let source = Arc::new(DiskImage::open(&path).unwrap());
    let key_hex = hex::encode((0..64u8).collect::<Vec<_>>());
    let (plain, _) = unlock(
        &source,
        options(
            EncryptionScheme::Luks,
            UnlockCredential::MasterKey {
                key_hex,
                tweak_hex: None,
            },
        ),
        CancellationToken::new(),
    )
    .unwrap();
    let plain = Arc::new(plain);
    assert_eq!(plain.len() as usize, source.len() as usize - payload_start);
    let whole = check_read_shapes(&plain);
    assert!(whole[..expected.len()] == expected[..]);
}
