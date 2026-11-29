//! The XML evtx renders for one record, read back into an ordered tree: the
//! `System` fields the index filters on, the event's data fields and its text.

use anyhow::{Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde::Serialize;

use crate::core::common::error::Failure;

/// Elements nested deeper than this are not read; evtx bounds its own output
/// far below it.
const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Node {
    Element(Element),
    Text(String),
}

/// One named value of an event, in document order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxField {
    pub name: String,
    pub value: String,
}

/// The `System` values the index keeps for every record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SystemSummary {
    pub provider: Option<String>,
    pub event_id: Option<u32>,
    pub level: Option<u8>,
    pub keywords: Option<u64>,
    /// `TimeCreated/@SystemTime` as written.
    pub time_created: Option<String>,
    /// `EventRecordID`, which an exported log keeps while its record headers
    /// are numbered anew.
    pub record_id: Option<u64>,
}

impl Element {
    pub(super) fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|element| element.name == name)
    }

    pub(super) fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
    }

    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The element's own text, without that of its children.
    pub(super) fn text(&self) -> String {
        let mut text = String::new();
        for node in &self.children {
            if let Node::Text(piece) = node {
                text.push_str(piece);
            }
        }
        text
    }

    fn push_text(&mut self, piece: &str) {
        if piece.is_empty() {
            return;
        }
        if let Some(Node::Text(text)) = self.children.last_mut() {
            text.push_str(piece);
        } else {
            self.children.push(Node::Text(piece.to_owned()));
        }
    }

    /// Drops the indentation between child elements; text that is an
    /// element's whole content stays as it is.
    fn finish(&mut self) {
        if self
            .children
            .iter()
            .any(|node| matches!(node, Node::Element(_)))
        {
            self.children.retain(|node| match node {
                Node::Text(text) => !text.trim().is_empty(),
                Node::Element(_) => true,
            });
        }
    }
}

fn start_element(start: &BytesStart<'_>) -> Result<Element> {
    let name = start.name().as_ref().to_owned();
    let mut attributes = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.context(Failure::corrupt("事件 XML 属性无效"))?;
        let key = attribute.key.as_ref().to_owned();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .context(Failure::corrupt("事件 XML 属性无效"))?
            .into_owned();
        attributes.push((key, value));
    }
    Ok(Element {
        name,
        attributes,
        children: Vec::new(),
    })
}

/// Reads the first element of `xml` (the record's `Event`).
pub(super) fn parse(xml: &str) -> Result<Element> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<Element> = Vec::new();
    loop {
        let event = reader
            .read_event()
            .context(Failure::corrupt("事件 XML 无效"))?;
        match event {
            Event::Start(start) => {
                anyhow::ensure!(
                    stack.len() < MAX_DEPTH,
                    Failure::corrupt("事件 XML 嵌套过深")
                );
                stack.push(start_element(&start)?);
            }
            Event::Empty(start) => {
                let element = start_element(&start)?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(Node::Element(element)),
                    None => return Ok(element),
                }
            }
            Event::End(_) => {
                let mut element = stack
                    .pop()
                    .context(Failure::corrupt("事件 XML 结束标记不匹配"))?;
                element.finish();
                match stack.last_mut() {
                    Some(parent) => parent.children.push(Node::Element(element)),
                    None => return Ok(element),
                }
            }
            Event::Text(text) => {
                if let Some(element) = stack.last_mut() {
                    element.push_text(&text.xml10_content());
                }
            }
            Event::CData(data) => {
                if let Some(element) = stack.last_mut() {
                    element.push_text(&data.xml10_content());
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(element) = stack.last_mut() {
                    let resolved = reference
                        .resolve_char_ref()
                        .context(Failure::corrupt("事件 XML 字符引用无效"))?;
                    let name: &str = &reference;
                    match resolved {
                        Some(character) => element.push_text(character.encode_utf8(&mut [0; 4])),
                        None => match quick_xml::escape::resolve_predefined_entity(name) {
                            Some(text) => element.push_text(text),
                            None => element.push_text(&format!("&{name};")),
                        },
                    }
                }
            }
            Event::Eof => anyhow::bail!(Failure::corrupt("事件 XML 没有根元素")),
            Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::Comment(_) => {}
        }
    }
}

