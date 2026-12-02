//! Scheduler controls for task creation, cancellation, start, restart, and deletion, with evidence
//! open and removal hooks.
//!
//! Each operation checks the state machine's `can_*` methods in `model.rs`, writes the ledger, and
//! broadcasts the change. Cancelling a running task revokes its token and stops that task's worker.
//! Other tasks from the same plugin keep running. Apply a state transition only from the state that
//! was read. If a concurrent commit wins, report that the state has changed.
//!
//! Synchronous queries, task creation, and evidence startup directly access the ledger and belong
//! on a blocking thread. Async methods move ledger operations to the blocking pool themselves.

use std::sync::Arc;

use super::{
    config::{SchedError, SchedResult},
    dependence::{self, LocatedTarget, TaskTarget},
    functions::SchedFunction,
    model::{NewTask, SchedTaskRecord, SchedTaskStatus, TaskParams},
    scheduler::{BoundCase, TaskScheduler},
    store::{InsertOutcome, TaskFilter},
    upstream::{format_waits, Planner},
};

/// Whether new tasks of `function` may wait for producers: it reads other
/// analyzers' records or waits for profile facts.
pub(super) fn needs_upstream(function: &SchedFunction) -> bool {
    !function.reads.is_empty() || !function.requires.is_empty()
}
use crate::core::common::error::Failure;
use crate::core::extensions::plugin::{AnalyzerScope, TaskTrigger};

/// Task cleanup before evidence removal, returned by [`TaskScheduler::withdraw_evidence`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidenceWithdrawal {
    /// Primary key in the ledger, or `None` when no case is bound or the evidence is absent.
    pub evidence_id: Option<i64>,
    /// All tasks for the evidence item. Removing its ledger row cascades to these tasks.
    pub task_ids: Vec<i64>,
    /// Number of unfinished tasks cancelled by this operation.
    pub cancelled: usize,
}

/// Control operation for changing one task's state.
#[derive(Clone, Copy, Debug)]
enum Control {
    Cancel,
    Start,
}

impl Control {
    fn action(self) -> &'static str {
        match self {
            Self::Cancel => "取消",
            Self::Start => "启动",
        }
    }

    fn target(self) -> SchedTaskStatus {
        match self {
            Self::Cancel => SchedTaskStatus::Cancel,
            Self::Start => SchedTaskStatus::Created,
        }
    }

    fn allows(self, task: &SchedTaskRecord) -> bool {
        match self {
            Self::Cancel => task.status.can_cancel(),
            Self::Start => task.status.can_start(),
        }
    }
}

/// A manual task's target, checked against its analyzer: the options, and
/// for a system analyzer a system of `systems` it applies to (whose label
/// the task keeps). Fields of the other scopes are dropped.
pub(super) fn manual_target(
    function: &SchedFunction,
    evidence_id: i64,
    mut params: TaskParams,
    targets: &[LocatedTarget],
) -> SchedResult<TaskTarget> {
    function.check_params(&params)?;
    if function.scope == AnalyzerScope::Target {
        let target_id = params.system_id.clone().unwrap_or_default();
        let target = targets
            .iter()
            .find(|target| target.id == target_id)
            .ok_or_else(|| SchedError::InvalidParams(format!("检材上没有目标 {target_id}")))?;
        if !function.applies_to(&target.kind) {
            return Err(SchedError::InvalidParams(format!(
                "{} 不适用于 {}",
                function.display_name, target.label
            )));
        }
        params.target_label = Some(target.label.clone());
    }
    if function.scope != AnalyzerScope::Target {
        params.system_id = None;
    }
    if function.scope != AnalyzerScope::Files {
        params.node_id = None;
        params.file_name = None;
    }
    Ok(TaskTarget {
        evidence_id,
        params,
    })
}

impl TaskScheduler {
    // ----- queries ------------------------------------------------------------

