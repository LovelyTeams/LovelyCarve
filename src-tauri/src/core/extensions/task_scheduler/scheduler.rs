//! Scheduler core: case binding, crash recovery, the dispatch loop, and task dispatch.
//!
//! This module owns scheduler state and moves `created` tasks to `queued`. `lifecycle.rs` handles
//! execution, commit, completion, and progress. `control.rs` exposes task controls and evidence
//! hooks. `watchdog.rs` checks for offline and stalled work. `config.rs` defines configuration and
//! errors.
//!
//! Give each running task its own plugin worker and allow concurrent tasks from the same plugin.
//! Dispatch in creation order and cap queued and running tasks at `SchedulerConfig::max_running`.
//! Per-attempt progress arrives through a channel keyed by `(task_id, seq)`.
//!
//! Run all ledger access on the blocking pool through [`TaskScheduler::on_blocking`]. Waiting for
//! the ledger or another connection only blocks that operation, leaving the async IPC runtime free.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

use tokio_util::sync::CancellationToken;

use super::{
    config::{SchedError, SchedResult, SchedulerConfig},
    dependence::LocatedTarget,
    executor::TaskRunner,
    functions::FunctionRegistry,
    model::{SchedEvent, SchedNotice, SchedNoticeKind, SchedTaskRecord, SchedTaskStatus},
    post_action::{PostActionHandler, PostActionWatcher},
    store::TaskStore,
    upstream::{self, WaitState},
};

pub type RegistrySource = Arc<dyn Fn() -> FunctionRegistry + Send + Sync>;
pub type RunnerFactory = Arc<dyn Fn(&Path) -> Arc<dyn TaskRunner> + Send + Sync>;
/// The targets of an evidence item (by image id): its identified systems and
/// what the installed detectors find. Blocking.
pub type TargetsSource = Arc<dyn Fn(&str) -> Vec<LocatedTarget> + Send + Sync>;
type EventSink = Arc<dyn Fn(SchedEvent) + Send + Sync>;

pub(super) struct BoundCase {
    pub(super) store: Arc<TaskStore>,
    pub(super) runner: Arc<dyn TaskRunner>,
    /// The case directory (the evidence's `records.db` lives under it).
    pub(super) case_dir: PathBuf,
}

/// In-process handle for an execution. `seq` distinguishes attempts for one task. A late commit
/// from an offline attempt must not remove the registration of its requeued replacement.
pub(super) struct RunningTask {
    pub(super) seq: u64,
    pub(super) token: CancellationToken,
    /// Serializes publication + terminal state with withdrawal of this execution.
    pub(super) publication: Arc<parking_lot::Mutex<()>>,
    pub(super) started_at: Instant,
    /// Time of the latest progress report, used by the watchdog timeout.
    pub(super) last_update: Instant,
    /// Latest percentage reported by the plugin, which may still be pending persistence.
    pub(super) progress: i64,
    /// Whether progress arrived after the last ledger write.
    pub(super) progress_reported: bool,
    pub(super) last_written_progress: i64,
    pub(super) last_write_at: Instant,
}

/// Tasks dispatched this cycle and waiting for execution to start.
struct Dispatched {
    task: SchedTaskRecord,
    seq: u64,
    token: CancellationToken,
}

pub(super) struct SchedulerInner {
    pub(super) config: SchedulerConfig,
    registry_source: RegistrySource,
    runner_factory: RunnerFactory,
    bound: parking_lot::Mutex<Option<Arc<BoundCase>>>,
    pub(super) running: parking_lot::Mutex<HashMap<i64, RunningTask>>,
    run_seq: AtomicU64,
    pub(super) post_actions: PostActionWatcher,
    event_sink: parking_lot::Mutex<Option<EventSink>>,
    targets_source: parking_lot::RwLock<Option<TargetsSource>>,
    loops_started: AtomicBool,
    /// Serialize dispatch, watchdog checks, and external controls to avoid concurrent writes to the
    /// same task.
    pub(super) tick_lock: tokio::sync::Mutex<()>,
    /// Ordering lock for ledger writes and row broadcasts. See [`TaskScheduler::ordered`].
    row_events: parking_lot::Mutex<()>,
}

#[derive(Clone)]
pub struct TaskScheduler {
    pub(super) inner: Arc<SchedulerInner>,
}

