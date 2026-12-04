//! scope implementation.
use std::collections::HashMap;
use std::ops::ControlFlow;

use super::*;
use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;

// ── Scope resolution ──

/// Parse encoding labels. An empty list selects all encodings.
pub fn resolve_encodings(labels: &[String]) -> anyhow::Result<Vec<SearchEncoding>> {
    if labels.is_empty() {
        return Ok(SearchEncoding::ALL.to_vec());
    }
    let mut encodings = Vec::new();
    for label in labels {
        let encoding = SearchEncoding::from_label(label)
            .ok_or_else(|| anyhow::anyhow!(Failure::invalid_input(format!("未知编码：{label}"))))?;
        if !encodings.contains(&encoding) {
            encodings.push(encoding);
        }
    }
    // Normalize to ALL priority order, which determines deduplication across encodings.
    Ok(SearchEncoding::ALL
        .iter()
        .copied()
        .filter(|encoding| encodings.contains(encoding))
        .collect())
}

/// Resolve host Docker container files to underlying volume nodes. Return `None` for other nodes.
/// If mapping a container file fails, keep its original node so the session's Docker resolver can
/// still read it. A read failure is counted as such.
pub(super) fn host_docker_read_id(image: &Arc<EvidenceSession>, node_id: &str) -> Option<String> {
    let id = host_docker::parse_host_docker_id(node_id)?;
    match host_docker::source_file_id(image, &id) {
        Ok(source_id) => Some(source_id),
        Err(err) => {
            tracing::debug!("global_search: unresolved Docker file {node_id}: {err:#}");
            None
        }
    }
}

/// Every source of the search scope, collected, and their count.
#[cfg(test)]
pub(super) fn resolve_sources(
    params: &GlobalSearchParams<'_>,
) -> anyhow::Result<(Vec<ScanSource>, u64)> {
    let mut sources: Vec<ScanSource> = Vec::new();
    let _gaps = for_each_source(params, &mut |source| {
        sources.push(source);
        true
    })?;
    let files_total = sources.len() as u64;
    Ok((sources, files_total))
}

