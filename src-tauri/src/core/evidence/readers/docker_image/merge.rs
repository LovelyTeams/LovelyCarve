//! Per-layer tar indexes and the merge of a Docker / OCI image's layers.
//!
//! Layers apply bottom to top following the OCI image spec ("Applying
//! Changesets"): whiteouts remove lower paths first, then the layer's own
//! entries are added. A non-directory replaces a lower directory together
//! with its subtree, while a directory over a directory keeps the lower
//! children. Layer tars may leave out parent directory entries (some builders
//! emit only the files a step changes), so missing parents are added as
//! implicit directories after the merge.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::ops::Bound;

use anyhow::{Context, Result};

use super::{DataLoc, EntryKind, FileEntry};

/// Mode of a parent directory the layer tars never listed.
const IMPLICIT_DIRECTORY_MODE: u32 = 0o755;

#[derive(Debug, Clone)]
pub(super) struct LayerEntry {
    path: String,
    kind: EntryKind,
    size: u64,
    mode: u32,
    mtime: i64,
    uid: u64,
    gid: u64,
    link_target: Option<String>,
    location: Option<DataLoc>,
}

/// Index one layer tar: headers and data offsets only.
pub(super) fn walk_layer(
    bytes: &[u8],
    layer_index: usize,
    digest: &str,
) -> Result<Vec<LayerEntry>> {
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut out = Vec::new();
    // The reader is seekable, so skip member bodies instead of copying every
    // payload through `Read` just to reach the next header.
    for entry in archive
        .entries_with_seek()
        .with_context(|| format!("read layer tar {digest}"))?
    {
        let entry = entry.with_context(|| format!("read entry in layer {digest}"))?;
        let header = entry.header();
        let raw_path = entry
            .path()
            .with_context(|| format!("decode path in layer {digest}"))?
            .to_string_lossy()
            .replace('\\', "/");
        let Some(path) = normalize_layer_path(&raw_path) else {
            continue;
        };
        let kind = match header.entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous => EntryKind::File,
            tar::EntryType::Directory => EntryKind::Dir,
            tar::EntryType::Symlink => EntryKind::Symlink,
            tar::EntryType::Link => EntryKind::Hardlink,
            tar::EntryType::Char => EntryKind::CharDevice,
            tar::EntryType::Block => EntryKind::BlockDevice,
            tar::EntryType::Fifo => EntryKind::Fifo,
            // PAX/global extension headers are surfaced internally by the tar
            // crate; anything else (XGlobalHeader, GNUSparse, ...) we skip.
            _ => continue,
        };
        let size = header.size().unwrap_or(0);
        let location = (kind == EntryKind::File).then(|| DataLoc {
            layer_index,
            offset_in_layer: entry.raw_file_position(),
            size,
        });
        out.push(LayerEntry {
            path,
            kind,
            size,
            mode: header.mode().unwrap_or(0),
            mtime: header.mtime().unwrap_or(0) as i64,
            uid: header.uid().unwrap_or(0),
            gid: header.gid().unwrap_or(0),
            link_target: header
                .link_name()
                .ok()
                .flatten()
                .map(|target| target.to_string_lossy().replace('\\', "/")),
            location,
        });
    }
    Ok(out)
}

/// Merge the layers' indexes, bottom layer first.
pub(super) fn merge_layers(layers: Vec<Vec<LayerEntry>>) -> BTreeMap<String, FileEntry> {
    let mut merged = BTreeMap::new();
    for (layer_index, entries) in layers.into_iter().enumerate() {
        apply_layer(&mut merged, layer_index, entries);
    }
    add_implicit_directories(&mut merged);
    merged
}