impl TaskScheduler {
    pub fn new(
        config: SchedulerConfig,
        registry_source: RegistrySource,
        runner_factory: RunnerFactory,
    ) -> Self {
        let post_actions = PostActionWatcher::new(config.post_action_debounce);
        Self {
            inner: Arc::new(SchedulerInner {
                config,
                registry_source,
                runner_factory,
                bound: parking_lot::Mutex::new(None),
                running: parking_lot::Mutex::new(HashMap::new()),
                run_seq: AtomicU64::new(0),
                post_actions,
                event_sink: parking_lot::Mutex::new(None),
                targets_source: parking_lot::RwLock::new(None),
                loops_started: AtomicBool::new(false),
                tick_lock: tokio::sync::Mutex::new(()),
                row_events: parking_lot::Mutex::new(()),
            }),
        }
    }

    pub fn set_event_sink(&self, sink: impl Fn(SchedEvent) + Send + Sync + 'static) {
        *self.inner.event_sink.lock() = Some(Arc::new(sink));
    }

    /// Where target-scope tasks find the targets of an evidence item.
    /// Without a source no target is known and target tasks cannot be
    /// created.
    pub fn set_targets_source(
        &self,
        source: impl Fn(&str) -> Vec<LocatedTarget> + Send + Sync + 'static,
    ) {
        *self.inner.targets_source.write() = Some(Arc::new(source));
    }

    /// The targets of `image_id` (blocking; see [`TargetsSource`]).
    pub(super) fn targets_for(&self, image_id: &str) -> Vec<LocatedTarget> {
        let source = self.inner.targets_source.read().clone();
        source.map(|source| source(image_id)).unwrap_or_default()
    }

    pub fn register_post_action_handler(
        &self,
        action: impl Into<String>,
        handler: impl PostActionHandler + 'static,
    ) {
        self.inner.post_actions.register_handler(action, handler);
    }

    pub fn registry(&self) -> FunctionRegistry {
        (self.inner.registry_source)()
    }

    pub fn is_bound(&self) -> bool {
        self.inner.bound.lock().is_some()
    }

    pub(super) fn bound(&self) -> Option<Arc<BoundCase>> {
        self.inner.bound.lock().clone()
    }

    pub(super) fn require_bound(&self) -> SchedResult<Arc<BoundCase>> {
        self.bound().ok_or(SchedError::NoCase)
    }

    pub(super) fn emit(&self, event: SchedEvent) {
        let sink = self.inner.event_sink.lock().clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    pub(super) fn emit_task(&self, task: &SchedTaskRecord) {
        self.emit(SchedEvent::TaskChanged {
            task: Box::new(task.clone()),
        });
    }

    /// Treat a task-row write and its broadcast as one step. Start, commit, progress flushes,
    /// controls, and the watchdog can all write concurrently. Hold the same lock from write through
    /// broadcast so observers cannot see an older running status after a newer terminal status. Do
    /// not nest this call.
    pub(super) fn ordered<T>(&self, step: impl FnOnce() -> T) -> T {
        let _ordered = self.inner.row_events.lock();
        step()
    }

    /// Use [`Self::ordered`] to write a row and broadcast the resulting record.
    pub(super) fn write_task(
        &self,
        write: impl FnOnce() -> anyhow::Result<Option<SchedTaskRecord>>,
    ) -> anyhow::Result<Option<SchedTaskRecord>> {
        self.ordered(|| {
            let written = write();
            if let Ok(Some(task)) = &written {
                self.emit_task(task);
            }
            written
        })
    }

    pub(super) fn emit_notice(
        &self,
        kind: SchedNoticeKind,
        task_id: Option<i64>,
        evidence_id: Option<i64>,
        message: impl Into<String>,
    ) {
        self.emit(SchedEvent::Notice {
            notice: SchedNotice {
                kind,
                task_id,
                evidence_id,
                message: message.into(),
            },
        });
    }

    /// Run one scheduler bookkeeping step in the blocking pool. Ledger operations either use this
    /// helper or already run on a blocking thread. Database contention stays off async workers.
    pub(super) async fn on_blocking<T, F>(&self, work: F) -> SchedResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&TaskScheduler) -> T + Send + 'static,
    {
        let scheduler = self.clone();
        tokio::task::spawn_blocking(move || work(&scheduler))
            .await
            .map_err(|error| {
                SchedError::Store(anyhow::anyhow!(
                    "task scheduler database work failed: {error}"
                ))
            })
    }

    // ----- case binding -------------------------------------------------------

