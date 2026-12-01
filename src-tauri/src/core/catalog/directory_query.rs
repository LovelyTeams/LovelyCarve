//! Directory filtering, sorting and stable keyset pages, shared by indexed
//! and live sources: [`memory_page`] defines a page, and a volume index
//! answers the same page from its columns
//! (`core::catalog::volume_index::indexed_page`).
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::HashSet;
use {
    crate::core::catalog::flat_query::{node_filter_keeps, FlatFileFilter, FlatSort, FlatSortKey},
    crate::core::catalog::volume_index::{parent_key, NodePage},
    crate::core::filesystem::docker::host_docker::{parse_host_docker_id, HostDockerNodeId},
    crate::core::filesystem::tree::fs_tree::{FsNode, FsWalkEntry, NodeKind},
};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DirectoryQuery {
    pub filter: FlatFileFilter,
    pub sort: Option<FlatSortKey>,
    pub descending: bool,
    /// The list's "hide empty directories" toggle: leave out child directories
    /// whose whole subtree holds no file, in both the page and its total.
    /// Directories the source cannot judge stay visible.
    pub hide_empty_dirs: bool,
}

impl DirectoryQuery {
    /// Whether a page under `parent` drops empty directories. The image root
    /// lists partitions and is never filtered.
    pub fn hides_empty_dirs_under(&self, parent: &str) -> bool {
        self.hide_empty_dirs && parent_key(parent) != "root"
    }
    fn order(&self) -> FlatSort {
        FlatSort {
            key: Some(self.sort.unwrap_or(FlatSortKey::Name)),
            desc: self.descending,
        }
    }
    fn compare(&self, left: &FsWalkEntry, right: &FsWalkEntry) -> Ordering {
        (left.node.kind != NodeKind::Dir)
            .cmp(&(right.node.kind != NodeKind::Dir))
            .then_with(|| self.order().compare(left, right))
    }
    fn keeps(&self, node: &FsNode) -> bool {
        let mut filter = self.filter.clone();
        if node.kind != NodeKind::File {
            filter.extensions.clear();
            filter.other_category_exts.clear();
        }
        if node.kind == NodeKind::Dir
            && (filter.size_ge.is_some() || filter.size_le.is_some() || filter.size_mod.is_some())
        {
            return false;
        }
        node_filter_keeps(&walk(node.clone()), &filter)
    }
}
fn walk(node: FsNode) -> FsWalkEntry {
    FsWalkEntry {
        path: format!("/{}", node.name),
        node,
    }
}

/// A Docker container root stays visible as a navigation and mount entry,
/// even before its layers are composed.
pub(crate) fn is_docker_container_root(id: &str) -> bool {
    matches!(
        parse_host_docker_id(id),
        Some(HostDockerNodeId::Container { path, .. }) if path.is_empty()
    )
}

/// The child directories of a memory page whose emptiness is worth judging:
/// a walk never descends into a deleted directory, so no source can call one
/// empty, and Docker container roots always stay visible.
pub fn empty_dir_candidates(nodes: &[FsNode]) -> Vec<String> {
    nodes
        .iter()
        .filter(|node| {
            node.kind == NodeKind::Dir && !node.deleted && !is_docker_container_root(&node.id)
        })
        .map(|node| node.id.clone())
        .collect()
}
pub(crate) fn decode(cursor: Option<&str>) -> anyhow::Result<Option<FsNode>> {
    cursor
        .map(|cursor| {
            anyhow::ensure!(cursor.len() <= 65536, "目录分页游标过长");
            Ok(serde_json::from_str(cursor)?)
        })
        .transpose()
}
pub(crate) fn finish(
    mut items: Vec<FsNode>,
    total: usize,
    limit: usize,
) -> anyhow::Result<NodePage> {
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = if more {
        items.last().map(serde_json::to_string).transpose()?
    } else {
        None
    };
    Ok(NodePage {
        items,
        next_cursor,
        total: Some(total),
        truncated: false,
    })
}

/// One page of an in-memory listing. `hidden_dirs` holds the directories the
/// caller judged empty for [`DirectoryQuery::hide_empty_dirs`] (empty when the
/// toggle is off); they leave both the page and the total.
pub fn memory_page(
    mut nodes: Vec<FsNode>,
    query: &DirectoryQuery,
    hidden_dirs: &HashSet<String>,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<NodePage> {
    nodes.retain(|node| {
        query.keeps(node) && !(node.kind == NodeKind::Dir && hidden_dirs.contains(&node.id))
    });
    let mut nodes: Vec<_> = nodes.into_iter().map(walk).collect();
    nodes.sort_by(|left, right| query.compare(left, right));
    let total = nodes.len();
    let cursor = decode(cursor)?.map(walk);
    let start = cursor.map_or_default(|cursor| {
        nodes.partition_point(|node| query.compare(node, &cursor) != Ordering::Greater)
    });
    finish(
        nodes
            .into_iter()
            .skip(start)
            .take(limit + 1)
            .map(|entry| entry.node)
            .collect(),
        total,
        limit,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::tree::fs_tree::Mactb;

    #[test]
    fn empty_directory_rules_spare_the_root_and_docker_containers() {
        let query = DirectoryQuery {
            hide_empty_dirs: true,
            ..Default::default()
        };
        assert!(query.hides_empty_dirs_under("part:0"));
        assert!(!query.hides_empty_dirs_under("root"));
        assert!(!query.hides_empty_dirs_under(""));
        assert!(!DirectoryQuery::default().hides_empty_dirs_under("part:0"));
        let dir = |id: &str, deleted: bool| FsNode {
            id: id.into(),
            name: id.into(),
            parent_id: None,
            kind: NodeKind::Dir,
            size: 0,
            deleted,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        };
        let nodes = [
            dir("plain", false),
            dir("removed", true),
            dir("host-docker:abc:", false),
            dir("host-docker:abc:2f657463", false),
        ];
        assert_eq!(
            empty_dir_candidates(&nodes),
            vec!["plain".to_string(), "host-docker:abc:2f657463".to_string()]
        );
    }
}
