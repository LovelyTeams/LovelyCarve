use crc::{Algorithm, Crc};

/// CRC-32/JAMCRC configuration.
static CRC32_JAMCRC: Crc<u32> = Crc::<u32>::new(&Algorithm {
    width: 32,
    poly: 0x04C11DB7,
    init: 0xFFFFFFFF,
    refin: true,
    refout: true,
    xorout: 0x00000000,
    check: 0x340BC6D9,
    residue: 0x00000000,
});

/// CRC-32/JAMCRC result.
pub type Crc32Jamcrc = u32;

/// Compute the CRC-32/JAMCRC checksum for a byte slice.
///
/// # Parameters
/// * `data` — input bytes.
///
/// # Returns
/// The CRC-32/JAMCRC checksum.
pub fn crc32_jamcrc(data: &[u8]) -> Crc32Jamcrc {
    CRC32_JAMCRC.checksum(data)
}