fn apply_layer(
    merged: &mut BTreeMap<String, FileEntry>,
    layer_index: usize,
    entries: Vec<LayerEntry>,
) {
    let mut removals = Vec::new();
    let mut opaque_directories = Vec::new();
    let mut regular = Vec::with_capacity(entries.len());
    for entry in entries {
        match split_whiteout(&entry.path) {
            Some(Whiteout::Remove { target }) => removals.push(target),
            Some(Whiteout::Opaque { dir }) => opaque_directories.push(dir),
            None => regular.push(entry),
        }
    }
    // An opaque marker hides everything inherited below its directory, but
    // not the entries this layer adds there.
    for directory in &opaque_directories {
        remove_descendants(merged, directory);
    }
    for target in &removals {
        merged.remove(target);
        remove_descendants(merged, target);
    }
    for entry in regular {
        // A hardlink shares its target's data: the target precedes it in
        // the same layer or comes from a lower one.
        let (location, size) = match entry.kind {
            EntryKind::Hardlink => entry
                .link_target
                .as_deref()
                .and_then(normalize_layer_path)
                .and_then(|target| merged.get(&target))
                .map_or((None, entry.size), |target| {
                    (target.location.clone(), target.size)
                }),
            _ => (entry.location, entry.size),
        };
        let replaces_directory = merged
            .get(&entry.path)
            .is_some_and(|existing| existing.kind == EntryKind::Dir);
        if entry.kind != EntryKind::Dir && replaces_directory {
            remove_descendants(merged, &entry.path);
        }
        merged.insert(
            entry.path.clone(),
            FileEntry {
                path: entry.path,
                kind: entry.kind,
                size,
                mode: entry.mode,
                mtime: entry.mtime,
                uid: entry.uid,
                gid: entry.gid,
                link_target: entry.link_target,
                layer_index,
                location,
            },
        );
    }
}

/// Remove every entry below `directory` ("" is the image root). The
/// descendants are one contiguous key range.
fn remove_descendants(merged: &mut BTreeMap<String, FileEntry>, directory: &str) {
    let prefix = if directory.is_empty() {
        String::new()
    } else {
        format!("{directory}/")
    };
    let descendants = merged
        .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
        .map(|(path, _)| path)
        .take_while(|path| path.starts_with(&prefix))
        .cloned()
        .collect::<Vec<_>>();
    for path in descendants {
        merged.remove(&path);
    }
}

fn add_implicit_directories(merged: &mut BTreeMap<String, FileEntry>) {
    let mut missing = BTreeMap::new();
    for (path, entry) in merged.iter() {
        let mut current = path.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            if merged.contains_key(parent) || missing.contains_key(parent) {
                break;
            }
            missing.insert(parent.to_string(), entry.layer_index);
            current = parent;
        }
    }
    for (path, layer_index) in missing {
        merged.insert(
            path.clone(),
            FileEntry {
                path,
                kind: EntryKind::Dir,
                size: 0,
                mode: IMPLICIT_DIRECTORY_MODE,
                mtime: 0,
                uid: 0,
                gid: 0,
                link_target: None,
                layer_index,
                location: None,
            },
        );
    }
}

pub(super) fn normalize_layer_path(raw: &str) -> Option<String> {
    let mut path = raw
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string();
    while path.ends_with('/') {
        path.pop();
    }
    if path.is_empty() {
        return None;
    }
    // Reject `..` traversal — a hostile layer must not punch out of its
    // own root.
    if path.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(path)
}

fn split_whiteout(path: &str) -> Option<Whiteout> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    if name == ".wh..wh..opq" {
        return Some(Whiteout::Opaque {
            dir: parent.to_string(),
        });
    }
    let stripped = name.strip_prefix(".wh.")?;
    let target = if parent.is_empty() {
        stripped.to_string()
    } else {
        format!("{parent}/{stripped}")
    };
    Some(Whiteout::Remove { target })
}

#[derive(Debug, PartialEq, Eq)]
enum Whiteout {
    Remove { target: String },
    Opaque { dir: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: EntryKind) -> LayerEntry {
        LayerEntry {
            path: path.to_string(),
            kind,
            size: if kind == EntryKind::File { 3 } else { 0 },
            mode: 0o644,
            mtime: 1,
            uid: 0,
            gid: 0,
            link_target: None,
            location: (kind == EntryKind::File).then_some(DataLoc {
                layer_index: 0,
                offset_in_layer: 512,
                size: 3,
            }),
        }
    }

    fn paths(merged: &BTreeMap<String, FileEntry>) -> Vec<&str> {
        merged.keys().map(String::as_str).collect()
    }

    #[test]
    fn normalize_strips_leading_dot_slash() {
        assert_eq!(
            normalize_layer_path("./etc/passwd"),
            Some("etc/passwd".into())
        );
        assert_eq!(
            normalize_layer_path("/etc/passwd"),
            Some("etc/passwd".into())
        );
        assert_eq!(normalize_layer_path("etc/"), Some("etc".into()));
        assert_eq!(normalize_layer_path("./"), None);
        assert_eq!(normalize_layer_path("../escape"), None);
    }

