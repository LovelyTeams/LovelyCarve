//! Task execution, cancellation and progress contracts for scheduler runners.
use super::model::{SchedTaskRecord, TaskResult};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio_util::sync::CancellationToken;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Progress callback carrying `(current, total)`. It updates only the scheduler's in-memory
/// registration, so a plugin waiting for acknowledgment cannot block on the database lock.
pub type TaskProgress = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// Result of committing one execution.
#[derive(Clone, Debug, PartialEq)]
pub enum ExecutionOutcome {
    Success(TaskResult),
    Failed(String),
}

/// One attempt dispatched from the scheduler to the executor.
pub struct TaskExecution {
    /// Distinguish attempts for the same task. Requeueing after an offline detection uses a new
    /// `seq`.
    pub seq: u64,
    /// Revoked on cancellation, pause, timeout, or case closure.
    pub token: CancellationToken,
    pub progress: TaskProgress,
}

/// Task execution backend. The implementation receives a `running` task and returns its commit
/// result. It can execute multiple tasks concurrently, including tasks from the same plugin. Honor
/// `execution.token` promptly and report progress through `execution.progress`. `terminate_worker`
/// stops the plugin instance for cancellation, pause, or timeout. `worker_alive` supports watchdog
/// offline checks. Both identify an attempt by `(task_id, seq)` so they cannot affect a newer
/// attempt.
pub trait TaskRunner: Send + Sync {
    fn run(
        &self,
        task: SchedTaskRecord,
        execution: TaskExecution,
    ) -> BoxFuture<'static, ExecutionOutcome>;

    /// Publish prepared outputs only after the scheduler fences this execution
    /// against cancellation, pause, timeout and case close. Runs on a blocking
    /// worker; return the persisted output identity in the resulting TaskResult.
    /// An error must leave no published outputs behind.
    fn publish_results(
        &self,
        _task: &SchedTaskRecord,
        _seq: u64,
        result: TaskResult,
    ) -> anyhow::Result<TaskResult> {
        Ok(result)
    }

    /// Release unpublished output held for a completed or superseded execution.
    fn discard_execution(&self, _task_id: i64, _seq: u64) {}

    /// Remove only the outputs identified by task.result after task deletion
    /// or failed ledger commit. Errors are logged without undoing deletion.
    /// Runners that publish no external outputs can keep the default no-op.
    fn remove_results(&self, _task: &SchedTaskRecord) -> anyhow::Result<()> {
        Ok(())
    }

    fn terminate_worker(&self, task_id: i64, seq: u64) -> BoxFuture<'static, ()>;

    fn worker_alive(&self, task_id: i64, seq: u64) -> BoxFuture<'static, bool>;
}
