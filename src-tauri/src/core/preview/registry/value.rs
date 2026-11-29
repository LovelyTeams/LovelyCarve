//! Registry values as text: the one-line form of the value list, the full
//! detail of one value and the texts the search looks through.

use std::fmt::Write as _;

use notatin::cell_key_value::{CellKeyValue, CellKeyValueDataTypes};
use notatin::cell_value::CellValue;
use serde::Serialize;

use crate::core::preview::filetime;

/// Bytes of binary data a list row shows.
const ROW_BYTES: usize = 64;
/// Characters of text a list row shows.
const ROW_CHARS: usize = 512;
/// Bytes of raw data one value's detail carries.
pub(super) const DETAIL_BYTES: usize = 1024 * 1024;
/// Bit of the data size field that marks data stored in the value cell.
const DATA_IS_RESIDENT: u32 = 0x8000_0000;

/// One value of a key, as the value list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryValueRow {
    /// Position in the key's list, for the value's detail.
    pub index: u32,
    /// Empty for the key's default value.
    pub name: String,
    pub type_name: String,
    pub size: u32,
    pub data: String,
    pub deleted: bool,
}

/// One value in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryValueDetail {
    pub name: String,
    pub type_name: String,
    pub type_code: u32,
    pub size: u32,
    pub deleted: bool,
    /// Text for string, number and time types.
    pub text: Option<String>,
    /// The strings of a `REG_MULTI_SZ`.
    pub strings: Option<Vec<String>>,
    /// The raw data, hexadecimal.
    pub hex: String,
    /// `hex` stops at [`DETAIL_BYTES`].
    pub truncated: bool,
}

/// The type's name as Windows writes it; notatin's own differ for binary data
/// and unknown types.
pub(super) fn type_name(value: &CellKeyValue) -> String {
    match value.data_type {
        CellKeyValueDataTypes::REG_BIN => "REG_BINARY".to_owned(),
        CellKeyValueDataTypes::REG_UNKNOWN => format!("0x{:x}", value.detail.data_type_raw()),
        known => format!("{known:?}"),
    }
}

pub(super) fn data_size(value: &CellKeyValue) -> u32 {
    value.detail.data_size_raw() & !DATA_IS_RESIDENT
}

fn hex_spaced(bytes: &[u8], limit: usize) -> String {
    let mut text = String::with_capacity(bytes.len().min(limit) * 3);
    for (index, byte) in bytes.iter().take(limit).enumerate() {
        if index > 0 {
            text.push(' ');
        }
        // Writing to a String cannot fail.
        if write!(text, "{byte:02x}").is_err() {
            break;
        }
    }
    if bytes.len() > limit {
        text.push_str(" …");
    }
    text
}

fn hex_compact(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        if write!(text, "{byte:02x}").is_err() {
            break;
        }
    }
    text
}

/// The value's data as text, if it is text, a number or a time.
fn text_of(value: &CellKeyValue, content: &CellValue) -> Option<String> {
    match content {
        CellValue::String(text) => Some(text.clone()),
        CellValue::MultiString(strings) => Some(strings.join(" | ")),
        CellValue::U32(number) => Some(format!("0x{number:08x} ({number})")),
        CellValue::U64(number) => {
            if value.data_type == CellKeyValueDataTypes::REG_FILETIME {
                filetime::iso_u64(*number).or_else(|| Some(format!("0x{number:016x}")))
            } else {
                Some(format!("0x{number:016x} ({number})"))
            }
        }
        CellValue::I32(number) => Some(number.to_string()),
        CellValue::I64(number) => Some(number.to_string()),
        CellValue::Binary(_) | CellValue::None | CellValue::Error => None,
    }
}

fn shorten(text: &str, limit: usize) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    if single_line.chars().count() > limit {
        let mut short: String = single_line.chars().take(limit).collect();
        short.push('…');
        short
    } else {
        single_line
    }
}

/// A value's data as the hive stores it, for the registry service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedData {
    None,
    Text(String),
    Strings(Vec<String>),
    Signed(i64),
    Unsigned(u64),
    Binary(Vec<u8>),
}

/// One value with typed data (the registry service's view of a value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedValue {
    /// Empty for the key's default value.
    pub name: String,
    pub type_name: String,
    pub deleted: bool,
    pub data: TypedData,
}

