//! Digit-aware natural ordering of file names.

use std::cmp::Ordering;

/// Compares two names in natural order: embedded ASCII digit runs compare
/// numerically, so `file2` sorts before `file10`; everything else compares by
/// Unicode code point.
///
/// Rows, child lists and name ranks are stored in this order, so the
/// definition is part of the file format: changing it needs a new format
/// version.
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    natural_cmp_bytes(left.as_bytes(), right.as_bytes())
}

/// [`natural_cmp`] on the UTF-8 bytes of two names.
///
/// The only runs a character-wise comparison steps over are identical ones,
/// so both names stay aligned up to the first differing byte. If neither byte
/// there is an ASCII digit, UTF-8 byte order equals code-point order and
/// decides; otherwise the digit runs containing that byte (possibly starting
/// inside the shared prefix) decide numerically. Two names compare equal only
/// when their bytes are equal.
pub(crate) fn natural_cmp_bytes(left: &[u8], right: &[u8]) -> Ordering {
    let shared = left
        .iter()
        .zip(right)
        .position(|(left_byte, right_byte)| left_byte != right_byte)
        .unwrap_or_else(|| left.len().min(right.len()));
    let (Some(&left_byte), Some(&right_byte)) = (left.get(shared), right.get(shared)) else {
        // One side is a prefix of the other. Extending a name, even inside a
        // digit run, always sorts it later.
        return left.len().cmp(&right.len());
    };
    let run_start = shared
        - left[..shared]
            .iter()
            .rev()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
    let left_digit = left_byte.is_ascii_digit();
    let right_digit = right_byte.is_ascii_digit();
    let inside_numbers =
        (left_digit && right_digit) || (run_start < shared && (left_digit || right_digit));
    if !inside_numbers {
        return left_byte.cmp(&right_byte);
    }
    compare_numeric_runs(
        &left[run_start..digit_run_end(left, shared)],
        &right[run_start..digit_run_end(right, shared)],
    )
}

/// End (exclusive) of the ASCII digit run continuing at `from`.
fn digit_run_end(bytes: &[u8], from: usize) -> usize {
    from + bytes[from..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count()
}

/// Compares ASCII digit runs numerically: by length without leading zeros
/// first, then by digits. Equal values with different zero padding order the
/// shorter run first, which keeps the order total.
fn compare_numeric_runs(left: &[u8], right: &[u8]) -> Ordering {
    let left_trimmed = trim_leading_zeros(left);
    let right_trimmed = trim_leading_zeros(right);
    left_trimmed
        .len()
        .cmp(&right_trimmed.len())
        .then_with(|| left_trimmed.cmp(right_trimmed))
        .then_with(|| left.len().cmp(&right.len()))
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let zeros = digits.iter().take_while(|&&byte| byte == b'0').count();
    &digits[zeros..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_compare_numerically() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(natural_cmp("a9b1", "a9b2"), Ordering::Less);
    }

    #[test]
    fn equal_numbers_with_more_padding_sort_last() {
        assert_eq!(natural_cmp("7", "007"), Ordering::Less);
        assert_eq!(natural_cmp("007", "7"), Ordering::Greater);
        assert_eq!(natural_cmp("07", "007"), Ordering::Less);
    }

    #[test]
    fn plain_text_compares_by_code_point() {
        assert_eq!(natural_cmp("abc", "abd"), Ordering::Less);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
        assert_eq!(natural_cmp("证据1", "证据2"), Ordering::Less);
        assert_eq!(natural_cmp("档案10", "档案9"), Ordering::Greater);
    }

    #[test]
    fn mixed_digit_and_text_boundaries() {
        assert_eq!(natural_cmp("a1b", "a1c"), Ordering::Less);
        assert_eq!(natural_cmp("a1", "a"), Ordering::Greater);
        assert_eq!(natural_cmp("1a", "1b"), Ordering::Less);
    }

    /// The character-wise definition the byte comparison must agree with.
    fn reference_natural_cmp(left: &str, right: &str) -> Ordering {
        let mut left_chars = left.chars().peekable();
        let mut right_chars = right.chars().peekable();
        loop {
            match (left_chars.peek().copied(), right_chars.peek().copied()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some(left_char), Some(right_char)) => {
                    if left_char.is_ascii_digit() && right_char.is_ascii_digit() {
                        let left_digits: String = left_chars
                            .clone()
                            .take_while(char::is_ascii_digit)
                            .collect();
                        let right_digits: String = right_chars
                            .clone()
                            .take_while(char::is_ascii_digit)
                            .collect();
                        let ordering =
                            compare_numeric_runs(left_digits.as_bytes(), right_digits.as_bytes());
                        if ordering != Ordering::Equal {
                            return ordering;
                        }
                        for _ in 0..left_digits.len() {
                            left_chars.next();
                        }
                        for _ in 0..right_digits.len() {
                            right_chars.next();
                        }
                    } else {
                        let ordering = left_char.cmp(&right_char);
                        if ordering != Ordering::Equal {
                            return ordering;
                        }
                        left_chars.next();
                        right_chars.next();
                    }
                }
            }
        }
    }

    /// splitmix64: a deterministic pseudo-random stream without a dependency.
    struct Sequence(u64);

    impl Sequence {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut mixed = self.0;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            mixed ^ (mixed >> 31)
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }

        fn name(&mut self) -> String {
            const PIECES: &[&str] = &[
                "0",
                "1",
                "2",
                "9",
                "00",
                "007",
                "10",
                "a",
                "b",
                "Z",
                "_",
                "-",
                ".",
                " ",
                "(",
                "~",
                "é",
                "中",
                "证据",
                "\u{10000}",
                "/",
                "A1",
                "x0y",
                "9z",
                "!",
                "ß",
            ];
            (0..self.below(7))
                .map(|_| PIECES[self.below(PIECES.len())])
                .collect()
        }
    }

    #[test]
    fn byte_comparison_matches_the_character_definition() {
        let mut sequence = Sequence(0x5EED);
        for _ in 0..300_000 {
            let left = sequence.name();
            // Half the pairs share a prefix so digit runs straddle the first
            // difference.
            let right = if sequence.below(2) == 0 {
                let cut = left
                    .char_indices()
                    .map(|(index, _)| index)
                    .nth(sequence.below(left.chars().count() + 1))
                    .unwrap_or(left.len());
                format!("{}{}", &left[..cut], sequence.name())
            } else {
                sequence.name()
            };
            assert_eq!(
                natural_cmp(&left, &right),
                reference_natural_cmp(&left, &right),
                "{left:?} vs {right:?}"
            );
            assert_eq!(
                natural_cmp(&left, &right) == Ordering::Equal,
                left == right,
                "only identical names compare equal: {left:?} vs {right:?}"
            );
        }
    }

    #[test]
    fn digit_runs_straddling_the_first_difference() {
        for (left, right) in [
            ("a1", "a01"),
            ("a10", "a9"),
            ("a1x", "a1"),
            ("a19", "a1!"),
            ("x05", "x050"),
            ("v2.10", "v2.9"),
            ("img_0010", "img_010"),
            ("9", "a"),
            ("1中", "1a"),
        ] {
            assert_eq!(
                natural_cmp(left, right),
                reference_natural_cmp(left, right),
                "{left:?} vs {right:?}"
            );
            assert_eq!(
                natural_cmp(right, left),
                reference_natural_cmp(right, left),
                "{right:?} vs {left:?}"
            );
        }
    }
}
