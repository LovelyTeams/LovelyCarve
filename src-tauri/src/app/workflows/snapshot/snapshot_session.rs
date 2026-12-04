//! Caseless volume-index orchestration.
//!
//! When an image is loaded with NO case open, [`spawn_session_snapshot`] walks
//! each volume and builds the same index the case path would
//! (`app::workflows::snapshot::case_snapshot`), but keeps it in
//! [`crate::state::AppState::session_snapshots`] instead of publishing it into
//! a case, so browsing, flat view, and child counts can use an index even
//! with no case, and the directory structure is ready in the background right
//! after load instead of on first click.
//!
//! The index is written to a scratch file in the temp directory, deleted when
//! its session snapshot is dropped; when the file cannot be written the index
//! stays in memory and serves the same queries. Builds are cancellable
//! background tasks registered in `AppState::tasks` under
//! `snapshot-session:<image_id>:<volume_key>` (distinct from the case path's
//! `snapshot:...`) and emit the shared
//! [`crate::app::workflows::snapshot::case_snapshot::SNAPSHOT_PROGRESS_EVENT`]
//! events, so the frontend progress chip is the same for both.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::host::AppHandle;
use tokio::sync::Mutex;

use crate::app::workflows::snapshot::case_snapshot::{
    emit_progress, emit_unified_snapshot_progress, SnapshotProgressPayload, PROGRESS_THROTTLE,
};
use crate::core::casework::case::CaseState;
use crate::core::casework::case_paths;
use crate::core::catalog::snapshot::volume_snapshot::{
    volume_size_for_key, DEFAULT_MAX_SNAPSHOT_ENTRIES,
};
use crate::core::catalog::volume_index::{self, IndexOutput, IndexSource};
use crate::core::common::ids::{ImageId, VolumeKey, VolumeRef};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::fs_all;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
use crate::state::{SessionIndex, SessionSnapshot, SessionSnapshots};
use crate::task_manager::{TaskFlag, TaskKind, TaskManager};

type ImageStore = Arc<Mutex<HashMap<ImageId, Arc<EvidenceSession>>>>;
type TaskStore = TaskManager;
type ActiveCase = Arc<Mutex<Option<CaseState>>>;

/// Scratch directory for the index files of caseless session snapshots. An
/// index is deleted when its session snapshot is dropped; a dedicated subdir
/// keeps any crash-orphaned file collectable and out of the temp root.
fn session_scratch_dir() -> PathBuf {
    std::env::temp_dir().join("lovelycarve-snapshots")
}

fn session_index_path(image_id: &str, volume_key: &str) -> PathBuf {
    session_scratch_dir().join(format!(
        "index-{}-{}-{}.{}",
        case_paths::path_segment(image_id, "image"),
        case_paths::volume_segment(volume_key),
        uuid::Uuid::new_v4().simple(),
        case_paths::INDEX_EXTENSION
    ))
}

/// Cancel any in-flight caseless session-snapshot build for `image_id` and drop
/// any session snapshot already installed for it. Used when a case takes over
/// the image (the persisted case store supersedes) and on image unload.
pub(crate) async fn purge_session_snapshots(
    session_snapshots: &SessionSnapshots,
    tasks: &TaskStore,
    image_id: &str,
) {
    tasks.cancel_image_kind(image_id, TaskKind::SessionSnapshot);
    session_snapshots
        .lock()
        .await
        .retain(|volume, _| volume.image != image_id);
}

/// What a session build produced: the installed index and the counts of its
/// walk.
struct SessionBuild {
    index: SessionIndex,
    vol_id: i64,
    source_volume_size: u64,
    entry_count: u64,
    truncated: bool,
    unreadable: UnreadableDirectories,
}

