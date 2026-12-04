// SPDX-License-Identifier: MIT OR Apache-2.0
//
//! Decoder for XPRESS with Huffman coding ([MS-XCA] section 2.2), which the Windows Overlay
//! Filter compresses the chunks of XPRESS4K, XPRESS8K and XPRESS16K files with.
//!
//! A decoder of a single chunk mostly waits, because only a decoded symbol tells where the next
//! one begins. This one decodes two chunks in turns, which fills most of that time.

use core::array;
use core::hint::select_unpredictable;
use core::mem;

use crate::error::{NtfsError, Result};

/// Size of the largest chunk, decoded as well as stored.
const MAX_CHUNK: usize = 16384;

/// Size of the code lengths in front of every chunk, in bytes.
const HEADER_SIZE: usize = 256;
const SYMBOLS: usize = 512;
const MAX_CODE_LENGTH: usize = 15;

/// Codes up to this length are looked up at once.
const TABLE_BITS: usize = 11;
/// Table entries written at once.
const FILL: usize = 8;

/// Where the decoded bytes begin in [`Lane::output`]: behind one copy of every byte value.
const OUTPUT_START: usize = 256;

/// What the lookup table tells about a code.
///
/// * Bits 0 to 5: length of the code and of the offset that follows it
/// * Bit 6: set for a literal byte
/// * Bits 8 to 15: the literal byte, or the length of the match
/// * Bits 19 to 31: as many ones as the offset has bits
type Entry = u32;

const LITERAL: Entry = 1 << 6;

/// A symbol that only [`Lane::slow_step`] decodes. [`Lane::step`] takes it for a match of 31 bytes
/// at an offset of one, and leaves every match alone that is longer than its offset.
const OTHER: Entry = 31 << 8;

/// The entries of all symbols, without the length of their codes.
const ENTRIES: [Entry; SYMBOLS] = {
    let mut entries = [OTHER; SYMBOLS];
    let mut symbol = 0;
    while symbol < SYMBOLS {
        let length = (symbol as u32 & 15) + 3;
        let offset_bits = (symbol as u32 >> 4) & 15;
        if symbol < 256 {
            entries[symbol] = LITERAL | (symbol as u32) << 8;
        } else if length <= 16 && 1 << offset_bits < MAX_CHUNK {
            entries[symbol] = ((1 << offset_bits) - 1) << 19 | length << 8 | offset_bits;
        }
        symbol += 1;
    }
    entries
};

/// A compressed chunk and the buffer it is decoded into.
#[derive(Debug)]
pub struct XpressChunk<'a> {
    /// The chunk as stored.
    pub stored: &'a [u8],
    /// Exactly as many bytes as the chunk decodes to.
    pub output: &'a mut [u8],
}

/// Decodes chunks compressed with XPRESS and Huffman coding.
///
/// The decoder is large but keeps nothing between two calls. Reuse it for many chunks.
#[derive(Default)]
pub struct XpressDecoder {
    lanes: [Lane; 2],
}

