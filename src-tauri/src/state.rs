use crate::app::workflows::task_journal::TaskJournal;
use crate::core::analysis::identify::targets::TargetCache;
use crate::core::preview::media_cache::{MediaScratch, MediaTempCache};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use crate::core::carving::carve_session::CarveScanSession;
use crate::core::casework::case::CaseState;
use crate::core::common::ids::ImageId;
use crate::core::extensions::plugin::PluginManager;
use crate::core::extensions::plugin_market::PluginMarket;
use crate::core::extensions::task_scheduler::TaskScheduler;
use crate::core::filesystem::evidence_session::EvidenceSession;
#[cfg(windows)]
use crate::core::platform::dokan_mount::{DokanMountSession, MountShareView};
use crate::task_manager::TaskManager;
use tokio::sync::Mutex;

/// Shared app state, handed to every backend command by the desktop app and
/// by the standalone CLI alike.
/// Wrapped in `Arc<Mutex<…>>` at the field level so individual sections can be
/// locked independently during long-running work.
///
/// Runtime handles and caches live here for exactly as long as the process
/// does; durable state (case manifest, volume indexes, task store, search /
/// timeline results) is persisted by the case layer, not by this struct.
pub struct AppState {
    pub images: Arc<Mutex<HashMap<ImageId, Arc<EvidenceSession>>>>,
    /// Case generation and publication gate, never held during decompression.
    pub image_load_context: Mutex<u64>,
    /// Drain staged BCP writers before releasing the case or deleting its evidence files.
    pub(crate) bcp_imports: Arc<tokio::sync::RwLock<()>>,
    /// Per-path single-flight locks for `image_load`. The map keeps weak
    /// references so completed/abandoned paths do not accumulate, while every
    /// concurrent caller for the same evidence path serialises behind the
    /// first opener and then reuses the registered `EvidenceSession`.
    pub image_load_locks: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
    /// Discovered plugin packages. The setup hook installs the manager
    /// after Tauri resolves the per-user application-data directory.
    pub plugins: Arc<parking_lot::RwLock<Option<Arc<PluginManager>>>>,
    /// The plugin market (official index cache and downloads), set by the
    /// setup hook once the application-data directory is known.
    pub plugin_market: std::sync::OnceLock<PluginMarket>,
    /// Targets per loaded image: identified systems and what plugin
    /// detectors find (target runs and the analysis dialog). Purged per image
    /// on unload.
    pub targets: Arc<TargetCache>,
    pub tasks: TaskManager,
    /// Plugin scheduler bound to the case.db task table while a case is open. Control methods
    /// report no active case when unbound.
    pub scheduler: TaskScheduler,
    /// Raw signature-carving sessions. Workers update one session through a
    /// short-lived parking_lot lock while IPC readers page stable results.
    pub carve_scans: Arc<Mutex<HashMap<String, Arc<parking_lot::RwLock<CarveScanSession>>>>>,
    /// Idempotency cache for `raid_auto_detect`: maps an assembled device's
    /// label (its `assembled://` path) → already-registered synthetic image
    /// id. Repeated detect calls reuse the existing assembled `EvidenceSession`
    /// instead of allocating a duplicate.
    pub assembled_arrays: Arc<Mutex<HashMap<String, String>>>,
    /// Live read-only Dokan projections keyed by mount id.
    #[cfg(windows)]
    pub dokan_mounts: Arc<Mutex<HashMap<String, Arc<DokanMountSession>>>>,
    /// SMB shares published for live Dokan projections, keyed by mount id.
    #[cfg(windows)]
    pub dokan_mount_shares: Arc<Mutex<HashMap<String, MountShareView>>>,
    /// The single active forensic case, if one is open: the case ledger
    /// connection, its cached evidence and volume records, and in-memory
    /// snapshot bodies used when a volume index is unavailable. `None` means
    /// "no case open" — in that state `image_load` keeps its lazy,
    /// in-memory-only behaviour.
    pub active_case: Arc<Mutex<Option<CaseState>>>,
    /// Image ids explicitly removed from the active case while a matching
    /// `image_load` may still be opening in a blocking worker. Late and queued
    /// loads keep seeing this tombstone until the case changes, so none can
    /// resurrect the evidence row the user just removed.
    pub removed_case_evidence: Arc<Mutex<HashSet<ImageId>>>,
    /// Single-slot cache for the SQLite preview: the most recently opened
    /// database imported into the process-local preview VFS. Paging / sorting
    /// the same file reuses it instead of re-reading the bytes; switching to
    /// another database releases the cached session. In-flight SQL readers
    /// own an Arc, run outside this mutex, and release their VFS files on exit.
    pub sqlite_session:
        Arc<Mutex<Option<Arc<crate::core::preview::sqlite::sqlite_preview::SqliteSession>>>>,
    /// Single-slot cache of the most recently materialised inner ZIP's bytes,
    /// keyed by its node ([`NodeRef`](crate::core::common::ids::NodeRef)). The structure preview must read
    /// the whole archive (its central directory sits at the file end, and the
    /// file-node read primitives have no ranged read), so member-content clicks
    /// reuse these bytes instead of re-reading the file. Switching to another
    /// archive drops the previous buffer.
    pub zip_session: Arc<Mutex<Option<ZipBytesCache>>>,
    /// Single-slot cache for the Realm native preview: the most recently read
    /// `.realm` file bytes, keyed by its node ([`NodeRef`](crate::core::common::ids::NodeRef)). The vendored
    /// reader works from immutable in-memory bytes, so paging a table reuses
    /// this shared slice instead of re-reading the file or creating a temp copy.
    pub realm_session: Arc<Mutex<Option<RealmBytesCache>>>,
    /// Single-slot cache for the event log native view: the most recently
    /// indexed `.evtx`, keyed by its node. Paging and filtering reuse the
    /// index; opening another log drops it.
    pub evtx_session: Arc<Mutex<Option<EvtxSession>>>,
    /// Single-slot cache for the registry native view: the most recently
    /// opened hive with its transaction logs replayed. Requests clone the Arc
    /// and lock the hive itself, so a search releases it between steps.
    pub registry_session: Arc<Mutex<Option<Arc<RegistrySession>>>>,
    /// Volume indexes built on image load when NO case is open, keyed by
    /// evidence and volume ([`VolumeRef`](crate::core::common::ids::VolumeRef)).
    /// Process-local — each index is a scratch file in the temp directory,
    /// or held in memory when that file cannot be written — so caseless
    /// directory browsing, flat view, and child counts use an index just like the
    /// case path, without ever creating a case directory. Purged per-image on
    /// unload; the case takes priority and supersedes these once a case is
    /// opened. Built and installed by `app::workflows::snapshot::snapshot_session`.
    pub session_snapshots: SessionSnapshots,
    /// Per-session cache of media (video / audio) files materialised to a temp
    /// directory so the Tauri `asset` protocol — which serves real files with
    /// full HTTP Range / seek support — can stream them at any size. The
    /// in-memory Blob path (`fs_read` → object URL) is capped at 16 MiB and
    /// cannot seek, so large clips never previewed. Keyed by node and
    /// extension ([`MediaKey`](crate::core::preview::media_cache::MediaKey)); a byte-bounded LRU whose
    /// viewer leases prevent eviction until release. The base directory is created and
    /// added to the asset-protocol scope by the `lib.rs` setup hook.
    pub media_temp: Arc<Mutex<MediaTempCache>>,
    pub media_scratch: parking_lot::Mutex<Option<Arc<MediaScratch>>>,
    /// Serialises materialisation and byte-budget admission across keys.
    pub media_writer: Arc<Mutex<()>>,
    /// Live global searches in `state.global_searches`. The command layer uses this set for task
    /// listing, cancellation on deletion, and repair of orphaned running rows. The evidence item's
    /// `search.db` is authoritative for hits and terminal status. [`RunRegistration`] unregisters
    /// on every exit.
    pub global_searches: RunRegistry<GlobalSearchRunState>,
    /// In-process timeline rebuilds, one per image ID in `state.timeline_builds`. Use the set to
    /// detect running work, reject duplicate starts, and repair orphaned running states.
    /// `timeline.db` is authoritative. [`RunRegistration`] ties the entry to the rebuild lifetime.
    pub timeline_builds: RunRegistry<TimelineBuildRunState>,
    /// Small cache for live flat-view walks (`allowAllFiles`). See [`FlatWalkCache`]. Hold its
    /// synchronous lock only briefly within `spawn_blocking`.
    pub flat_walk_cache: Arc<parking_lot::Mutex<FlatWalkCache>>,
    /// The case journal writer for task events, set by `app::setup::initialize`.
    /// Shutdown flushes it before the case closes.
    pub(crate) task_journal: std::sync::OnceLock<TaskJournal>,
}

