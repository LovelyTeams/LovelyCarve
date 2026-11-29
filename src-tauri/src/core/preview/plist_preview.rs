//! Apple property lists in the native view: binary (`bplist00`) and XML, read
//! with the plist crate into a tree of typed values. Data that is itself a
//! binary plist is read too, and an NSKeyedArchiver archive is also shown as
//! the object graph its `$top` names, with each object's class.

use std::io::Cursor;
use std::time::SystemTime;

use anyhow::{Context, Result};
use plist::{Dictionary, Value};
use serde::Serialize;

use crate::core::common::error::Failure;

/// Nodes one report holds; larger lists are cut with `truncated`.
const MAX_NODES: usize = 200_000;
const MAX_DEPTH: usize = 128;
/// Binary plists nested in data, read at most this deep.
const MAX_NESTED: usize = 4;
/// Bytes of data a node shows.
const DATA_PREVIEW: usize = 64;
/// Seconds between 1970-01-01 and 2001-01-01, the epoch of `NSDate`.
const APPLE_EPOCH_SECONDS: f64 = 978_307_200.0;
const BINARY_MAGIC: &[u8] = b"bplist00";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlistKind {
    Dictionary,
    Array,
    String,
    Integer,
    Real,
    Boolean,
    Date,
    Data,
    Uid,
    /// An archived object; `value` is its class.
    Object,
    /// `$null` in an archive.
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlistNode {
    /// Dictionary key or array index; empty for the root.
    pub key: String,
    pub kind: PlistKind,
    /// A leaf's value as text, or an archived object's class.
    pub value: String,
    /// Bytes of data, or entries of a container.
    pub size: u64,
    pub children: Vec<PlistNode>,
}

/// How the property list is written. Named `encoding` in the report, because
/// CLI `inspect` already labels its results with a `format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlistEncoding {
    Binary,
    Xml,
    /// The old OpenStep text form: `{ key = value; }`.
    Ascii,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlistReport {
    pub encoding: PlistEncoding,
    pub file_size: u64,
    pub root: PlistNode,
    /// The NSKeyedArchiver object graph, when the plist is such an archive.
    pub archive: Option<PlistNode>,
    pub nodes: u64,
    /// The tree stopped at its node or depth limit.
    pub truncated: bool,
}

fn hex_preview(bytes: &[u8]) -> String {
    let mut text: Vec<String> = bytes
        .iter()
        .take(DATA_PREVIEW)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if bytes.len() > DATA_PREVIEW {
        text.push("…".to_owned());
    }
    text.join(" ")
}

fn date_text(time: SystemTime) -> String {
    match jiff::Timestamp::try_from(time) {
        Ok(timestamp) => timestamp.to_string(),
        Err(_) => String::new(),
    }
}

fn apple_seconds_text(seconds: f64) -> String {
    let unix = seconds + APPLE_EPOCH_SECONDS;
    if !unix.is_finite() {
        return seconds.to_string();
    }
    let whole = unix.floor();
    let nanos = ((unix - whole) * 1e9).round() as i32;
    match jiff::Timestamp::new(whole as i64, nanos.clamp(0, 999_999_999)) {
        Ok(timestamp) => timestamp.to_string(),
        Err(_) => seconds.to_string(),
    }
}

fn leaf(key: String, kind: PlistKind, value: String, size: u64) -> PlistNode {
    PlistNode {
        key,
        kind,
        value,
        size,
        children: Vec::new(),
    }
}

/// Builds nodes within the report's limits.
struct Builder {
    nodes: usize,
    truncated: bool,
}

impl Builder {
    fn admit(&mut self, depth: usize) -> bool {
        if self.nodes >= MAX_NODES || depth >= MAX_DEPTH {
            self.truncated = true;
            return false;
        }
        self.nodes += 1;
        true
    }

    fn data(&mut self, key: String, bytes: &[u8], depth: usize, nested: usize) -> PlistNode {
        let mut node = leaf(key, PlistKind::Data, hex_preview(bytes), bytes.len() as u64);
        if bytes.starts_with(BINARY_MAGIC) && nested < MAX_NESTED {
            if let Ok(value) = Value::from_reader(Cursor::new(bytes)) {
                if self.admit(depth + 1) {
                    node.children.push(self.value(
                        "bplist00".to_owned(),
                        &value,
                        depth + 1,
                        nested + 1,
                    ));
                }
            }
        }
        node
    }

    fn container(
        &mut self,
        key: String,
        kind: PlistKind,
        value: String,
        entries: Vec<(String, &Value)>,
        depth: usize,
        nested: usize,
    ) -> PlistNode {
        let mut node = leaf(key, kind, value, entries.len() as u64);
        for (key, child) in entries {
            if !self.admit(depth + 1) {
                break;
            }
            node.children
                .push(self.value(key, child, depth + 1, nested));
        }
        node
    }

    fn value(&mut self, key: String, value: &Value, depth: usize, nested: usize) -> PlistNode {
        match value {
            Value::Dictionary(dictionary) => self.container(
                key,
                PlistKind::Dictionary,
                String::new(),
                dictionary
                    .iter()
                    .map(|(key, value)| (key.clone(), value))
                    .collect(),
                depth,
                nested,
            ),
            Value::Array(items) => self.container(
                key,
                PlistKind::Array,
                String::new(),
                items
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (index.to_string(), value))
                    .collect(),
                depth,
                nested,
            ),
            Value::String(text) => leaf(
                key,
                PlistKind::String,
                text.clone(),
                text.chars().count() as u64,
            ),
            Value::Integer(integer) => leaf(
                key,
                PlistKind::Integer,
                integer
                    .as_signed()
                    .map(|number| number.to_string())
                    .or_else(|| integer.as_unsigned().map(|number| number.to_string()))
                    .unwrap_or_default(),
                0,
            ),
            Value::Real(real) => leaf(key, PlistKind::Real, real.to_string(), 0),
            Value::Boolean(boolean) => leaf(key, PlistKind::Boolean, boolean.to_string(), 0),
            Value::Date(date) => leaf(key, PlistKind::Date, date_text(SystemTime::from(*date)), 0),
            Value::Data(bytes) => self.data(key, bytes, depth, nested),
            Value::Uid(uid) => leaf(key, PlistKind::Uid, uid.get().to_string(), 0),
            other => leaf(key, PlistKind::String, format!("{other:?}"), 0),
        }
    }
}

