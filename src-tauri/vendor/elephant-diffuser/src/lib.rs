//! # elephant-diffuser — the BitLocker Elephant Diffuser
//!
//! The BitLocker Elephant Diffuser as a standalone, dependency-free primitive:
//! Diffuser A, Diffuser B, and the per-sector-key XOR that together form the
//! diffuser stage of BitLocker's CBC-plus-diffuser sector cipher (encryption
//! methods `0x8000` and `0x8001`).
//!
//! The diffuser is **not** a cipher and holds no secret — it is a keyed,
//! invertible byte-mixing transform applied to a sector *after* AES-CBC
//! decryption (and *before* AES-CBC encryption), spreading each bit across the
//! whole sector. Every other primitive in BitLocker's cipher (AES, CBC, CCM,
//! SHA-256) has an audited RustCrypto crate; the Elephant Diffuser does not, so
//! it is the one documented exception to "never hand-roll crypto." The rotation
//! constants and cycle order follow the `dislocker` (`diffuser.c`) / `libbde`
//! reference; correctness is proven in situ by `bitlocker-core`'s Tier-1
//! `bdetogo.raw`-vs-`pybde` oracle (see `docs/validation.md`).
//!
//! ```
//! let mut sector = vec![0u8; 512];
//! let sector_key = [0u8; 32]; // caller-derived (BitLocker: AES-ECB over the offset with the TWEAK key)
//! elephant_diffuser::decrypt(&mut sector, &sector_key);
//! elephant_diffuser::encrypt(&mut sector, &sector_key); // exact inverse
//! assert_eq!(sector, vec![0u8; 512]);
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

/// Diffuser A rotation amounts (`Ra`), indexed by word position `i % 4`.
const RA: [u32; 4] = [9, 0, 13, 0];
/// Diffuser B rotation amounts (`Rb`), indexed by word position `i % 4`.
const RB: [u32; 4] = [0, 10, 0, 25];