/// The values the index keeps: provider, event ID, level, keywords and the
/// creation time.
pub(super) fn system_summary(event: &Element) -> SystemSummary {
    let Some(system) = event.child("System") else {
        return SystemSummary::default();
    };
    let text_of = |name: &str| system.child(name).map(Element::text);
    let provider = system.child("Provider").and_then(|provider| {
        provider
            .attribute("Name")
            .or_else(|| provider.attribute("EventSourceName"))
            .map(str::to_owned)
    });
    SystemSummary {
        provider,
        event_id: text_of("EventID").and_then(|text| text.trim().parse().ok()),
        level: text_of("Level").and_then(|text| text.trim().parse().ok()),
        keywords: text_of("Keywords").and_then(|text| parse_hex(text.trim())),
        time_created: system
            .child("TimeCreated")
            .and_then(|time| time.attribute("SystemTime"))
            .map(str::to_owned),
        record_id: text_of("EventRecordID").and_then(|text| text.trim().parse().ok()),
    }
}

fn parse_hex(text: &str) -> Option<u64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

/// Every `System` value: `Element` for text, `Element.Attribute` for attributes.
pub(super) fn system_fields(event: &Element) -> Vec<EvtxField> {
    let mut fields = Vec::new();
    if let Some(system) = event.child("System") {
        for element in system.elements() {
            let text = element.text();
            if !text.is_empty() {
                fields.push(EvtxField {
                    name: element.name.clone(),
                    value: text,
                });
            }
            for (key, value) in &element.attributes {
                fields.push(EvtxField {
                    name: format!("{}.{key}", element.name),
                    value: value.clone(),
                });
            }
        }
    }
    fields
}

/// The section after `System` (`EventData`, `UserData`, …) and its values.
/// `EventData/Data` is named by its `Name` attribute (`Data[n]` without one);
/// other elements are named by their path below the section, or below the
/// one element a `UserData` section wraps its values in.
pub(super) fn data_fields(event: &Element) -> (Option<String>, Vec<EvtxField>) {
    let Some(section) = event
        .elements()
        .find(|element| element.name != "System" && element.name != "RenderingInfo")
    else {
        return (None, Vec::new());
    };
    let mut base = section;
    if section.name == "UserData" {
        let mut wrapped = section.elements();
        if let (Some(only), None) = (wrapped.next(), wrapped.next()) {
            base = only;
        }
    }
    let mut fields = Vec::new();
    let mut unnamed = 0usize;
    let own = base.text();
    if !own.trim().is_empty() {
        fields.push(EvtxField {
            name: base.name.clone(),
            value: own,
        });
    }
    for element in base.elements() {
        if element.name == "Data" && element.elements().next().is_none() {
            let name = match element.attribute("Name") {
                Some(name) => name.to_owned(),
                None => {
                    unnamed += 1;
                    format!("Data[{unnamed}]")
                }
            };
            fields.push(EvtxField {
                name,
                value: element.text(),
            });
        } else {
            flatten(element, &element.name, &mut fields);
        }
    }
    (Some(section.name.clone()), fields)
}

fn flatten(element: &Element, path: &str, fields: &mut Vec<EvtxField>) {
    for (key, value) in &element.attributes {
        if key == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        fields.push(EvtxField {
            name: format!("{path}@{key}"),
            value: value.clone(),
        });
    }
    let text = element.text();
    let has_children = element.elements().next().is_some();
    if !has_children || !text.trim().is_empty() {
        fields.push(EvtxField {
            name: path.to_owned(),
            value: text,
        });
    }
    for child in element.elements() {
        flatten(child, &format!("{path}.{}", child.name), fields);
    }
}

