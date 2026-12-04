//! Live directories that could not be read, and how results report them.
//!
//! A reader that cannot list a directory fails with a reason. Walks go on
//! past it, so what they produce (an index, a listing of everything below a
//! directory, an export) lacks whatever the directory holds. Each of them
//! says which directories those were: an unreadable directory must not pass
//! for an empty one. Deleted directories are left out. What is left of them
//! often cannot be listed, and nothing claims to cover them.

use serde::{Deserialize, Serialize};

/// The most directories a result names. It counts all of them.
const MAX_NAMED: usize = 20;

/// A live directory whose entries could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadableDirectory {
    /// The volume `path` starts at; empty when it starts at the directory the
    /// operation began with.
    pub volume_key: String,
    /// `/…`, or empty for the place it starts at.
    pub path: String,
    /// The directory itself. No listing shows it when its own record is what
    /// could not be read.
    pub node_id: String,
    /// What the reader reported.
    pub error: String,
}

/// The live directories a result lacks: how many, and the first of them. A
/// result that lacks none is sent without the field.
#[must_use = "a result that lacks directories has to say so"]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadableDirectories {
    pub count: u64,
    /// At most 20.
    pub directories: Vec<UnreadableDirectory>,
}

impl UnreadableDirectories {
    pub fn push(&mut self, directory: UnreadableDirectory) {
        self.count += 1;
        if self.directories.len() < MAX_NAMED {
            self.directories.push(directory);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl Extend<UnreadableDirectory> for UnreadableDirectories {
    fn extend<I: IntoIterator<Item = UnreadableDirectory>>(&mut self, directories: I) {
        for directory in directories {
            self.push(directory);
        }
    }
}

impl FromIterator<UnreadableDirectory> for UnreadableDirectories {
    fn from_iter<I: IntoIterator<Item = UnreadableDirectory>>(directories: I) -> Self {
        let mut found = Self::default();
        found.extend(directories);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_directory_counts_and_the_first_are_named() {
        let found: UnreadableDirectories = (0..30)
            .map(|number| UnreadableDirectory {
                volume_key: "part:0".into(),
                path: format!("/{number}"),
                node_id: format!("exfat:part:0:{number}"),
                error: "no clusters".into(),
            })
            .collect();
        assert_eq!(found.count, 30);
        assert_eq!(found.directories.len(), MAX_NAMED);
        assert_eq!(found.directories[0].path, "/0");
        assert!(!found.is_empty());
        assert!(UnreadableDirectories::default().is_empty());
    }
}
