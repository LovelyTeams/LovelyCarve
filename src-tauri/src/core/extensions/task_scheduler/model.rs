//! Scheduler data model for task states, persisted rows, and broadcast events.
//!
//! The case ledger stores `created`, `queued`, `running`, `success`, `failed`, `cancel`, `pause`,
//! and `offline` verbatim in `task.status` and validates them with a CHECK constraint. Plugin,
//! analyzer, trigger, parent task, and failure reason each have a column. Only `params` and
//! `result` are JSON. [`SchedTaskRecord`] carries those columns in `info` on the wire. `pause`
//! exists only in legacy cases, and a paused legacy task can be started or cancelled.

use serde::{Deserialize, Serialize};

use crate::core::extensions::plugin::TaskTrigger;

/// Task state. The watchdog or process shutdown can mark a task `Offline` until the offline handler
/// requeues it for an automatic run or fails it for a manual run.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SchedTaskStatus {
    Created,
    Queued,
    Running,
    Success,
    Failed,
    Cancel,
    Pause,
    Offline,
}

impl SchedTaskStatus {
    pub const ALL: [Self; 8] = [
        Self::Created,
        Self::Queued,
        Self::Running,
        Self::Success,
        Self::Failed,
        Self::Cancel,
        Self::Pause,
        Self::Offline,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancel => "cancel",
            Self::Pause => "pause",
            Self::Offline => "offline",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == text)
    }

    /// Terminal state. The scheduler does not transition from it.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Success | Self::Failed | Self::Cancel)
    }

    /// PostActionWatcher's completion rule. Terminal tasks are complete. Paused and offline tasks
    /// are still unfinished.
    pub fn is_finished(self) -> bool {
        self.is_terminal()
    }

    /// States from which cancellation is allowed.
    pub fn can_cancel(self) -> bool {
        matches!(
            self,
            Self::Created | Self::Queued | Self::Running | Self::Pause | Self::Offline
        )
    }

    /// States from which a task can be started: offline or paused in a legacy case.
    pub fn can_start(self) -> bool {
        matches!(self, Self::Pause | Self::Offline)
    }

    /// States from which a task can be restarted. Restarting a terminal task creates a new one.
    pub fn can_restart(self) -> bool {
        self.is_terminal() || matches!(self, Self::Offline)
    }

    /// States counted toward scheduling and active execution.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Created | Self::Queued | Self::Running)
    }
}

/// Task arguments stored as JSON in `task.params`, including the job's target and user-selected
/// options. Ignore older row fields such as platform and child item.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskParams {
    /// File scope. This is the node to analyze.
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    /// System scope. Identifier of the detected system, such as `linux@part:2`.
    #[serde(default)]
    pub system_id: Option<String>,
    /// Display name for the target, such as the system or file name.
    #[serde(default)]
    pub target_label: Option<String>,
    /// Analyzer options validated against its package declaration.
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
    /// Batch ID shared by tasks created together for a plugin's analyzers on one target. The task
    /// center groups rows by it. Standalone tasks have no batch ID.
    #[serde(default)]
    pub batch: Option<String>,
}

impl TaskParams {
    /// Job target within the evidence: a system ID, a file node, or an empty string for the entire
    /// evidence. Singleton constraints and result replacement use the function, evidence, and
    /// target as the job identity.
    pub fn target_key(&self) -> &str {
        self.system_id
            .as_deref()
            .or(self.node_id.as_deref())
            .unwrap_or_default()
    }
}

/// Plugin and scheduling metadata on the wire. The ledger stores columns separately and obtains
/// `image_id` from the evidence row.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub plugin_id: String,
    pub analyzer: String,
    pub image_id: String,
    pub trigger: TaskTrigger,
    /// Previous task ID in a dependency chain or restart.
    #[serde(default)]
    pub parent_tid: Option<i64>,
    /// Most recent failure or offline reason for display.
    #[serde(default)]
    pub error: Option<String>,
}

/// Commit result in `task.result` JSON. Read legacy `artifactCount` as a record count.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResult {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default, alias = "artifactCount")]
    pub record_count: u64,
    /// Number of timestamps projected to the timeline.
    #[serde(default)]
    pub timeline_count: u64,
    /// Number of warnings saved during the run. See the run audit for details.
    #[serde(default)]
    pub warning_count: u64,
    /// Number of source bytes synthesized with zeroes after read faults.
    #[serde(default)]
    pub synthetic_bytes: u64,
    /// Run ID in the evidence item's `records.db` or legacy `analysis.db`.
    #[serde(default)]
    pub run_id: Option<String>,
}

/// Complete task view used by the frontend list and broadcast events. Timestamps use the ledger's
/// UTC RFC 3339 format.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedTaskRecord {
    pub id: i64,
    /// Function name (`<plugin id>/<analyzer>`), used to match dependencies.
    pub name: String,
    pub display_name: String,
    pub type_name: String,
    /// Integer primary key of the ledger evidence row.
    pub evidence_id: i64,
    pub progress: i64,
    pub params: TaskParams,
    pub result: Option<TaskResult>,
    pub dependence: String,
    pub status: SchedTaskStatus,
    pub info: TaskInfo,
    pub can_pause: bool,
    pub single_instance: bool,
    pub internal: bool,
    /// Elapsed seconds. For terminal tasks, calculate from the start and end timestamps.
    pub spend_time_secs: Option<i64>,
    /// Estimated remaining seconds, extrapolated linearly from progress.
    pub remain_time_secs: Option<i64>,
    pub start_at: Option<String>,
    pub create_at: String,
    pub update_at: String,
}

