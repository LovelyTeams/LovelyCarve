//! Name patterns: `*` / `?` wildcards, and globs with character sets.
//!
//! Both match whole names, character by character. A `*` is retried from the
//! last one only, so matching takes time proportional to name times pattern.

/// One element of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    /// `*`: any run of characters, also none.
    Any,
    /// `?`: exactly one character.
    One,
    Literal(char),
    /// `[...]`: one character that is (or, negated, is not) in the set.
    Set {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    /// A `[` that is never closed: matches nothing.
    Never,
}

impl Token {
    fn accepts(&self, character: char) -> bool {
        match self {
            Self::Any | Self::Never => false,
            Self::One => true,
            Self::Literal(expected) => *expected == character,
            Self::Set { negated, ranges } => {
                ranges
                    .iter()
                    .any(|&(low, high)| (low..=high).contains(&character))
                    != *negated
            }
        }
    }
}

/// What a pattern comes down to when most of it is plain text. Patterns
/// such as `*.log` are tested against every name of a volume, so the common
/// shapes are matched as bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// No `*`, `?` or set: the name is the text.
    Text,
    /// Text, one run of `*`, text: the name starts and ends with them.
    AroundAny,
    Other,
}

/// A compiled pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pattern {
    tokens: Vec<Token>,
    /// The text every matching name starts with.
    prefix: String,
    /// The text every matching name ends with.
    suffix: String,
    shape: Shape,
}

impl Pattern {
    fn new(tokens: Vec<Token>) -> Self {
        let literal = |token: &Token| match token {
            Token::Literal(character) => Some(*character),
            _ => None,
        };
        let prefix: String = tokens.iter().map_while(literal).collect();
        let mut suffix: Vec<char> = tokens.iter().rev().map_while(literal).collect();
        suffix.reverse();
        let between = tokens
            .get(prefix.chars().count()..tokens.len() - suffix.len())
            .unwrap_or_default();
        let shape = if prefix.chars().count() == tokens.len() {
            Shape::Text
        } else if !between.is_empty() && between.iter().all(|token| *token == Token::Any) {
            Shape::AroundAny
        } else {
            Shape::Other
        };
        Self {
            prefix,
            suffix: suffix.into_iter().collect(),
            shape,
            tokens,
        }
    }

    /// `*` matches any run of characters and `?` exactly one; every other
    /// character stands for itself.
    pub(crate) fn wildcard(pattern: &str) -> Self {
        Self::new(
            pattern
                .chars()
                .map(|character| match character {
                    '*' => Token::Any,
                    '?' => Token::One,
                    other => Token::Literal(other),
                })
                .collect(),
        )
    }

    /// A glob: `*`, `?`, and `[...]` sets with `a-z` ranges, negated by a
    /// leading `^`. A `]` right after the opening bracket (or the `^`) is a
    /// member of the set. There is no escape character: `[[]` is how a
    /// pattern spells a literal `[`. A set that is never closed matches
    /// nothing.
    pub(crate) fn glob(pattern: &str) -> Self {
        let characters: Vec<char> = pattern.chars().collect();
        let mut tokens = Vec::with_capacity(characters.len());
        let mut at = 0;
        while let Some(&character) = characters.get(at) {
            at += 1;
            match character {
                '*' => tokens.push(Token::Any),
                '?' => tokens.push(Token::One),
                '[' => {
                    let (token, after) = glob_set(&characters, at);
                    tokens.push(token);
                    at = after;
                }
                other => tokens.push(Token::Literal(other)),
            }
        }
        Self::new(tokens)
    }

    /// Whether the whole of `name` matches.
    pub(crate) fn matches(&self, name: &str) -> bool {
        let framed = name.starts_with(self.prefix.as_str()) && name.ends_with(self.suffix.as_str());
        match self.shape {
            Shape::Text => name == self.prefix,
            // The two texts must not share characters of the name.
            Shape::AroundAny => framed && name.len() >= self.prefix.len() + self.suffix.len(),
            Shape::Other => framed && self.matches_tokens(name),
        }
    }