impl XpressDecoder {
    /// Decodes `chunks` of up to 16 KiB. One without a buffer is left out.
    ///
    /// The buffers have no defined content after an error.
    pub fn decompress(&mut self, chunks: &mut [XpressChunk<'_>]) -> Result<()> {
        let mut waiting = chunks.iter_mut().filter(|chunk| !chunk.output.is_empty());
        let mut places = [Place::default(); 2];
        // Where the chunk of a lane goes. Empty while the lane has none.
        let mut outputs: [&mut [u8]; 2] = Default::default();

        loop {
            for ((lane, place), output) in self.lanes.iter_mut().zip(&mut places).zip(&mut outputs)
            {
                if output.is_empty() {
                    let Some(chunk) = waiting.next() else { break };
                    *place = lane.start(chunk.stored, chunk.output.len())?;
                    *output = chunk.output;
                }
            }

            let stopped = match outputs.each_ref().map(|output| output.is_empty()) {
                [true, true] => return Ok(()),
                [false, false] => run_both(&mut self.lanes, &mut places),
                [idle, _] => {
                    let busy = usize::from(idle);
                    self.lanes[busy].run(&mut places[busy]);
                    busy
                }
            };

            let (lane, place) = (&mut self.lanes[stopped], &mut places[stopped]);
            if place.target < place.end {
                lane.slow_step(place)?;
            } else {
                lane.finish(place, mem::take(&mut outputs[stopped]))?;
            }
        }
    }
}

/// Decodes common symbols of both lanes in turns until one lane comes to something else, and
/// returns which.
fn run_both(lanes: &mut [Lane; 2], places: &mut [Place; 2]) -> usize {
    let [first, second] = lanes;
    let [mut first_place, mut second_place] = *places;
    let stopped = loop {
        if !first.two_steps(&mut first_place) {
            break 0;
        }
        if !second.two_steps(&mut second_place) {
            break 1;
        }
    };
    *places = [first_place, second_place];
    stopped
}

/// How far the decoding of a chunk has come. This is not part of [`Lane`], so that loops can keep
/// it in registers.
#[derive(Clone, Copy, Default)]
struct Place {
    /// The next bit in the input.
    bit: usize,
    /// The end of the input.
    last_bit: usize,
    /// Where the next byte goes in the output.
    target: usize,
    /// The end of the output.
    end: usize,
}

impl Place {
    /// 1 while the units that begin at odd bytes are read, otherwise 0 (see [`Lane::input`]).
    fn odd(&self) -> usize {
        usize::from(self.bit >= 8 * MAX_CHUNK)
    }

    /// How many of the coded bytes the format has read by now: it reads them in units of 16 bits,
    /// and after every code as many as it takes to hold 16 more bits.
    fn position(&self) -> usize {
        let odd = self.odd();
        let bits = self.bit - odd * (8 * MAX_CHUNK + 8);
        odd + 2 * (bits.div_ceil(16) + 1)
    }
}

/// The place where one chunk is decoded at a time.
struct Lane {
    code: Code,
    /// The coded bytes in the order their bits are read in, which swaps the two bytes of every
    /// unit. Units begin at even bytes until a length, stored in whole bytes between them, changes
    /// that. Hence the input exists twice: for units at even bytes, and behind it for odd ones.
    input: [u8; 2 * MAX_CHUNK + 8],
    input_length: usize,
    /// One copy of every byte value, and behind them the decoded bytes: literals are copied the
    /// same way as matches.
    output: [u8; 2 * MAX_CHUNK + 16],
}

impl Default for Lane {
    fn default() -> Self {
        Self {
            code: Code::default(),
            input: [0; 2 * MAX_CHUNK + 8],
            input_length: 0,
            output: array::from_fn(|index| if index < OUTPUT_START { index as u8 } else { 0 }),
        }
    }
}

impl Lane {
    fn start(&mut self, stored: &[u8], length: usize) -> Result<Place> {
        let Some((header, coded)) = stored.split_first_chunk() else {
            return Err(invalid("truncated chunk"));
        };
        if length > MAX_CHUNK || coded.len() > MAX_CHUNK - HEADER_SIZE {
            return Err(invalid("too large a chunk"));
        }
        self.code.read(header)?;

        for odd in 0..2 {
            let input = &mut self.input[odd * MAX_CHUNK + odd..];
            let (units, rest) = coded.get(odd..).unwrap_or_default().as_chunks::<2>();
            for (swapped, unit) in input.as_chunks_mut::<2>().0.iter_mut().zip(units) {
                *swapped = [unit[1], unit[0]];
            }
            // What follows is read as zeroes, for as long as it takes to notice.
            let behind = &mut input[2 * units.len()..][..16];
            behind.fill(0);
            if let [last] = rest {
                behind[1] = *last;
            }
        }
        self.input_length = coded.len();

        Ok(Place {
            bit: 0,
            last_bit: 8 * coded.len(),
            target: OUTPUT_START,
            end: OUTPUT_START + length,
        })
    }

    fn finish(&self, place: &Place, output: &mut [u8]) -> Result<()> {
        if place.position() > self.input_length {
            return Err(invalid("truncated chunk"));
        }
        if place.target > place.end {
            return Err(invalid("match behind the end"));
        }
        output.copy_from_slice(&self.output[OUTPUT_START..place.end]);
        Ok(())
    }

    /// Decodes common symbols until it comes to something else.
    fn run(&mut self, place: &mut Place) {
        let mut current = *place;
        while self.two_steps(&mut current) {}
        *place = current;
    }

