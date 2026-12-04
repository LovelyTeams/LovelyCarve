// IPC for the task center and background tasks. `task_list` lists plugin tasks and built-in tasks
// (loading, hashing, exporting, unlocking, platform detection, snapshots and indexes, global
// search, timelines, file recovery, and Docker merging). Changes use the unified `task-entry`
// event. `task_cancel` cancels by task ID (plugin tasks use
// `plugin:<id>`)。Interfaces mirror `app::workflows::task_center` and
// `task_manager` (camelCase on the wire).
import { onEvent, type UnlistenFn } from './events';
import { invokeCmd } from './client';
import type { SchedNotice, SchedTaskRecord, SchedTaskStatus } from './tasks';
import type { ImageId } from './ids';

export type BackendTaskKind =
  | 'autoDetect'
  | 'bcpImport'
  | 'bitlockerScan'
  | 'encryptedVolumeUnlock'
  | 'filevaultInspect'
  | 'carveRecovery'
  | 'carveScan'
  | 'directoryExport'
  | 'dockerPrepare'
  | 'fileExport'
  | 'fileHash'
  | 'flatList'
  | 'imageExport'
  | 'imageHash'
  | 'imageLoad'
  | 'iosBackupAudit'
  | 'iosBackupUnlock'
  | 'globalSearch'
  | 'mediaMaterialization'
  | 'ocrScan'
  | 'qrScan'
  | 'searchHash'
  | 'sessionSnapshot'
  | 'shadowCopyOpen'
  | 'timelineBuild'
  | 'typeIdentify'
  | 'volumeSnapshot';

export type BackendTaskStatus = 'queued' | 'running' | 'cancellationRequested';

export type BackendTaskProgressUnit = 'attempts' | 'bytes' | 'entries' | 'percent';

export type BackendTaskResourceClass =
  | 'globalBackground'
  | 'imageSequentialIo'
  | 'imageRandomIo'
  | 'cpu'
  | 'gpu';

/** Rust `TaskCount`. Counts reported by a task. */
export type TaskCount =
  | 'hits'
  | 'matchedFiles'
  | 'rows'
  | 'fileRows'
  | 'eventRows'
  | 'entries'
  | 'found'
  | 'files'
  | 'failed'
  | 'syntheticBytes'
  | 'badRegions'
  | 'unreadableDirs';

/**
 * Rust `TaskLabel`. Result values shown verbatim: platform ID, vendor name, evidence type,
 * encryption scheme, algorithm, and archive member.
 */
export type TaskLabel = 'platform' | 'platformName' | 'evidenceType' | 'scheme' | 'cipher' | 'item' | 'runId';

export type TaskFlag = 'truncated' | 'persisted' | 'reused' | 'backup';

export type TaskStage =
  | 'opening'
  | 'decompressing'
  | 'detectingPartitions'
  | 'detectingFilesystems'
  | 'filesystem'
  | 'index'
  | 'signature';

export interface TaskAmount {
  unit: BackendTaskProgressUnit;
  done: number;
  /** Null when unknown. */
  total: number | null;
}

/** Task center view of a built-in task (Rust `TaskView`). */
export interface TaskView {
  /**
   * Raw pieces of a task's subject, formatted by the UI: path, keyword, volume key, and container
   * name.
   */
  subject: string[];
  stage: TaskStage | null;
  progress: TaskAmount | null;
  counts: Partial<Record<TaskCount, number>>;
  labels: Partial<Record<TaskLabel, string>>;
  flags: TaskFlag[];
}

export type TaskOutcome =
  | { state: 'succeeded' }
  | { state: 'failed'; error: string }
  | { state: 'cancelled' }
  | { state: 'interrupted' };

export interface BackendTaskSnapshot {
  id: string;
  kind: BackendTaskKind;
  imageId: ImageId | null;
  status: BackendTaskStatus;
  resourceClasses: BackendTaskResourceClass[];
  elapsedMs: number;
  automatic: boolean;
  createdAtMs: number;
  finishedAtMs: number | null;
  view: TaskView;
  outcome: TaskOutcome | null;
}

export interface BackendTaskProgressEvent {
  task: BackendTaskSnapshot;
  unit: BackendTaskProgressUnit;
  done: number;
  total: number | null;
  message: string | null;
}

/**
 * Task center actions. Pause and Resume apply only to file recovery scans. Start, Reanalyze, and
 * Delete apply only to plugin tasks.
 */
export type TaskAction = 'cancel' | 'pause' | 'resume' | 'start' | 'restart' | 'remove';

interface TaskEntryBase {
  /** Task ID for built-in tasks and `plugin:<task ID>` for plugin tasks. */
  id: string;
  /** Null for tasks without an evidence source yet, such as an open-evidence task. */
  imageId: ImageId | null;
  /**
   * Scheduler states. `pause` denotes a paused recovery scan or a paused plugin task from an older
   * version. `offline` means the task disappeared before reporting an outcome.
   */
  status: SchedTaskStatus;
  /** Cancellation has been requested and the task is stopping. */
  cancelling: boolean;
  /** Started by the application when evidence is added to a case. */
  automatic: boolean;
  /** Unix milliseconds. */
  createdAtMs: number;
  startedAtMs: number | null;
  finishedAtMs: number | null;
  /** Null if the amount of work is unknown. */
  progress: TaskAmount | null;
  error: string | null;
  actions: TaskAction[];
}

export interface PluginTaskEntry extends TaskEntryBase {
  source: 'plugin';
  job: SchedTaskRecord;
}

export interface BuiltinTaskEntry extends TaskEntryBase {
  source: 'builtin';
  kind: BackendTaskKind;
  view: TaskView;
  /** Session ID for the file recovery scan. */
  scanId?: string;
}

export type TaskEntry = PluginTaskEntry | BuiltinTaskEntry;

export type TaskEntryEvent =
  | { kind: 'changed'; entry: TaskEntry }
  | { kind: 'removed'; id: string }
  | { kind: 'notice'; notice: SchedNotice };

export const TASK_ENTRY_EVENT = 'task-entry';

/**
 * Cancel a task cooperatively. Use the task ID for built-in tasks or `plugin:<id>` for plugin
 * tasks.
 */
export function taskCancel(args: { taskId: string }): Promise<void> {
  return invokeCmd<void>('task_cancel', args);
}

export function taskStatus(args: { taskId: string }): Promise<TaskEntry | null> {
  return invokeCmd<TaskEntry | null>('task_status', args);
}

/**
 * Tasks shown in the task center. Omit `imageId` to include all evidence sources. Tasks without an
 * evidence source are always listed.
 */
export function taskList(args: { imageId?: ImageId | null } = {}): Promise<TaskEntry[]> {
  return invokeCmd<TaskEntry[]>('task_list', { imageId: args.imageId ?? null });
}

export function onTaskEntry(
  handler: Parameters<typeof onEvent<TaskEntryEvent>>[1],
): Promise<UnlistenFn> {
  return onEvent<TaskEntryEvent>(TASK_ENTRY_EVENT, handler);
}

export function onTaskProgress(
  handler: Parameters<typeof onEvent<BackendTaskProgressEvent>>[1],
): Promise<UnlistenFn> {
  return onEvent<BackendTaskProgressEvent>('task-progress', handler);
}
