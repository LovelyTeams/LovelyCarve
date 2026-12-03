//! Substring search the way SQLite's `LIKE '%needle%'` compares: ASCII
//! letters ignore case, every other byte must be equal.
//!
//! The search can stop after any byte and go on later from the state it
//! reached. A split string column uses that: the shared prefix (a
//! directory) is searched once per query, and each row only continues from
//! the prefix's state over its own suffix.

/// A compiled needle. The state is the length of the longest needle prefix
/// that ends the text seen so far; [`TextMatcher::FOUND`] is absorbing.
pub struct TextMatcher {
    needle: Vec<u8>,
    /// KMP failure function over the folded needle.
    fail: Vec<u32>,
    /// `state * 256 + byte` → next state, for needles shorter than 256
    /// bytes; longer needles step through `fail`.
    table: Option<Vec<u8>>,
}

/// Where a search stands.
pub type MatchState = u32;

impl TextMatcher {
    /// The state of a search that found the needle.
    pub const FOUND: MatchState = u32::MAX;

    /// Compiles `needle`. `None` for an empty needle, which every text
    /// contains.
    pub fn new(needle: &str) -> Option<Self> {
        if needle.is_empty() {
            return None;
        }
        let needle: Vec<u8> = needle
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .collect();
        let mut fail = vec![0u32; needle.len()];
        let mut matched = 0usize;
        for at in 1..needle.len() {
            while matched > 0 && needle[at] != needle[matched] {
                matched = fail[matched - 1] as usize;
            }
            if needle[at] == needle[matched] {
                matched += 1;
            }
            fail[at] = matched as u32;
        }
        let mut matcher = Self {
            needle,
            fail,
            table: None,
        };
        if matcher.needle.len() < 256 {
            let states = matcher.needle.len();
            let mut table = vec![0u8; states * 256];
            for state in 0..states {
                for byte in 0..=255u8 {
                    let next = matcher.step_slow(state as u32, byte);
                    // `next` is at most `states`, which fits a byte.
                    table[state * 256 + usize::from(byte)] = next as u8;
                }
            }
            matcher.table = Some(table);
        }
        Some(matcher)
    }

    /// The state before any text.
    pub fn start(&self) -> MatchState {
        0
    }

    pub fn is_found(state: MatchState) -> bool {
        state == Self::FOUND
    }

    fn step_slow(&self, mut state: u32, byte: u8) -> u32 {
        let byte = byte.to_ascii_lowercase();
        loop {
            if self.needle.get(state as usize) == Some(&byte) {
                return state + 1;
            }
            if state == 0 {
                return 0;
            }
            state = self.fail[state as usize - 1];
        }
    }

    /// The state after `bytes`, searching on from `state`.
    pub fn feed(&self, mut state: MatchState, bytes: &[u8]) -> MatchState {
        if state == Self::FOUND {
            return state;
        }
        let complete = self.needle.len() as u32;
        match &self.table {
            Some(table) => {
                for &byte in bytes {
                    let folded = byte.to_ascii_lowercase();
                    state = u32::from(table[state as usize * 256 + usize::from(folded)]);
                    if state == complete {
                        return Self::FOUND;
                    }
                }
            }
            None => {
                for &byte in bytes {
                    state = self.step_slow(state, byte);
                    if state == complete {
                        return Self::FOUND;
                    }
                }
            }
        }
        state
    }

    /// Whether `text` contains the needle.
    pub fn contains(&self, text: &[u8]) -> bool {
        Self::is_found(self.feed(self.start(), text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What SQLite's `LIKE '%needle%'` answers, written out naively.
    fn naive(text: &str, needle: &str) -> bool {
        let fold =
            |text: &str| -> Vec<u8> { text.bytes().map(|b| b.to_ascii_lowercase()).collect() };
        let (text, needle) = (fold(text), fold(needle));
        text.windows(needle.len())
            .any(|window| window == needle.as_slice())
    }

    #[test]
    fn matches_like_ascii_case_folding_only() {
        let matcher = TextMatcher::new("System32").unwrap();
        assert!(matcher.contains(b"C:/Windows/SYSTEM32/x.dll"));
        assert!(!matcher.contains(b"C:/Windows/System3/2"));
        // Only ASCII folds: these differ in a non-ASCII letter.
        let umlaut = TextMatcher::new("ä").unwrap();
        assert!(umlaut.contains("aäa".as_bytes()));
        assert!(!umlaut.contains("aÄa".as_bytes()));
        assert!(TextMatcher::new("").is_none());
    }

    #[test]
    fn resuming_from_a_prefix_equals_searching_the_whole_text() {
        let texts = [
            "/Users/alice/AppData/Local/temp/abab.txt",
            "/aaa/aab",
            "abababa",
            "xyz",
            "/ab/ab/ab/aba",
        ];
        let needles = ["aba", "ab/a", "AAB", "local/t", "abababa", "/", "zz"];
        for needle in needles {
            let long = format!("{needle}{}", "q".repeat(300));
            for matcher_needle in [needle, long.as_str()] {
                let matcher = TextMatcher::new(matcher_needle).unwrap();
                for text in texts {
                    for cut in 0..=text.len() {
                        let (head, tail) = text.as_bytes().split_at(cut);
                        let state = matcher.feed(matcher.feed(matcher.start(), head), tail);
                        assert_eq!(
                            TextMatcher::is_found(state),
                            naive(text, matcher_needle),
                            "{text:?} split at {cut}, needle {matcher_needle:?}"
                        );
                    }
                }
            }
        }
    }
}
