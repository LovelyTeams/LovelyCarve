//! Runtime snapshot state.
use crate::core::catalog::volume_index::VolumeIndex;
use crate::core::common::ids::VolumeRef;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

/// Where the index of a caseless session's volume is.
pub enum SessionIndex {
    /// A scratch file of the same format as a case volume index, deleted
    /// when the snapshot is dropped.
    File(PathBuf),
    /// The scratch file could not be written: the index, held in memory.
    Memory(Arc<VolumeIndex>),
}

/// One process-local volume index held outside any case (see
/// [`super::AppState::session_snapshots`]).
pub struct SessionSnapshot {
    pub index: SessionIndex,
    pub volume_key: String,
    /// Position in the image's filesystem array (`fs_all`).
    pub vol_id: i64,
    pub source_volume_size: u64,
    pub entry_count: u64,
    pub truncated: bool,
    /// The directories whose contents the index lacks.
    pub unreadable: UnreadableDirectories,
}

impl Drop for SessionSnapshot {
    fn drop(&mut self) {
        let SessionIndex::File(path) = &self.index else {
            return;
        };
        if let Err(error) = crate::core::casework::case_paths::remove_database_files(path) {
            tracing::debug!(
                "session snapshot index {} not removed: {error}",
                path.display()
            );
        }
    }
}

/// Caseless volume snapshots by evidence and volume. See
/// [`super::AppState::session_snapshots`].
pub type SessionSnapshots = Arc<Mutex<HashMap<VolumeRef, Arc<SessionSnapshot>>>>;