    pub fn list(&self, filter: &TaskFilter) -> SchedResult<Vec<SchedTaskRecord>> {
        match self.bound() {
            Some(bound) => Ok(bound.store.list(filter)?),
            None => Ok(Vec::new()),
        }
    }

    /// Filter tasks by image ID. Unknown evidence yields an empty list.
    pub fn list_for_image(
        &self,
        image_id: Option<&str>,
        include_internal: bool,
    ) -> SchedResult<Vec<SchedTaskRecord>> {
        let Some(bound) = self.bound() else {
            return Ok(Vec::new());
        };
        let evidence_id = match image_id {
            Some(image_id) => match bound.store.evidence_id_for_image(image_id)? {
                Some(evidence_id) => Some(evidence_id),
                None => return Ok(Vec::new()),
            },
            None => None,
        };
        Ok(bound.store.list(&TaskFilter {
            evidence_id,
            include_internal,
        })?)
    }

    pub fn get(&self, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let bound = self.require_bound()?;
        bound
            .store
            .get(task_id)?
            .ok_or(SchedError::TaskNotFound(task_id))
    }

    // ----- create -------------------------------------------------------------

    /// Create a task manually. Validate the target and options against the analyzer's scope and
    /// declarations. A target-scoped analyzer needs an applicable detected system or detector
    /// target on this evidence. A singleton match returns the existing task. This can detect
    /// systems or run detectors and belongs on a blocking thread.
    pub fn create_task(
        &self,
        function: &str,
        image_id: &str,
        params: TaskParams,
    ) -> SchedResult<InsertOutcome> {
        let bound = self.require_bound()?;
        let registry = self.registry();
        let function = registry
            .get(function)
            .ok_or_else(|| SchedError::FunctionUnknown(function.to_owned()))?;
        let targets = if function.scope == AnalyzerScope::Target || needs_upstream(function) {
            self.targets_for(image_id)
        } else {
            Vec::new()
        };
        let evidence_id = bound
            .store
            .evidence_id_for_image(image_id)?
            .ok_or_else(|| SchedError::EvidenceUnknown(image_id.to_owned()))?;
        let target = manual_target(function, evidence_id, params, &targets)?;
        self.insert_manual(&bound, function, &target, image_id, &targets)
    }

    /// Inserts a manual task [`manual_target`] checked and announces it,
    /// after the tasks of the producers it waits for (see
    /// [`super::upstream`]).
    pub(super) fn insert_manual(
        &self,
        bound: &BoundCase,
        function: &SchedFunction,
        target: &TaskTarget,
        image_id: &str,
        targets: &[LocatedTarget],
    ) -> SchedResult<InsertOutcome> {
        let mut new_task =
            dependence::new_task_for_function(function, target, TaskTrigger::Manually, None);
        if function.single_instance {
            if let Some(existing) = bound.store.unfinished_task(
                &function.function,
                target.evidence_id,
                target.params.target_key(),
            )? {
                return Ok(InsertOutcome::Existing(existing));
            }
        }
        new_task.depends_on = self.plan_upstream(bound, function, target, image_id, targets)?;
        let outcome = self.ordered(|| {
            let outcome = bound.store.insert_task(&new_task);
            if let Ok(InsertOutcome::Created(task)) = &outcome {
                self.emit_task(task);
            }
            outcome
        })?;
        match &outcome {
            InsertOutcome::Created(task) => {
                self.inner.post_actions.on_task_created(task.evidence_id);
            }
            InsertOutcome::Existing(task) => tracing::info!(
                "task {} for evidence {} already exists (tid {})",
                task.name,
                task.evidence_id,
                task.id
            ),
        }
        Ok(outcome)
    }