    fn matches_tokens(&self, name: &str) -> bool {
        let tokens = &self.tokens;
        let mut rest = name.chars();
        let mut token_at = 0usize;
        // Where to resume when a match attempt fails: the token after the
        // last `*`, and the name from one character further than last time.
        let mut retry: Option<(usize, std::str::Chars<'_>)> = None;
        loop {
            let token = tokens.get(token_at);
            if token == Some(&Token::Any) {
                token_at += 1;
                retry = Some((token_at, rest.clone()));
                continue;
            }
            let mut ahead = rest.clone();
            match (token, ahead.next()) {
                (None, None) => return true,
                (Some(token), Some(character)) if token.accepts(character) => {
                    token_at += 1;
                    rest = ahead;
                }
                _ => {
                    // Mismatch, or one side ran out: let the last `*` take
                    // one more character, if the name has one left.
                    let Some((resume_at, mut resume)) = retry.take() else {
                        return false;
                    };
                    if resume.next().is_none() {
                        return false;
                    }
                    token_at = resume_at;
                    rest = resume.clone();
                    retry = Some((resume_at, resume));
                }
            }
        }
    }
}

/// Parses a set whose `[` was just read; `at` is the first character after
/// it. Returns the token and the position after the closing `]`.
fn glob_set(characters: &[char], mut at: usize) -> (Token, usize) {
    let negated = characters.get(at) == Some(&'^');
    if negated {
        at += 1;
    }
    let mut ranges = Vec::new();
    let mut first = true;
    loop {
        let Some(&character) = characters.get(at) else {
            return (Token::Never, characters.len());
        };
        at += 1;
        if character == ']' && !first {
            return (Token::Set { negated, ranges }, at);
        }
        first = false;
        // `a-z` is a range unless the `-` is the last member before `]`.
        let range_end = match (characters.get(at), characters.get(at + 1)) {
            (Some('-'), Some(&end)) if end != ']' => Some(end),
            _ => None,
        };
        match range_end {
            Some(end) => {
                ranges.push((character, end));
                at += 2;
            }
            None => ranges.push((character, character)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_whole_names() {
        let matches = |pattern: &str, name: &str| Pattern::wildcard(pattern).matches(name);
        assert!(matches("file-?.log", "file-2.log"));
        assert!(!matches("file-?.log", "file-10.log"));
        assert!(matches("file*", "file"));
        assert!(matches("*", ""));
        assert!(matches("*.txt", "a.b.txt"));
        assert!(!matches("*.txt", "a.txt.bak"));
        assert!(matches("a*b*c", "a--b--b--c"));
        assert!(!matches("a*b*c", "a--b--b--"));
        assert!(matches("证?.pdf", "证据.pdf"));
        assert!(!matches("", "x"));
        assert!(matches("", ""));
        assert!(matches("**a", "a"));
        assert!(!matches("?", ""));
        // No sets: a bracket is an ordinary character.
        assert!(matches("[a]", "[a]"));
        assert!(!matches("[a]", "a"));
    }

    #[test]
    fn globs_follow_the_sqlite_rules() {
        let matches = |pattern: &str, name: &str| Pattern::glob(pattern).matches(name);
        assert!(matches("auth*.log.[12]", "auth.log.1"));
        assert!(matches("auth*.log.[12]", "auth.log.2"));
        assert!(!matches("auth*.log.[12]", "auth.log.12"));
        assert!(!matches("auth*.log.[12]", "auth.log.3"));
        assert!(!matches("auth", "auth.log"));
        assert!(matches("auth.log.[^1]", "auth.log.2"));
        assert!(!matches("auth.log.[^1]", "auth.log.1"));
        assert!(matches("auth.log.[1-2]", "auth.log.2"));
        assert!(!matches("auth.log.[1-2]", "auth.log.3"));
        assert!(matches("report[[]1].txt", "report[1].txt"));
        assert!(matches("日志?.log", "日志甲.log"));
        assert!(!matches("日志?.log", "日志甲乙.log"));
        assert!(matches("auth%.log", "auth%.log"));
        assert!(!matches("auth%.log", "authx.log"));
        assert!(matches("auth_.log", "auth_.log"));
        assert!(!matches("auth_.log", "authx.log"));
        // A leading `]` belongs to the set; a trailing `-` is a member.
        assert!(matches("[]a]", "]"));
        assert!(matches("[^]a]", "b"));
        assert!(!matches("[^]a]", "]"));
        assert!(matches("[a-]", "-"));
        assert!(matches("[a-c]x", "bx"));
        // A set that is never closed matches nothing.
        assert!(!matches("a[bc", "ab"));
        assert!(!matches("*[", "["));
    }
}
