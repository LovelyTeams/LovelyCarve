//! Where a deleted key used to be: its key node keeps the offset of its parent,
//! whose node keeps its own, up to the root.

use std::collections::HashSet;

use super::header::BASE_BLOCK_SIZE;

/// `nk` flag of the hive's root key.
const KEY_HIVE_ENTRY: u16 = 0x0004;
/// `nk` flag of a name stored in ASCII rather than UTF-16LE.
const KEY_COMP_NAME: u16 = 0x0020;
/// Deeper chains are taken for loops in damaged data.
const MAX_DEPTH: usize = 512;

struct KeyNode {
    name: String,
    parent: u32,
    root: bool,
}

fn key_node(bytes: &[u8], relative: u32) -> Option<KeyNode> {
    let start = BASE_BLOCK_SIZE.checked_add(usize::try_from(relative).ok()?)?;
    let header = bytes.get(start..start.checked_add(80)?)?;
    if &header[4..6] != b"nk" {
        return None;
    }
    let flags = u16::from_le_bytes([header[6], header[7]]);
    let parent = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    let name_length = usize::from(u16::from_le_bytes([header[76], header[77]]));
    let raw = bytes.get(start + 80..start + 80 + name_length)?;
    let name = if flags & KEY_COMP_NAME != 0 {
        // Windows stores these names in Latin-1.
        raw.iter().map(|byte| char::from(*byte)).collect()
    } else {
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    Some(KeyNode {
        name,
        parent,
        root: flags & KEY_HIVE_ENTRY != 0,
    })
}

/// The path below the root of the key whose node is at `parent` (relative to
/// the first hive bin), following parent links; `None` when a link does not
/// lead to a key node or loops.
pub(super) fn parent_path(bytes: &[u8], parent: u32) -> Option<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = parent;
    for _ in 0..MAX_DEPTH {
        if !seen.insert(offset) {
            return None;
        }
        let node = key_node(bytes, offset)?;
        if node.root {
            names.reverse();
            return Some(names.join("\\"));
        }
        names.push(node.name);
        offset = node.parent;
    }
    None
}
