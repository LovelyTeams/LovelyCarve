//! LZNT1 compression units.
use anyhow::Result;

use crate::core::common::error::Failure;

/// Decodes the blocks of a compression unit into `output` and returns their
/// length.
pub(super) fn decompress(stored: &[u8], output: &mut [u8]) -> Result<usize> {
    // A zero header ends the blocks. The rest of the clusters is padding, which
    // may hold anything.
    let mut blocks = stored;
    let mut end = 0;
    while let Some(header) = stored.get(end..).and_then(<[u8]>::first_chunk) {
        let header = u16::from_le_bytes(*header);
        if header == 0 {
            blocks = &stored[..end];
            break;
        }
        end += usize::from(header & 0x0fff) + 3;
    }
    ms_compress::lznt1::decompress_storage_unit(blocks, output)
        .map(|(length, _)| length)
        .map_err(|error| Failure::corrupt(format!("invalid LZNT1 data: {error}")).into())
}

#[cfg(test)]
#[path = "lznt1_tests.rs"]
mod tests;
