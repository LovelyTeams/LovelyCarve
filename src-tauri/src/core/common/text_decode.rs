//! Detect and decode character encodings for native and plain-text previews. Treating all bytes as
//! UTF-8 garbles legacy text such as GBK, GB18030, Big5, Shift-JIS, and EUC. Use chardetng,
//! Firefox's legacy encoding detector, to choose an encoding and encoding_rs to decode it to a
//! UTF-8 string for rendering.
//!
//! A UTF-8, UTF-16LE, or UTF-16BE BOM takes precedence over statistical detection. Without a BOM,
//! use chardetng. Version 1.0 has no numeric confidence score, so expose `from_bom` and
//! `had_errors` as separate signals. The UI can adjust its wording and let the user override the
//! encoding.
//!
//! Reads often cover part of a file. A multibyte character cut off at the end of a sample is not an
//! encoding error. Otherwise encodings such as GBK could lose to windows-1252 during detection.
//! Defer the partial character to the next range and have `next_offset` point to its first byte.

use std::borrow::Cow;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{CoderResult, Decoder, Encoding};
use serde::Serialize;

/// The smallest read that holds any character of a supported encoding.
pub const MIN_SPAN_BYTES: usize = 4;

/// Decoded text preview. `text` is UTF-8 and can be rendered directly in text, code, Markdown, and
/// structured views. The encoding fields drive the badge and override control.
#[derive(Debug, Serialize)]
pub struct DecodedText {
    /// UTF-8 text decoded using the detected or BOM-declared encoding.
    pub text: String,
    /// Canonical WHATWG name of the encoding used, for example `UTF-8`, `GBK`, `Big5`, or
    /// `Shift_JIS`.
    pub encoding: String,
    /// The file's BOM declared the encoding. This lets the UI label it as BOM-declared instead of
    /// automatically detected.
    pub from_bom: bool,
    /// True when decoding replaced unmappable bytes with U+FFFD. Misidentified encoding or binary
    /// content can cause this. The UI uses it as a hint that the user may need to override the
    /// encoding.
    pub had_errors: bool,
}

/// One decoded run of a file and where the next one starts: the fields of
/// [`DecodedText`], then the offsets. Not flattened, so that the CLI renames
/// its fields as it renames every struct's.
#[derive(Debug, Serialize)]
pub struct TextPage {
    pub text: String,
    pub encoding: String,
    pub from_bom: bool,
    pub had_errors: bool,
    /// The byte offset in the file the text starts at.
    pub offset: u64,
    /// Where the next run starts, at a character boundary; `None` at the end
    /// of the file.
    pub next_offset: Option<u64>,
}

impl TextPage {
    pub fn new(decoded: DecodedText, offset: u64, next_offset: Option<u64>) -> Self {
        Self {
            text: decoded.text,
            encoding: decoded.encoding,
            from_bom: decoded.from_bom,
            had_errors: decoded.had_errors,
            offset,
            next_offset,
        }
    }
}

/// A [`TextPage`] verdict without its text. The WebView decodes the preview
/// bytes it already holds with `TextDecoder(encoding)`: encoding_rs and
/// `TextDecoder` implement the same WHATWG Encoding Standard, so the same
/// label yields the same text and the decoded text need not cross IPC again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextEncodingGuess {
    pub encoding: String,
    pub from_bom: bool,
    pub had_errors: bool,
    /// More of the file follows the bytes: a character cut at their end stays
    /// out of the text (`TextDecoder` with `stream: true`), as
    /// [`decode_span`] keeps it for the next run.
    pub continues: bool,
}

impl From<&TextPage> for TextEncodingGuess {
    fn from(page: &TextPage) -> Self {
        Self {
            encoding: page.encoding.clone(),
            from_bom: page.from_bom,
            had_errors: page.had_errors,
            continues: page.next_offset.is_some(),
        }
    }
}

/// Where a run of bytes sits in its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// The whole file.
    Whole,
    /// The start of the file, with more following.
    Head,
    /// Bytes after the start, with more following.
    Middle,
    /// The end of the file, after its start.
    Tail,
}

impl Span {
    /// Where a byte order mark can appear.
    fn starts_file(self) -> bool {
        matches!(self, Self::Whole | Self::Head)
    }

    /// Whether a character cut at the end is incomplete rather than continued
    /// by the following bytes.
    fn ends_file(self) -> bool {
        matches!(self, Self::Whole | Self::Tail)
    }
}

/// An encoding to decode with, and whether a byte order mark declared it.
#[derive(Clone, Copy, Debug)]
pub struct Guess {
    pub encoding: &'static Encoding,
    pub from_bom: bool,
}

/// The encoding a WHATWG label names (`gbk`, `gb18030`, `big5`, `shift_jis`,
/// `utf-16le`, …).
pub fn encoding_for_label(label: &str) -> Option<&'static Encoding> {
    Encoding::for_label(label.trim().as_bytes())
}