/// Background build (or reuse) of one volume's index into the caseless
/// session store. Fire-and-forget; mirrors `case::spawn_volume_snapshot` but
/// without any case ledger or persistence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_session_snapshot(
    app: AppHandle,
    session_snapshots: SessionSnapshots,
    images: ImageStore,
    tasks: TaskStore,
    active_case: ActiveCase,
    image: Arc<EvidenceSession>,
    volume_key: VolumeKey,
    token_id: String,
) {
    // Registration must precede spawn: a caller may immediately wait or unload.
    let Some(task) = tasks.register_if_absent(
        token_id.clone(),
        TaskKind::SessionSnapshot,
        Some(image.id.clone()),
    ) else {
        return;
    };
    task.set_automatic();
    tokio::spawn(async move {
        let send = |payload: SnapshotProgressPayload| {
            emit_unified_snapshot_progress(&tasks, &payload);
            emit_progress(&app, payload);
        };
        let report = |phase: &str, message: Option<String>| {
            let mut payload =
                SnapshotProgressPayload::new(&token_id, &image.id, &volume_key, phase);
            payload.message = message;
            send(payload);
        };
        // What an index in place says about itself.
        let report_index = |phase: &str, snapshot: &SessionSnapshot| {
            let mut payload =
                SnapshotProgressPayload::new(&token_id, &image.id, &volume_key, phase);
            payload.entries = snapshot.entry_count;
            payload.truncated = snapshot.truncated;
            payload.unreadable = snapshot.unreadable.clone();
            send(payload);
        };
        let key = VolumeRef::new(image.id.clone(), volume_key.clone());
        let current_size = volume_size_for_key(&image, &volume_key);

        // Reuse the index of an unchanged volume instead of walking again
        // (covers the `image_load` early-return path that re-registers an
        // already-loaded image while still caseless). `done` is emitted again
        // so the frontend chip stays consistent — the case path likewise
        // reports a reuse.
        {
            let reuse = {
                let store = session_snapshots.lock().await;
                store
                    .get(&key)
                    .filter(|existing| existing.source_volume_size == current_size)
                    .cloned()
            };
            if let Some(existing) = reuse {
                task.update(|view| {
                    view.flags.insert(TaskFlag::Reused);
                });
                report_index("indexing", &existing);
                report_index("done", &existing);
                return;
            }
        }

        let resource_permit = match tasks.acquire_resources(&task).await {
            Ok(permit) => permit,
            Err(err) => {
                report("cancelled", Some(err.to_string()));
                return;
            }
        };
        let cancel = task.token();
        report("started", None);

        let index_path = session_index_path(&image.id, &volume_key);
        let build = {
            let app = app.clone();
            let tasks = tasks.clone();
            let token_id = token_id.clone();
            let volume_key = volume_key.clone();
            let image = Arc::clone(&image);
            let index_path = index_path.clone();
            let cancel = cancel.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<SessionBuild> {
                // Held until the index is written: the walk is the task's
                // reads, the layout its memory.
                let _resource_permit = resource_permit;
                let progress = |phase: &str, entries: u64| {
                    let mut payload =
                        SnapshotProgressPayload::new(&token_id, &image.id, &volume_key, phase);
                    payload.entries = entries;
                    emit_unified_snapshot_progress(&tasks, &payload);
                    emit_progress(&app, payload);
                };
                let mut last = Instant::now()
                    .checked_sub(PROGRESS_THROTTLE)
                    .unwrap_or_else(Instant::now);
                let mut on_walked = |entries: u64| {
                    if last.elapsed() >= PROGRESS_THROTTLE {
                        last = Instant::now();
                        progress("walking", entries);
                    }
                };
                let vol_id = fs_all::vol_id_for_key(&image, &volume_key)?;
                let fingerprint = image.evidence_fingerprint();
                let built_at = crate::core::casework::case_ledger::now();
                let walked = volume_index::walk_volume_index(
                    &image,
                    &IndexSource {
                        image_id: &image.id,
                        volume_key: &volume_key,
                        vol_id,
                        built_at: &built_at,
                        fingerprint: &fingerprint,
                        truncated: false,
                    },
                    DEFAULT_MAX_SNAPSHOT_ENTRIES,
                    &cancel,
                    &mut on_walked,
                    &mut |entries| progress("indexing", entries),
                )?;
                if let Some(scratch_dir) = index_path.parent() {
                    // Without the directory the write below fails, which
                    // keeps the index in memory.
                    if let Err(error) = std::fs::create_dir_all(scratch_dir) {
                        tracing::warn!(
                            "session snapshot scratch directory {}: {error}",
                            scratch_dir.display()
                        );
                    }
                }
                let index = match volume_index::write_or_keep(walked.built, &index_path)? {
                    IndexOutput::File => SessionIndex::File(index_path),
                    // A session index lives only as long as the process, so
                    // one held in memory serves exactly like a scratch file.
                    IndexOutput::Memory { index, .. } => SessionIndex::Memory(index),
                };
                Ok(SessionBuild {
                    index,
                    vol_id,
                    source_volume_size: walked.source_volume_size,
                    entry_count: walked.entry_count,
                    truncated: walked.truncated,
                    unreadable: walked.unreadable,
                })
            })
            .await
        };

        let built = match build {
            Ok(Ok(built)) => built,
            Ok(Err(err)) => {
                let phase = if cancel.is_cancelled() {
                    "cancelled"
                } else {
                    "error"
                };
                report(phase, Some(format!("{err:#}")));
                return;
            }
            Err(join_err) => {
                report("error", Some(format!("snapshot task crashed: {join_err}")));
                return;
            }
        };
        // Dropping the snapshot removes its scratch file.
        let snapshot = Arc::new(SessionSnapshot {
            index: built.index,
            volume_key: volume_key.to_string(),
            vol_id: built.vol_id,
            source_volume_size: built.source_volume_size,
            entry_count: built.entry_count,
            truncated: built.truncated,
            unreadable: built.unreadable,
        });

        // Install — but first re-validate under the `session_snapshots` lock,
        // mirroring the case path's publication guards: this detached build
        // may have raced an unload or a case-open while it was walking. Bail
        // if cancelled, if the image was unloaded (its slot was purged), or
        // if a case now owns the image (the published case index supersedes —
        // `register_and_snapshot`'s purge already cleared our slot).
        // Checking all three while holding `session_snapshots` makes the decision
        // atomic with the insert: a concurrent `purge_session_snapshots` runs
        // either entirely before us (we observe it and bail) or entirely after
        // (it clears the entry we just inserted) — never resurrecting a slot.
        // Holding the session lock across the `images` / `active_case`
        // acquisitions is deadlock-free: no path ever holds either while awaiting
        // `session_snapshots` (both fast paths and `purge` drop them first), so
        // `session_snapshots` is always the outermost of the three here.
        {
            let mut store = session_snapshots.lock().await;
            let superseded = cancel.is_cancelled()
                || !images.lock().await.contains_key(&image.id)
                || active_case.lock().await.is_some();
            if superseded {
                drop(store);
                drop(snapshot);
                report(
                    "cancelled",
                    Some("superseded by case or unload during build".into()),
                );
                return;
            }
            store.insert(key, Arc::clone(&snapshot));
        }

        report_index("done", &snapshot);
    });
}