    /// Returns the next 57 or more bits, beginning with the highest.
    #[inline(always)]
    fn window(&self, bit: usize) -> u64 {
        let start = (bit / 8) % (2 * MAX_CHUNK);
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&self.input[start..start + 8]);
        u64::from_be_bytes(bytes) << (bit % 8)
    }

    /// Decodes two symbols, which have up to 48 bits with their offsets.
    /// Returns `false` when it cannot decode one of them, or when the chunk ends.
    #[inline(always)]
    fn two_steps(&mut self, place: &mut Place) -> bool {
        let mut bits = self.window(place.bit);
        place.bit <= place.last_bit && self.step(&mut bits, place) && self.step(&mut bits, place)
    }

    /// Decodes the symbol `bits` begins with, if it is a common one, and moves on to the next.
    ///
    /// Whether a symbol is a literal or a match is hard to predict, so there is no branch for it.
    #[inline(always)]
    fn step(&mut self, bits: &mut u64, place: &mut Place) -> bool {
        let entry = self.code.table[(*bits >> (64 - TABLE_BITS)) as usize];
        // This moves the bits of the offset to the bottom, where the mask finds them.
        let next_bits = bits.rotate_left(entry);
        let offset_mask = entry >> 19;
        // A literal has an offset of one here.
        let offset = ((next_bits as u32 & offset_mask) + offset_mask + 1) as usize;
        let is_literal = entry & LITERAL != 0;
        let value = (entry >> 8) as usize & 255;
        let length = select_unpredictable(is_literal, 1, value);

        let target = place.target;
        if offset < length || offset > target - OUTPUT_START || target >= place.end {
            return false;
        }

        let source = select_unpredictable(is_literal, value, target - offset) % (2 * MAX_CHUNK);
        let mut copied = [0; 16];
        copied.copy_from_slice(&self.output[source..source + 16]);
        let start = target % (2 * MAX_CHUNK);
        self.output[start..start + 16].copy_from_slice(&copied);

        place.target = target + length;
        place.bit += entry as usize & 63;
        *bits = next_bits;
        true
    }

    /// Decodes any symbol.
    #[inline(never)]
    fn slow_step(&mut self, place: &mut Place) -> Result<()> {
        if place.bit > place.last_bit {
            return Err(invalid("truncated chunk"));
        }
        let (symbol, code_length) = self.code.symbol(self.window(place.bit));
        place.bit += code_length;
        let target = place.target;
        if symbol < 256 {
            self.output[target] = symbol as u8;
            place.target += 1;
            return Ok(());
        }

        let mut length = symbol & 15;
        if length == 15 {
            length += usize::from(self.length_bytes::<1>(place)?[0]);
            if length == 270 {
                length = usize::from(u16::from_le_bytes(self.length_bytes(place)?));
                if length == 0 {
                    length = u32::from_le_bytes(self.length_bytes(place)?) as usize;
                }
                if length < 15 {
                    return Err(invalid("match length"));
                }
            }
        }
        length += 3;
        let offset_bits = (symbol >> 4) & 15;
        let offset_window = self.window(place.bit) >> 1;
        let offset = 1 << offset_bits | (offset_window >> (63 - offset_bits)) as usize;
        place.bit += offset_bits;

        if offset > target - OUTPUT_START {
            return Err(invalid("match before the start"));
        }
        if length > place.end - target {
            return Err(invalid("match behind the end"));
        }
        // A match that overlaps itself repeats the bytes in front of it.
        let mut copied = 0;
        while copied < length {
            let count = (length - copied).min(offset + copied);
            let source = target - offset;
            self.output
                .copy_within(source..source + count, target + copied);
            copied += count;
        }
        place.target += length;
        Ok(())
    }

    /// Reads a match length that is stored in whole bytes where the format stands.
    fn length_bytes<const N: usize>(&mut self, place: &mut Place) -> Result<[u8; N]> {
        let start = place.position();
        let end = start + N;
        if end > self.input_length {
            return Err(invalid("truncated chunk"));
        }
        let bytes = array::from_fn(|index| self.input[(start + index) ^ 1]);

        // The units go on behind these bytes. Move the two that still hold bits there.
        let held = place.odd() * MAX_CHUNK + start - 4;
        let moved = end % 2 * MAX_CHUNK + end - 4;
        self.input.copy_within(held..held + 4, moved);
        place.bit = 8 * moved + (place.bit - 8 * held);
        place.last_bit = 8 * (end % 2 * MAX_CHUNK + self.input_length);
        Ok(bytes)
    }
}