/// The encoding of a file whose first bytes are `sample`, a [`Span::Whole`]
/// or [`Span::Head`]: a byte order mark, else chardetng's guess.
pub fn detect(sample: &[u8], span: Span) -> Guess {
    if let Some((encoding, _)) = Encoding::for_bom(sample) {
        return Guess {
            encoding,
            from_bom: true,
        };
    }
    // Allow UTF-8 and ISO-2022-JP. This forensic viewer displays text without executing scripts, so
    // it can support a wider detection set than a browser. Tell the detector it reached the end of
    // input only when the sample reaches the file's actual end.
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
    detector.feed(sample, span.ends_file());
    Guess {
        encoding: detector.guess(None, Utf8Detection::Allow),
        from_bom: false,
    }
}

/// Decode `input` into `text`; whether any byte was malformed.
fn feed(decoder: &mut Decoder, mut input: &[u8], text: &mut String, last: bool) -> bool {
    let mut had_errors = false;
    loop {
        text.reserve(
            decoder
                .max_utf8_buffer_length(input.len())
                .unwrap_or(input.len().saturating_mul(3))
                .max(4),
        );
        let (result, read, errors) = decoder.decode_to_string(input, text, last);
        had_errors |= errors;
        input = &input[read..];
        match result {
            CoderResult::InputEmpty => return had_errors,
            CoderResult::OutputFull => {}
        }
    }
}

/// Decode `bytes`, which sit at `span` in their file, as `guess` says, with
/// the number of bytes the text covers. A byte order mark is removed only at
/// the start of the file. When more of the file follows, a character cut at
/// the end stays out of the text, and the covered bytes end where it begins.
pub fn decode_span(bytes: &[u8], span: Span, guess: Guess) -> (DecodedText, usize) {
    let mut decoder = if span.starts_file() {
        guess.encoding.new_decoder_with_bom_removal()
    } else {
        guess.encoding.new_decoder_without_bom_handling()
    };
    let mut text = String::new();
    let decoded = |text, had_errors| DecodedText {
        text,
        encoding: guess.encoding.name().to_owned(),
        from_bom: guess.from_bom,
        had_errors,
    };
    if span.ends_file() {
        let had_errors = feed(&mut decoder, bytes, &mut text, true);
        return (decoded(text, had_errors), bytes.len());
    }
    // No character is longer than four bytes: feed the last ones one at a
    // time and cover the bytes up to the last one that completed a character.
    let split = bytes.len().saturating_sub(MIN_SPAN_BYTES);
    let mut had_errors = feed(&mut decoder, &bytes[..split], &mut text, false);
    let mut covered = split;
    for (index, byte) in bytes.iter().enumerate().skip(split) {
        let before = text.len();
        had_errors |= feed(&mut decoder, std::slice::from_ref(byte), &mut text, false);
        if text.len() > before {
            covered = index + 1;
        }
    }
    if covered == 0 && !bytes.is_empty() {
        // Nothing complete at all: decode the bytes as they are, rather than
        // offer the same offset again.
        let span = if span.starts_file() {
            Span::Whole
        } else {
            Span::Tail
        };
        return decode_span(bytes, span, guess);
    }
    (decoded(text, had_errors), covered)
}

/// Detect the encoding of a complete file and decode `bytes` to UTF-8. Treat an empty input as
/// empty UTF-8.
pub fn decode(bytes: &[u8]) -> DecodedText {
    decode_span(bytes, Span::Whole, detect(bytes, Span::Whole)).0
}

/// Decode the name of a file. A byte that is no character becomes the replacement character and
/// its value, so different names stay different.
pub fn decode_name(mut name: &[u8], encoding: &'static Encoding) -> String {
    if let Some(text) = decode_exactly(name, encoding) {
        return text.into_owned();
    }
    let mut text = String::new();
    while let Some(byte) = name.first() {
        let (character, length) = (1..=MIN_SPAN_BYTES)
            .find_map(|length| Some((decode_exactly(name.get(..length)?, encoding)?, length)))
            .unwrap_or_else(|| (format!("\u{fffd}{byte:02X}").into(), 1));
        text.push_str(&character);
        name = &name[length..];
    }
    text
}

