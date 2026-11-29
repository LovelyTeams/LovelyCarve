//! `plist@1`: an XML or binary property list parsed by the same crate the
//! native plist view and system identification use, as one value tree.

use lovelycarve_plugin::{
    services::wire::{PlistDocument, PlistRead},
    Value,
};

use super::super::RunContext;
use super::{rpc, source_of};
use crate::core::extensions::plugin::Result;

/// Largest property list read.
const MAX_PLIST_BYTES: u64 = 64 * 1024 * 1024;

impl RunContext {
    pub(super) fn plist_read(&self, request: PlistRead) -> Result<Option<PlistDocument>> {
        let Some(file) = self.service_file(&request.file)? else {
            return Ok(None);
        };
        let bytes = self.read_whole(&file, MAX_PLIST_BYTES)?;
        let parsed = plist::Value::from_reader(std::io::Cursor::new(&bytes))
            .map_err(|error| rpc("CORRUPT", format!("{}: {error}", file.info.name)))?;
        Ok(Some(PlistDocument {
            value: value_of(parsed),
            format: if bytes.starts_with(b"bplist") {
                "binary"
            } else {
                "xml"
            }
            .to_owned(),
            source: source_of(&file),
        }))
    }
}

/// Dictionaries become maps, dates RFC 3339 text, data binaries and UIDs
/// integers.
fn value_of(value: plist::Value) -> Value {
    match value {
        plist::Value::Array(items) => Value::Array(items.into_iter().map(value_of).collect()),
        plist::Value::Dictionary(entries) => Value::Map(
            entries
                .into_iter()
                .map(|(key, item)| (Value::from(key), value_of(item)))
                .collect(),
        ),
        plist::Value::Boolean(flag) => Value::Boolean(flag),
        plist::Value::Data(bytes) => Value::Binary(bytes),
        plist::Value::Date(date) => Value::from(date.to_xml_format()),
        plist::Value::Real(number) => Value::F64(number),
        plist::Value::Integer(number) => number
            .as_signed()
            .map(Value::from)
            .or_else(|| number.as_unsigned().map(Value::from))
            .unwrap_or(Value::Nil),
        plist::Value::String(text) => Value::from(text),
        plist::Value::Uid(uid) => Value::from(uid.get()),
        _ => Value::Nil,
    }
}
