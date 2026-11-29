//! What the event list is filtered and ordered by.

use std::ops::RangeInclusive;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::core::common::error::Failure;

/// The `Keywords` bit Windows names Audit Failure.
const AUDIT_FAILURE: u64 = 0x0010_0000_0000_0000;
/// The `Keywords` bit Windows names Audit Success.
const AUDIT_SUCCESS: u64 = 0x0020_0000_0000_0000;

/// How Event Viewer labels an event's level. Security audit events carry
/// level 0 and say what they are in their keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvtxLevelClass {
    Critical,
    Error,
    Warning,
    Information,
    Verbose,
    AuditSuccess,
    AuditFailure,
    /// A custom level a provider defines (above 5), or none.
    Other,
}

impl EvtxLevelClass {
    pub(super) const ALL: [Self; 8] = [
        Self::Critical,
        Self::Error,
        Self::Warning,
        Self::Information,
        Self::Verbose,
        Self::AuditSuccess,
        Self::AuditFailure,
        Self::Other,
    ];

    pub(super) fn of(level: Option<u8>, keywords: u64) -> Self {
        if keywords & AUDIT_FAILURE != 0 {
            return Self::AuditFailure;
        }
        if keywords & AUDIT_SUCCESS != 0 {
            return Self::AuditSuccess;
        }
        match level {
            Some(1) => Self::Critical,
            Some(2) => Self::Error,
            Some(3) => Self::Warning,
            Some(0 | 4) => Self::Information,
            Some(5) => Self::Verbose,
            Some(_) | None => Self::Other,
        }
    }
}

/// Newest or oldest first, by creation time and then record ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvtxOrder {
    #[default]
    Newest,
    Oldest,
}

/// The event list's filters. Empty fields do not filter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EvtxQuery {
    /// Any of these levels.
    pub levels: Vec<EvtxLevelClass>,
    /// Event IDs and ranges, comma separated, a leading `-` excluding:
    /// `4624, 4625, 4688-4690, -4634`.
    pub event_ids: Option<String>,
    /// One provider, by name (case-insensitive).
    pub provider: Option<String>,
    /// Text in any attribute value or element text (case-insensitive).
    pub text: Option<String>,
    pub order: EvtxOrder,
}

/// [`EvtxQuery`] with its text parsed and lowered, compared to reuse a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedQuery {
    pub levels: Vec<EvtxLevelClass>,
    pub event_ids: Option<EventIdFilter>,
    pub provider: Option<String>,
    pub text: Option<String>,
    pub order: EvtxOrder,
}

impl ParsedQuery {
    pub(super) fn parse(query: &EvtxQuery) -> Result<Self> {
        let mut levels = query.levels.clone();
        levels.sort_unstable();
        levels.dedup();
        let event_ids = match query.event_ids.as_deref() {
            Some(spec) => EventIdFilter::parse(spec)?,
            None => None,
        };
        let provider = query
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let text = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_lowercase);
        Ok(Self {
            levels,
            event_ids,
            provider,
            text,
            order: query.order,
        })
    }
}

/// Event Viewer's event ID criteria: IDs and inclusive ranges, comma
/// separated, a leading `-` excluding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EventIdFilter {
    include: Vec<RangeInclusive<u32>>,
    exclude: Vec<RangeInclusive<u32>>,
}

impl EventIdFilter {
    /// `None` for a blank criterion.
    pub(super) fn parse(spec: &str) -> Result<Option<Self>> {
        let mut filter = Self {
            include: Vec::new(),
            exclude: Vec::new(),
        };
        for token in spec
            .split([',', '，', ';', '；'])
            .flat_map(str::split_whitespace)
        {
            let (exclude, body) = match token.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, token),
            };
            let invalid = || Failure::invalid_input(format!("事件 ID 条件无效：{token}"));
            let range = match body.split_once('-') {
                Some((start, end)) => {
                    let start: u32 = start.trim().parse().map_err(|_| invalid())?;
                    let end: u32 = end.trim().parse().map_err(|_| invalid())?;
                    anyhow::ensure!(start <= end, invalid());
                    start..=end
                }
                None => {
                    let id: u32 = body.parse().map_err(|_| invalid())?;
                    id..=id
                }
            };
            if exclude {
                filter.exclude.push(range);
            } else {
                filter.include.push(range);
            }
        }
        Ok((!filter.include.is_empty() || !filter.exclude.is_empty()).then_some(filter))
    }

    pub(super) fn matches(&self, id: Option<u32>) -> bool {
        let Some(id) = id else {
            return self.include.is_empty();
        };
        (self.include.is_empty() || self.include.iter().any(|range| range.contains(&id)))
            && !self.exclude.iter().any(|range| range.contains(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_id_criteria_follow_event_viewer() {
        let filter = EventIdFilter::parse("4624, 4625，4688-4690 -4689")
            .expect("valid criteria")
            .expect("non-empty criteria");
        let matched: Vec<u32> = [4624, 4625, 4626, 4688, 4689, 4690, 4691]
            .into_iter()
            .filter(|id| filter.matches(Some(*id)))
            .collect();
        assert_eq!(matched, vec![4624, 4625, 4688, 4690]);
        assert!(!filter.matches(None));

        let exclude_only = EventIdFilter::parse("-7036")
            .expect("valid criteria")
            .expect("non-empty criteria");
        assert!(exclude_only.matches(Some(7040)) && !exclude_only.matches(Some(7036)));
        assert!(exclude_only.matches(None));

        assert_eq!(EventIdFilter::parse(" , ").expect("blank criteria"), None);
        for invalid in ["46x", "10-5", "4624-", "--1", "99999999999"] {
            assert!(EventIdFilter::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn level_classes_put_audit_keywords_first() {
        assert_eq!(
            [
                EvtxLevelClass::of(Some(0), 0x8020_0000_0000_0000),
                EvtxLevelClass::of(Some(0), 0x8010_0000_0000_0000),
                EvtxLevelClass::of(Some(0), 0),
                EvtxLevelClass::of(Some(2), 0x8000_0000_0000_0000),
                EvtxLevelClass::of(Some(16), 0),
                EvtxLevelClass::of(None, 0),
            ],
            [
                EvtxLevelClass::AuditSuccess,
                EvtxLevelClass::AuditFailure,
                EvtxLevelClass::Information,
                EvtxLevelClass::Error,
                EvtxLevelClass::Other,
                EvtxLevelClass::Other,
            ]
        );
    }

    #[test]
    fn queries_normalise_their_text() {
        let parsed = ParsedQuery::parse(&EvtxQuery {
            levels: vec![
                EvtxLevelClass::Error,
                EvtxLevelClass::Critical,
                EvtxLevelClass::Error,
            ],
            event_ids: Some(" ".into()),
            provider: Some("  ".into()),
            text: Some("  Admin ".into()),
            order: EvtxOrder::Oldest,
        })
        .expect("valid query");
        assert_eq!(
            parsed,
            ParsedQuery {
                levels: vec![EvtxLevelClass::Critical, EvtxLevelClass::Error],
                event_ids: None,
                provider: None,
                text: Some("admin".into()),
                order: EvtxOrder::Oldest,
            }
        );
    }
}