    /// Bind the case ledger, recover leftover queued and running tasks through offline handling,
    /// restore PostActionWatcher entries, and start the scheduler loop.
    pub async fn bind_case(&self, ledger_path: &Path, case_dir: PathBuf) -> anyhow::Result<()> {
        if self.is_bound() {
            self.unbind_case().await;
        }
        let ledger_path = ledger_path.to_owned();
        let store = tokio::task::spawn_blocking(move || TaskStore::open(&ledger_path))
            .await
            .map_err(|error| anyhow::anyhow!("open task store: {error}"))??;
        let runner = (self.inner.runner_factory)(&case_dir);
        let bound = Arc::new(BoundCase {
            store: Arc::new(store),
            runner,
            case_dir,
        });
        let _guard = self.inner.tick_lock.lock().await;
        self.on_blocking(move |scheduler| scheduler.recover(&bound))
            .await??;
        drop(_guard);
        self.ensure_loops();
        Ok(())
    }

    /// Recover from the preceding process and make this case current. Call `bind_case` on a
    /// blocking thread.
    fn recover(&self, bound: &Arc<BoundCase>) -> anyhow::Result<()> {
        let offline = bound
            .store
            .reset_active_to_offline("上次会话异常结束，执行器已丢失")?;
        if !offline.is_empty() {
            tracing::info!(
                "task scheduler recovery: {} tasks set offline",
                offline.len()
            );
        }
        *self.inner.bound.lock() = Some(Arc::clone(bound));
        self.inner.post_actions.reset();
        for task in offline {
            self.emit_task(&task);
            self.handle_offline(bound, &task);
        }
        self.inner.post_actions.init_from_db(&bound.store)?;
        Ok(())
    }

    /// Unbind a case by stopping active executions, marking their tasks `offline`, and clearing
    /// in-process registrations. Reopening the case recovers those tasks by requeuing or failing
    /// them.
    pub async fn unbind_case(&self) {
        let _guard = self.inner.tick_lock.lock().await;
        let Some(bound) = self.inner.bound.lock().take() else {
            return;
        };
        let executions: Vec<(i64, u64, Arc<parking_lot::Mutex<()>>)> = self
            .inner
            .running
            .lock()
            .iter()
            .map(|(id, entry)| (*id, entry.seq, Arc::clone(&entry.publication)))
            .collect();
        let settled = self
            .on_blocking({
                let bound = Arc::clone(&bound);
                let executions = executions.clone();
                move |scheduler| {
                    for (task_id, seq, publication) in executions {
                        let _publication = publication.lock();
                        let entry = {
                            let mut running = scheduler.inner.running.lock();
                            if running.get(&task_id).is_some_and(|entry| entry.seq == seq) {
                                running.remove(&task_id)
                            } else {
                                None
                            }
                        };
                        if let Some(entry) = entry {
                            entry.token.cancel();
                        }
                        let offline = scheduler.write_task(|| {
                            bound.store.transition(
                                task_id,
                                &[SchedTaskStatus::Queued, SchedTaskStatus::Running],
                                SchedTaskStatus::Offline,
                                Some("案件已关闭"),
                            )
                        });
                        if let Err(error) = offline {
                            tracing::warn!("unbind: set task {task_id} offline: {error:#}");
                        }
                    }
                }
            })
            .await;
        if let Err(error) = settled {
            tracing::warn!("unbind: {error}");
        }
        for (task_id, seq, _) in executions {
            bound.runner.terminate_worker(task_id, seq).await;
        }
        self.inner.post_actions.reset();
    }