/// Split a sector into little-endian 32-bit words. Trailing bytes that do not
/// fill a word are dropped from the diffused words (the per-sector-key XOR in
/// [`decrypt`]/[`encrypt`] still covers them), so the transform touches
/// `sector.len() / 4` words. Real BitLocker sectors are word-aligned, so a
/// sub-word remainder only arises for out-of-spec inputs the reference never
/// specifies.
fn to_words(sector: &[u8]) -> Vec<u32> {
    sector
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// Write words back over the sector they came from.
fn from_words(words: &[u32], out: &mut [u8]) {
    for (i, w) in words.iter().enumerate() {
        // `words` was produced by `to_words(out)`, so `i*4 + 4 <= out.len()` for
        // every `i`; the `get_mut` guard keeps this panic-free regardless.
        if let Some(slot) = out.get_mut(i * 4..i * 4 + 4) {
            slot.copy_from_slice(&w.to_le_bytes());
        }
    }
}

/// `(i - k) mod n`, computed without unsigned underflow for any `k` and `n >= 1`.
/// For the real BitLocker case (`n >= 5`, i.e. sectors of 20+ bytes) this equals
/// the reference `(i + n - k) % n`; it additionally stays panic-free for the
/// 1..=4-word buffers a fuzzer can present.
#[inline]
fn back(i: usize, k: usize, n: usize) -> usize {
    (i + n - (k % n)) % n
}

/// Diffuser A, decryption direction: `d[i] += d[i-2] ^ ROL(d[i-5], Ra[i%4])`,
/// five cycles, indices ascending, modulo the word count.
fn diffuser_a_decrypt(sector: &mut [u8]) {
    let mut d = to_words(sector);
    let n = d.len();
    if n == 0 {
        return;
    }
    for _ in 0..5 {
        for i in 0..n {
            let a = d[back(i, 2, n)];
            let b = d[back(i, 5, n)].rotate_left(RA[i % 4]);
            d[i] = d[i].wrapping_add(a ^ b);
        }
    }
    from_words(&d, sector);
}

/// Diffuser B, decryption direction: `d[i] += d[i+2] ^ ROL(d[i+5], Rb[i%4])`,
/// three cycles, indices ascending, modulo the word count.
fn diffuser_b_decrypt(sector: &mut [u8]) {
    let mut d = to_words(sector);
    let n = d.len();
    if n == 0 {
        return;
    }
    for _ in 0..3 {
        for i in 0..n {
            let a = d[(i + 2) % n];
            let b = d[(i + 5) % n].rotate_left(RB[i % 4]);
            d[i] = d[i].wrapping_add(a ^ b);
        }
    }
    from_words(&d, sector);
}

/// Diffuser A, encryption direction — the inverse of [`diffuser_a_decrypt`]
/// (indices descending, `wrapping_sub`).
fn diffuser_a_encrypt(sector: &mut [u8]) {
    let mut d = to_words(sector);
    let n = d.len();
    if n == 0 {
        return;
    }
    for _ in 0..5 {
        for i in (0..n).rev() {
            let a = d[back(i, 2, n)];
            let b = d[back(i, 5, n)].rotate_left(RA[i % 4]);
            d[i] = d[i].wrapping_sub(a ^ b);
        }
    }
    from_words(&d, sector);
}

/// Diffuser B, encryption direction — the inverse of [`diffuser_b_decrypt`].
fn diffuser_b_encrypt(sector: &mut [u8]) {
    let mut d = to_words(sector);
    let n = d.len();
    if n == 0 {
        return;
    }
    for _ in 0..3 {
        for i in (0..n).rev() {
            let a = d[(i + 2) % n];
            let b = d[(i + 5) % n].rotate_left(RB[i % 4]);
            d[i] = d[i].wrapping_sub(a ^ b);
        }
    }
    from_words(&d, sector);
}

/// Decrypt one sector in place (the method-`0x8000` diffuser order): Diffuser B,
/// then Diffuser A, then XOR the 32-byte sector key. The exact inverse of
/// [`encrypt`]. Operates on a sector of any length and never panics.
///
/// Real sectors (a whole number of 16-byte groups, 64 bytes or more) take
/// [`decrypt_words`]; any other length keeps the general modular form above.
pub fn decrypt(sector: &mut [u8], sector_key: &[u8; 32]) {
    let words = sector.len() / 4;
    if sector.len() % 16 != 0 || words < FAST_MIN_WORDS {
        decrypt_general(sector, sector_key);
        return;
    }
    let mut stack = [0u32; FAST_STACK_WORDS];
    let mut heap = Vec::new();
    let d = if words <= FAST_STACK_WORDS {
        &mut stack[..words]
    } else {
        heap.resize(words, 0);
        &mut heap[..]
    };
    for (word, bytes) in d.iter_mut().zip(sector.chunks_exact(4)) {
        *word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    decrypt_words(d);
    let key: [u32; 8] = std::array::from_fn(|index| {
        u32::from_le_bytes([
            sector_key[index * 4],
            sector_key[index * 4 + 1],
            sector_key[index * 4 + 2],
            sector_key[index * 4 + 3],
        ])
    });
    for (index, (bytes, word)) in sector.chunks_exact_mut(4).zip(d.iter()).enumerate() {
        bytes.copy_from_slice(&(word ^ key[index % 8]).to_le_bytes());
    }
}

/// The upstream decryption over any length: one word vector per diffuser,
/// modular indices for every word.
fn decrypt_general(sector: &mut [u8], sector_key: &[u8; 32]) {
    diffuser_b_decrypt(sector);
    diffuser_a_decrypt(sector);
    for (i, b) in sector.iter_mut().enumerate() {
        *b ^= sector_key[i % 32];
    }
}

/// Fewest words [`decrypt_words`] takes: its unrolled runs need four whole
/// groups of four plus the wrapped ends.
const FAST_MIN_WORDS: usize = 16;
/// Words a 4096-byte sector holds, the largest BitLocker data unit.
const FAST_STACK_WORDS: usize = 1024;

/// Diffuser B then Diffuser A over `d` (`d.len() % 4 == 0`, at least
/// [`FAST_MIN_WORDS`]), word for word the same updates in the same order as
/// [`diffuser_b_decrypt`] and [`diffuser_a_decrypt`]. Only the five words at
/// each end wrap around; the rest index directly, four words per step with
/// the rotation amounts of positions `0..4` as constants.
fn decrypt_words(d: &mut [u32]) {
    let n = d.len();
    for _ in 0..3 {
        // B reads ahead (`i + 2`, `i + 5`): groups while `group + 8 < n`,
        // then the words whose reads wrap past the end.
        let mut group = 0;
        while group + 9 <= n {
            let g = group;
            d[g] = d[g].wrapping_add(d[g + 2] ^ d[g + 5].rotate_left(RB[0]));
            d[g + 1] = d[g + 1].wrapping_add(d[g + 3] ^ d[g + 6].rotate_left(RB[1]));
            d[g + 2] = d[g + 2].wrapping_add(d[g + 4] ^ d[g + 7].rotate_left(RB[2]));
            d[g + 3] = d[g + 3].wrapping_add(d[g + 5] ^ d[g + 8].rotate_left(RB[3]));
            group += 4;
        }
        for i in group..n {
            let ahead = d[(i + 2) % n] ^ d[(i + 5) % n].rotate_left(RB[i % 4]);
            d[i] = d[i].wrapping_add(ahead);
        }
    }
    for _ in 0..5 {
        // A reads behind (`i - 2`, `i - 5`): the first eight words wrap, then
        // groups of four from word 8.
        for i in 0..8 {
            let behind = d[back(i, 2, n)] ^ d[back(i, 5, n)].rotate_left(RA[i % 4]);
            d[i] = d[i].wrapping_add(behind);
        }
        let mut group = 8;
        while group + 4 <= n {
            let g = group;
            d[g] = d[g].wrapping_add(d[g - 2] ^ d[g - 5].rotate_left(RA[0]));
            d[g + 1] = d[g + 1].wrapping_add(d[g - 1] ^ d[g - 4].rotate_left(RA[1]));
            d[g + 2] = d[g + 2].wrapping_add(d[g] ^ d[g - 3].rotate_left(RA[2]));
            d[g + 3] = d[g + 3].wrapping_add(d[g + 1] ^ d[g - 2].rotate_left(RA[3]));
            group += 4;
        }
    }
}

/// Encrypt one sector in place — the exact inverse of [`decrypt`]: XOR the
/// 32-byte sector key, then Diffuser A, then Diffuser B. Operates on a sector of
/// any length and never panics.
pub fn encrypt(sector: &mut [u8], sector_key: &[u8; 32]) {
    for (i, b) in sector.iter_mut().enumerate() {
        *b ^= sector_key[i % 32];
    }
    diffuser_a_encrypt(sector);
    diffuser_b_encrypt(sector);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write;
        bytes.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// The same 512-byte pattern the source impl was captured against.
    fn sample_sector() -> Vec<u8> {
        (0..512u32)
            .map(|i| (i.wrapping_mul(31) ^ 0xA5) as u8)
            .collect()
    }

    /// Sector key = bytes 0x00..=0x1f.
    fn sample_key() -> [u8; 32] {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = i as u8;
        }
        k
    }

    // Tier-3 regression vector captured from the Tier-1-validated bitlocker-core
    // impl BEFORE extraction (rustc -O over the exact diffuser code). The
    // authoritative proof is bitlocker-core's in-situ 0x8000 oracle
    // (bdetogo.raw vs pybde) — see docs/validation.md.
    #[test]
    fn decrypt_matches_captured_regression_vector() {
        let mut buf = sample_sector();
        decrypt(&mut buf, &sample_key());
        assert_eq!(
            hex(&buf[..32]),
            "9649e3f15c8ecdb6fceb5a864f24e97596052689bf414d5c3137edb27dc43c6e"
        );
        assert_eq!(hex(&buf[496..512]), "21eafdd00ad4826068a2d7a8f28fcf97");
    }

    #[test]
    fn encrypt_decrypt_roundtrip_is_identity() {
        let key = sample_key();
        let orig = sample_sector();
        let mut buf = orig.clone();
        encrypt(&mut buf, &key);
        assert_ne!(buf, orig);
        decrypt(&mut buf, &key);
        assert_eq!(buf, orig);
    }

    #[test]
    fn empty_and_subword_inputs_do_not_panic() {
        let key = sample_key();
        let mut empty: [u8; 0] = [];
        decrypt(&mut empty, &key);
        encrypt(&mut empty, &key);
        let mut three = [1u8, 2, 3]; // < 1 word after chunks_exact -> no-op
        decrypt(&mut three, &key);
        encrypt(&mut three, &key);
    }

    /// Deterministic bytes for the differential tests.
    fn pattern(length: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    // The word path against the upstream modular form, for every length up to
    // two 4096-byte sectors: real lengths take the word path, the rest must
    // stay on the general one, and both agree byte for byte.
    #[test]
    fn word_path_matches_the_modular_form_for_every_length() {
        for length in (0..=8192 + 64).filter(|length| length % 4 == 0 || *length < 40) {
            let sector = pattern(length, length as u64 + 7);
            let key: [u8; 32] = pattern(32, length as u64 + 1000).try_into().unwrap();
            let mut fast = sector.clone();
            decrypt(&mut fast, &key);
            let mut general = sector.clone();
            decrypt_general(&mut general, &key);
            assert_eq!(fast, general, "{length} bytes");
            // With 1, 2 or 5 words a word reads itself, so the transform has
            // no inverse; from 6 words on `encrypt` undoes `decrypt`.
            if length >= 24 {
                encrypt(&mut fast, &key);
                assert_eq!(fast, sector, "{length} bytes round trip");
            }
        }
    }

    // Real BitLocker sectors are >=512 bytes (128 words), so the diffuser is only
    // ever driven at n>=5. A fuzzer over arbitrary bytes, however, hits n in
    // 1..=4 where a naive `(i + n - 5)` index underflows. This locks in the
    // panic-free modular form for those word counts.
    #[test]
    fn tiny_sector_word_counts_do_not_panic() {
        let key = sample_key();
        for words in 1..=6usize {
            let mut buf = vec![0xABu8; words * 4];
            decrypt(&mut buf, &key);
            let mut buf2 = vec![0xABu8; words * 4];
            encrypt(&mut buf2, &key);
        }
    }
}