impl AppState {
    pub fn new() -> Self {
        let images: Arc<Mutex<HashMap<ImageId, Arc<EvidenceSession>>>> = Arc::default();
        let plugins: Arc<parking_lot::RwLock<Option<Arc<PluginManager>>>> = Arc::default();
        let targets: Arc<TargetCache> = Arc::default();
        let scheduler = crate::app::setup::build_task_scheduler(
            Arc::clone(&images),
            Arc::clone(&plugins),
            Arc::clone(&targets),
        );
        Self {
            images,
            image_load_locks: Arc::default(),
            image_load_context: Mutex::new(0),
            bcp_imports: Arc::default(),
            plugins,
            plugin_market: std::sync::OnceLock::new(),
            targets,
            tasks: TaskManager::default(),
            scheduler,
            carve_scans: Arc::default(),
            assembled_arrays: Arc::default(),
            #[cfg(windows)]
            dokan_mounts: Arc::default(),
            #[cfg(windows)]
            dokan_mount_shares: Arc::default(),
            active_case: Arc::default(),
            removed_case_evidence: Arc::default(),
            sqlite_session: Arc::default(),
            zip_session: Arc::default(),
            realm_session: Arc::default(),
            evtx_session: Arc::default(),
            registry_session: Arc::default(),
            session_snapshots: Arc::default(),
            media_temp: Arc::default(),
            media_scratch: parking_lot::Mutex::new(None),
            media_writer: Arc::default(),
            global_searches: Arc::default(),
            timeline_builds: Arc::default(),
            flat_walk_cache: Arc::default(),
            task_journal: std::sync::OnceLock::new(),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

mod preview;
mod runs;
mod snapshot;
mod walk;
pub use preview::{EvtxSession, RealmBytesCache, RegistrySession, ZipBytesCache};
pub use runs::{GlobalSearchRunState, RunRegistration, RunRegistry, TimelineBuildRunState};
pub use snapshot::{SessionIndex, SessionSnapshot, SessionSnapshots};
pub use walk::{FlatWalkCache, FlatWalkKind, FlatWalkRows};