/// Resolves an NSKeyedArchiver object graph from its `$objects` table.
struct Archive<'a> {
    objects: &'a [Value],
    visiting: Vec<u64>,
}

fn class_name<'a>(objects: &'a [Value], object: &Dictionary) -> Option<&'a str> {
    let class = object.get("$class")?.as_uid()?.get();
    objects
        .get(usize::try_from(class).ok()?)?
        .as_dictionary()?
        .get("$classname")?
        .as_string()
}

impl Archive<'_> {
    fn resolve(
        &mut self,
        builder: &mut Builder,
        key: String,
        value: &Value,
        depth: usize,
    ) -> PlistNode {
        let Value::Uid(uid) = value else {
            return self.object(builder, key, value, depth);
        };
        let index = uid.get();
        let object = usize::try_from(index)
            .ok()
            .and_then(|index| self.objects.get(index));
        match object {
            Some(Value::String(text)) if text == "$null" => {
                leaf(key, PlistKind::Null, String::new(), 0)
            }
            Some(_) if self.visiting.contains(&index) => {
                leaf(key, PlistKind::Uid, index.to_string(), 0)
            }
            Some(object) => {
                self.visiting.push(index);
                let node = self.object(builder, key, object, depth);
                self.visiting.pop();
                node
            }
            None => leaf(key, PlistKind::Uid, index.to_string(), 0),
        }
    }

    fn children(
        &mut self,
        builder: &mut Builder,
        node: &mut PlistNode,
        entries: Vec<(String, &Value)>,
        depth: usize,
    ) {
        node.size = entries.len() as u64;
        for (key, child) in entries {
            if !builder.admit(depth + 1) {
                break;
            }
            let child = self.resolve(builder, key, child, depth + 1);
            node.children.push(child);
        }
    }

    fn key_text(&self, value: &Value, index: usize) -> String {
        let object = match value {
            Value::Uid(uid) => usize::try_from(uid.get())
                .ok()
                .and_then(|index| self.objects.get(index)),
            other => Some(other),
        };
        match object {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Integer(integer)) => integer
                .as_signed()
                .map_or_else(|| index.to_string(), |number| number.to_string()),
            Some(_) | None => index.to_string(),
        }
    }

    fn object(
        &mut self,
        builder: &mut Builder,
        key: String,
        value: &Value,
        depth: usize,
    ) -> PlistNode {
        let Some(dictionary) = value.as_dictionary() else {
            if let Value::Array(items) = value {
                let mut node = leaf(key, PlistKind::Array, String::new(), 0);
                let entries = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (index.to_string(), item))
                    .collect();
                self.children(builder, &mut node, entries, depth);
                return node;
            }
            return builder.value(key, value, depth, 0);
        };
        let Some(class) = class_name(self.objects, dictionary) else {
            let mut node = leaf(key, PlistKind::Dictionary, String::new(), 0);
            let entries = dictionary
                .iter()
                .map(|(key, value)| (key.clone(), value))
                .collect();
            self.children(builder, &mut node, entries, depth);
            return node;
        };
        let field = |name: &str| dictionary.get(name);
        let list = |name: &str| {
            field(name)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        match class {
            "NSDictionary" | "NSMutableDictionary" => {
                let keys = list("NS.keys");
                let values = list("NS.objects");
                let entries: Vec<(String, &Value)> = keys
                    .iter()
                    .zip(values)
                    .enumerate()
                    .map(|(index, (key, value))| (self.key_text(key, index), value))
                    .collect();
                let mut node = leaf(key, PlistKind::Dictionary, class.to_owned(), 0);
                self.children(builder, &mut node, entries, depth);
                node
            }
            "NSArray"
            | "NSMutableArray"
            | "NSSet"
            | "NSMutableSet"
            | "NSOrderedSet"
            | "NSMutableOrderedSet" => {
                let entries = list("NS.objects")
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (index.to_string(), item))
                    .collect();
                let mut node = leaf(key, PlistKind::Array, class.to_owned(), 0);
                self.children(builder, &mut node, entries, depth);
                node
            }
            "NSString" | "NSMutableString" => match field("NS.string") {
                Some(value) => self.resolve(builder, key, value, depth),
                None => leaf(key, PlistKind::String, String::new(), 0),
            },
            "NSData" | "NSMutableData" => match field("NS.data").or_else(|| field("NS.bytes")) {
                Some(Value::Data(bytes)) => builder.data(key, bytes, depth, 0),
                Some(value) => self.resolve(builder, key, value, depth),
                None => leaf(key, PlistKind::Data, String::new(), 0),
            },
            "NSDate" => match field("NS.time").and_then(Value::as_real) {
                Some(seconds) => leaf(key, PlistKind::Date, apple_seconds_text(seconds), 0),
                None => leaf(key, PlistKind::Date, String::new(), 0),
            },
            "NSUUID" => match field("NS.uuidbytes").and_then(Value::as_data) {
                Some(bytes) if bytes.len() == 16 => {
                    let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
                    let text = format!(
                        "{}-{}-{}-{}-{}",
                        &hex[..8],
                        &hex[8..12],
                        &hex[12..16],
                        &hex[16..20],
                        &hex[20..]
                    );
                    leaf(key, PlistKind::String, text, 16)
                }
                Some(bytes) => builder.data(key, bytes, depth, 0),
                None => leaf(key, PlistKind::Data, String::new(), 0),
            },
            other => {
                let entries = dictionary
                    .iter()
                    .filter(|(name, _)| name.as_str() != "$class")
                    .map(|(name, value)| (name.clone(), value))
                    .collect();
                let mut node = leaf(key, PlistKind::Object, other.to_owned(), 0);
                self.children(builder, &mut node, entries, depth);
                node
            }
        }
    }
}

