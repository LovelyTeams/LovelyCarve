//! Segment families of a nested container, found among its sibling names.
//!
//! Mirrors the host rules — `ewf::discover_segments` for EWF and
//! `smraw::discover` for split RAW — over the names of the parent directory
//! inside the evidence. Names compare ASCII case-insensitively, as the host
//! does for Windows paths: the parent filesystem is often case-insensitive and
//! an acquisition tool's set never differs only by case.

use std::collections::BTreeMap;

use crate::core::common::error::Failure;

/// Upper bound of split RAW members, matching `smraw`.
const MAX_SEGMENTS: usize = 65_536;

/// How an EWF segment name relates to its set.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum EwfSegmentName {
    /// The first segment (`.E01`, `.Ex01`, `.L01`, `.Lx01`, `.S01`).
    First,
    /// A later segment of the set; the image opens from its first segment.
    Later { first: String },
    /// Not a segment extension (signature-only names open alone).
    Other,
}

/// Classify `name` by its EWF segment extension.
pub(super) fn ewf_segment_name(name: &str) -> EwfSegmentName {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return EwfSegmentName::Other;
    };
    let lower = extension.to_ascii_lowercase();
    if matches!(lower.as_str(), "e01" | "l01" | "s01" | "ex01" | "lx01") {
        return EwfSegmentName::First;
    }
    let Some(prefix) = lower.chars().next() else {
        return EwfSegmentName::Other;
    };
    if !matches!(prefix, 'e' | 'l' | 's') || !is_segment_extension(extension, prefix) {
        return EwfSegmentName::Other;
    }
    let first_extension = match extension.len() {
        4 => format!("{}x01", &extension[..1]),
        _ => format!("{}01", &extension[..1]),
    };
    EwfSegmentName::Later {
        first: format!("{stem}.{first_extension}"),
    }
}

/// Whether `extension` is a segment extension of the set whose first
/// segment's extension starts with `prefix`: `[p][0-9]{2}` / `[p][A-Za-z]{2}`
/// for EWF1, `[p][x-z][0-9]{2}` / `[p][x-z][A-Za-z]{2}` for EWF2.
fn is_segment_extension(extension: &str, prefix: char) -> bool {
    let bytes = extension.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    if !char::from(*first).eq_ignore_ascii_case(&prefix) {
        return false;
    }
    let counter = match bytes.len() {
        3 => &bytes[1..],
        4 if matches!(bytes[1].to_ascii_lowercase(), b'x'..=b'z') => &bytes[2..],
        _ => return false,
    };
    counter.iter().all(u8::is_ascii_digit) || counter.iter().all(u8::is_ascii_alphabetic)
}

/// The segment names of the EWF set whose first segment is `first`, in
/// segment order: the host's extension sort. Returns just `first` when the
/// name carries no segment extension.
pub(super) fn ewf_segment_names(first: &str, siblings: &[String]) -> Vec<String> {
    let Some((stem, extension)) = first.rsplit_once('.') else {
        return vec![first.to_owned()];
    };
    let Some(prefix) = extension.chars().next().map(|c| c.to_ascii_lowercase()) else {
        return vec![first.to_owned()];
    };
    if ewf_segment_name(first) != EwfSegmentName::First {
        return vec![first.to_owned()];
    }
    let version_two = extension.len() == 4;
    let mut members: BTreeMap<String, String> = BTreeMap::new();
    for sibling in siblings {
        let Some((sibling_stem, sibling_extension)) = sibling.rsplit_once('.') else {
            continue;
        };
        if !sibling_stem.eq_ignore_ascii_case(stem)
            || (sibling_extension.len() == 4) != version_two
            || !is_segment_extension(sibling_extension, prefix)
        {
            continue;
        }
        members
            .entry(sibling_extension.to_ascii_uppercase())
            .or_insert_with(|| sibling.clone());
    }
    // The selected file itself is always the first member, even when the
    // listing does not show it (a deleted entry, or no directory).
    members.insert(extension.to_ascii_uppercase(), first.to_owned());
    members.into_values().collect()
}

#[derive(Debug, Clone, Copy)]
enum Numbering {
    Decimal { width: usize },
    Alphabetic { width: usize },
}

#[derive(Debug)]
struct Family {
    prefix: String,
    numbering: Numbering,
}

/// Case-insensitive lookup over the sibling names.
struct Names<'a> {
    lower: std::collections::HashSet<String>,
    all: &'a [String],
}

