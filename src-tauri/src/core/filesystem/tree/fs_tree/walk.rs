//! Filesystem session walk operations.
//!
//! A walk goes on past a directory it cannot list and returns the live ones
//! it had to leave out, so that its caller can say what its result lacks.
use super::*;
use crate::core::filesystem::tree::unreadable::{UnreadableDirectories, UnreadableDirectory};

/// A walk in progress.
struct Walk<'w, F> {
    visit: &'w mut F,
    prune: &'w dyn Fn(&FsNode) -> bool,
    /// Directories visited so far. Directory hardlinks and cycles are neither
    /// descended into nor emitted twice, so stats and scans do not
    /// double-count a directory reachable through multiple parents.
    visited: HashSet<String>,
    unreadable: UnreadableDirectories,
}

impl<'a> FsSession<'a> {
    /// Stream-walk the whole tree using this walker's cached `children`,
    /// invoking `visit` per node. Return `Ok(false)` from `visit` to stop
    /// early (how a cancellable search aborts enumeration promptly). Every
    /// directory listing reuses the cached volume handle, so enumerating a
    /// large NTFS/ext4 tree opens each volume once rather than once per
    /// directory.
    pub fn walk_visit<F>(&mut self, visit: &mut F) -> anyhow::Result<UnreadableDirectories>
    where
        F: FnMut(&FsWalkEntry) -> anyhow::Result<bool>,
    {
        self.walk_visit_from("", visit)
    }

    /// Like [`Self::walk_visit`] but rooted at `start_id`'s children rather
    /// than the image root. An empty `start_id` walks the whole image. Used by
    /// the mactime timeline export to scope a body-file to one subtree. A
    /// start that cannot be listed is an error.
    pub fn walk_visit_from<F>(
        &mut self,
        start_id: &str,
        visit: &mut F,
    ) -> anyhow::Result<UnreadableDirectories>
    where
        F: FnMut(&FsWalkEntry) -> anyhow::Result<bool>,
    {
        self.walk_visit_from_pruned(start_id, visit, &no_prune)
    }

    /// Like [`Self::walk_visit_from`] but starts from a caller-supplied root
    /// node and visits that node before its descendants. Used when the caller
    /// already resolved the logical directory node and wants the root included
    /// in aggregate accounting.
    pub fn walk_visit_subtree<F>(
        &mut self,
        root: FsNode,
        visit: &mut F,
    ) -> anyhow::Result<UnreadableDirectories>
    where
        F: FnMut(&FsWalkEntry) -> anyhow::Result<bool>,
    {
        let mut walk = Walk {
            visit,
            prune: &no_prune,
            visited: HashSet::new(),
            unreadable: UnreadableDirectories::default(),
        };
        self.walk_visit_node(&mut walk, root, "", true)?;
        Ok(walk.unreadable)
    }

    /// Like [`Self::walk_visit_from`] but never descends into a directory for
    /// which `prune` returns `true` — the directory node itself is still
    /// visited, only its subtree is skipped.
    pub fn walk_visit_from_pruned<F>(
        &mut self,
        start_id: &str,
        visit: &mut F,
        prune: &dyn Fn(&FsNode) -> bool,
    ) -> anyhow::Result<UnreadableDirectories>
    where
        F: FnMut(&FsWalkEntry) -> anyhow::Result<bool>,
    {
        let mut walk = Walk {
            visit,
            prune,
            visited: HashSet::new(),
            unreadable: UnreadableDirectories::default(),
        };
        for node in self.children(start_id)? {
            if !self.walk_visit_node(&mut walk, node, "", true)? {
                break;
            }
        }
        Ok(walk.unreadable)
    }

    /// Visits `node` and everything below it. `live` says that no directory
    /// above it is deleted. `false` ends the walk.
    fn walk_visit_node<F>(
        &mut self,
        walk: &mut Walk<'_, F>,
        node: FsNode,
        parent_path: &str,
        live: bool,
    ) -> anyhow::Result<bool>
    where
        F: FnMut(&FsWalkEntry) -> anyhow::Result<bool>,
    {
        let path = format!("{parent_path}/{}", node.name);
        let is_dir = node.kind == NodeKind::Dir;
        // Files remain leaves and are emitted for every directory entry.
        if is_dir && !walk.visited.insert(node.id.clone()) {
            return Ok(true);
        }
        let entry = FsWalkEntry { node, path };
        if !(walk.visit)(&entry)? {
            return Ok(false);
        }
        if !is_dir || (walk.prune)(&entry.node) {
            return Ok(true);
        }
        let FsWalkEntry { node, path } = entry;
        let live = live && !node.deleted;
        let children = match self.children(&node.id) {
            Ok(children) => children,
            Err(err) => {
                tracing::debug!("skip unreadable directory {}: {err:#}", node.id);
                // What is left of a deleted directory often cannot be listed.
                if live {
                    walk.unreadable.push(UnreadableDirectory {
                        volume_key: String::new(),
                        path,
                        node_id: node.id,
                        error: format!("{err:#}"),
                    });
                }
                return Ok(true);
            }
        };
        for child in children {
            if !self.walk_visit_node(walk, child, &path, live)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