/// Task creation input. Derive the image ID from `evidence_id` rather than storing it twice.
#[derive(Clone, Debug, PartialEq)]
pub struct NewTask {
    /// Function name (`<plugin id>/<analyzer>`).
    pub name: String,
    pub display_name: String,
    pub type_name: String,
    pub evidence_id: i64,
    pub plugin_id: String,
    pub analyzer: String,
    pub trigger: TaskTrigger,
    /// Preceding task that triggered this one, either the fact publisher or the restarted task.
    pub parent_tid: Option<i64>,
    pub params: TaskParams,
    pub single_instance: bool,
    pub internal: bool,
    /// Producer tasks that this task waits for, formatted by `upstream::format_waits`. Empty when
    /// there are none.
    pub depends_on: String,
}

/// Compute per-evidence task status from the current rows. PostActionWatcher uses this to detect
/// completion without persisting the aggregate.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceTaskStatus {
    pub total: u64,
    pub created: u64,
    pub queued: u64,
    pub running: u64,
    pub success: u64,
    pub failed: u64,
    pub cancel: u64,
    pub pause: u64,
    pub offline: u64,
}

impl EvidenceTaskStatus {
    pub fn from_statuses(statuses: impl IntoIterator<Item = SchedTaskStatus>) -> Self {
        let mut aggregate = Self::default();
        for status in statuses {
            aggregate.total += 1;
            match status {
                SchedTaskStatus::Created => aggregate.created += 1,
                SchedTaskStatus::Queued => aggregate.queued += 1,
                SchedTaskStatus::Running => aggregate.running += 1,
                SchedTaskStatus::Success => aggregate.success += 1,
                SchedTaskStatus::Failed => aggregate.failed += 1,
                SchedTaskStatus::Cancel => aggregate.cancel += 1,
                SchedTaskStatus::Pause => aggregate.pause += 1,
                SchedTaskStatus::Offline => aggregate.offline += 1,
            }
        }
        aggregate
    }

    pub fn finished(&self) -> u64 {
        self.success + self.failed + self.cancel
    }

    pub fn all_finished(&self) -> bool {
        self.total > 0 && self.finished() == self.total
    }
}

/// Frontend notifications for offline, timed-out, or completed work from the watchdog and
/// PostActionWatcher.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SchedNoticeKind {
    TaskOffline,
    TaskTimeout,
    AllTasksFinished,
    PostActionFailed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedNotice {
    pub kind: SchedNoticeKind,
    pub task_id: Option<i64>,
    pub evidence_id: Option<i64>,
    pub message: String,
}

/// Scheduler events. Box task rows to keep other variants small.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SchedEvent {
    TaskChanged { task: Box<SchedTaskRecord> },
    TaskRemoved { task_id: i64, evidence_id: i64 },
    Notice { notice: SchedNotice },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_through_text_and_serde() {
        for status in SchedTaskStatus::ALL {
            assert_eq!(SchedTaskStatus::parse(status.as_str()), Some(status));
            let json = serde_json::to_string(&status).expect("serialize");
            assert_eq!(json, format!("\"{}\"", status.as_str()));
            let parsed: SchedTaskStatus = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(parsed, status);
        }
        assert_eq!(SchedTaskStatus::parse("restarting"), None);
    }

    #[test]
    fn transition_guards_follow_reference_state_machine() {
        assert!(SchedTaskStatus::Running.can_cancel());
        assert!(SchedTaskStatus::Pause.can_cancel());
        assert!(!SchedTaskStatus::Success.can_cancel());
        assert!(SchedTaskStatus::Pause.can_start());
        assert!(SchedTaskStatus::Offline.can_start());
        assert!(!SchedTaskStatus::Running.can_start());
        assert!(SchedTaskStatus::Failed.can_restart());
        assert!(SchedTaskStatus::Offline.can_restart());
        assert!(!SchedTaskStatus::Queued.can_restart());
        assert!(SchedTaskStatus::Cancel.is_finished());
        assert!(!SchedTaskStatus::Offline.is_finished());
    }

    #[test]
    fn evidence_aggregate_counts_every_status() {
        let aggregate = EvidenceTaskStatus::from_statuses([
            SchedTaskStatus::Success,
            SchedTaskStatus::Failed,
            SchedTaskStatus::Running,
            SchedTaskStatus::Cancel,
        ]);
        assert_eq!(
            aggregate,
            EvidenceTaskStatus {
                total: 4,
                created: 0,
                queued: 0,
                running: 1,
                success: 1,
                failed: 1,
                cancel: 1,
                pause: 0,
                offline: 0,
            }
        );
        assert_eq!(aggregate.finished(), 3);
        assert!(!aggregate.all_finished());
        assert!(EvidenceTaskStatus::from_statuses([SchedTaskStatus::Success]).all_finished());
        assert!(!EvidenceTaskStatus::default().all_finished());
    }

    #[test]
    fn old_task_rows_still_parse() {
        let params: TaskParams = serde_json::from_str(
            r#"{"nodeId":null,"fileName":null,"platform":"linux","subItems":["用户列表"]}"#,
        )
        .expect("old params");
        assert_eq!(params, TaskParams::default());
        let result: TaskResult = serde_json::from_str(
            r#"{"summary":"done","artifactCount":7,"timelineCount":2,"findingCount":0,"runId":"run_1"}"#,
        )
        .expect("old result");
        assert_eq!(result.record_count, 7);
        assert_eq!(result.run_id.as_deref(), Some("run_1"));
        let system = TaskParams {
            system_id: Some("linux@part:2".to_owned()),
            node_id: Some("ignored".to_owned()),
            ..TaskParams::default()
        };
        assert_eq!(system.target_key(), "linux@part:2");
    }
}