impl<'a> Names<'a> {
    fn new(all: &'a [String]) -> Self {
        Self {
            lower: all.iter().map(|name| name.to_ascii_lowercase()).collect(),
            all,
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.lower.contains(&name.to_ascii_lowercase())
    }
}

impl Family {
    /// `smraw`'s family rules: a dotted decimal counter (`.000`/`.001`…), or a
    /// two- or three-character no-dot counter whose first member exists.
    fn parse(name: &str, names: &Names<'_>) -> Option<Self> {
        if let Some((prefix, suffix)) = name.rsplit_once('.') {
            if !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                let value = suffix.parse::<u64>().ok()?;
                let width = (1..=suffix.len())
                    .rev()
                    .find(|width| {
                        format!("{value:0width$}") == suffix
                            && [0, 1]
                                .iter()
                                .any(|first| names.contains(&format!("{prefix}.{first:0width$}")))
                    })
                    .unwrap_or(suffix.len());
                return Some(Self {
                    prefix: format!("{prefix}."),
                    numbering: Numbering::Decimal { width },
                });
            }
        }
        // Keep plain .raw/.img/.dd/.dmg names outside the no-dot heuristic.
        if name.rsplit_once('.').is_some_and(|(_, suffix)| {
            matches!(
                suffix.to_ascii_lowercase().as_str(),
                "raw" | "img" | "dd" | "dmg"
            )
        }) {
            return None;
        }
        for width in [3, 2] {
            let Some(index) = name.len().checked_sub(width) else {
                continue;
            };
            let Some(suffix) = name.get(index..) else {
                continue;
            };
            let numbering = if suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                Numbering::Decimal { width }
            } else if suffix.bytes().all(|byte| byte.is_ascii_lowercase()) {
                Numbering::Alphabetic { width }
            } else {
                continue;
            };
            let prefix = &name[..index];
            let first_suffix = match numbering {
                Numbering::Decimal { width } => "0".repeat(width),
                Numbering::Alphabetic { width } => "a".repeat(width),
            };
            if !names.contains(&format!("{prefix}{first_suffix}")) {
                continue;
            }
            return Some(Self {
                prefix: prefix.to_owned(),
                numbering,
            });
        }
        None
    }

    fn identifier(&self, name: &str) -> Option<u64> {
        let prefix = name.get(..self.prefix.len())?;
        if !prefix.eq_ignore_ascii_case(&self.prefix) {
            return None;
        }
        let suffix = name.get(self.prefix.len()..)?;
        match self.numbering {
            Numbering::Decimal { width } => {
                if suffix.len() < width
                    || suffix.len() > 9
                    || !suffix.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return None;
                }
                let value = suffix.parse::<u64>().ok()?;
                (format!("{value:0width$}") == suffix).then_some(value)
            }
            Numbering::Alphabetic { width } => {
                if suffix.len() != width || !suffix.bytes().all(|byte| byte.is_ascii_lowercase()) {
                    return None;
                }
                Some(
                    suffix
                        .bytes()
                        .fold(0, |value, byte| value * 26 + u64::from(byte - b'a')),
                )
            }
        }
    }
}

/// The members of the split RAW family `name` belongs to, in order, or `None`
/// when it is no numbered family. A family must be opened from its first
/// member and may not have holes.
pub(super) fn split_raw_names(
    name: &str,
    siblings: &[String],
) -> anyhow::Result<Option<Vec<String>>> {
    let names = Names::new(siblings);
    let Some(family) = Family::parse(name, &names) else {
        return Ok(None);
    };
    // The selected file is a member even when the listing does not show it.
    let selected = name.to_owned();
    let mut members = BTreeMap::new();
    for sibling in names.all.iter().chain(std::iter::once(&selected)) {
        if let Some(identifier) = family.identifier(sibling) {
            anyhow::ensure!(
                members.len() < MAX_SEGMENTS,
                Failure::resource_limit("RAW segment count limit exceeded")
            );
            members.entry(identifier).or_insert_with(|| sibling.clone());
        }
    }
    let alphabetic = matches!(family.numbering, Numbering::Alphabetic { .. });
    if alphabetic && !members.contains_key(&0) {
        return Ok(None);
    }
    let first = if members.contains_key(&0) { 0 } else { 1 };
    let first_name = members.get(&first).cloned().ok_or_else(|| {
        anyhow::anyhow!(Failure::not_found(format!(
            "missing first RAW segment for {name}"
        )))
    })?;
    anyhow::ensure!(
        first_name.eq_ignore_ascii_case(name),
        Failure::invalid_input(format!(
            "这是 RAW 镜像的后续分段，请打开第一个分段：{first_name}"
        ))
    );
    let mut ordered = Vec::with_capacity(members.len());
    for (index, (identifier, member)) in members.into_iter().enumerate() {
        anyhow::ensure!(
            identifier == first + index as u64,
            Failure::not_found(format!(
                "missing RAW segment {} before {member}",
                first + index as u64
            ))
        );
        ordered.push(member);
    }
    Ok(Some(ordered))
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