    /// Creates the tasks of the producers a new task of `function` waits for
    /// and returns its `depends_on` (see [`super::upstream`]). `targets` are
    /// the evidence's targets when the caller already has them.
    pub(super) fn plan_upstream(
        &self,
        bound: &BoundCase,
        function: &SchedFunction,
        target: &TaskTarget,
        image_id: &str,
        targets: &[LocatedTarget],
    ) -> SchedResult<String> {
        if let Some(reason) = &function.unavailable {
            return Err(SchedError::InvalidParams(format!(
                "{} 不可用：{reason}",
                function.display_name
            )));
        }
        if !needs_upstream(function) {
            return Ok(String::new());
        }
        let located;
        let targets = if targets.is_empty() {
            located = self.targets_for(image_id);
            located.as_slice()
        } else {
            targets
        };
        let published = crate::core::analysis::results::record_query::published_job_keys(
            &bound.case_dir,
            image_id,
        )
        .map_err(SchedError::Store)?;
        let registry = self.registry();
        self.ordered(|| {
            let mut planner = Planner::new(
                &bound.store,
                &registry,
                target.evidence_id,
                targets,
                &published,
            );
            let waits = planner.waits(function, target.params.target_key());
            for task in &planner.created {
                self.emit_task(task);
                self.inner.post_actions.on_task_created(task.evidence_id);
                tracing::info!(
                    "task {} on {:?} runs first for {}",
                    task.name,
                    task.params.target_key(),
                    function.function
                );
            }
            waits.map(|waits| format_waits(&waits))
        })
    }

    // ----- evidence hooks -----------------------------------------------------

    /// When evidence becomes available, create a task for each automatic function that needs no
    /// facts, one per matching target for target-scoped functions. Run on a blocking thread.
    pub fn on_evidence_online(&self, image_id: &str) -> SchedResult<Vec<InsertOutcome>> {
        let bound = self.require_bound()?;
        let evidence_id = bound
            .store
            .evidence_id_for_image(image_id)?
            .ok_or_else(|| SchedError::EvidenceUnknown(image_id.to_owned()))?;
        let registry = self.registry();
        // Finding targets reads the evidence: only when an analyzer needs it.
        let targets = if registry
            .auto_roots()
            .any(|function| function.scope == AnalyzerScope::Target)
        {
            self.targets_for(image_id)
        } else {
            Vec::new()
        };
        let outcomes = self.ordered(|| {
            let outcomes =
                dependence::create_first_tasks(&bound.store, &registry, evidence_id, &targets);
            for outcome in outcomes.iter().flatten() {
                if let InsertOutcome::Created(task) = outcome {
                    self.emit_task(task);
                }
            }
            outcomes
        })?;
        for outcome in &outcomes {
            if let InsertOutcome::Created(task) = outcome {
                self.inner.post_actions.on_task_created(task.evidence_id);
            }
        }
        Ok(outcomes)
    }

