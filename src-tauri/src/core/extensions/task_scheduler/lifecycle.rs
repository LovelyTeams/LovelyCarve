//! Advance one task through queued, running, execution, commit, and completion. Also handle
//! progress updates and offline tasks.
//!
//! Tasks can execute in parallel. Ledger reads and writes run in the blocking pool through
//! `TaskScheduler::on_blocking`. Plugin callbacks update in-memory progress only, and dispatch
//! flushes it in batches. The executor tracks each worker by `(task_id, seq)` in memory only.
//! Worker instances end with the process.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use tokio_util::sync::CancellationToken;

use super::{
    dependence,
    executor::{ExecutionOutcome, TaskExecution, TaskProgress},
    model::{SchedEvent, SchedNoticeKind, SchedTaskRecord, SchedTaskStatus},
    scheduler::{BoundCase, TaskScheduler},
    store::InsertOutcome,
};
use crate::core::extensions::plugin::TaskTrigger;

/// When the percentage is unchanged, write progress no more than once a second to refresh
/// `update_at` and the remaining time.
const PROGRESS_REFRESH: Duration = Duration::from_secs(1);

impl TaskScheduler {
    /// One task cycle on the worker side. `seq` identifies the attempt so commit cleans up only its
    /// own registration.
    pub(super) async fn run_task(
        &self,
        bound: Arc<BoundCase>,
        task: SchedTaskRecord,
        seq: u64,
        token: CancellationToken,
    ) {
        let task_id = task.id;
        let started = self
            .on_blocking({
                let bound = Arc::clone(&bound);
                move |scheduler| scheduler.start_execution(&bound, task, seq)
            })
            .await;
        let running = match started {
            Ok(Some(running)) => running,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!("run: start task {task_id}: {error}");
                self.remove_running(task_id, seq);
                return;
            }
        };
        let execution = TaskExecution {
            seq,
            token,
            progress: self.progress_reporter(task_id, seq),
        };
        let outcome = bound.runner.run(running, execution).await;
        let committed = self
            .on_blocking({
                let bound = Arc::clone(&bound);
                move |scheduler| scheduler.commit(&bound, task_id, seq, outcome)
            })
            .await;
        if let Err(error) = committed {
            tracing::warn!("commit task {task_id}: {error}");
            bound.runner.discard_execution(task_id, seq);
            self.remove_running(task_id, seq);
        }
    }

    /// Move `queued` to `running`. A task cancelled, paused, or closed with its case after dispatch
    /// has already left `queued` and will not start. Order the transition and running event
    /// together so cancellation either prevents startup or follows its announcement.
    fn start_execution(
        &self,
        bound: &BoundCase,
        task: SchedTaskRecord,
        seq: u64,
    ) -> Option<SchedTaskRecord> {
        self.ordered(|| {
            match bound.store.transition(
                task.id,
                &[SchedTaskStatus::Queued],
                SchedTaskStatus::Running,
                None,
            ) {
                Ok(Some(running)) => {
                    self.emit_task(&running);
                    Some(running)
                }
                Ok(None) => {
                    tracing::debug!("run: task {} left queued before it started", task.id);
                    self.remove_running(task.id, seq);
                    None
                }
                Err(error) => {
                    tracing::warn!("run: mark task {} running: {error:#}", task.id);
                    self.remove_running(task.id, seq);
                    None
                }
            }
        })
    }

    /// Commit the result and handle completion. If the controls or watchdog have taken over the
    /// registration, or the task is no longer running, just clean up in memory. Retain the
    /// registration until the terminal state is persisted so the watchdog does not mistake an
    /// active commit for an offline task.
    pub(super) fn commit(
        &self,
        bound: &BoundCase,
        task_id: i64,
        seq: u64,
        outcome: ExecutionOutcome,
    ) {
        let Some(publication) = self.publication_gate(task_id) else {
            bound.runner.discard_execution(task_id, seq);
            return;
        };
        let _publication = publication.lock();
        let owned = self
            .inner
            .running
            .lock()
            .get(&task_id)
            .is_some_and(|entry| entry.seq == seq);
        if !owned {
            tracing::debug!(
                "commit: execution {seq} of task {task_id} was superseded, result dropped"
            );
            bound.runner.discard_execution(task_id, seq);
            return;
        }
        let task = match bound.store.get(task_id) {
            Ok(Some(task)) if task.status == SchedTaskStatus::Running => task,
            other => {
                if let Err(error) = other {
                    tracing::warn!("read task before publication: {error:#}");
                }
                bound.runner.discard_execution(task_id, seq);
                self.remove_running(task_id, seq);
                return;
            }
        };
        let outcome = match outcome {
            ExecutionOutcome::Success(result) => {
                match bound.runner.publish_results(&task, seq, result) {
                    Ok(result) => ExecutionOutcome::Success(result),
                    Err(error) => ExecutionOutcome::Failed(format!("分析结果发布失败：{error:#}")),
                }
            }
            failed @ ExecutionOutcome::Failed(_) => failed,
        };
        let committed = self.write_task(|| match &outcome {
            ExecutionOutcome::Success(result) => {
                bound
                    .store
                    .complete(task_id, SchedTaskStatus::Success, Some(result), None)
            }
            ExecutionOutcome::Failed(error) => {
                bound
                    .store
                    .complete(task_id, SchedTaskStatus::Failed, None, Some(error))
            }
        });
        bound.runner.discard_execution(task_id, seq);
        if !matches!(&committed, Ok(Some(_))) {
            if let ExecutionOutcome::Success(result) = &outcome {
                let mut unpublished = task.clone();
                unpublished.result = Some(result.clone());
                if let Err(error) = bound.runner.remove_results(&unpublished) {
                    tracing::error!("rollback unpublished task {task_id} outputs: {error:#}");
                }
            }
        }
        match committed {
            Ok(Some(finished)) => self.after_finish(bound, &finished),
            Ok(None) => {
                tracing::debug!("commit: task {task_id} is no longer running, result dropped");
            }
            Err(error) => tracing::warn!("commit task error:{error:#}"),
        }
        // Keep the gate discoverable until follow-ups and bookkeeping finish,
        // so case close also drains the final publication work.
        self.remove_running(task_id, seq);
    }

    /// OnTaskFinish updates the PostActionWatcher and creates follow-ups for published facts.
    pub(super) fn after_finish(&self, bound: &BoundCase, finished: &SchedTaskRecord) {
        if finished.status.is_finished() {
            if let Err(error) = self
                .inner
                .post_actions
                .on_task_finished(&bound.store, finished.evidence_id)
            {
                tracing::warn!("PostActionWatcher on finish tid {}: {error:#}", finished.id);
            }
        }
        if finished.status != SchedTaskStatus::Success {
            return;
        }
        let registry = self.registry();
        let outcomes = self.ordered(|| {
            let outcomes = dependence::check_follow_ups(&bound.store, &registry, finished);
            for outcome in outcomes.iter().flatten() {
                if let InsertOutcome::Created(next) = outcome {
                    self.emit_task(next);
                }
            }
            outcomes
        });
        match outcomes {
            Ok(outcomes) => {
                for outcome in outcomes {
                    if let InsertOutcome::Created(next) = outcome {
                        self.inner.post_actions.on_task_created(next.evidence_id);
                    }
                }
            }
            Err(error) => tracing::warn!("follow-up tasks of {} error: {error:#}", finished.name),
        }
    }

    /// Requeue offline automatic tasks and fail offline manual tasks.
    pub(super) fn handle_offline(&self, bound: &BoundCase, task: &SchedTaskRecord) {
        let offline = [SchedTaskStatus::Offline];
        let outcome = self.write_task(|| match task.info.trigger {
            TaskTrigger::Auto => {
                bound
                    .store
                    .transition(task.id, &offline, SchedTaskStatus::Created, None)
            }
            TaskTrigger::Manually => bound.store.transition(
                task.id,
                &offline,
                SchedTaskStatus::Failed,
                Some(
                    task.info
                        .error
                        .as_deref()
                        .unwrap_or("receive request offline"),
                ),
            ),
        });
        match outcome {
            Ok(Some(updated)) if updated.status.is_finished() => {
                self.after_finish(bound, &updated);
            }
            Ok(Some(_) | None) => {}
            Err(error) => tracing::warn!("offline handler tid {}: {error:#}", task.id),
        }
    }

    /// For evidence whose debounce has expired, verify that all its tasks are still complete before
    /// broadcasting and running post-actions.
    pub(super) fn run_due_post_actions(&self, bound: &BoundCase) {
        for evidence_id in self.inner.post_actions.take_due(Instant::now()) {
            let aggregate = match bound.store.evidence_task_status(evidence_id) {
                Ok(aggregate) => aggregate,
                Err(error) => {
                    tracing::warn!("post action aggregate eid={evidence_id}: {error:#}");
                    continue;
                }
            };
            if !aggregate.all_finished() {
                continue;
            }
            self.emit_notice(
                SchedNoticeKind::AllTasksFinished,
                None,
                Some(evidence_id),
                format!(
                    "检材 {evidence_id} 的 {} 个任务已全部完成（成功 {}，失败 {}，取消 {}）",
                    aggregate.total, aggregate.success, aggregate.failed, aggregate.cancel
                ),
            );
            match self.inner.post_actions.execute(&bound.store, evidence_id) {
                Ok(report) => {
                    for notice in report.failure_notices() {
                        self.emit(SchedEvent::Notice { notice });
                    }
                }
                Err(error) => tracing::warn!("post actions eid={evidence_id}: {error:#}"),
            }
        }
    }

    /// Progress channel for one execution. Hold only a weak scheduler reference so an outliving
    /// plugin instance cannot keep the scheduler alive.
    fn progress_reporter(&self, task_id: i64, seq: u64) -> TaskProgress {
        let inner = Arc::downgrade(&self.inner);
        Arc::new(move |current, total| {
            if let Some(inner) = inner.upgrade() {
                TaskScheduler { inner }.on_task_progress(task_id, seq, current, total);
            }
        })
    }

    /// Route `host.progress` to the owning attempt, immediately updating the watchdog's
    /// `last_update` and the saved percentage. [`Self::flush_progress`] persists the updates
    /// without making the plugin wait on the ledger.
    pub(super) fn on_task_progress(
        &self,
        task_id: i64,
        seq: u64,
        current: u64,
        total: Option<u64>,
    ) {
        let mut running = self.inner.running.lock();
        let Some(entry) = running.get_mut(&task_id).filter(|entry| entry.seq == seq) else {
            return;
        };
        entry.last_update = Instant::now();
        if let Some(total) = total.filter(|total| *total > 0) {
            entry.progress = percent(current, total);
        }
        entry.progress_reported = true;
    }

    /// Persist the latest progress for each attempt on the dispatch loop's blocking thread. Write
    /// changed percentages immediately and throttle unchanged values to once per second.
    /// `update_progress` updates only running rows, so late writes cannot alter completed tasks.
    pub(super) fn flush_progress(&self, bound: &BoundCase) {
        let now = Instant::now();
        let due: Vec<(i64, i64, Option<i64>)> = self
            .inner
            .running
            .lock()
            .iter_mut()
            .filter_map(|(task_id, entry)| {
                if !entry.progress_reported {
                    return None;
                }
                let changed = entry.progress != entry.last_written_progress;
                if !changed && now.duration_since(entry.last_write_at) < PROGRESS_REFRESH {
                    return None;
                }
                entry.progress_reported = false;
                entry.last_written_progress = entry.progress;
                entry.last_write_at = now;
                let elapsed = i64::try_from(now.duration_since(entry.started_at).as_secs())
                    .unwrap_or(i64::MAX);
                Some((
                    *task_id,
                    entry.progress,
                    remaining_seconds(elapsed, entry.progress),
                ))
            })
            .collect();
        for (task_id, progress, remain) in due {
            let written =
                self.write_task(|| bound.store.update_progress(task_id, progress, remain));
            if let Err(error) = written {
                tracing::debug!("progress tid {task_id}: {error:#}");
            }
        }
    }
}

/// Compute the integer percentage of `current / total` with u128 arithmetic to avoid overflow on
/// very large byte counts.
fn percent(current: u64, total: u64) -> i64 {
    let percent = u128::from(current.min(total)) * 100 / u128::from(total);
    i64::try_from(percent).unwrap_or(100)
}

/// Estimate remaining seconds by linear extrapolation from progress.
fn remaining_seconds(elapsed: i64, progress: i64) -> Option<i64> {
    if progress >= 100 {
        Some(0)
    } else if progress > 0 {
        Some(elapsed.saturating_mul(100 - progress) / progress)
    } else {
        None
    }
}