/// Resolve the search scope into sources and hand each to `emit`, in row
/// order; `emit` returns `false` to stop early. File rows come from the
/// current index of every volume the ledger lists, unallocated space from the
/// partitions' virtual nodes. The caller plans and scans the sources as they
/// arrive, so a whole volume's rows are never held at once. Returns what the
/// scope lacks because the indexes do.
pub(super) fn for_each_source(
    params: &GlobalSearchParams<'_>,
    emit: &mut dyn FnMut(ScanSource) -> bool,
) -> anyhow::Result<IndexGaps> {
    let options = params.options;

    let tag_allowed: Option<HashSet<String>> = if options.scope.tags.is_empty() {
        None
    } else {
        let tags = tag_store::load(params.case_dir, params.image_id)?;
        Some(
            tags.into_iter()
                .filter(|(_, tag)| options.scope.tags.contains(tag))
                .map(|(node_id, _)| node_id)
                .collect(),
        )
    };

    // A published index never changes: it is opened read-only, and no writer
    // is waited for.
    let volumes = indexed_volumes(params.case_dir, params.image_id)?;
    let mut gaps = IndexGaps {
        unindexed: unindexed_volumes(params.image, &volumes),
        ..IndexGaps::default()
    };
    let mut indexes: Vec<(IndexedVolume, IndexReader)> = Vec::with_capacity(volumes.len());
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        indexes.push((volume, index));
    }
    // A partition scope names volume indexes by their key. A partition's index
    // holds the logical volumes inside it, so `part:N` covers them; one logical
    // volume alone is a tree-node scope, its subtree in that index.
    let in_scope = |volume_key: &str| {
        options.scope.partitions.is_empty()
            || options
                .scope
                .partitions
                .iter()
                .any(|selected| selected == volume_key)
    };

    // A tree-node scope: every item is located in the volume that holds it,
    // a file as that one node, a directory as everything below it.
    let mut tree_scopes: HashMap<String, FileScope> = HashMap::new();
    for node_or_path in &options.scope.tree_nodes {
        resolve_tree_node(&indexes, node_or_path, &mut tree_scopes)?;
    }
    let tree_scoped = !options.scope.tree_nodes.is_empty();

    // A scope of single files lacks nothing but the files no index has, which
    // only a tag scope can name.
    gaps.unindexed.retain(|volume| {
        let directories = |scope: &FileScope| !scope.directories.is_empty();
        in_scope(volume)
            && (!tree_scoped || tree_scopes.get(volume.as_str()).is_some_and(directories))
    });
    if let Some(tagged) = tag_allowed.as_ref().filter(|_| !gaps.unindexed.is_empty()) {
        let mut indexed = true;
        for node_id in tagged {
            indexed &= locate(&indexes, node_id)?.is_some();
        }
        if indexed {
            gaps.unindexed.clear();
        }
    }

    for (volume, index) in &indexes {
        if !in_scope(&volume.volume_key) {
            continue;
        }
        let tree_scope = tree_scopes.get(&volume.volume_key);
        if tree_scoped && tree_scope.is_none() {
            // No item of the scope lies in this volume.
            continue;
        }
        // A tag scope names the files themselves.
        if tag_allowed.is_none() {
            let below = tree_scope.map(|scope| scope.directories.as_slice());
            gaps.unreadable
                .extend(volume_index::unreadable(index, below)?);
        }
        let flow = volume_index::visit_files(index, tree_scope, &mut |file| {
            if file.deleted && !options.search_deleted {
                return Ok(ControlFlow::Continue(()));
            }
            // A tag scope keeps only the nodes carrying a chosen tag.
            if tag_allowed
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(file.nid))
            {
                return Ok(ControlFlow::Continue(()));
            }
            let source = ScanSource {
                node_id: file.nid.to_string(),
                read_id: host_docker_read_id(params.image, file.nid),
                name: file.name.to_string(),
                size_bytes: file.size,
                path: file.path.to_string(),
                volume_key: volume.volume_key.clone(),
                source_kind: "file",
            };
            Ok(if emit(source) {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            })
        })?;
        if flow.is_break() {
            return Ok(gaps);
        }
    }

    // Include unallocated physical space for whole-image or partition scopes. Skip it for tag and
    // tree-node scopes.
    let empty_space_enabled =
        options.search_empty_space && options.scope.tags.is_empty() && !tree_scoped;
    if empty_space_enabled {
        for partition in &params.image.partitions {
            let part_key = format!("part:{}", partition.id);
            if !in_scope(&part_key) {
                continue;
            }
            for node in fs_unalloc_nodes(params.image, partition) {
                if node.size == 0 {
                    continue;
                }
                let source = ScanSource {
                    node_id: node.id,
                    read_id: None,
                    name: node.name.clone(),
                    size_bytes: node.size,
                    path: node.name.clone(),
                    volume_key: part_key.clone(),
                    source_kind: "unallocated",
                };
                if !emit(source) {
                    return Ok(gaps);
                }
            }
        }
        for node in disk_gap_nodes(params.image) {
            if node.size == 0 {
                continue;
            }
            let source = ScanSource {
                node_id: node.id,
                read_id: None,
                name: node.name.clone(),
                size_bytes: node.size,
                path: node.name.clone(),
                volume_key: String::new(),
                source_kind: "diskgap",
            };
            if !emit(source) {
                return Ok(gaps);
            }
        }
    }

    Ok(gaps)
}

/// The indexed volume that holds a node, and the node's row there. The node is
/// given by its id or by its path within a volume starting with `/`, compared
/// without case; when several volumes have the path, the first in volume key
/// order.
fn locate<'a>(
    indexes: &'a [(IndexedVolume, IndexReader)],
    node_or_path: &str,
) -> anyhow::Result<Option<(&'a IndexedVolume, NodeRow)>> {
    for (volume, index) in indexes {
        let row = if node_or_path.starts_with('/') {
            volume_index::node_row_by_path(index, node_or_path)?
        } else {
            volume_index::node_row(index, node_or_path)?
        };
        if let Some(row) = row {
            return Ok(Some((volume, row)));
        }
    }
    Ok(None)
}

/// Adds one item of a tree-node scope, a ticked node or a typed path, to the
/// scope of the volume that holds it: a file as itself, anything else as a
/// directory. Every indexed volume is looked at: an item on a volume outside
/// the partition scope is simply not scanned. An item no volume holds is an
/// error, since the ticks come from this tree and a miss means the index is
/// out of date.
pub(super) fn resolve_tree_node(
    indexes: &[(IndexedVolume, IndexReader)],
    node_or_path: &str,
    tree_scopes: &mut HashMap<String, FileScope>,
) -> anyhow::Result<()> {
    let Some((volume, row)) = locate(indexes, node_or_path)? else {
        anyhow::bail!("树节点不在文件索引中（索引可能已过期）：{node_or_path}");
    };
    let scope = tree_scopes.entry(volume.volume_key.clone()).or_default();
    if row.kind == "file" {
        scope.files.insert(row.nid);
    } else {
        scope.directories.push(row.nid);
    }
    Ok(())
}