/// The object graph of an NSKeyedArchiver archive, from `$top`.
fn archive(root: &Value, builder: &mut Builder) -> Option<PlistNode> {
    let dictionary = root.as_dictionary()?;
    if dictionary.get("$archiver")?.as_string()? != "NSKeyedArchiver" {
        return None;
    }
    let objects = dictionary.get("$objects")?.as_array()?;
    let top = dictionary.get("$top")?.as_dictionary()?;
    let mut graph = Archive {
        objects,
        visiting: Vec::new(),
    };
    let mut node = leaf("$top".to_owned(), PlistKind::Dictionary, String::new(), 0);
    let entries = top
        .iter()
        .map(|(key, value)| (key.clone(), value))
        .collect();
    graph.children(builder, &mut node, entries, 0);
    Some(node)
}

/// Reads a whole property list: binary when it starts with `bplist00`,
/// otherwise XML, or the OpenStep text form when the XML reader refuses it.
pub fn parse(bytes: &[u8]) -> Result<PlistReport> {
    let (encoding, value) = if bytes.starts_with(BINARY_MAGIC) {
        let value = Value::from_reader(Cursor::new(bytes))
            .context(Failure::corrupt("二进制属性列表无效"))?;
        (PlistEncoding::Binary, value)
    } else {
        match Value::from_reader_xml(Cursor::new(bytes)) {
            Ok(value) => (PlistEncoding::Xml, value),
            Err(xml_error) => match Value::from_reader_ascii(Cursor::new(bytes)) {
                Ok(value) => (PlistEncoding::Ascii, value),
                Err(_) => anyhow::bail!(Failure::unsupported(format!("不是属性列表：{xml_error}"))),
            },
        }
    };
    let mut builder = Builder {
        nodes: 1,
        truncated: false,
    };
    let root = builder.value(String::new(), &value, 0, 0);
    let archive = archive(&value, &mut builder);
    Ok(PlistReport {
        encoding,
        file_size: bytes.len() as u64,
        root,
        archive,
        nodes: builder.nodes as u64,
        truncated: builder.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyed_archive() -> Vec<u8> {
        // {"$archiver": "NSKeyedArchiver", "$top": {"root": UID(1)},
        //  "$objects": ["$null", {NS.keys: [UID 2], NS.objects: [UID 3], $class: UID 4}, "name", "Alice",
        //               {"$classname": "NSMutableDictionary", "$classes": [...]}]}
        let mut class = Dictionary::new();
        class.insert(
            "$classname".into(),
            Value::String("NSMutableDictionary".into()),
        );
        class.insert(
            "$classes".into(),
            Value::Array(vec![
                Value::String("NSMutableDictionary".into()),
                Value::String("NSObject".into()),
            ]),
        );
        let mut object = Dictionary::new();
        object.insert(
            "NS.keys".into(),
            Value::Array(vec![Value::Uid(plist::Uid::new(2))]),
        );
        object.insert(
            "NS.objects".into(),
            Value::Array(vec![Value::Uid(plist::Uid::new(3))]),
        );
        object.insert("$class".into(), Value::Uid(plist::Uid::new(4)));
        let objects = vec![
            Value::String("$null".into()),
            Value::Dictionary(object),
            Value::String("name".into()),
            Value::String("Alice".into()),
            Value::Dictionary(class),
        ];
        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(plist::Uid::new(1)));
        let mut root = Dictionary::new();
        root.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        root.insert("$version".into(), Value::Integer(100_000.into()));
        root.insert("$top".into(), Value::Dictionary(top));
        root.insert("$objects".into(), Value::Array(objects));
        let mut bytes = Vec::new();
        Value::Dictionary(root)
            .to_writer_binary(&mut bytes)
            .expect("archive serialises");
        bytes
    }

    #[test]
    fn xml_plists_keep_types_and_order() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Name</key><string>Ünïcode</string>
<key>Count</key><integer>-3</integer>
<key>When</key><date>2024-04-28T08:30:12Z</date>
<key>Blob</key><data>3q2+7w==</data>
<key>List</key><array><true/><real>1.5</real></array>
</dict></plist>"#;
        let report = parse(xml.as_bytes()).expect("XML plist parses");
        assert_eq!(report.encoding, PlistEncoding::Xml);
        let rows: Vec<(String, PlistKind, String)> = report
            .root
            .children
            .iter()
            .map(|node| (node.key.clone(), node.kind, node.value.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("Name".into(), PlistKind::String, "Ünïcode".into()),
                ("Count".into(), PlistKind::Integer, "-3".into()),
                (
                    "When".into(),
                    PlistKind::Date,
                    "2024-04-28T08:30:12Z".into()
                ),
                ("Blob".into(), PlistKind::Data, "de ad be ef".into()),
                ("List".into(), PlistKind::Array, String::new()),
            ]
        );
        assert_eq!(report.root.children[4].children[1].value, "1.5");
        assert_eq!(report.archive, None);
    }

    #[test]
    fn keyed_archives_resolve_their_objects() {
        let report = parse(&keyed_archive()).expect("archive parses");
        assert_eq!(report.encoding, PlistEncoding::Binary);
        let archive = report.archive.expect("archive graph");
        let root = &archive.children[0];
        assert_eq!(
            (root.key.as_str(), root.kind, root.value.as_str()),
            ("root", PlistKind::Dictionary, "NSMutableDictionary")
        );
        assert_eq!(
            (
                root.children[0].key.as_str(),
                root.children[0].value.as_str()
            ),
            ("name", "Alice")
        );
    }

    #[test]
    fn nested_binary_plists_are_read_and_damage_is_an_error() {
        let mut outer = Dictionary::new();
        outer.insert("Archive".into(), Value::Data(keyed_archive()));
        let mut bytes = Vec::new();
        Value::Dictionary(outer)
            .to_writer_binary(&mut bytes)
            .expect("outer plist serialises");
        let report = parse(&bytes).expect("outer plist parses");
        let data = &report.root.children[0];
        assert_eq!(data.kind, PlistKind::Data);
        assert_eq!(data.children[0].key, "bplist00");
        assert_eq!(data.children[0].kind, PlistKind::Dictionary);

        let mut damaged = bytes.clone();
        let len = damaged.len();
        damaged[len - 10] ^= 0xFF;
        assert!(parse(&damaged[..len - 4]).is_err());
        assert!(parse(b"not a plist <").is_err());
    }

    #[test]
    fn openstep_text_plists_are_read() {
        let report =
            parse(br#"{ Name = "Alice"; Tags = (a, b); }"#).expect("OpenStep plist parses");
        assert_eq!(report.encoding, PlistEncoding::Ascii);
        let keys: Vec<&str> = report
            .root
            .children
            .iter()
            .map(|node| node.key.as_str())
            .collect();
        assert_eq!(keys, vec!["Name", "Tags"]);
        assert_eq!(report.root.children[1].size, 2);
    }
}
