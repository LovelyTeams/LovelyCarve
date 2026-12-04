//! OverlayFS layer composition for Docker containers found inside disk
//! images: overlay2 graph-driver layers or containerd overlayfs snapshots,
//! merged with the same whiteout and opaque-directory rules.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::core::common::error::Failure;
use crate::core::filesystem::docker::ext4_directory::Ext4Directory;
use crate::core::filesystem::docker::host_docker::{
    container_node_id, ContainerLayers, HostDockerContainer,
};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{FsNode, NodeKind};
use crate::core::filesystem::volumes::ext4::{open_ext4_in_session, Ext4Inode, Ext4Volume};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MergedEntry {
    source_node: FsNode,
}

/// The merged view of one container: every visible path and the host-side
/// node that provides it. The child index is derived from the paths, so a
/// persisted mapping carries only the entries.
#[derive(Debug, Serialize, Deserialize)]
#[serde(from = "StoredContainerFs")]
pub struct MergedContainerFs {
    entries: BTreeMap<String, MergedEntry>,
    #[serde(skip_serializing)]
    children: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct StoredContainerFs {
    entries: BTreeMap<String, MergedEntry>,
}

impl From<StoredContainerFs> for MergedContainerFs {
    fn from(stored: StoredContainerFs) -> Self {
        Self::new(stored.entries)
    }
}

impl MergedContainerFs {
    fn new(entries: BTreeMap<String, MergedEntry>) -> Self {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for path in entries.keys() {
            children
                .entry(parent_path(path))
                .or_default()
                .push(path.clone());
        }
        Self { entries, children }
    }

    pub(crate) fn entry_count(&self) -> u64 {
        self.entries.len() as u64
    }

    pub(crate) fn walk_entries(
        &self,
        container_id: &str,
    ) -> impl Iterator<Item = (String, String, FsNode)> + '_ {
        let container_id = container_id.to_owned();
        self.entries.iter().map(move |(path, entry)| {
            let parent = container_node_id(&container_id, &parent_path(path));
            let mut node = entry.source_node.clone();
            node.id = container_node_id(&container_id, path);
            node.parent_id = Some(parent.clone());
            node.deleted = false;
            (parent, path.clone(), node)
        })
    }