/// The `RenderingInfo/Message` Windows stores with forwarded events.
pub(super) fn message(event: &Element) -> Option<String> {
    let message = event.child("RenderingInfo")?.child("Message")?.text();
    (!message.trim().is_empty()).then_some(message)
}

/// Every attribute value and text of the event, one per line, for the text
/// filter. Element and attribute names are left out, and so are the field
/// names `Data/@Name` gives.
pub(super) fn search_text(event: &Element) -> String {
    fn collect(element: &Element, out: &mut String) {
        for (key, value) in &element.attributes {
            if key == "xmlns"
                || key.starts_with("xmlns:")
                || (element.name == "Data" && key == "Name")
            {
                continue;
            }
            out.push_str(value);
            out.push('\n');
        }
        for node in &element.children {
            match node {
                Node::Element(child) => collect(child, out),
                Node::Text(text) => {
                    out.push_str(text);
                    out.push('\n');
                }
            }
        }
    }
    let mut out = String::new();
    collect(event, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        r#"<?xml version="1.0" encoding="utf-8"?>"#,
        r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event"><System>"#,
        r#"<Provider Name="Microsoft-Windows-Security-Auditing" Guid="{54849625-5478-4994-A5BA-3E3B0328C30D}"/>"#,
        r#"<EventID Qualifiers="16384">4624</EventID><Level>0</Level><Keywords>0x8020000000000000</Keywords>"#,
        r#"<TimeCreated SystemTime="2024-04-28T08:30:12.3456789Z"/><Computer>WS01</Computer></System>"#,
        r#"<EventData><Data Name="TargetUserName">alice &amp; bob</Data><Data>&#20013;文</Data>"#,
        r#"<Data Name="Empty"></Data><Binary>DEAD</Binary></EventData></Event>"#
    );

    #[test]
    fn reads_system_and_event_data() {
        let event = parse(SAMPLE).expect("sample event parses");
        assert_eq!(
            system_summary(&event),
            SystemSummary {
                provider: Some("Microsoft-Windows-Security-Auditing".into()),
                event_id: Some(4624),
                level: Some(0),
                keywords: Some(0x8020_0000_0000_0000),
                time_created: Some("2024-04-28T08:30:12.3456789Z".into()),
                record_id: None,
            }
        );
        let field = |name: &str, value: &str| EvtxField {
            name: name.into(),
            value: value.into(),
        };
        assert_eq!(
            data_fields(&event),
            (
                Some("EventData".into()),
                vec![
                    field("TargetUserName", "alice & bob"),
                    field("Data[1]", "中文"),
                    field("Empty", ""),
                    field("Binary", "DEAD"),
                ]
            )
        );
        assert_eq!(
            system_fields(&event)[..3],
            [
                field("Provider.Name", "Microsoft-Windows-Security-Auditing"),
                field("Provider.Guid", "{54849625-5478-4994-A5BA-3E3B0328C30D}"),
                field("EventID", "4624"),
            ]
        );
        let text = search_text(&event);
        assert!(text.contains("alice & bob\n") && text.contains("WS01\n"));
        assert!(!text.contains("TargetUserName") && !text.contains("schemas.microsoft"));
    }

    #[test]
    fn indentation_and_user_data_flatten() {
        let xml = "<Event>\n  <System>\n    <EventID>1102</EventID>\n  </System>\n  <UserData>\n    \
                   <LogFileCleared xmlns=\"x\">\n      <SubjectUserName> admin </SubjectUserName>\n    \
                   </LogFileCleared>\n  </UserData>\n</Event>";
        let event = parse(xml).expect("indented event parses");
        assert_eq!(system_summary(&event).event_id, Some(1102));
        assert_eq!(
            data_fields(&event),
            (
                Some("UserData".into()),
                vec![EvtxField {
                    name: "SubjectUserName".into(),
                    value: " admin ".into()
                }]
            )
        );
    }

    #[test]
    fn malformed_xml_is_an_error() {
        assert!(parse("<Event><System></Event>").is_err());
        assert!(parse("").is_err());
    }
}
