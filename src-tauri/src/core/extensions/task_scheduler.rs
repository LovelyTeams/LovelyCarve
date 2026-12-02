//! Plugin task scheduling and lifecycle.
//!
//! | Responsibility | Module |
//! |---|---|
//! | `task` and `task_followup` tables in the case ledger | `store.rs`, `store_evidence.rs` |
//! | States: created, queued, running, success, failed, cancel, offline | `model.rs` |
//! | Register schedulable functions from package manifests | `functions.rs` |
//! | Scheduling loop and task dispatch | `scheduler.rs` |
//! | Run plugins, publish results, and broadcast progress | `lifecycle.rs`, `executor.rs` |
//! | Cancel, start, restart, and delete tasks | `control.rs` |
//! | Tasks for one plugin on one target | `batch.rs` |
//! | Per-job tasks, published runs, and analyzers that have never run | `job_status.rs` |
//! | Detect offline or timed-out tasks and handle them | `watchdog.rs`, `lifecycle.rs::handle_offline` |
//! | Initial tasks when evidence opens and follow-ups triggered by profile facts | `dependence.rs` |
//! | Analyzer read dependencies, missing producers, and cycles | `read_graph.rs` |
//! | Start producers on demand and wait for dependencies before dispatch | `upstream.rs` |
//! | `PostActionWatcher` | `post_action.rs` |
//! | `LOVELYCARVE_TASK_*` environment variables | `config.rs` |
//!
//! A job identifies a function, an evidence item, and a target. The target can be a detected
//! system, a selected file, or the whole evidence item. Each execution starts a separate plugin
//! instance in an lc-plugin-host child process. Tasks from the same plugin can run concurrently,
//! bounded by `LOVELYCARVE_TASK_MAX_RUNNING` across all plugins. Cancellation ends execution.
//! Restarting runs it again from the beginning.

mod batch;
mod config;
mod control;
mod dependence;
mod executor;
mod functions;
pub mod job_status;
mod lifecycle;
mod model;
mod post_action;
mod read_graph;
mod scheduler;
mod store;
mod store_evidence;
mod upstream;
mod watchdog;

#[cfg(test)]
mod scheduler_tests;

pub use batch::SchedBatch;
pub use config::{SchedError, SchedResult, SchedulerConfig};
pub use control::EvidenceWithdrawal;
pub use dependence::{LocatedTarget, TaskTarget};
pub use executor::{BoxFuture, ExecutionOutcome, TaskExecution, TaskProgress, TaskRunner};
pub use functions::{
    function_name, FunctionChoice, FunctionOption, FunctionRead, FunctionRegistry, SchedFunction,
};
pub use model::{
    EvidenceTaskStatus, NewTask, SchedEvent, SchedNotice, SchedNoticeKind, SchedTaskRecord,
    SchedTaskStatus, TaskInfo, TaskParams, TaskResult,
};
pub use post_action::{PostAction, PostActionHandler, PostActionRequest};
pub use scheduler::{RegistrySource, RunnerFactory, TargetsSource, TaskScheduler};
pub use store::{InsertOutcome, TaskFilter, TaskStore};
pub use upstream::job_key;
