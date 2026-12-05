//! What lies at one path of a view.

use std::iter;

use super::{join, Located, Mount};
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};

/// A node of a volume and its path inside that volume.
#[derive(Clone, Debug)]
pub(super) struct Layer {
    pub node: FsNode,
    /// See [`Located::Node`].
    pub live: bool,
    root: String,
    root_path: String,
}

impl Layer {
    /// The directory `mount` shows at `stack`.
    pub fn mounted(mount: &Mount, stack: &[String]) -> Self {
        Self {
            node: FsNode {
                id: mount.node.clone(),
                name: stack.last().cloned().unwrap_or_default(),
                parent_id: None,
                kind: NodeKind::Dir,
                size: 0,
                deleted: false,
                inode: None,
                timestamps: Mactb::default(),
                link_target: None,
                has_snapshot: false,
            },
            live: true,
            root: mount.root.clone(),
            root_path: mount.node_path.clone(),
        }
    }

    /// `node`, an entry of this directory.
    pub fn child(&self, node: FsNode) -> Self {
        Self {
            live: self.live && !node.deleted,
            root: self.root.clone(),
            root_path: join(&self.root_path, &node.name),
            node,
        }
    }
}

/// One node, or the directories several mounts lay over each other.
#[derive(Clone, Debug)]
pub(super) struct Position {
    top: Layer,
    /// Directories under `top`, which is one then.
    under: Vec<Layer>,
}

impl Position {
    /// The position the entries of one name make up, in mount order: the first
    /// one, with the directories below it when it is one itself. `None` without
    /// entries.
    pub fn of(found: impl IntoIterator<Item = Layer>) -> Option<Self> {
        let mut found = found.into_iter();
        let top = found.next()?;
        let under = if top.node.kind == NodeKind::Dir {
            found
                .filter(|layer| layer.node.kind == NodeKind::Dir)
                .collect()
        } else {
            Vec::new()
        };
        Some(Self { top, under })
    }

    pub fn layers(&self) -> impl Iterator<Item = &Layer> {
        iter::once(&self.top).chain(&self.under)
    }

    /// The topmost node.
    pub fn node(&self) -> &FsNode {
        &self.top.node
    }

    pub fn located(self) -> Located {
        Located::Node {
            node: Box::new(self.top.node),
            live: self.top.live,
            root: self.top.root,
            root_path: self.top.root_path,
        }
    }
}
