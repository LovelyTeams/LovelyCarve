//! Building one volume's index for the active case.
use super::*;
use crate::core::casework::case::snapshot_ref;
use crate::core::catalog::volume_index::{self, IndexOutput, IndexSource, VolumeIndex};
use crate::core::common::ids::VolumeKey;
use crate::core::filesystem::evidence_session::EvidenceSession;

/// Background build (or reuse) of one volume's index. Fire-and-forget;
/// publishes the result into the active case.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_volume_snapshot(
    app: AppHandle,
    active_case: Arc<Mutex<Option<CaseState>>>,
    tasks: TaskManager,
    image: Arc<EvidenceSession>,
    volume_key: VolumeKey,
    token_id: String,
    force_rebuild: bool,
) {
    // Claim before spawning so wait/shutdown cannot overlook a not-yet-polled build.
    let Some(task) = tasks.register_if_absent(
        token_id.clone(),
        TaskKind::VolumeSnapshot,
        Some(image.id.clone()),
    ) else {
        tracing::debug!(
            "case: snapshot already active image={} volume={volume_key}",
            image.id
        );
        return;
    };
    // Evidence joining the case builds its snapshots on its own; a rebuild
    // is the user's.
    if !force_rebuild {
        task.set_automatic();
    }
    tokio::spawn(async move {
        run_volume_snapshot(
            &app,
            &active_case,
            &tasks,
            image,
            &volume_key,
            &token_id,
            force_rebuild,
            task,
        )
        .await;
    });
}

