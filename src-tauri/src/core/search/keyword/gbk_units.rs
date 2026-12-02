//! Count source bytes consumed by each character emitted from the WHATWG gb18030 decoder for GBK
//! text.
//!
//! The GBK regex route decodes through `encoding_rs::GBK.decode_without_bom_handling`, matches
//! text, and maps character spans back to byte offsets. Characters do not reveal the input width:
//! one byte 0x80 and bytes A2 E3 both decode to the euro sign, four-byte sequences can yield one
//! character, and malformed input can consume one to four bytes and reprocess following bytes.
//! [`GbkUnits`] follows the same state machine to emit one width per output character. Two-byte
//! mappings use encoding_rs's actual decoding.

use std::sync::OnceLock;

/// Input bytes consumed by the first output after lead 0x81..=0xFE and a following byte. One means
/// the lead produces an error and the next byte is reprocessed. Two means both bytes are consumed
/// as a valid character or one error involving a non-ASCII trail. A digit trail starts a four-byte
/// sequence handled by [`four_byte_len`].
fn pair_lengths() -> &'static [u8] {
    static TABLE: OnceLock<Vec<u8>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![2u8; 126 * 256];
        for lead in 0x81u8..=0xFE {
            for trail in 0u8..=0xFF {
                let pair = [lead, trail];
                let (text, _) = encoding_rs::GBK.decode_without_bom_handling(&pair);
                if text.chars().count() > 1 {
                    table[usize::from(lead - 0x81) * 256 + usize::from(trail)] = 1;
                }
            }
        }
        table
    })
}

/// Input bytes consumed by the first output when the first byte is followed by 0x30..=0x39. `rest`
/// begins at the lead byte.
fn four_byte_len(rest: &[u8]) -> usize {
    match (rest.get(2), rest.get(3)) {
        // If the stream ends after two bytes, combine both pending bytes into one decoding error.
        (None, _) => 2,
        // If the third byte is outside 0x81..=0xFE, emit an error for the lead and reprocess bytes
        // two and three.
        (Some(third), _) if !(0x81..=0xFE).contains(third) => 1,
        // If the stream ends after the third byte, combine the three pending bytes into one error.
        (Some(_), None) => 3,
        // A complete four-byte sequence consumes all four bytes whether it maps to a character or
        // produces one error.
        (Some(_), Some(fourth)) if (0x30..=0x39).contains(fourth) => 4,
        // If the fourth byte is not a digit, emit an error for the lead and reprocess the remaining
        // bytes.
        (Some(_), Some(_)) => 1,
    }
}

/// Yield the source-byte width of each output character from
/// `GBK.decode_without_bom_handling(bytes)` in order.
pub(crate) struct GbkUnits<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> GbkUnits<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }
}

impl Iterator for GbkUnits<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let rest = self.bytes.get(self.position..)?;
        let first = *rest.first()?;
        let len = match first {
            // ASCII, the euro sign at 0x80, and the error byte 0xFF each consume one byte.
            0x00..=0x80 | 0xFF => 1,
            0x81..=0xFE => match rest.get(1) {
                // If the stream ends after the lead byte, emit one error for that pending byte.
                None => 1,
                Some(0x30..=0x39) => four_byte_len(rest),
                Some(&trail) => usize::from(
                    pair_lengths()[usize::from(first - 0x81) * 256 + usize::from(trail)],
                ),
            },
        };
        self.position += len;
        Some(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that output character and unit counts match and that the unit widths sum to the input
    /// length. Also decode standalone ASCII, 0x80, and mapped two- and four-byte units to confirm
    /// the character at each position.
    fn assert_aligned(bytes: &[u8]) {
        let (text, _) = encoding_rs::GBK.decode_without_bom_handling(bytes);
        let lengths: Vec<usize> = GbkUnits::new(bytes).collect();
        assert_eq!(
            lengths.len(),
            text.chars().count(),
            "unit count for {bytes:02x?}"
        );
        assert_eq!(lengths.iter().sum::<usize>(), bytes.len());
        let mut position = 0usize;
        for (len, ch) in lengths.iter().zip(text.chars()) {
            let unit = &bytes[position..position + len];
            if ch != '\u{FFFD}' {
                let (alone, _) = encoding_rs::GBK.decode_without_bom_handling(unit);
                assert_eq!(
                    alone.chars().collect::<Vec<_>>(),
                    vec![ch],
                    "unit {unit:02x?}"
                );
            }
            position += len;
        }
    }

    #[test]
    fn single_byte_euro_and_four_byte_sequences_are_counted_exactly() {
        let mut bytes = vec![0x80, b'a', 0x81, 0x30, 0x81, 0x30]; // Euro sign, a, and four-byte U+0080.
        bytes.extend_from_slice(&encoding_rs::GBK.encode("密码").0);
        assert_eq!(
            GbkUnits::new(&bytes).collect::<Vec<_>>(),
            vec![1, 1, 4, 2, 2]
        );
        assert_aligned(&bytes);
    }

    #[test]
    fn errors_consume_what_the_decoder_consumes() {
        // Test a lead followed by an unmapped ASCII trail (which is reprocessed), a lead followed
        // by 0xFF, an unmapped complete four-byte sequence, four-byte sequences cut off before
        // completion, and a trailing pending lead.
        for bytes in [
            &[0x81, 0x7F, b'x'][..],
            &[0x81, 0xFF, b'x'],
            &[0x84, 0x31, 0xA5, 0x30, b'x'],
            &[0x81, 0x30, b'x', b'y'],
            &[0x81, 0x30, 0x81, b'x'],
            &[b'x', 0x81, 0x30, 0x81],
            &[b'x', 0x81, 0x30],
            &[b'x', 0xFE],
        ] {
            assert_aligned(bytes);
        }
    }

    #[test]
    fn pseudo_random_bytes_stay_aligned() {
        let mut state = 0x9E37_79B9_u32;
        let bytes: Vec<u8> = (0..200_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 24) as u8
            })
            .collect();
        assert_aligned(&bytes);
    }
}