/// The Huffman code of a chunk.
struct Code {
    /// By the next bits. Codes longer than [`TABLE_BITS`] have the entry [`OTHER`].
    table: [Entry; (1 << TABLE_BITS) + FILL],
    /// The symbols in the order of their codes, and behind [`SYMBOLS`] the ones without a code.
    symbols: [u16; 2 * SYMBOLS],
    /// By code length: the number that follows the last code of this length, which is filled up
    /// to [`MAX_CODE_LENGTH`] bits, and how many symbols have a code up to this length.
    ends: [(u32, u16); MAX_CODE_LENGTH + 1],
}

impl Default for Code {
    fn default() -> Self {
        Self {
            table: [OTHER; (1 << TABLE_BITS) + FILL],
            symbols: [0; 2 * SYMBOLS],
            ends: [(0, 0); MAX_CODE_LENGTH + 1],
        }
    }
}

impl Code {
    /// Reads the code lengths of all symbols, which have four bits each.
    fn read(&mut self, header: &[u8; HEADER_SIZE]) -> Result<()> {
        // Counting in two places spares waiting for the number just written.
        let mut counts = [[0u16; MAX_CODE_LENGTH + 1]; 2];
        for &pair in header {
            counts[0][usize::from(pair & 15)] += 1;
            counts[1][usize::from(pair >> 4)] += 1;
        }
        let mut next = [SYMBOLS as u16; MAX_CODE_LENGTH + 1];
        let mut end = (0, 0);
        for length in 1..=MAX_CODE_LENGTH {
            let count = counts[0][length] + counts[1][length];
            next[length] = end.1;
            end.0 += u32::from(count) << (MAX_CODE_LENGTH - length);
            end.1 += count;
            self.ends[length] = end;
        }
        if end.0 != 1 << MAX_CODE_LENGTH {
            return Err(invalid("incomplete code"));
        }

        for (index, &pair) in header.iter().enumerate().filter(|(_, &pair)| pair != 0) {
            for (symbol, length) in [(2 * index, pair & 15), (2 * index + 1, pair >> 4)] {
                let place = &mut next[usize::from(length)];
                self.symbols[usize::from(*place) % (2 * SYMBOLS)] = symbol as u16;
                *place += 1;
            }
        }

        let mut filled = 0;
        let mut first = 0;
        for length in 1..=TABLE_BITS {
            let last = usize::from(self.ends[length].1);
            for &symbol in &self.symbols[first..last] {
                let entry = ENTRIES[usize::from(symbol) % SYMBOLS] + length as u32;
                let end = filled + (1 << (TABLE_BITS - length));
                for start in (filled..end).step_by(FILL) {
                    // The next symbol overwrites what is too much.
                    self.table[start..start + FILL].fill(entry);
                }
                filled = end;
            }
            first = last;
        }
        self.table[filled..].fill(OTHER);
        Ok(())
    }

    /// Returns the symbol `bits` begins with and the length of its code.
    fn symbol(&self, bits: u64) -> (usize, usize) {
        let code = (bits >> (64 - MAX_CODE_LENGTH)) as u32;
        let mut length = 1;
        while length < MAX_CODE_LENGTH && code >= self.ends[length].0 {
            length += 1;
        }
        let (end, symbols) = self.ends[length];
        let back = (end - 1 - code) >> (MAX_CODE_LENGTH - length);
        let symbol = self.symbols[usize::from(symbols) - 1 - back as usize];
        (usize::from(symbol), length)
    }
}