/// What a build left behind.
enum Built {
    /// The index file in the staging directory, ready to publish, and the
    /// directories it lacks.
    Staged(VolumePublication, UnreadableDirectories),
    /// The file could not be written: the index, kept in memory.
    Kept {
        index: Arc<VolumeIndex>,
        unreadable: UnreadableDirectories,
        failure: String,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_volume_snapshot(
    app: &AppHandle,
    active_case: &Arc<Mutex<Option<CaseState>>>,
    tasks: &TaskManager,
    image: Arc<EvidenceSession>,
    volume_key: &str,
    token_id: &str,
    force_rebuild: bool,
    task: TaskRegistration,
) {
    let fail = |phase: &str, message: String| {
        let mut payload = SnapshotProgressPayload::new(token_id, &image.id, volume_key, phase);
        payload.message = Some(message);
        report(app, tasks, payload);
    };
    // Tells the file list that the volume can be browsed from its index now.
    let announce = |entries: u64| {
        let mut reused = SnapshotProgressPayload::new("", &image.id, volume_key, "reused");
        reused.entries = entries;
        emit_progress(app, reused);
    };
    let (case_dir, staging_dir, published) = {
        let guard = active_case.lock().await;
        let Some(case) = guard.as_ref().filter(|case| case.has_evidence(&image.id)) else {
            return;
        };
        let published = case
            .volume(&image.id, volume_key)
            .map(|record| (record.clone(), case.index_path(record)));
        (case.dir.clone(), case.staging_dir(), published)
    };

    let resource_permit = match tasks.acquire_resources(&task).await {
        Ok(permit) => permit,
        Err(err) => {
            fail("cancelled", err.to_string());
            return;
        }
    };
    let cancel = task.token();

    let current_size = volume_size_for_key(&image, volume_key);
    let fingerprint = image.evidence_fingerprint();
    // volId = position in the image's filesystem array (fs_all).
    let vol_id = {
        let image = Arc::clone(&image);
        let volume_key = volume_key.to_string();
        tokio::task::spawn_blocking(move || fs_all::vol_id_for_key(&image, &volume_key)).await
    };
    let vol_id = match vol_id {
        Ok(Ok(vol_id)) => vol_id,
        Ok(Err(err)) => {
            fail("error", format!("resolve volume id: {err:#}"));
            return;
        }
        Err(join_err) => {
            fail("error", format!("resolve volume id crashed: {join_err}"));
            return;
        }
    };

    // Reuse the published index of the same content instead of walking again.
    if let Some((record, index_path)) = published.filter(|(record, index_path)| {
        !force_rebuild
            && record.source_size == current_size
            && record.fingerprint == fingerprint
            && record.vol_id == vol_id
            && index_path.is_file()
    }) {
        task.update(|view| {
            view.flags.insert(TaskFlag::Reused);
        });
        let mut payload = SnapshotProgressPayload::new(token_id, &image.id, volume_key, "done");
        payload.entries = record.entry_count;
        payload.truncated = record.truncated;
        payload.unreadable = snapshot_ref(&record, &index_path).unreadable;
        payload.message = Some("已复用现有索引".into());
        report(app, tasks, payload);
        announce(record.entry_count);
        return;
    }

    report(
        app,
        tasks,
        SnapshotProgressPayload::new(token_id, &image.id, volume_key, "started"),
    );
    let staged = volume_index::staged_index_path(&staging_dir, volume_key);
    let build = {
        let app = app.clone();
        let tasks = tasks.clone();
        let token_id = token_id.to_string();
        let image = Arc::clone(&image);
        let volume_key = volume_key.to_string();
        let staged = staged.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<Built> {
            // Held until the index is written: the walk is the task's reads,
            // the layout its memory.
            let _resource_permit = resource_permit;
            let progress = |phase: &str, entries: u64| {
                let mut payload =
                    SnapshotProgressPayload::new(&token_id, &image.id, &volume_key, phase);
                payload.entries = entries;
                report(&app, &tasks, payload);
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
            let built_at = case_ledger::now();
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
            let publication = VolumePublication {
                image_id: image.id.to_string(),
                volume_key: volume_key.clone(),
                vol_id,
                source_size: walked.source_volume_size,
                fingerprint: fingerprint.clone(),
                index_file: String::new(),
                built_at,
                entry_count: walked.entry_count,
                truncated: walked.truncated,
            };
            if let Some(parent) = staged.parent() {
                // A missing staging directory fails the write below, which
                // keeps the index in memory.
                if let Err(error) = std::fs::create_dir_all(parent) {
                    tracing::warn!("case: create staging {}: {error}", parent.display());
                }
            }
            Ok(match volume_index::write_or_keep(walked.built, &staged)? {
                IndexOutput::File => Built::Staged(publication, walked.unreadable),
                IndexOutput::Memory { index, failure } => Built::Kept {
                    index,
                    unreadable: walked.unreadable,
                    failure,
                },
            })
        })
        .await
    };
    let (publication, unreadable) = match build {
        Ok(Ok(Built::Staged(publication, unreadable))) => (publication, unreadable),
        Ok(Ok(Built::Kept {
            index,
            unreadable,
            failure,
        })) => {
            // Browsing keeps a fast path. The ledger records nothing, so the
            // volume is walked again the next time its evidence loads.
            let entries = index.summary().entry_count;
            let truncated = index.summary().truncated;
            let installed = {
                let mut guard = active_case.lock().await;
                match guard.as_mut().filter(|case| {
                    case.dir == case_dir && case.has_evidence(&image.id) && !cancel.is_cancelled()
                }) {
                    Some(case) => {
                        case.install_memory_index(index);
                        true
                    }
                    None => false,
                }
            };
            let mut payload =
                SnapshotProgressPayload::new(token_id, &image.id, volume_key, "error");
            payload.entries = entries;
            payload.truncated = truncated;
            payload.unreadable = unreadable;
            payload.message = Some(format!("保存索引失败：{failure}"));
            report(app, tasks, payload);
            if installed {
                announce(entries);
            }
            return;
        }
        Ok(Err(err)) => {
            remove_staged_file(&staged);
            let phase = if cancel.is_cancelled() {
                "cancelled"
            } else {
                "error"
            };
            fail(phase, format!("{err:#}"));
            return;
        }
        Err(join_err) => {
            remove_staged_file(&staged);
            fail("error", format!("snapshot task crashed: {join_err}"));
            return;
        }
    };

    match publish_staged_volume(active_case, &case_dir, &staged, publication, &cancel).await {
        Ok(Some(record)) => {
            let mut payload = SnapshotProgressPayload::new(token_id, &image.id, volume_key, "done");
            payload.entries = record.entry_count;
            payload.truncated = record.truncated;
            payload.unreadable = unreadable;
            report(app, tasks, payload);
            announce(record.entry_count);
        }
        Ok(None) => {
            let message = if cancel.is_cancelled() {
                "快照构建已取消"
            } else {
                "案件或检材已切换"
            };
            fail("cancelled", message.to_string());
        }
        Err(err) => fail("error", format!("保存索引失败：{err:#}")),
    }
}

/// Publishes a staged index file into the active case on a blocking thread.
/// `Ok(None)` when the case or the evidence changed, the build was cancelled,
/// or the case already holds a newer walk; the staged file is removed then.
pub(super) async fn publish_staged_volume(
    active_case: &Arc<Mutex<Option<CaseState>>>,
    case_dir: &Path,
    staged: &Path,
    publication: VolumePublication,
    cancel: &CancellationToken,
) -> anyhow::Result<Option<VolumeRecord>> {
    let active_case = Arc::clone(active_case);
    let case_dir = case_dir.to_path_buf();
    let staged = staged.to_path_buf();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = active_case.blocking_lock();
        let Some(case) = guard.as_mut().filter(|case| {
            case.dir == case_dir
                && case.has_evidence(&publication.image_id)
                && !cancel.is_cancelled()
        }) else {
            remove_staged_file(&staged);
            return Ok(None);
        };
        match case.publish_volume(&staged, publication)? {
            VolumePublish::Published(record) => Ok(Some(record)),
            VolumePublish::Discarded => Ok(None),
        }
    })
    .await
    .map_err(|join_err| anyhow::anyhow!("publish volume task crashed: {join_err}"))?
}

fn remove_staged_file(path: &Path) {
    if let Err(err) = case_paths::remove_database_files(path) {
        tracing::warn!("case: remove staged file {} failed: {err}", path.display());
    }
}
