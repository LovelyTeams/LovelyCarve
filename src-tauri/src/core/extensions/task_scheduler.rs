//! 插件任务调度全生命周期。
//!
//! | 职责 | 模块 |
//! |---|---|
//! | 案件台账的 `task` / `task_followup` 表 | `store.rs` / `store_evidence.rs` |
//! | 状态机 created/queued/running/success/failed/cancel/offline | `model.rs` |
//! | 从插件包清单注册可调度功能 | `functions.rs` |
//! | 调度循环与任务派发 | `scheduler.rs` |
//! | 插件执行、提交结果与进度广播 | `lifecycle.rs` + `executor.rs` |
//! | 取消、启动、重启与删除任务 | `control.rs` |
//! | 一个插件在一个目标上的一批任务 | `batch.rs` |
//! | 每个作业的状态:任务、已发布的运行与未运行的分析器 | `job_status.rs` |
//! | 离线/超时巡检与分流 | `watchdog.rs` + `lifecycle.rs::handle_offline` |
//! | 检材上线首任务与画像事实触发的后续任务 | `dependence.rs` |
//! | 分析器之间的读取关系:产出方、缺少产出方与成环 | `read_graph.rs` |
//! | 按需先跑产出方与派发前的依赖等待 | `upstream.rs` |
//! | `PostActionWatcher` | `post_action.rs` |
//! | `LOVELYCARVE_TASK_*` 环境变量 | `config.rs` |
//!
//! 一个作业是 (function, 检材, 目标):目标是识别出的系统、选中的文件,
//! 或整个检材。worker 是为每次执行单独拉起的插件实例(lc-plugin-host 子
//! 进程);同一插件的多条任务并行,总数受 `LOVELYCARVE_TASK_MAX_RUNNING`
//! 限制。任务不能暂停:取消即结束执行,重启从头再跑。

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
