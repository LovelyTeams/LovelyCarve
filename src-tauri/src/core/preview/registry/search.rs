//! Searching a whole hive for text in key names, value names and value data.
//! The search walks the tree in steps, so the caller can release the hive
//! between them and stop a search a newer one replaces.

use anyhow::Result;
use notatin::cell_key_node::CellKeyNode;
use notatin::cell_key_value::CellKeyValue;
use serde::Serialize;

use super::{join, value, RegistryHive, RegistryKeyAddress};
use crate::core::common::error::Failure;

/// Hits one search returns.
pub const MAX_HITS: usize = 1000;
/// Characters of matched data a hit quotes around the match.
const SNIPPET_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RegistryMatch {
    Key,
    ValueName,
    ValueData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistrySearchHit {
    pub address: RegistryKeyAddress,
    /// The key's path below the root, or its location for a recovered key.
    pub path: String,
    pub value_name: Option<String>,
    /// The value's position in the key's list.
    pub value_index: Option<u32>,
    pub matched: RegistryMatch,
    /// The matched name, or the data around the match.
    pub text: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistrySearchResult {
    pub hits: Vec<RegistrySearchHit>,
    /// The search stopped at [`MAX_HITS`].
    pub truncated: bool,
    /// The search was replaced before it read the whole hive.
    pub incomplete: bool,
    pub keys: u64,
}

/// One search in progress.
pub struct RegistrySearch {
    needle: String,
    stack: Vec<(CellKeyNode, String)>,
    started: bool,
    hits: Vec<RegistrySearchHit>,
    keys: u64,
    truncated: bool,
}

/// The text around the first occurrence of `needle` in `haystack` (whose
/// lowercase form is `lowered`).
fn snippet(haystack: &str, lowered: &str, needle: &str) -> String {
    let flat = haystack.replace(['\r', '\n'], " ");
    let Some(byte) = lowered.find(needle) else {
        return flat.chars().take(SNIPPET_CHARS).collect();
    };
    // Lowercasing can change byte lengths; locate the match by characters.
    let start_char = lowered[..byte].chars().count();
    let skip = start_char.saturating_sub(SNIPPET_CHARS / 3);
    let mut text: String = flat.chars().skip(skip).take(SNIPPET_CHARS).collect();
    if skip > 0 {
        text.insert(0, '…');
    }
    text
}

impl RegistrySearch {
    pub fn new(query: &str) -> Result<Self> {
        let needle = query.trim().to_lowercase();
        anyhow::ensure!(!needle.is_empty(), Failure::invalid_input("搜索内容为空"));
        Ok(Self {
            needle,
            stack: Vec::new(),
            started: false,
            hits: Vec::new(),
            keys: 0,
            truncated: false,
        })
    }

    fn push(&mut self, hit: RegistrySearchHit) {
        if self.hits.len() < MAX_HITS {
            self.hits.push(hit);
        } else {
            self.truncated = true;
        }
    }

    fn check_key(&mut self, name: &str, address: &RegistryKeyAddress, path: &str, deleted: bool) {
        if name.to_lowercase().contains(&self.needle) {
            self.push(RegistrySearchHit {
                address: address.clone(),
                path: path.to_owned(),
                value_name: None,
                value_index: None,
                matched: RegistryMatch::Key,
                text: name.to_owned(),
                deleted,
            });
        }
    }

    fn check_values(
        &mut self,
        values: &[CellKeyValue],
        address: &RegistryKeyAddress,
        path: &str,
        deleted_key: bool,
    ) {
        for (index, cell) in values.iter().enumerate() {
            if self.truncated {
                return;
            }
            let name = cell.detail.value_name();
            let deleted = deleted_key || cell.cell_state.is_deleted();
            let lowered_name = name.to_lowercase();
            let (matched, text) = if lowered_name.contains(&self.needle) {
                (RegistryMatch::ValueName, name.clone())
            } else {
                let data = value::search_text(cell);
                let lowered = data.to_lowercase();
                if !lowered.contains(&self.needle) {
                    continue;
                }
                (
                    RegistryMatch::ValueData,
                    snippet(&data, &lowered, &self.needle),
                )
            };
            self.push(RegistrySearchHit {
                address: address.clone(),
                path: path.to_owned(),
                value_name: Some(name),
                value_index: u32::try_from(index).ok(),
                matched,
                text,
                deleted,
            });
        }
    }

    /// Searches the recovered keys and values, then up to `budget` keys of
    /// the tree. `Ok(true)` once the whole hive is searched or the hits are
    /// full.
    pub fn step(&mut self, hive: &mut RegistryHive, budget: usize) -> Result<bool> {
        if !self.started {
            self.started = true;
            let root = hive.allocated("")?;
            let deleted_values = hive.deleted_values.clone();
            self.check_values(
                &deleted_values,
                &RegistryKeyAddress::DeletedValues,
                "",
                false,
            );
            for key in &root.deleted_keys {
                if key.cell_state.is_deleted_primary_file() {
                    let row = hive.deleted_row(key, "");
                    let path = row.location.as_deref().map_or_else(
                        || key.key_name.clone(),
                        |location| join(location, &key.key_name),
                    );
                    self.check_key(&key.key_name, &row.address, &path, true);
                    let values: Vec<CellKeyValue> = key.value_iter().collect();
                    self.check_values(&values, &row.address, &path, true);
                }
            }
            self.stack.push((root, String::new()));
        }
        for _ in 0..budget {
            if self.truncated {
                return Ok(true);
            }
            let Some((mut key, path)) = self.stack.pop() else {
                return Ok(true);
            };
            self.keys += 1;
            let root = path.is_empty();
            let address = RegistryKeyAddress::Key { path: path.clone() };
            if !root {
                self.check_key(&key.key_name, &address, &path, false);
            }
            let values = RegistryHive::listed_values(&key, root);
            self.check_values(&values, &address, &path, false);
            for deleted in &key.deleted_keys {
                if root && deleted.cell_state.is_deleted_primary_file() {
                    continue;
                }
                let row = hive.deleted_row(deleted, &path);
                let deleted_path = join(&path, &deleted.key_name);
                self.check_key(&deleted.key_name, &row.address, &deleted_path, true);
                let values: Vec<CellKeyValue> = deleted.value_iter().collect();
                self.check_values(&values, &row.address, &deleted_path, true);
            }
            let children = key.read_sub_keys(&mut hive.parser);
            for child in children.into_iter().rev() {
                let child_path = join(&path, &child.key_name);
                self.stack.push((child, child_path));
            }
        }
        Ok(self.stack.is_empty() || self.truncated)
    }

    pub fn finish(self, incomplete: bool) -> RegistrySearchResult {
        RegistrySearchResult {
            hits: self.hits,
            truncated: self.truncated,
            incomplete,
            keys: self.keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_centre_on_the_match() {
        let long = format!("{}needle{}", "a".repeat(200), "b".repeat(200));
        let lowered = long.to_lowercase();
        let text = snippet(&long, &lowered, "needle");
        assert!(text.starts_with('…') && text.contains("needle"), "{text}");
        assert_eq!(snippet("Line\r\nTwo", "line\r\ntwo", "two"), "Line  Two");
    }
}
