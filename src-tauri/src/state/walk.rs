//! Runtime walk state.
use crate::core::filesystem::tree::{fs_tree::FsWalkEntry, unreadable::UnreadableDirectories};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

/// A live flat-view cache entry contains all file rows below the query root when neither an index
/// nor snapshot is available, or rows stitched in for deleted-directory subtrees that an index does
/// not descend into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlatWalkKind {
    Subtree,
    DeletedSplice,
}

/// Materialized file rows from a live walk, with paths relative to the starting node. For stitched
/// rows, `deleted_dirs` tracks the deleted directory set. Invalidate and walk again when that set
/// changes.
pub struct FlatWalkRows {
    pub entries: Vec<FsWalkEntry>,
    pub truncated: bool,
    pub deleted_dirs: Vec<(String, String)>,
    /// The live directories whose rows are missing.
    pub unreadable: UnreadableDirectories,
}

/// Cache live flat-view rows by image ID, parent ID, and purpose. Without an index, paging,
/// sorting, and filtering from the same root can reuse the rows instead of walking the filesystem
/// again. Each entry can hold a whole volume, so retain two entries FIFO. Refreshing in the
/// frontend explicitly invalidates the corresponding entry.
#[derive(Default)]
pub struct FlatWalkCache {
    map: HashMap<(String, String, FlatWalkKind), Arc<FlatWalkRows>>,
    order: VecDeque<(String, String, FlatWalkKind)>,
}

impl FlatWalkCache {
    const MAX_ENTRIES: usize = 2;

    pub fn get(
        &self,
        image_id: &str,
        parent_id: &str,
        kind: FlatWalkKind,
    ) -> Option<Arc<FlatWalkRows>> {
        self.map
            .get(&(image_id.to_string(), parent_id.to_string(), kind))
            .cloned()
    }

    pub fn put(
        &mut self,
        image_id: &str,
        parent_id: &str,
        kind: FlatWalkKind,
        rows: Arc<FlatWalkRows>,
    ) {
        let key = (image_id.to_string(), parent_id.to_string(), kind);
        if self.map.insert(key.clone(), rows).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > Self::MAX_ENTRIES {
            if let Some(evicted) = self.order.pop_front() {
                self.map.remove(&evicted);
            }
        }
    }

    /// Drop every cached row for an unloaded image. One entry can hold the files of an entire
    /// volume.
    pub fn purge_image(&mut self, image_id: &str) {
        self.map
            .retain(|(cached_image, _, _), _| cached_image != image_id);
        self.order
            .retain(|(cached_image, _, _)| cached_image != image_id);
    }

    /// Invalidate all cached walks from one root after a manual refresh.
    pub fn invalidate(&mut self, image_id: &str, parent_id: &str) {
        let stale = |cached_image: &String, cached_parent: &String| {
            cached_image == image_id && cached_parent == parent_id
        };
        self.map
            .retain(|(cached_image, cached_parent, _), _| !stale(cached_image, cached_parent));
        self.order
            .retain(|(cached_image, cached_parent, _)| !stale(cached_image, cached_parent));
    }
}