fn invalid(reason: &'static str) -> NtfsError {
    NtfsError::InvalidXpressData { reason }
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    /// Returns a chunk made of the header bytes that are not zero and of the coded bytes.
    fn chunk(header: &[(usize, u8)], coded: &[u8]) -> Vec<u8> {
        let mut chunk = vec![0; HEADER_SIZE];
        for &(place, lengths) in header {
            chunk[place] = lengths;
        }
        chunk.extend(coded);
        chunk
    }

    /// Returns chunks that Windows compressed, and their content.
    fn samples() -> [(Vec<u8>, Vec<u8>); 3] {
        let mut letters: Vec<_> = (49..59).map(|place| (place, 0x55)).collect();
        letters.extend([(48, 0x50), (59, 0x45), (60, 0x44), (61, 4), (128, 4)]);
        let mut digits: Vec<_> = (24..29).map(|place| (place, 0x44)).collect();
        digits.extend([(50, 0x44), (55, 4), (128, 4), (159, 0x30)]);
        [
            // Literals alone.
            (
                chunk(
                    &letters,
                    &[
                        0xd8, 0x52, 0x3e, 0xd7, 0x94, 0x11, 0x5b, 0xe9, 0x19, 0x5f, 0xf9, 0xd6,
                        0x7c, 0xdf, 0x8d, 4, 0, 0, 0, 0,
                    ],
                ),
                (b'a'..=b'z').collect(),
            ),
            // A match whose length takes three whole bytes.
            (
                chunk(
                    &[(48, 0x30), (49, 0x23), (128, 2), (143, 0x20)],
                    &[0xa8, 0xdc, 0, 0, 0xff, 0x26, 1],
                ),
                b"abc".repeat(100),
            ),
            // The same with symbols behind it, whose units begin at odd bytes.
            (
                chunk(
                    &digits,
                    &[
                        0x45, 0x23, 0x89, 0x67, 0x0b, 0xab, 0x3c, 0x7b, 0xff, 0x1b, 0x23, 0, 0,
                    ],
                ),
                [b"0123456789".repeat(900).as_slice(), b"end"].concat(),
            ),
        ]
    }

    fn decompress(stored: &[u8], length: usize) -> Result<Vec<u8>> {
        let mut decoded = vec![0xAA; length];
        Box::<XpressDecoder>::default().decompress(&mut [XpressChunk {
            stored,
            output: &mut decoded,
        }])?;
        Ok(decoded)
    }

    #[test]
    fn test_windows_chunks() {
        let samples = samples();
        for (stored, content) in &samples {
            assert_eq!(&decompress(stored, content.len()).unwrap(), content);
        }

        // All of them several times, with one reused decoder.
        let mut decoder = Box::<XpressDecoder>::default();
        for count in 0..20 {
            let expected: Vec<_> = samples.iter().cycle().take(count).collect();
            let mut decoded: Vec<_> = expected
                .iter()
                .map(|(_, content)| vec![0xAA; content.len()])
                .collect();
            let mut chunks: Vec<_> = expected
                .iter()
                .zip(&mut decoded)
                .map(|((stored, _), output)| XpressChunk { stored, output })
                .collect();
            decoder.decompress(&mut chunks).unwrap();
            for ((_, content), decoded) in expected.iter().zip(&decoded) {
                assert_eq!(content, decoded);
            }
        }
    }

    #[test]
    fn test_invalid_chunks() {
        for (stored, content) in samples() {
            // Less of a chunk is refused, unless the missing bytes were only padding.
            for length in 0..stored.len() {
                if let Ok(decoded) = decompress(&stored[..length], content.len()) {
                    assert_eq!(decoded, content);
                }
            }
            assert!(decompress(&stored[..HEADER_SIZE], content.len()).is_err());
            // An incomplete code.
            let mut damaged = stored.clone();
            damaged[255] = 1;
            assert!(decompress(&damaged, content.len()).is_err());
        }

        let [(letters, _), (abc, _), _] = samples();
        // A part of the content can be all there is, but not a part of a match.
        assert_eq!(decompress(&letters, 5).unwrap(), b"abcde");
        assert_eq!(decompress(&abc, 3).unwrap(), b"abc");
        assert!(decompress(&abc, 299).is_err());
        // A match in front of which there is nothing.
        assert!(decompress(&chunk(&[(128, 0x11)], &[0; 8]), 3).is_err());
        // More than a decoder holds.
        assert!(decompress(&abc, MAX_CHUNK + 1).is_err());
        assert!(decompress(&vec![0x11; MAX_CHUNK + 1], 10).is_err());
    }
}