    pub fn children(&self, container_id: &str, path: &str) -> Result<Vec<FsNode>> {
        let normalized = normalize_path(path);
        let child_paths = self.children.get(&normalized).cloned().unwrap_or_default();
        let mut nodes = child_paths
            .into_iter()
            .filter_map(|child_path| {
                self.entries.get(&child_path).map(|entry| {
                    let mut node = entry.source_node.clone();
                    node.id = container_node_id(container_id, &child_path);
                    node.parent_id = Some(container_node_id(container_id, &normalized));
                    node.deleted = false;
                    node
                })
            })
            .collect::<Vec<_>>();
        nodes.sort_by(|left, right| {
            let left_rank = usize::from(left.kind != NodeKind::Dir);
            let right_rank = usize::from(right.kind != NodeKind::Dir);
            left_rank
                .cmp(&right_rank)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(nodes)
    }

    pub fn source_node(&self, path: &str) -> Option<&FsNode> {
        self.entries
            .get(&normalize_path(path))
            .map(|entry| &entry.source_node)
    }
}

pub(crate) fn compose(
    image: &Arc<EvidenceSession>,
    container: &HostDockerContainer,
) -> Result<MergedContainerFs> {
    let volume = open_ext4_in_session(image, container.source)?;
    let layers = match &container.layers {
        ContainerLayers::Overlay2 {
            docker_root_inode,
            mount_id,
            init_id,
            lower_references,
        } => overlay2_diffs(
            &volume,
            *docker_root_inode,
            mount_id,
            init_id.as_deref(),
            lower_references,
        )?,
        ContainerLayers::Containerd {
            snapshots_inode,
            snapshot_ids,
        } => snapshot_diffs(&volume, *snapshots_inode, snapshot_ids)?,
    };

    let mut entries = BTreeMap::new();
    for (layer, diff_inode) in &layers {
        apply_layer(&volume, *diff_inode, &mut entries)
            .with_context(|| format!("apply {layer}"))?;
    }

    // Docker bind-mounts these three container-specific files over the init
    // layer placeholders. Project the actual host-side bytes into the virtual
    // container view so previews match what the process saw.
    for (path, node) in &container.runtime_files {
        replace_entry(&mut entries, path, node.clone());
    }
    Ok(MergedContainerFs::new(entries))
}

/// The overlay2 `diff` directories of a container, bottom layer first, each
/// with a label for errors.
fn overlay2_diffs(
    volume: &Ext4Volume,
    docker_root_inode: u64,
    mount_id: &str,
    init_id: Option<&str>,
    lower_references: &[String],
) -> Result<Vec<(String, u64)>> {
    let store = LayerStore::read(volume, docker_root_inode)?;
    let mut layer_ids = store.lower_layer_ids(lower_references)?;
    layer_ids.reverse();
    if let Some(init_id) = init_id {
        if !layer_ids.iter().any(|layer_id| layer_id == init_id) {
            layer_ids.push(init_id.to_string());
        }
    }
    layer_ids.push(mount_id.to_string());
    let mut seen = HashSet::new();
    layer_ids.retain(|layer_id| seen.insert(layer_id.clone()));
    layer_ids
        .into_iter()
        .map(|layer_id| {
            let diff = store.diff_inode(&layer_id)?;
            Ok((format!("overlay2 layer {layer_id}"), diff))
        })
        .collect()
}

/// The `fs` directories of a container's containerd snapshots, bottom layer
/// first. The snapshotter's `snapshots` directory holds one entry per
/// snapshot on the host and is read once.
fn snapshot_diffs(
    volume: &Ext4Volume,
    snapshots_inode: u64,
    snapshot_ids: &[u64],
) -> Result<Vec<(String, u64)>> {
    let snapshots = Ext4Directory::read(volume, snapshots_inode)?;
    snapshot_ids
        .iter()
        .map(|snapshot_id| {
            let missing = || {
                anyhow!(Failure::not_found(format!(
                    "containerd snapshot directory not found: {snapshot_id}"
                )))
            };
            let directory = snapshots
                .directory(volume, &snapshot_id.to_string())
                .ok_or_else(missing)?;
            let fs = Ext4Directory::read(volume, directory)?
                .directory(volume, "fs")
                .ok_or_else(missing)?;
            Ok((format!("containerd snapshot {snapshot_id}"), fs))
        })
        .collect()
}

/// `overlay2/`, one directory per layer on the whole host, read once per
/// composition instead of once per layer lookup.
struct LayerStore<'a> {
    volume: &'a Ext4Volume,
    layers: Option<Ext4Directory>,
}

impl<'a> LayerStore<'a> {
    fn read(volume: &'a Ext4Volume, docker_root_inode: u64) -> Result<Self> {
        let layers = Ext4Directory::read(volume, docker_root_inode)?
            .directory(volume, "overlay2")
            .map(|inode| Ext4Directory::read(volume, inode))
            .transpose()?;
        Ok(Self { volume, layers })
    }

    fn layer_directory(&self, name: &str) -> Option<u64> {
        self.layers.as_ref()?.directory(self.volume, name)
    }

    /// Layer ids of the `lower` file's references, top first. `l/<short>`
    /// references resolve through the links in `overlay2/l/`.
    fn lower_layer_ids(&self, references: &[String]) -> Result<Vec<String>> {
        let uses_links = references
            .iter()
            .any(|reference| reference.trim_matches('/').starts_with("l/"));
        let links = if uses_links {
            self.layer_directory("l")
                .map(|inode| Ext4Directory::read(self.volume, inode))
                .transpose()?
        } else {
            None
        };
        let mut layer_ids = Vec::with_capacity(references.len());
        for reference in references {
            let trimmed = reference.trim_matches('/');
            let layer_id = if let Some(link_name) = trimmed.strip_prefix("l/") {
                let link = links
                    .as_ref()
                    .and_then(|directory| directory.node(self.volume, link_name))
                    .ok_or_else(|| {
                        anyhow!(Failure::not_found(format!(
                            "overlay2 lower link not found: {reference}"
                        )))
                    })?;
                let target = link
                    .link_target
                    .as_deref()
                    .ok_or_else(|| anyhow!("overlay2 lower link has no target: {reference}"))?;
                layer_id_from_target(target).ok_or_else(|| {
                    anyhow!(Failure::corrupt(format!(
                        "invalid overlay2 lower link target: {target}"
                    )))
                })?
            } else {
                layer_id_from_target(trimmed).unwrap_or_else(|| trimmed.to_string())
            };
            layer_ids.push(layer_id);
        }
        Ok(layer_ids)
    }

