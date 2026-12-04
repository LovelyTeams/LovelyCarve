//! The live directories a view could not list. An analyzer goes on without
//! what they hold, so its run has to say which they were.

use std::collections::HashSet;

/// A live directory of a view whose entries could not be read.
#[derive(Clone, Debug, PartialEq)]
pub struct UnlistedDirectory {
    /// Its path in the view, `/` for the root.
    pub path: String,
    /// `None` when no view path leads to it.
    pub node_id: Option<String>,
    pub error: String,
}

/// Keeps each directory once, whichever calls met it.
#[derive(Default)]
pub(super) struct UnlistedDirectories {
    /// Every directory so far, by node id or else by path.
    known: HashSet<String>,
    untaken: Vec<UnlistedDirectory>,
}

impl UnlistedDirectories {
    pub fn push(&mut self, directory: UnlistedDirectory) {
        let key = directory.node_id.as_ref().unwrap_or(&directory.path);
        if self.known.insert(key.clone()) {
            self.untaken.push(directory);
        }
    }

    /// The directories met since the last call.
    pub fn take(&mut self) -> Vec<UnlistedDirectory> {
        std::mem::take(&mut self.untaken)
    }
}
