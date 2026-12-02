//! Locate and parse the RT_VERSION resource in a PE resource tree.
//!
//! Extract VS_FIXEDFILEINFO file and product versions and StringFileInfo values used in forensics,
//! such as CompanyName and OriginalFilename. Return any fields collected before a malformed
//! structure and bounds-check every offset. [`binfmt_pe`](crate::core::preview::binary::binfmt_pe)
//! supplies an RVA mapping from goblin's section table because goblin has no direct
//! version-resource accessor.

use serde::Serialize;

use crate::core::preview::binary::binfmt_util::{u16le, u32le};

/// Cap StringFileInfo key-value pairs across all languages.
const MAX_STRINGS: usize = 64;
/// Cap recursion into resource directories and version blocks to bound self-referential structures.
const MAX_DEPTH: usize = 8;

#[derive(Debug, Serialize)]
pub struct PeVersionInfo {
    /// Binary file or product version from VS_FIXEDFILEINFO, in `a.b.c.d` form.
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    /// StringFileInfo fields such as CompanyName, FileDescription, and OriginalFilename.
    pub strings: Vec<VersionString>,
    /// Language-ID and code-page pairs from Translation, for example `"0409 04b0"`.
    pub translations: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct VersionString {
    pub key: String,
    pub value: String,
}

/// Find and parse the first RT_VERSION resource. `rva_to_off` is the caller's section mapping and
/// `rsrc_rva` is the Resource directory RVA.
pub fn version_info(
    data: &[u8],
    rva_to_off: impl Fn(u32) -> Option<usize>,
    rsrc_rva: u32,
) -> anyhow::Result<Option<PeVersionInfo>> {
    let base =
        rva_to_off(rsrc_rva).ok_or_else(|| anyhow::anyhow!("资源目录 RVA 无法定位到文件偏移"))?;

    // The hierarchy is type, name or ID, and language. The first two levels point to subdirectories
    // with the offset's high bit set. Language leaves point to data entries with the bit clear.
    // Reject inconsistent flags instead of following a malformed tree.
    let Some((type_dir, true)) = find_entry(data, base, 0, EntryMatch::Id(16)) else {
        return Ok(None); // No version resource or unexpected entry flags.
    };
    let Some((name_dir, true)) = find_entry(data, base, type_dir, EntryMatch::First) else {
        return Ok(None);
    };
    let Some((leaf, false)) = find_entry(data, base, name_dir, EntryMatch::First) else {
        return Ok(None);
    };
    // The leaf is an IMAGE_RESOURCE_DATA_ENTRY offset relative to the resource base.
    let de = base + leaf;
    let data_rva = u32le(data, de).ok_or_else(|| anyhow::anyhow!("资源数据条目越界"))?;
    let data_size = u32le(data, de + 4).unwrap_or(0) as usize;
    let off = rva_to_off(data_rva)
        .ok_or_else(|| anyhow::anyhow!("版本资源数据 RVA 无法定位到文件偏移"))?;
    let block = data
        .get(off..off.saturating_add(data_size.min(64 * 1024)))
        .ok_or_else(|| anyhow::anyhow!("版本资源数据越过文件末尾"))?;
    Ok(parse_vs_versioninfo(block))
}

enum EntryMatch {
    /// Match a resource ID. RT_VERSION is 16.
    Id(u32),
    /// Take the first name or ID entry.
    First,
}

/// Find an entry in the directory at `dir_off` relative to the resource base. Return its relative
/// offset with the high bit removed and a subdirectory flag. The caller validates the flag for the
/// current depth.
fn find_entry(data: &[u8], base: usize, dir_off: usize, want: EntryMatch) -> Option<(usize, bool)> {
    let dir = base + dir_off;
    let named = u16le(data, dir + 12)? as usize;
    let ids = u16le(data, dir + 14)? as usize;
    let total = (named + ids).min(1024);
    for i in 0..total {
        let e = dir + 16 + i * 8;
        let key = u32le(data, e)?;
        let offset = u32le(data, e + 4)?;
        let matched = match want {
            // A numeric ID has its high bit clear. Named entries have that bit set and are excluded
            // from ID matching.
            EntryMatch::Id(id) => key & 0x8000_0000 == 0 && key == id,
            EntryMatch::First => true,
        };
        if matched {
            return Some(((offset & 0x7fff_ffff) as usize, offset & 0x8000_0000 != 0));
        }
    }
    None
}

// ---- VS_VERSIONINFO ------------------------------------------------------

/// Align to four bytes relative to the version block start.
fn align4(off: usize) -> usize {
    (off + 3) & !3
}

/// Read a NUL-terminated UTF-16LE string and return it with the offset immediately after the
/// terminator.
fn utf16z(d: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut units = Vec::new();
    loop {
        let u = u16le(d, off)?;
        off += 2;
        if u == 0 {
            break;
        }
        if units.len() >= 512 {
            return None; // Malformed string without a terminator.
        }
        units.push(u);
    }
    Some((String::from_utf16_lossy(&units), off))
}

struct VersionBlock {
    end: usize,
    value_len: usize,
    is_text: bool,
    key: String,
    /// Start of the optional value. Children begin after the aligned end of the value.
    value_off: usize,
}

/// Read a block header containing wLength, wValueLength, wType, szKey, and padding.
fn block_header(d: &[u8], off: usize) -> Option<VersionBlock> {
    let w_length = u16le(d, off)? as usize;
    let value_len = u16le(d, off + 2)? as usize;
    let w_type = u16le(d, off + 4)?;
    if w_length < 8 || off + w_length > d.len() {
        return None;
    }
    let (key, after_key) = utf16z(d, off + 6)?;
    Some(VersionBlock {
        end: off + w_length,
        value_len,
        is_text: w_type == 1,
        key,
        value_off: align4(after_key),
    })
}

fn parse_vs_versioninfo(d: &[u8]) -> Option<PeVersionInfo> {
    let root = block_header(d, 0)?;
    if root.key != "VS_VERSION_INFO" {
        return None;
    }
    let mut info = PeVersionInfo {
        file_version: None,
        product_version: None,
        strings: Vec::new(),
        translations: Vec::new(),
    };

    // Optional 52-byte VS_FIXEDFILEINFO with signature 0xFEEF04BD.
    let mut child_off = root.value_off;
    if root.value_len >= 52 && u32le(d, root.value_off) == Some(0xfeef_04bd) {
        let v = root.value_off;
        let ver =
            |ms: u32, ls: u32| format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff);
        if let (Some(fms), Some(fls), Some(pms), Some(pls)) = (
            u32le(d, v + 8),
            u32le(d, v + 12),
            u32le(d, v + 16),
            u32le(d, v + 20),
        ) {
            info.file_version = Some(ver(fms, fls));
            info.product_version = Some(ver(pms, pls));
        }
        child_off = align4(root.value_off + root.value_len);
    }