    fn diff_inode(&self, layer_id: &str) -> Result<u64> {
        let missing = || {
            anyhow!(Failure::not_found(format!(
                "overlay2 layer diff not found: {layer_id}"
            )))
        };
        let layer = self.layer_directory(layer_id).ok_or_else(missing)?;
        let diff = Ext4Directory::read(self.volume, layer)?
            .node(self.volume, "diff")
            .ok_or_else(missing)?;
        diff.inode
            .ok_or_else(|| anyhow!("overlay2 layer diff has no inode: {layer_id}"))
    }
}

fn layer_id_from_target(target: &str) -> Option<String> {
    let components = target
        .split('/')
        .filter(|component| !component.is_empty() && *component != "." && *component != "..")
        .collect::<Vec<_>>();
    let diff_index = components
        .iter()
        .position(|component| *component == "diff")?;
    diff_index
        .checked_sub(1)
        .and_then(|index| components.get(index))
        .map(|value| (*value).to_string())
}

/// Merge one layer's `diff` tree into `entries`. Each entry costs one inode
/// read; attributes are read only for inodes that carry any.
fn apply_layer(
    volume: &Ext4Volume,
    diff_inode: u64,
    entries: &mut BTreeMap<String, MergedEntry>,
) -> Result<()> {
    if is_opaque_directory(volume, &volume.read_inode(diff_inode)?)? {
        entries.clear();
    }
    let mut directories = vec![(String::new(), diff_inode)];
    while let Some((parent, directory_inode)) = directories.pop() {
        for entry in volume.dir_entries(directory_inode)? {
            // Like `Ext4Volume::children`, an entry whose inode cannot be read
            // is left out of the listing.
            let Ok(inode) = volume.read_inode(entry.inode) else {
                continue;
            };
            let node = volume.node_from_inode(
                directory_inode,
                entry.inode,
                &entry.name,
                entry.file_type,
                &inode,
            );
            if node.deleted {
                continue;
            }
            let path = join_path(&parent, &node.name);
            if is_whiteout(volume, &node, &inode)? {
                remove_path(entries, &path, true);
                continue;
            }
            if node.kind == NodeKind::Dir {
                if is_opaque_directory(volume, &inode)? {
                    remove_path(entries, &path, false);
                }
                replace_entry(entries, &path, node);
                directories.push((path, entry.inode));
            } else {
                replace_entry(entries, &path, node);
            }
        }
    }
    Ok(())
}

/// OverlayFS marks a removed lower path with a character device 0:0. Ext4
/// keeps a device number in `i_block[0]`, or in `i_block[1]` when it needs
/// the new encoding, so both words must be zero.
fn is_whiteout_device(inode: &Ext4Inode) -> bool {
    inode.mode & 0xF000 == 0x2000 && inode.block[..8].iter().all(|byte| *byte == 0)
}

fn is_whiteout(volume: &Ext4Volume, node: &FsNode, inode: &Ext4Inode) -> Result<bool> {
    if is_whiteout_device(inode) {
        return Ok(true);
    }
    if node.kind != NodeKind::File || node.size != 0 || !inode.may_have_xattrs() {
        return Ok(false);
    }
    Ok(volume
        .extended_attributes(inode.number)?
        .iter()
        .any(|attribute| attribute.name.ends_with(".overlay.whiteout")))
}

fn is_opaque_directory(volume: &Ext4Volume, inode: &Ext4Inode) -> Result<bool> {
    if !inode.may_have_xattrs() {
        return Ok(false);
    }
    Ok(volume
        .extended_attributes(inode.number)?
        .iter()
        .any(|attribute| {
            attribute.name.ends_with(".overlay.opaque")
                && attribute.value.first().copied() == Some(b'y')
        }))
}

fn replace_entry(entries: &mut BTreeMap<String, MergedEntry>, path: &str, source_node: FsNode) {
    if source_node.kind != NodeKind::Dir {
        remove_path(entries, path, false);
    }
    entries.insert(path.to_string(), MergedEntry { source_node });
}

/// Remove the descendants of `path` (and `path` itself with `include_exact`).
/// The descendants are one contiguous key range, so this costs O(removed ·
/// log n) instead of a pass over every merged entry.
fn remove_path(entries: &mut BTreeMap<String, MergedEntry>, path: &str, include_exact: bool) {
    if include_exact {
        entries.remove(path);
    }
    let prefix = format!("{}/", path.trim_end_matches('/'));
    let descendants = entries
        .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
        .map(|(candidate, _)| candidate)
        .take_while(|candidate| candidate.starts_with(&prefix))
        .cloned()
        .collect::<Vec<_>>();
    for descendant in descendants {
        entries.remove(&descendant);
    }
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("/{trimmed}")
    }
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        format!("/{name}")
    } else {
        format!("{}/{name}", parent.trim_end_matches('/'))
    }
}

