//! filter implementation.
use super::*;

/// The filter of a flat listing. A live walk filters its rows with it; a
/// volume index states the same tests on its columns, and tests hold the two
/// together.
pub fn flat_filter_keeps(entry: &FsWalkEntry, filter: &FlatFileFilter) -> bool {
    let node = &entry.node;
    if !is_flat_kind(node) {
        return false;
    }
    node_filter_keeps(entry, filter)
}

/// Shared metadata predicate, including navigation nodes.
pub fn node_filter_keeps(entry: &FsWalkEntry, filter: &FlatFileFilter) -> bool {
    let node = &entry.node;
    let path_low = entry.path.to_lowercase();
    if let Some(keyword) = &filter.keyword {
        let hit = node.name.to_lowercase().contains(keyword) || path_low.contains(keyword);
        if !hit {
            return false;
        }
    }
    if let Some(query) = &filter.name_query {
        if !name_query_matches(query, &node.name.to_lowercase()) {
            return false;
        }
    }
    if let Some(query) = &filter.path_query {
        let anchored = query.starts_with('/');
        let hit = if anchored {
            format!("{path_low}/").starts_with(query.as_str())
        } else {
            path_low.contains(query)
        };
        if !hit {
            return false;
        }
    }
    if let Some(query) = &filter.ext_query {
        if !flat_ext_of(node).contains(query) {
            return false;
        }
    }
    if let Some(query) = &filter.kind_query {
        let (chinese, english) = kind_filter_labels(node);
        if !chinese.contains(query) && !english.contains(query) {
            return false;
        }
    }
    if let Some(query) = &filter.link_query {
        let target = node.link_target.as_deref().unwrap_or_default();
        if !target.to_lowercase().contains(query) {
            return false;
        }
    }
    if let Some(query) = &filter.inode_query {
        let inode_text = node.inode.map(|v| v.to_string()).unwrap_or_default();
        if !inode_text.contains(query) {
            return false;
        }
    }
    if let Some(want_deleted) = filter.deleted {
        if node.deleted != want_deleted {
            return false;
        }
    }
    if let Some(bound) = filter.size_ge {
        if node.size < bound {
            return false;
        }
    }
    if let Some(bound) = filter.size_le {
        if node.size > bound {
            return false;
        }
    }
    if let Some(mod_) = &filter.size_mod {
        if node.size % mod_.divisor != mod_.remainder {
            return false;
        }
    }
    if !time_range_keeps(created_of(node), filter.time_created.as_ref())
        || !time_range_keeps(
            node.timestamps.accessed.as_deref(),
            filter.time_accessed.as_ref(),
        )
        || !time_range_keeps(
            node.timestamps.modified.as_deref(),
            filter.time_modified.as_ref(),
        )
    {
        return false;
    }
    if !filter.extensions.is_empty() || !filter.other_category_exts.is_empty() {
        let ext = flat_ext_of(node);
        let in_include = filter.extensions.contains(&ext);
        let in_other =
            !filter.other_category_exts.is_empty() && !filter.other_category_exts.contains(&ext);
        if !in_include && !in_other {
            return false;
        }
    }
    true
}

/// Use the same time comparison as frontend `matchesTimeFilter`. Format each timestamp as
/// `YYYY-MM-DD HH:MM:SS` and compare lexicographically. When a range is active, exclude missing and
/// unparseable times.
pub(super) fn time_range_keeps(value: Option<&str>, range: Option<&FlatTimeRange>) -> bool {
    let Some(range) = range else {
        return true;
    };
    let Some(display) = display_timestamp(value) else {
        return false;
    };
    if let Some(from) = range.from.as_deref() {
        if display.as_str() < from {
            return false;
        }
    }
    if let Some(to) = range.to.as_deref() {
        if display.as_str() > to {
            return false;
        }
    }
    true
}

/// A timestamp as the list shows it, `YYYY-MM-DD HH:MM:SS` (the shape the
/// frontend's `formatTimestamp` accepts); `None` for anything else.
pub(super) fn display_timestamp(value: Option<&str>) -> Option<String> {
    let value = value?;
    let bytes = value.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let digits_at = |positions: &[usize]| positions.iter().all(|&i| bytes[i].is_ascii_digit());
    let shape_ok = digits_at(&[0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18])
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b'T' || bytes[10] == b' ')
        && bytes[13] == b':'
        && bytes[16] == b':';
    if !shape_ok {
        return None;
    }
    let mut display = String::with_capacity(19);
    display.push_str(&value[..10]);
    display.push(' ');
    display.push_str(&value[11..19]);
    Some(display)
}

/// Use the same name matching as frontend `nameQueryMatcher`. `*` matches any string, `?` matches
/// one character, and a pattern without wildcards matches a substring. Both inputs are already
/// lowercase. Two pointers avoid regex backtracking.
pub(super) fn name_query_matches(query: &str, lower_name: &str) -> bool {
    if !query.contains(['*', '?']) {
        return lower_name.contains(query);
    }
    let pattern: Vec<char> = query.chars().collect();
    let chars: Vec<char> = lower_name.chars().collect();
    let mut string_index = 0usize;
    let mut pattern_index = 0usize;
    let mut star_pattern_index: Option<usize> = None;
    let mut star_string_index = 0usize;
    while string_index < chars.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == chars[string_index])
        {
            pattern_index += 1;
            string_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star_pattern_index = Some(pattern_index);
            pattern_index += 1;
            star_string_index = string_index;
        } else if let Some(star) = star_pattern_index {
            pattern_index = star + 1;
            star_string_index += 1;
            string_index = star_string_index;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}