    /// Start dispatch and watchdog loops once per process. Delay the first tick by a full interval
    /// so case binding can finish before dispatch.
    fn ensure_loops(&self) {
        if self.inner.loops_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let dispatcher = self.clone();
        tokio::spawn(async move {
            let period = dispatcher.inner.config.dispatch_interval;
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                dispatcher.dispatch_tick().await;
            }
        });
        let watchdog = self.clone();
        tokio::spawn(async move {
            let period = watchdog.inner.config.check_interval;
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                watchdog.watchdog_tick().await;
            }
        });
    }

    // ----- dispatch -----------------------------------------------------------

    /// One dispatch cycle: flush progress, queue `created` tasks in creation order up to
    /// `max_running`, and run any due evidence post-actions.
    pub async fn dispatch_tick(&self) {
        let _guard = self.inner.tick_lock.lock().await;
        let Some(bound) = self.bound() else {
            return;
        };
        let dispatched = self
            .on_blocking({
                let bound = Arc::clone(&bound);
                move |scheduler| scheduler.dispatch_created(&bound)
            })
            .await;
        let dispatched = match dispatched {
            Ok(dispatched) => dispatched,
            Err(error) => {
                tracing::warn!("dispatch: {error}");
                return;
            }
        };
        for Dispatched { task, seq, token } in dispatched {
            let scheduler = self.clone();
            let bound = Arc::clone(&bound);
            tokio::spawn(async move {
                scheduler.run_task(bound, task, seq, token).await;
            });
        }
    }

    fn dispatch_created(&self, bound: &BoundCase) -> Vec<Dispatched> {
        self.flush_progress(bound);
        let mut dispatched = Vec::new();
        match bound.store.list_by_status(SchedTaskStatus::Created) {
            Ok(created) if !created.is_empty() => {
                let registry = self.registry();
                let mut free_slots = self
                    .inner
                    .config
                    .max_running
                    .saturating_sub(self.inner.running.lock().len());
                for task in created {
                    if registry.get(&task.name).is_none() {
                        self.fail_before_dispatch(
                            bound,
                            &task,
                            "function 已不存在（插件已被移除）",
                        );
                        continue;
                    }
                    if !task.dependence.is_empty() {
                        match upstream::wait_state(&bound.store, &task) {
                            Ok(WaitState::Ready) => {}
                            Ok(WaitState::Pending) => continue,
                            Ok(WaitState::Unmet(reason)) => {
                                self.fail_before_dispatch(bound, &task, &reason);
                                continue;
                            }
                            Err(error) => {
                                tracing::warn!(
                                    "dispatch: producers of task {}: {error:#}",
                                    task.id
                                );
                                continue;
                            }
                        }
                    }
                    if free_slots == 0 {
                        continue;
                    }
                    let queued = self.write_task(|| {
                        bound.store.transition(
                            task.id,
                            &[SchedTaskStatus::Created],
                            SchedTaskStatus::Queued,
                            None,
                        )
                    });
                    let queued = match queued {
                        Ok(Some(queued)) => queued,
                        Ok(None) => continue,
                        Err(error) => {
                            tracing::warn!("dispatch: queue task {}: {error:#}", task.id);
                            continue;
                        }
                    };
                    tracing::info!(
                        "queued task eid:{} tid:{} name {}",
                        queued.evidence_id,
                        queued.id,
                        queued.name
                    );
                    free_slots -= 1;
                    let token = CancellationToken::new();
                    let now = Instant::now();
                    let seq = self.inner.run_seq.fetch_add(1, Ordering::SeqCst);
                    self.inner.running.lock().insert(
                        queued.id,
                        RunningTask {
                            seq,
                            token: token.clone(),
                            publication: Arc::default(),
                            started_at: now,
                            last_update: now,
                            progress: 0,
                            progress_reported: false,
                            last_written_progress: 0,
                            last_write_at: now,
                        },
                    );
                    dispatched.push(Dispatched {
                        task: queued,
                        seq,
                        token,
                    });
                }
            }
            Ok(_) => {}
            Err(error) => tracing::warn!("dispatch: list created tasks: {error:#}"),
        }
        self.run_due_post_actions(bound);
        dispatched
    }

    fn fail_before_dispatch(&self, bound: &BoundCase, task: &SchedTaskRecord, reason: &str) {
        let failed = self.write_task(|| {
            bound.store.transition(
                task.id,
                &[SchedTaskStatus::Created],
                SchedTaskStatus::Failed,
                Some(reason),
            )
        });
        match failed {
            Ok(Some(failed)) => self.after_finish(bound, &failed),
            Ok(None) => {}
            Err(error) => tracing::warn!("dispatch: fail task {}: {error:#}", task.id),
        }
    }

    /// Remove the registration only if its `seq` still belongs to this attempt. Return whether the
    /// registration was removed.
    pub(super) fn remove_running(&self, task_id: i64, seq: u64) -> bool {
        let mut running = self.inner.running.lock();
        if running.get(&task_id).is_some_and(|entry| entry.seq == seq) {
            running.remove(&task_id);
            true
        } else {
            false
        }
    }

    pub(super) fn publication_gate(&self, task_id: i64) -> Option<Arc<parking_lot::Mutex<()>>> {
        self.inner
            .running
            .lock()
            .get(&task_id)
            .map(|entry| Arc::clone(&entry.publication))
    }
}
