// Plugin task scheduling IPC. Typed wrappers over the `sched_*` backend commands.
// Interfaces mirror the Rust serde structs in `core::extensions::task_scheduler`
// (camelCase on the wire). The task center lists plugin and built-in tasks together through
// `taskList` and `task-entry`. See `taskRuntime.ts`.
//
// Lifecycle: created → queued → running → success | failed | cancel. `offline` is a recoverable
// intermediate state. `pause` is retained only for rows in older cases. Those tasks can be
// restarted from the beginning or cancelled. Task rows persist in the `task` table of `case.db` and
// remain visible when the case reopens. The process retains only active run handles. Timestamps use
// RFC 3339 UTC.
import { invokeCmd } from './client';
import type { AnalyzerScope, AnalyzerTrigger } from './plugins';
import type { ImageId, NodeId } from './ids';

/** Rust `SchedTaskStatus`(serde lowercase)。 */
export type SchedTaskStatus =
  | 'created'
  | 'queued'
  | 'running'
  | 'success'
  | 'failed'
  | 'cancel'
  | 'pause'
  | 'offline';

/** Rust `TaskTrigger`(serde snake_case)。 */
export type SchedTaskTrigger = AnalyzerTrigger;

/**
 * Task target and options. Tasks with the same function, evidence source, and target belong to the
 * same job.
 */
export interface SchedTaskParams {
  /** File scope: node ID of the file to analyze. */
  nodeId: NodeId | null;
  fileName: string | null;
  /** System scope: detected operating system (`linux@part:2`). */
  systemId: string | null;
  /** Target display name, such as the system name or file name. */
  targetLabel: string | null;
  /** Analyzer options keyed by option ID. */
  options: Record<string, unknown>;
  /**
   * Batch ID shared by tasks created together. Individually created tasks have no batch ID.
   */
  batch?: string | null;
}

export interface SchedTaskInfo {
  pluginId: string;
  analyzer: string;
  imageId: ImageId;
  trigger: SchedTaskTrigger;
  parentTid: number | null;
  error: string | null;
}

export interface SchedTaskResult {
  summary: string | null;
  recordCount: number;
  /** Number of timestamps added to the timeline. */
  timelineCount: number;
  /** Number of warnings reported by the run, available in the run audit. */
  warningCount: number;
  /** Number of unreadable source bytes replaced with zeroes. */
  syntheticBytes: number;
  runId: string | null;
}

export interface SchedTaskRecord {
  id: number;
  /** Function name in the form `<plugin id>/<analyzer>`. */
  name: string;
  displayName: string;
  typeName: string;
  /** Evidence primary key in the case ledger. */
  evidenceId: number;
  /** 0–100。 */
  progress: number;
  params: SchedTaskParams;
  result: SchedTaskResult | null;
  dependence: string;
  status: SchedTaskStatus;
  info: SchedTaskInfo;
  canPause: boolean;
  singleInstance: boolean;
  internal: boolean;
  spendTimeSecs: number | null;
  remainTimeSecs: number | null;
  startAt: string | null;
  createAt: string;
  updateAt: string;
}

/** Rust `OptionKind`. Multi-select (empty means all), single choice, toggle, or text. */
export type SchedOptionKind = 'multi' | 'choice' | 'flag' | 'text';

export interface SchedFunctionChoice {
  id: string;
  label: string;
}

/** An analyzer option the user may set before running it. */
export interface SchedFunctionOption {
  id: string;
  kind: SchedOptionKind;
  label: string;
  choices: SchedFunctionChoice[];
  /**
   * Default value: an array of IDs for `multi`, a string for `choice` or `text`, and a boolean for
   * `flag`.
   */
  default: unknown;
}

export interface SchedFunction {
  /** `<plugin id>/<analyzer>`。 */
  function: string;
  pluginId: string;
  pluginName: string;
  pluginVersion: string;
  analyzer: string;
  displayName: string;
  /** Results tree category (`baseinfo`, `vehicle`, and so on). */
  typeName: string;
  /** Declared targets (`os.linux`, `os.*`, `app.chrome`, `evidence`, and `file`). */
  target: string;
  scope: AnalyzerScope;
  trigger: SchedTaskTrigger;
  internal: boolean;
  singleInstance: boolean;
  /** Produced record types, excluding profile facts. */
  emits: string[];
  /** Profile facts published by a successful run. */
  provides: string[];
  /** Profile facts an automatic run waits for. */
  requires: string[];
  /** Extensions and MIME types accepted in file scope. */
  extensions: string[];
  mimeTypes: string[];
  /** Input path patterns declared for target or evidence scope. */
  inputs: string[];
  options: SchedFunctionOption[];
  /** Records from other analyzers that this analyzer reads. */
  reads: SchedFunctionRead[];
  /** Traits implemented by the produced record types (`message`, `account`, and so on). */
  traits: string[];
  /**
   * Reason scheduling is unavailable: missing producer, field mismatch, or a circular read
   * dependency.
   */
  unavailable: string | null;
}

/**
 * Rust `ReadScope`. Read results for this target and its ancestors, or for the entire evidence
 * source.
 */
export type SchedReadScope = 'target' | 'evidence';

/**
 * One read dependency: a record type or `@trait`, the fields it uses, and matching producers in
 * the registry.
 */
export interface SchedFunctionRead {
  source: string;
  optional: boolean;
  scope: SchedReadScope;
  fields: { id: string; kind: string }[];
  /** Required producer plugin and version constraint. */
  providedBy: { id: string; version: string } | null;
  /** Producer function name. */
  producers: string[];
}