    /// Before removing evidence, cancel every unfinished task and return all its tasks. The ledger
    /// cascades their deletion from the evidence row. Then call [`Self::forget_evidence`] to
    /// broadcast removal.
    pub async fn withdraw_evidence(&self, image_id: &str) -> SchedResult<EvidenceWithdrawal> {
        let Some(bound) = self.bound() else {
            return Ok(EvidenceWithdrawal::default());
        };
        let image_id = image_id.to_owned();
        let (evidence_id, tasks) = self
            .on_blocking(
                move |_| -> SchedResult<(Option<i64>, Vec<SchedTaskRecord>)> {
                    match bound.store.evidence_id_for_image(&image_id)? {
                        Some(evidence_id) => Ok((
                            Some(evidence_id),
                            bound.store.list_for_evidence(evidence_id)?,
                        )),
                        None => Ok((None, Vec::new())),
                    }
                },
            )
            .await??;
        let mut cancelled = 0;
        for task in &tasks {
            if !task.status.can_cancel() {
                continue;
            }
            match self.cancel(task.id).await {
                Ok(_) => cancelled += 1,
                // Finished or removed meanwhile: nothing left to cancel.
                Err(SchedError::InvalidState { .. } | SchedError::TaskNotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(EvidenceWithdrawal {
            evidence_id,
            task_ids: tasks.iter().map(|task| task.id).collect(),
            cancelled,
        })
    }

    /// After the evidence row and its tasks have been deleted, broadcast task removal and discard
    /// post-action registrations.
    pub fn forget_evidence(&self, withdrawal: &EvidenceWithdrawal) {
        let Some(evidence_id) = withdrawal.evidence_id else {
            return;
        };
        self.inner.post_actions.forget(evidence_id);
        for task_id in &withdrawal.task_ids {
            self.emit(super::model::SchedEvent::TaskRemoved {
                task_id: *task_id,
                evidence_id,
            });
        }
    }

    // ----- control ------------------------------------------------------------

    /// Cancel a task by checking its state, setting it to `cancel`, terminating the worker, and
    /// handling completion.
    pub async fn cancel(&self, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let bound = self.require_bound()?;
        let _guard = self.inner.tick_lock.lock().await;
        let (task, cancelled) = self
            .on_blocking({
                let bound = Arc::clone(&bound);
                move |scheduler| scheduler.apply_control(&bound, task_id, Control::Cancel)
            })
            .await??;
        self.stop_execution(&bound, &task).await;
        self.on_blocking({
            let bound = Arc::clone(&bound);
            let cancelled = cancelled.clone();
            move |scheduler| scheduler.after_finish(&bound, &cancelled)
        })
        .await?;
        Ok(cancelled)
    }

    /// Start a task by requeuing it as `created` if offline or if paused in a legacy case.
    pub async fn start(&self, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let bound = self.require_bound()?;
        let _guard = self.inner.tick_lock.lock().await;
        self.on_blocking(move |scheduler| scheduler.start_task(&bound, task_id))
            .await?
    }

    /// Restart a terminal task by creating a new task with `parent_tid` set to the original.
    /// Requeue an offline task directly.
    pub async fn restart(&self, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let bound = self.require_bound()?;
        let _guard = self.inner.tick_lock.lock().await;
        self.on_blocking(move |scheduler| scheduler.restart_task(&bound, task_id))
            .await?
    }

    /// Delete a terminal task and broadcast removal.
    pub async fn remove(&self, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let bound = self.require_bound()?;
        let _guard = self.inner.tick_lock.lock().await;
        self.on_blocking(move |scheduler| scheduler.remove_task(&bound, task_id))
            .await?
    }

    /// Set evidence post-actions in the ledger's `task_followup` and reset execution markers.
    pub fn set_evidence_post_actions(
        &self,
        image_id: &str,
        actions_json: Option<&str>,
    ) -> SchedResult<()> {
        let bound = self.require_bound()?;
        let evidence_id = bound
            .store
            .evidence_id_for_image(image_id)?
            .ok_or_else(|| SchedError::EvidenceUnknown(image_id.to_owned()))?;
        if let Some(text) = actions_json {
            serde_json::from_str::<Vec<super::post_action::PostAction>>(text).map_err(|error| {
                anyhow::anyhow!(Failure::invalid_input(format!(
                    "post actions JSON invalid: {error}"
                )))
            })?;
        }
        bound
            .store
            .set_evidence_post_actions(evidence_id, actions_json)?;
        Ok(())
    }

    /// Validate and apply a transition, returning the old and new states. If a commit changes the
    /// state between read and write, return `InvalidState` with the current state.
    fn apply_control(
        &self,
        bound: &BoundCase,
        task_id: i64,
        control: Control,
    ) -> SchedResult<(SchedTaskRecord, SchedTaskRecord)> {
        let publication = self.publication_gate(task_id);
        let _publication = publication.as_ref().map(|gate| gate.lock());
        let task = bound
            .store
            .get(task_id)?
            .ok_or(SchedError::TaskNotFound(task_id))?;
        if !control.allows(&task) {
            return Err(SchedError::InvalidState {
                task_id,
                status: task.status.as_str(),
                action: control.action(),
            });
        }
        let Some(updated) = self.write_task(|| {
            bound
                .store
                .transition(task_id, &[task.status], control.target(), None)
        })?
        else {
            let current = bound
                .store
                .get(task_id)?
                .ok_or(SchedError::TaskNotFound(task_id))?;
            return Err(SchedError::InvalidState {
                task_id,
                status: current.status.as_str(),
                action: control.action(),
            });
        };
        Ok((task, updated))
    }

    fn start_task(&self, bound: &BoundCase, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let (_, started) = self.apply_control(bound, task_id, Control::Start)?;
        Ok(started)
    }

    fn restart_task(&self, bound: &BoundCase, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let task = bound
            .store
            .get(task_id)?
            .ok_or(SchedError::TaskNotFound(task_id))?;
        if !task.status.can_restart() {
            return Err(SchedError::InvalidState {
                task_id,
                status: task.status.as_str(),
                action: "重启",
            });
        }
        if task.status == SchedTaskStatus::Offline {
            return self.start_task(bound, task_id);
        }
        let registry = self.registry();
        let function = registry
            .get(&task.name)
            .ok_or_else(|| SchedError::FunctionUnknown(task.name.clone()))?;
        let depends_on = self.plan_upstream(
            bound,
            function,
            &TaskTarget {
                evidence_id: task.evidence_id,
                params: task.params.clone(),
            },
            &task.info.image_id,
            &[],
        )?;
        let new_task = NewTask {
            name: task.name.clone(),
            display_name: function.display_name.clone(),
            type_name: function.type_name.clone(),
            evidence_id: task.evidence_id,
            plugin_id: task.info.plugin_id.clone(),
            analyzer: task.info.analyzer.clone(),
            trigger: task.info.trigger,
            parent_tid: Some(task.id),
            params: task.params.clone(),
            single_instance: function.single_instance,
            internal: function.internal,
            depends_on,
        };
        tracing::info!("restarting task {} ({})", task.id, task.name);
        let outcome = self.ordered(|| {
            let outcome = bound.store.insert_task(&new_task);
            if let Ok(InsertOutcome::Created(created)) = &outcome {
                self.emit_task(created);
            }
            outcome
        })?;
        if let InsertOutcome::Created(created) = &outcome {
            self.inner.post_actions.on_task_created(created.evidence_id);
        }
        Ok(outcome.into_record())
    }

    fn remove_task(&self, bound: &BoundCase, task_id: i64) -> SchedResult<SchedTaskRecord> {
        let publication = self.publication_gate(task_id);
        let _publication = publication.as_ref().map(|gate| gate.lock());
        let task = bound
            .store
            .get(task_id)?
            .ok_or(SchedError::TaskNotFound(task_id))?;
        if !task.status.is_terminal() {
            return Err(SchedError::InvalidState {
                task_id,
                status: task.status.as_str(),
                action: "删除",
            });
        }
        let removed = bound
            .store
            .remove(task_id)?
            .ok_or(SchedError::TaskNotFound(task_id))?;
        // Also clean up published results and timeline projections when deleting a task. A cleanup
        // failure can leave an orphan run but does not prevent task removal.
        if let Err(error) = bound.runner.remove_results(&removed) {
            tracing::warn!(
                "remove analysis results for task {} ({}): {error:#}",
                removed.id,
                removed.name
            );
        }
        if let Err(error) = self
            .inner
            .post_actions
            .on_task_removed(&bound.store, removed.evidence_id)
        {
            tracing::warn!("PostActionWatcher on remove tid {task_id}: {error:#}");
        }
        self.emit(super::model::SchedEvent::TaskRemoved {
            task_id,
            evidence_id: removed.evidence_id,
        });
        Ok(removed)
    }

    /// Revoke the execution token, remove its live registration, and stop its plugin instance. An
    /// undispatched or offline task has no local execution to revoke.
    async fn stop_execution(&self, bound: &Arc<BoundCase>, task: &SchedTaskRecord) {
        let entry = self.inner.running.lock().remove(&task.id);
        let Some(entry) = entry else {
            return;
        };
        entry.token.cancel();
        bound.runner.terminate_worker(task.id, entry.seq).await;
    }
}