fn parent_path(path: &str) -> String {
    let trimmed = path.trim_start_matches('/');
    match trimmed.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => format!("/{parent}"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::tree::fs_tree::Mactb;
    use crate::core::filesystem::volumes::ext4_raw::RawInode;

    fn node(name: &str, kind: NodeKind) -> FsNode {
        FsNode {
            id: format!("source:{name}"),
            name: name.to_string(),
            parent_id: None,
            kind,
            size: 1,
            deleted: false,
            inode: Some(1),
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        }
    }

    fn keys(entries: &BTreeMap<String, MergedEntry>) -> Vec<&str> {
        entries.keys().map(String::as_str).collect()
    }

    #[test]
    fn replacement_of_file_removes_lower_directory_children() {
        let mut entries = BTreeMap::new();
        replace_entry(&mut entries, "/etc", node("etc", NodeKind::Dir));
        replace_entry(&mut entries, "/etc/lower", node("lower", NodeKind::File));
        replace_entry(&mut entries, "/etc", node("etc", NodeKind::File));
        assert_eq!(entries.keys().cloned().collect::<Vec<_>>(), vec!["/etc"]);
        assert_eq!(
            entries.get("/etc").unwrap().source_node.kind,
            NodeKind::File
        );
    }

    #[test]
    fn opaque_removal_preserves_directory_itself() {
        let mut entries = BTreeMap::new();
        replace_entry(&mut entries, "/tmp", node("tmp", NodeKind::Dir));
        replace_entry(&mut entries, "/tmp/lower", node("lower", NodeKind::File));
        remove_path(&mut entries, "/tmp", false);
        assert!(entries.contains_key("/tmp"));
        assert!(!entries.contains_key("/tmp/lower"));
    }

    #[test]
    fn removal_drops_only_the_subtree_of_the_path() {
        let mut entries = BTreeMap::new();
        for path in [
            "/etc", "/etc-old", "/etc.d", "/etc/a", "/etc/a/b", "/etc0", "/etcx", "/usr",
        ] {
            replace_entry(&mut entries, path, node(path, NodeKind::Dir));
        }
        remove_path(&mut entries, "/etc", false);
        assert_eq!(
            keys(&entries),
            vec!["/etc", "/etc-old", "/etc.d", "/etc0", "/etcx", "/usr"]
        );
        remove_path(&mut entries, "/etc", true);
        assert_eq!(
            keys(&entries),
            vec!["/etc-old", "/etc.d", "/etc0", "/etcx", "/usr"]
        );
    }

    #[test]
    fn whiteout_device_needs_both_device_words_zero() {
        let inode = |mode: u16, block: [u8; 8]| {
            let mut bytes = vec![0u8; 256];
            bytes[..2].copy_from_slice(&mode.to_le_bytes());
            bytes[40..48].copy_from_slice(&block);
            RawInode::parse(12, &bytes).expect("raw inode")
        };
        assert!(is_whiteout_device(&inode(0x2000 | 0o644, [0; 8])));
        // Old encoding (`i_block[0]`) and new encoding (`i_block[1]`) devices.
        assert!(!is_whiteout_device(&inode(
            0x2000,
            [3, 1, 0, 0, 0, 0, 0, 0]
        )));
        assert!(!is_whiteout_device(&inode(
            0x2000,
            [0, 0, 0, 0, 0, 0x10, 0, 0]
        )));
        // A regular file with an empty block map is not a device.
        assert!(!is_whiteout_device(&inode(0x8000 | 0o644, [0; 8])));
    }

    #[test]
    fn stored_mapping_keeps_entries_and_rebuilds_children() {
        let mut entries = BTreeMap::new();
        replace_entry(&mut entries, "/etc", node("etc", NodeKind::Dir));
        replace_entry(&mut entries, "/etc/hosts", node("hosts", NodeKind::File));
        replace_entry(&mut entries, "/usr", node("usr", NodeKind::Dir));
        let merged = MergedContainerFs::new(entries);
        let json = serde_json::to_value(&merged).expect("serialize");
        assert!(json.get("children").is_none());
        let restored: MergedContainerFs = serde_json::from_value(json).expect("deserialize");
        assert_eq!(restored.children, merged.children);
        let names = |fs: &MergedContainerFs, path: &str| {
            fs.children("abc", path)
                .expect("children")
                .into_iter()
                .map(|node| node.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&restored, ""), vec!["etc", "usr"]);
        assert_eq!(names(&restored, "/etc"), vec!["hosts"]);
    }

    #[test]
    fn extracts_layer_id_from_overlay_link_target() {
        assert_eq!(
            layer_id_from_target("../abc123/diff"),
            Some("abc123".to_string())
        );
    }
}