    walk_children(d, child_off, root.end, &mut info, 0);
    Some(info)
}

/// Recurse into StringFileInfo and VarFileInfo.
fn walk_children(d: &[u8], mut off: usize, end: usize, info: &mut PeVersionInfo, depth: usize) {
    if depth >= MAX_DEPTH {
        return;
    }
    while off + 8 <= end {
        let Some(block) = block_header(d, off) else {
            break;
        };
        if block.end <= off {
            break; // Stop if length fails to advance.
        }
        match (depth, block.key.as_str()) {
            (0, "StringFileInfo") | (0, "VarFileInfo") => {
                walk_children(d, block.value_off, block.end, info, depth + 1);
            }
            // StringTable within StringFileInfo. Its key is a hex language-ID and code-page pair.
            (1, _) if !block.is_text || block.value_len == 0 => {
                if block.key == "Translation" {
                    // VarFileInfo/Translation is a u32 array of language and code-page pairs.
                    let mut v = block.value_off;
                    while v + 4 <= block.end && info.translations.len() < 16 {
                        if let (Some(lang), Some(cp)) = (u16le(d, v), u16le(d, v + 2)) {
                            info.translations.push(format!("{lang:04x} {cp:04x}"));
                        }
                        v += 4;
                    }
                } else {
                    walk_children(d, block.value_off, block.end, info, depth + 1);
                }
            }
            // A String under StringTable stores UTF-16 text.
            (2, _) if block.is_text && info.strings.len() < MAX_STRINGS => {
                let value = utf16z(d, block.value_off)
                    .map(|(s, _)| s)
                    .unwrap_or_default();
                info.strings.push(VersionString {
                    key: block.key,
                    value: value.trim_end_matches('\0').to_string(),
                });
            }
            _ => {}
        }
        off = align4(block.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Construct a minimal VS_VERSIONINFO with fixed info and one StringFileInfo/StringTable pair.
    fn push_u16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn push_utf16z(v: &mut Vec<u8>, s: &str) {
        for u in s.encode_utf16() {
            push_u16(v, u);
        }
        push_u16(v, 0);
    }
    fn pad4(v: &mut Vec<u8>) {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
    }

    #[test]
    fn parses_minimal_versioninfo() {
        // String block: "CompanyName" = "ACME".
        let mut s = Vec::new();
        push_u16(&mut s, 0); // Placeholder for wLength.
        push_u16(&mut s, 5); // wValueLength counts characters including NUL.
        push_u16(&mut s, 1); // String text.
        push_utf16z(&mut s, "CompanyName");
        pad4(&mut s);
        push_utf16z(&mut s, "ACME");
        let s_len = s.len() as u16;
        s[0..2].copy_from_slice(&s_len.to_le_bytes());
        pad4(&mut s);

        // StringTable "040904b0"
        let mut st = Vec::new();
        push_u16(&mut st, 0);
        push_u16(&mut st, 0);
        push_u16(&mut st, 1);
        push_utf16z(&mut st, "040904b0");
        pad4(&mut st);
        st.extend_from_slice(&s);
        let st_len = st.len() as u16;
        st[0..2].copy_from_slice(&st_len.to_le_bytes());
        pad4(&mut st);

        // StringFileInfo
        let mut sfi = Vec::new();
        push_u16(&mut sfi, 0);
        push_u16(&mut sfi, 0);
        push_u16(&mut sfi, 1);
        push_utf16z(&mut sfi, "StringFileInfo");
        pad4(&mut sfi);
        sfi.extend_from_slice(&st);
        let sfi_len = sfi.len() as u16;
        sfi[0..2].copy_from_slice(&sfi_len.to_le_bytes());

        // Root block and VS_FIXEDFILEINFO.
        let mut root = Vec::new();
        push_u16(&mut root, 0);
        push_u16(&mut root, 52);
        push_u16(&mut root, 0);
        push_utf16z(&mut root, "VS_VERSION_INFO");
        pad4(&mut root);
        let mut fixed = vec![0u8; 52];
        fixed[0..4].copy_from_slice(&0xfeef_04bdu32.to_le_bytes());
        fixed[8..12].copy_from_slice(&0x0001_0002u32.to_le_bytes()); // file 1.2
        fixed[12..16].copy_from_slice(&0x0003_0004u32.to_le_bytes()); // .3.4
        fixed[16..20].copy_from_slice(&0x0005_0000u32.to_le_bytes()); // product 5.0
        fixed[20..24].copy_from_slice(&0u32.to_le_bytes());
        root.extend_from_slice(&fixed);
        pad4(&mut root);
        root.extend_from_slice(&sfi);
        let root_len = root.len() as u16;
        root[0..2].copy_from_slice(&root_len.to_le_bytes());

        let info = parse_vs_versioninfo(&root).expect("parses");
        assert_eq!(info.file_version.as_deref(), Some("1.2.3.4"));
        assert_eq!(info.product_version.as_deref(), Some("5.0.0.0"));
        assert_eq!(info.strings.len(), 1);
        assert_eq!(info.strings[0].key, "CompanyName");
        assert_eq!(info.strings[0].value, "ACME");
    }
}
