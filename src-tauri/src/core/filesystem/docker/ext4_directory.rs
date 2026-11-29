//! Name lookups in the Ext4 directories of a Docker data root.
//!
//! Discovery and layer composition resolve single names inside directories
//! that grow with the host: `overlay2/` holds one directory per layer,
//! `overlay2/l/` one link per layer and `image/overlay2/layerdb/mounts/` one
//! directory per container. Listing them through `Ext4Volume::children` reads
//! every child inode for each lookup, so a directory is read once here (its
//! entries only) and a lookup reads just the inode it returns.

use std::collections::HashMap;

use anyhow::Result;

use crate::core::filesystem::tree::fs_tree::{FsNode, NodeKind};
use crate::core::filesystem::volumes::ext4::{Ext4DirEntry, Ext4Volume};

/// The entries of one directory, by name.
pub(in crate::core) struct Ext4Directory {
    inode: u64,
    entries: HashMap<String, Vec<Ext4DirEntry>>,
}

impl Ext4Directory {
    pub(in crate::core) fn read(volume: &Ext4Volume, inode: u64) -> Result<Self> {
        let mut entries: HashMap<String, Vec<Ext4DirEntry>> = HashMap::new();
        for entry in volume.dir_entries(inode)? {
            entries.entry(entry.name.clone()).or_default().push(entry);
        }
        Ok(Self { inode, entries })
    }

    /// The live node named `name`, built like `Ext4Volume::children` lists it.
    /// Entries whose inode cannot be read or is marked deleted are skipped.
    pub(in crate::core) fn node(&self, volume: &Ext4Volume, name: &str) -> Option<FsNode> {
        self.entries.get(name)?.iter().find_map(|entry| {
            let inode = volume.read_inode(entry.inode).ok()?;
            let node = volume.node_from_inode(
                self.inode,
                entry.inode,
                &entry.name,
                entry.file_type,
                &inode,
            );
            (!node.deleted).then_some(node)
        })
    }

    /// The inode of the live directory named `name`.
    pub(in crate::core) fn directory(&self, volume: &Ext4Volume, name: &str) -> Option<u64> {
        self.node(volume, name)
            .filter(|node| node.kind == NodeKind::Dir)
            .and_then(|node| node.inode)
    }
}

/// Resolve `components` below `start_inode`. Every component but the last must
/// be a live directory; the last may be any kind.
pub(in crate::core) fn find_node(
    volume: &Ext4Volume,
    start_inode: u64,
    components: &[&str],
) -> Result<Option<FsNode>> {
    let Some((last, parents)) = components.split_last() else {
        return Ok(None);
    };
    let mut parent = start_inode;
    for component in parents {
        match Ext4Directory::read(volume, parent)?.directory(volume, component) {
            Some(inode) => parent = inode,
            None => return Ok(None),
        }
    }
    Ok(Ext4Directory::read(volume, parent)?.node(volume, last))
}
