//! The live directories a walk could not read, as its index names them.

use std::ops::Range;

use volume_index::VolumeIndex;

use super::lookup::directory_row;
use crate::core::filesystem::tree::unreadable::UnreadableDirectory;

/// The live directories the walk could not read, in path order. With `below`,
/// only those at or under the directories it names: the ones a read of these
/// directories lacks. A directory whose own record could not be read has no
/// place in the tree and may lie under any of them, so it counts as well.
pub fn unreadable(
    index: &VolumeIndex,
    below: Option<&[String]>,
) -> anyhow::Result<Vec<UnreadableDirectory>> {
    let volume_key = &index.identity().volume_key;
    let mut ranges: Vec<Range<u32>> = Vec::new();
    for node_id in below.unwrap_or_default() {
        if let Some(row) = directory_row(index, node_id)? {
            ranges.push(row..index.subtree(row).end);
        }
    }
    let mut found = Vec::new();
    for directory in index.unreadable()? {
        let covered = match (below, directory_row(index, directory.id)?) {
            (None, _) => true,
            (Some(_), Some(row)) => ranges.iter().any(|range| range.contains(&row)),
            (Some(_), None) => directory.id != volume_key && !ranges.is_empty(),
        };
        if covered {
            found.push(UnreadableDirectory {
                volume_key: volume_key.clone(),
                path: directory.path.to_string(),
                node_id: directory.id.to_string(),
                error: directory.error.to_string(),
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::catalog::flat_query::{FlatFileFilter, FlatSort};
    use crate::core::catalog::volume_index::test_support::{entry, source};
    use crate::core::catalog::volume_index::{
        child_counts, children, children_page, finish_index, flat_page, identity_of, push_entry,
        subtree_has_file, FlatPageQuery,
    };
    use crate::core::filesystem::tree::fs_tree::NodeKind;

    fn index(unreadable: &[(&str, &str)]) -> VolumeIndex {
        let mut builder = volume_index::IndexBuilder::new(identity_of(&source("part:0"), 1024));
        for row in [
            entry("part:0", "dir-a", "a", NodeKind::Dir, "/a"),
            entry("dir-a", "dir-b", "b", NodeKind::Dir, "/a/b"),
            entry("part:0", "dir-c", "c", NodeKind::Dir, "/c"),
            entry("dir-c", "file-d", "d", NodeKind::File, "/c/d"),
        ] {
            push_entry(&mut builder, &row).expect("push");
        }
        for (id, path) in unreadable {
            builder.unreadable(id, path, "no clusters");
        }
        finish_index(builder, false, None)
            .expect("lay out")
            .into_index()
            .expect("open")
    }

    fn named(index: &VolumeIndex, below: Option<&[&str]>) -> Vec<String> {
        let below: Option<Vec<String>> =
            below.map(|ids| ids.iter().map(ToString::to_string).collect());
        unreadable(index, below.as_deref())
            .expect("unreadable")
            .into_iter()
            .map(|directory| directory.node_id)
            .collect()
    }

    #[test]
    fn an_unreadable_directory_is_listed_live_and_named_where_it_is_missing() {
        // `/a/b` could not be read; record 9 has no place in the tree.
        let index = index(&[("dir-b", "/a/b"), ("ntfs:part:0:9", "")]);
        assert_eq!(
            unreadable(&index, None).expect("unreadable")[1],
            UnreadableDirectory {
                volume_key: "part:0".into(),
                path: "/a/b".into(),
                node_id: "dir-b".into(),
                error: "no clusters".into(),
            }
        );
        assert_eq!(named(&index, None), ["ntfs:part:0:9", "dir-b"]);
        assert_eq!(named(&index, Some(&["dir-a"])), ["ntfs:part:0:9", "dir-b"]);
        assert_eq!(named(&index, Some(&["dir-b"])), ["ntfs:part:0:9", "dir-b"]);
        assert_eq!(named(&index, Some(&["dir-c"])), ["ntfs:part:0:9"]);
        // A search of single files reads no directory.
        assert!(named(&index, Some(&[])).is_empty());

        // Not covered: the caller lists it live. Its siblings are.
        assert!(children(&index, "dir-b").expect("children").is_none());
        assert!(children_page(&index, "dir-b", None, None)
            .expect("page")
            .is_none());
        assert_eq!(
            children(&index, "dir-a")
                .expect("children")
                .map(|rows| rows.len()),
            Some(1)
        );
        let counts = child_counts(&index, &["dir-a".into(), "dir-b".into()]).expect("counts");
        assert_eq!(counts.keys().collect::<Vec<_>>(), ["dir-a"]);
        // What it holds is unknown, so nothing above it passes for empty.
        for (id, expected) in [("dir-a", None), ("dir-b", None), ("dir-c", Some(true))] {
            assert_eq!(
                subtree_has_file(&index, id).expect("subtree"),
                expected,
                "{id}"
            );
        }
    }

    #[test]
    fn an_unreadable_top_level_covers_nothing() {
        let index = index(&[("part:0", "")]);
        assert_eq!(named(&index, None), ["part:0"]);
        assert!(named(&index, Some(&["dir-c"])).is_empty());
        for parent in ["part:0", "dir-a"] {
            assert_eq!(
                children(&index, parent).expect("children").is_some(),
                parent == "dir-a"
            );
        }
        let page = |parent_id| {
            flat_page(
                &index,
                &FlatPageQuery {
                    volume_key: "part:0",
                    parent_id,
                    filter: &FlatFileFilter::default(),
                    sort: FlatSort {
                        key: None,
                        desc: false,
                    },
                    skip: 0,
                    limit: 10,
                    force_window: false,
                    window_floor: 0,
                },
            )
            .expect("flat page")
        };
        // Asked for itself it is listed live; as a part of the evidence the
        // page says what it lacks.
        assert!(page("part:0").is_none());
        assert_eq!(page("").expect("page").unreadable.len(), 1);
    }
}