/// The text that `bytes` encode. Some characters have a second code, which does not count.
fn decode_exactly<'a>(bytes: &'a [u8], encoding: &'static Encoding) -> Option<Cow<'a, str>> {
    let text = encoding.decode_without_bom_handling_and_without_replacement(bytes)?;
    (*encoding.encode(&text).0 == *bytes).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_ascii_is_utf8_clean() {
        let r = decode(b"hello, world\n");
        assert_eq!(r.text, "hello, world\n");
        assert_eq!(r.encoding, "UTF-8");
        assert!(!r.from_bom);
        assert!(!r.had_errors);
        assert_eq!(decode(b"").encoding, "UTF-8");
    }

    #[test]
    fn utf8_bom_is_detected_and_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("中文".as_bytes());
        let r = decode(&bytes);
        assert_eq!(r.text, "中文");
        assert_eq!(r.encoding, "UTF-8");
        assert!(r.from_bom);
        assert!(!r.had_errors);
    }

    #[test]
    fn gbk_chinese_decodes_without_mojibake() {
        // Four GBK-encoded characters for “Hello, world,” two bytes each, without a BOM.
        let gbk = [0xC4, 0xE3, 0xBA, 0xC3, 0xCA, 0xC0, 0xBD, 0xE7];
        let r = decode(&gbk);
        assert_eq!(r.text, "你好世界");
        assert!(!r.from_bom);
        // GBK/GB18030 family.
        assert!(
            r.encoding.eq_ignore_ascii_case("gbk") || r.encoding.eq_ignore_ascii_case("gb18030"),
            "unexpected encoding: {}",
            r.encoding
        );
    }

    #[test]
    fn utf16le_bom_decodes() {
        // "AB" in UTF-16LE with BOM.
        let bytes = [0xFF, 0xFE, b'A', 0x00, b'B', 0x00];
        let r = decode(&bytes);
        assert_eq!(r.text, "AB");
        assert!(r.from_bom);
        assert_eq!(r.encoding, "UTF-16LE");
    }

    /// A GBK log whose sample ends inside a character: as a whole file the
    /// cut character rules GBK out, as the head of a longer file it must not.
    #[test]
    fn a_character_cut_at_the_end_of_a_head_is_left_for_the_next_read() {
        let line = "2024-06-01 12:00:00 INFO 用户登录成功，来源地址 10.0.0.8\n";
        let text = line.repeat(40);
        let (gbk, _, _) = encoding_rs::GBK.encode(&text);
        let cut = gbk
            .iter()
            .rposition(|byte| *byte >= 0x81)
            .expect("multi-byte text");
        let head = &gbk[..cut];
        assert_ne!(detect(head, Span::Whole).encoding, encoding_rs::GBK);
        let guess = detect(head, Span::Head);
        assert_eq!(guess.encoding, encoding_rs::GBK);
        let (decoded, covered) = decode_span(head, Span::Head, guess);
        assert!(!decoded.had_errors, "{}", decoded.text);
        assert_eq!(covered, cut - 1);
        assert_eq!(
            encoding_rs::GBK.encode(&decoded.text).0.as_ref(),
            &gbk[..covered]
        );
        // The rest decodes from the boundary on, and the parts make the whole.
        let (rest, rest_covered) = decode_span(&gbk[covered..], Span::Tail, guess);
        assert_eq!(rest_covered, gbk.len() - covered);
        assert_eq!(format!("{}{}", decoded.text, rest.text), text);
    }

    #[test]
    fn spans_page_through_every_encoding_at_character_boundaries() {
        let text = "日志：résumé 🙂 测试 ok\r\n".repeat(30);
        for encoding in [
            encoding_rs::UTF_8,
            encoding_rs::GB18030,
            encoding_rs::BIG5,
            encoding_rs::SHIFT_JIS,
            encoding_rs::UTF_16LE,
            encoding_rs::UTF_16BE,
        ] {
            let bytes: Vec<u8> = if encoding == encoding_rs::UTF_16LE {
                text.encode_utf16().flat_map(u16::to_le_bytes).collect()
            } else if encoding == encoding_rs::UTF_16BE {
                text.encode_utf16().flat_map(u16::to_be_bytes).collect()
            } else {
                encoding.encode(&text).0.into_owned()
            };
            let reference = encoding.decode_without_bom_handling(&bytes).0;
            let guess = Guess {
                encoding,
                from_bom: false,
            };
            for page in [MIN_SPAN_BYTES, 5, 7, 64, 1000] {
                let mut offset = 0;
                let mut joined = String::new();
                while offset < bytes.len() {
                    let end = (offset + page).min(bytes.len());
                    let span = match (offset == 0, end == bytes.len()) {
                        (true, true) => Span::Whole,
                        (true, false) => Span::Head,
                        (false, false) => Span::Middle,
                        (false, true) => Span::Tail,
                    };
                    let (decoded, covered) = decode_span(&bytes[offset..end], span, guess);
                    assert!(covered > 0, "{} page {page} stalled", encoding.name());
                    joined.push_str(&decoded.text);
                    offset += covered;
                }
                assert_eq!(joined, reference, "{} page {page}", encoding.name());
            }
        }
    }

    #[test]
    fn labels_name_encodings_and_a_forced_bom_is_removed_only_at_the_start() {
        assert_eq!(encoding_for_label(" GBK "), Some(encoding_rs::GBK));
        assert_eq!(encoding_for_label("utf-16le"), Some(encoding_rs::UTF_16LE));
        assert_eq!(encoding_for_label("no-such-encoding"), None);
        let guess = Guess {
            encoding: encoding_rs::UTF_8,
            from_bom: false,
        };
        let bytes = [0xEF, 0xBB, 0xBF, b'a'];
        assert_eq!(decode_span(&bytes, Span::Whole, guess).0.text, "a");
        assert_eq!(decode_span(&bytes, Span::Tail, guess).0.text, "\u{feff}a");
    }
}
