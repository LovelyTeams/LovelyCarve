//! Runtime preview state.
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use crate::core::common::ids::{NodeId, NodeRef};
use crate::core::preview::evtx::EvtxLog;
use crate::core::preview::registry::{RegistryDigest, RegistryHive};

/// Cached bytes of one inner ZIP archive (see [`AppState::zip_session`]).
/// `truncated` records whether the read hit the structure-parse cap, so the
/// preview can warn without re-stat-ing the file on a cache hit.
pub struct ZipBytesCache {
    pub key: NodeRef,
    pub bytes: Arc<Vec<u8>>,
    pub truncated: bool,
}

/// Cached bytes of one Realm database (see [`AppState::realm_session`]).
pub struct RealmBytesCache {
    pub key: NodeRef,
    pub bytes: Arc<[u8]>,
    pub file_size: u64,
}

/// One indexed event log (see [`AppState::evtx_session`]).
pub struct EvtxSession {
    pub key: NodeRef,
    pub log: Arc<EvtxLog>,
}

/// One opened registry hive (see [`AppState::registry_session`]). `parent`
/// is the directory its transaction logs were looked for in.
pub struct RegistrySession {
    pub key: NodeRef,
    pub parent: Option<NodeId>,
    pub hive: parking_lot::Mutex<RegistryHive>,
    pub digest: RegistryDigest,
    /// Bumped by every search, so a running search sees that a newer one
    /// replaced it.
    pub search: AtomicU64,
}