/** A volume mounted by a detected operating system. */
export interface SystemMount {
  /**
   * Mount location in the view. `""` is the root. Other examples include `home`, `boot/efi`, and
   * `D:`.
   */
  path: string;
  /** Volume key. */
  root: string;
  node: string;
  nodePath: string;
  /** `root`, `fstab`, `drive_letter`, `data` (iOS data volume), or `backup` (iOS backup domain). */
  source: string;
  listed: boolean;
}

/** Operating system detected on the evidence source. */
export interface DetectedSystem {
  /** Stable within the evidence source, such as `linux@part:2` or `linux@part:3/@`. */
  id: string;
  /** `linux`、`windows`、`macos`…… */
  family: string;
  product: string;
  version: string | null;
  /** `Kali GNU/Linux 2024.1 · part:2`。 */
  label: string;
  /** Volume key for the system volume. */
  root: string;
  mounts: SystemMount[];
}

/**
 * Rust `TargetEntry`. One target for target-scoped analysis, either a detected system or a target
 * found by a plugin detector.
 */
export interface AnalysisTarget {
  /** `os.linux`、`app.chrome`。 */
  kind: string;
  /**
   * Stable within the evidence source, such as `linux@part:2` or
   * `app.chrome@part:3/Users/alice/…/Default`.
   */
  id: string;
  label: string;
  /** System where the target was found. Null for targets found at evidence scope. */
  parent: string | null;
  /** Target directory within the read view. An operating system uses the empty string. */
  root: string;
  /** For an operating system, its detection result and volume mounts. */
  system?: DetectedSystem;
  /** For a detected target, the plugin that found it. */
  detector?: string;
}

/** Rust `SchedNoticeKind`(serde camelCase)。 */
export type SchedNoticeKind = 'taskOffline' | 'taskTimeout' | 'allTasksFinished' | 'postActionFailed';

export interface SchedNotice {
  kind: SchedNoticeKind;
  taskId: number | null;
  evidenceId: number | null;
  message: string;
}

export interface SchedTaskCreateResponse {
  task: SchedTaskRecord;
  /**
   * False when an unfinished task already exists for this job and is returned in place of a new
   * task.
   */
  created: boolean;
}

/** Rust `SchedBatch`. A batch of tasks for one plugin on one target. */
export interface SchedBatch {
  batchId: string;
  /** One row per analyzer. If a job already has an unfinished task, its row is returned. */
  tasks: SchedTaskRecord[];
  /** Number of newly created tasks in the batch. */
  created: number;
}

export function schedTaskFunctions(): Promise<SchedFunction[]> {
  return invokeCmd<SchedFunction[]>('sched_task_functions');
}

/**
 * Targets on loaded evidence, with detected systems first and targets found by installed detectors
 * second. The first call reads platform detection results and runs the detectors.
 */
export function schedTargetsList(imageId: ImageId): Promise<AnalysisTarget[]> {
  return invokeCmd<AnalysisTarget[]>('sched_targets_list', { imageId });
}

/**
 * Create a task. Pass `systemId` (the target ID) for target scope, or `nodeId` and `fileName` for
 * file scope. Key `options` by analyzer option ID. Omitted options use defaults.
 */
export function schedTaskCreate(args: {
  function: string;
  imageId: ImageId;
  nodeId?: NodeId | null;
  fileName?: string | null;
  systemId?: string | null;
  options?: Record<string, unknown> | null;
}): Promise<SchedTaskCreateResponse> {
  return invokeCmd<SchedTaskCreateResponse>('sched_task_create', {
    function: args.function,
    imageId: args.imageId,
    nodeId: args.nodeId ?? null,
    fileName: args.fileName ?? null,
    systemId: args.systemId ?? null,
    options: args.options ?? null,
  });
}

/**
 * Create one task per selected analyzer for `pluginId` on a single target. Omit `analyzers` or
 * leave it empty to use every applicable analyzer. The target works as in {@link schedTaskCreate}.
 * Each option is passed only to analyzers that declare it.
 */
export function schedTaskBatchCreate(args: {
  pluginId: string;
  analyzers?: string[] | null;
  imageId: ImageId;
  nodeId?: NodeId | null;
  fileName?: string | null;
  systemId?: string | null;
  options?: Record<string, unknown> | null;
}): Promise<SchedBatch> {
  return invokeCmd<SchedBatch>('sched_task_batch_create', {
    pluginId: args.pluginId,
    analyzers: args.analyzers ?? null,
    imageId: args.imageId,
    nodeId: args.nodeId ?? null,
    fileName: args.fileName ?? null,
    systemId: args.systemId ?? null,
    options: args.options ?? null,
  });
}

export function schedTaskCancel(taskId: number): Promise<SchedTaskRecord> {
  return invokeCmd<SchedTaskRecord>('sched_task_cancel', { taskId });
}

/**
 * Restart an offline task or a paused task from an older case. The task runs again from the
 * beginning.
 */
export function schedTaskStart(taskId: number): Promise<SchedTaskRecord> {
  return invokeCmd<SchedTaskRecord>('sched_task_start', { taskId });
}

export function schedTaskRestart(taskId: number): Promise<SchedTaskRecord> {
  return invokeCmd<SchedTaskRecord>('sched_task_restart', { taskId });
}

export function schedTaskRemove(taskId: number): Promise<SchedTaskRecord> {
  return invokeCmd<SchedTaskRecord>('sched_task_remove', { taskId });
}

export function schedEvidencePostActionsSet(args: {
  imageId: ImageId;
  actionsJson: string | null;
}): Promise<void> {
  return invokeCmd<void>('sched_evidence_post_actions_set', args);
}