pub(super) fn typed(value: &CellKeyValue) -> TypedValue {
    let (content, _) = value.get_content();
    let data = match content {
        CellValue::String(text) => TypedData::Text(text),
        CellValue::MultiString(strings) => TypedData::Strings(strings),
        CellValue::U32(number) => TypedData::Unsigned(u64::from(number)),
        CellValue::U64(number) => TypedData::Unsigned(number),
        CellValue::I32(number) => TypedData::Signed(i64::from(number)),
        CellValue::I64(number) => TypedData::Signed(number),
        CellValue::Binary(bytes) => TypedData::Binary(bytes),
        CellValue::None | CellValue::Error => TypedData::None,
    };
    TypedValue {
        name: value.detail.value_name(),
        type_name: type_name(value),
        deleted: value.cell_state.is_deleted_primary_file(),
        data,
    }
}

pub(super) fn row(index: u32, value: &CellKeyValue) -> RegistryValueRow {
    let (content, _) = value.get_content();
    let data = match text_of(value, &content) {
        Some(text) => shorten(&text, ROW_CHARS),
        None => {
            if let CellValue::Binary(bytes) = &content {
                hex_spaced(bytes, ROW_BYTES)
            } else {
                String::new()
            }
        }
    };
    RegistryValueRow {
        index,
        name: value.detail.value_name(),
        type_name: type_name(value),
        size: data_size(value),
        data,
        deleted: value.cell_state.is_deleted(),
    }
}

pub(super) fn detail(value: &CellKeyValue) -> RegistryValueDetail {
    let (content, _) = value.get_content();
    let raw = value.detail.value_bytes().unwrap_or_default();
    let truncated = raw.len() > DETAIL_BYTES;
    let strings = match &content {
        CellValue::MultiString(strings) => Some(strings.clone()),
        CellValue::String(_)
        | CellValue::Binary(_)
        | CellValue::U32(_)
        | CellValue::I32(_)
        | CellValue::U64(_)
        | CellValue::I64(_)
        | CellValue::None
        | CellValue::Error => None,
    };
    RegistryValueDetail {
        name: value.detail.value_name(),
        type_name: type_name(value),
        type_code: value.detail.data_type_raw(),
        size: data_size(value),
        deleted: value.cell_state.is_deleted(),
        text: text_of(value, &content).filter(|_| strings.is_none()),
        strings,
        hex: hex_compact(&raw[..raw.len().min(DETAIL_BYTES)]),
        truncated,
    }
}

/// Printable runs of at least four characters, UTF-16LE and single-byte, so a
/// search finds paths and names inside binary data.
fn binary_texts(bytes: &[u8]) -> String {
    fn flush(run: &mut String, out: &mut String) {
        const MIN_RUN: usize = 4;
        if run.chars().count() >= MIN_RUN {
            out.push_str(run);
            out.push('\n');
        }
        run.clear();
    }
    let mut out = String::new();
    let mut run = String::new();
    for pair in bytes.as_chunks::<2>().0 {
        match char::from_u32(u32::from(u16::from_le_bytes(*pair))) {
            Some(character) if !character.is_control() => run.push(character),
            Some(_) | None => flush(&mut run, &mut out),
        }
    }
    flush(&mut run, &mut out);
    for byte in bytes {
        if byte.is_ascii_graphic() || *byte == b' ' {
            run.push(char::from(*byte));
        } else {
            flush(&mut run, &mut out);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// What the search matches in a value's data: its text form, or for binary
/// data its hexadecimal and the text inside it.
pub(super) fn search_text(value: &CellKeyValue) -> String {
    let (content, _) = value.get_content();
    if let CellValue::MultiString(strings) = &content {
        return strings.join("\n");
    }
    if let Some(text) = text_of(value, &content) {
        return text;
    }
    if let CellValue::Binary(bytes) = &content {
        let mut text = hex_compact(bytes);
        text.push('\n');
        text.push_str(&binary_texts(bytes));
        return text;
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_texts_find_utf16_and_ascii_runs() {
        let mut bytes: Vec<u8> = "C:\\Tools\\nc.exe"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        bytes.extend_from_slice(&[0, 0, 0x01, 0x02]);
        bytes.extend_from_slice(b"MRUListEx\x00\x01");
        let texts = binary_texts(&bytes);
        assert!(texts.contains("C:\\Tools\\nc.exe\n"), "{texts}");
        assert!(texts.contains("MRUListEx\n"), "{texts}");
    }

    #[test]
    fn hex_rows_are_capped() {
        assert_eq!(hex_spaced(&[0xde, 0xad, 0xbe, 0xef], 2), "de ad …");
        assert_eq!(hex_compact(&[0x00, 0xff]), "00ff");
        assert_eq!(shorten("a\r\nb", 10), "a  b");
        assert_eq!(shorten("abcdef", 3), "abc…");
    }
}