    #[test]
    fn whiteout_detection() {
        assert_eq!(
            split_whiteout("etc/.wh.passwd"),
            Some(Whiteout::Remove {
                target: "etc/passwd".into()
            })
        );
        assert_eq!(
            split_whiteout("var/lib/.wh..wh..opq"),
            Some(Whiteout::Opaque {
                dir: "var/lib".into()
            })
        );
        assert_eq!(
            split_whiteout(".wh.root-file"),
            Some(Whiteout::Remove {
                target: "root-file".into()
            })
        );
        assert_eq!(split_whiteout("etc/passwd"), None);
    }

    #[test]
    fn file_over_directory_drops_the_lower_subtree() {
        let lower = vec![
            entry("opt", EntryKind::Dir),
            entry("opt/app", EntryKind::Dir),
            entry("opt/app/data.bin", EntryKind::File),
            entry("opt/app-2", EntryKind::File),
        ];
        let upper = vec![entry("opt/app", EntryKind::File)];
        let merged = merge_layers(vec![lower, upper]);
        assert_eq!(paths(&merged), vec!["opt", "opt/app", "opt/app-2"]);
        assert_eq!(merged["opt/app"].kind, EntryKind::File);
        assert_eq!(merged["opt/app"].layer_index, 1);
    }

    #[test]
    fn directory_over_directory_keeps_the_lower_children() {
        let lower = vec![
            entry("etc", EntryKind::Dir),
            entry("etc/hosts", EntryKind::File),
        ];
        let mut upper_etc = entry("etc", EntryKind::Dir);
        upper_etc.mode = 0o700;
        let merged = merge_layers(vec![lower, vec![upper_etc]]);
        assert_eq!(paths(&merged), vec!["etc", "etc/hosts"]);
        assert_eq!(merged["etc"].mode, 0o700);
    }

    #[test]
    fn hardlink_takes_the_size_and_data_of_its_target() {
        let lower = vec![
            entry("bin", EntryKind::Dir),
            entry("bin/tool", EntryKind::File),
        ];
        let mut link = entry("bin/tool-link", EntryKind::Hardlink);
        link.link_target = Some("./bin/tool".into());
        let mut dangling = entry("bin/dangling", EntryKind::Hardlink);
        dangling.link_target = Some("bin/missing".into());
        let merged = merge_layers(vec![lower, vec![link, dangling]]);
        assert_eq!(merged["bin/tool-link"].size, 3);
        assert_eq!(
            merged["bin/tool-link"]
                .location
                .as_ref()
                .map(|loc| loc.offset_in_layer),
            Some(512)
        );
        assert_eq!(merged["bin/dangling"].size, 0);
        assert!(merged["bin/dangling"].location.is_none());
    }

    #[test]
    fn whiteouts_and_opaque_markers_apply_before_the_layer_entries() {
        let lower = vec![
            entry("etc", EntryKind::Dir),
            entry("etc/passwd", EntryKind::File),
            entry("var", EntryKind::Dir),
            entry("var/cache", EntryKind::Dir),
            entry("var/cache/old", EntryKind::File),
            entry("var/cache-keep", EntryKind::File),
        ];
        let upper = vec![
            entry("etc/.wh.passwd", EntryKind::File),
            entry("var/cache/new", EntryKind::File),
            entry("var/cache/.wh..wh..opq", EntryKind::File),
        ];
        let merged = merge_layers(vec![lower, upper]);
        assert_eq!(
            paths(&merged),
            vec!["etc", "var", "var/cache", "var/cache-keep", "var/cache/new"]
        );
    }

    #[test]
    fn missing_parent_directories_are_implied() {
        let lower = vec![entry("usr", EntryKind::Dir)];
        let sparse = vec![
            entry("usr/lib/pkg/file.so", EntryKind::File),
            entry("srv/www/index.html", EntryKind::File),
        ];
        let merged = merge_layers(vec![lower, sparse]);
        assert_eq!(
            paths(&merged),
            vec![
                "srv",
                "srv/www",
                "srv/www/index.html",
                "usr",
                "usr/lib",
                "usr/lib/pkg",
                "usr/lib/pkg/file.so"
            ]
        );
        for implied in ["srv", "srv/www", "usr/lib", "usr/lib/pkg"] {
            assert_eq!(merged[implied].kind, EntryKind::Dir, "{implied}");
            assert_eq!(merged[implied].layer_index, 1, "{implied}");
        }
        assert_eq!(merged["usr"].layer_index, 0);
    }
}
