// IPC for platform autodetection. Wire
// contracts mirror the Rust serde structs in `core::autodetect` (snake_case
// fields; enums serialise to the reference platform words). The backend runs
// the same detection as a background first task when evidence first joins a
// case. Every run, manual or first task, is an `autoDetect` backend task and
// ends with `AUTODETECT_FINISHED_EVENT` (the report) or
// `AUTODETECT_FAILED_EVENT` before its `task-lifecycle` registration goes.
import { invokeCmd, type BackendAppError } from './client';
import { onEvent, type UnlistenFn } from './events';
import type { ImageId } from './ids';

/** Evidence platform vocabulary, stored in `evidence.platform`. */
export type EvidencePlatform =
  | 'android'
  | 'ios'
  | 'windows'
  | 'macos'
  | 'linux'
  | 'harmony'
  | 'huaweihmos'
  | 'othermobile'
  | 'drone';

/** The detection route used for the evidence source. See section 3.0 for the three routes. */
export type DetectRoute = 'disk_image' | 'archive' | 'phone_image';

export interface MarkerCheck {
  path: string;
  present: boolean;
}

export interface PartitionPlatform {
  partition_id: number;
  label: string;
  kind: string;
  /**
   * Filesystem type code used for platform detection. Null if absent from the eligibility table.
   */
  ftype: number | null;
  /** Full-match result from the C++ layer (system partition). */
  native_platform: EvidencePlatform | null;
  native_markers: MarkerCheck[];
  /** Mapping result from the Go layer. */
  platform: EvidencePlatform | null;
  go_markers: MarkerCheck[];
  filesystem_opened: boolean;
  bitlocker_locked: boolean;
  error: string | null;
}

export interface BackupConclusion {
  /** Backup type enum value written back to `evidence.type`. */
  backup_type: string;
  tool: string;
  platform: EvidencePlatform;
  manufactor: string | null;
  features: string[];
  needs_password: boolean;
}

export interface AutoDetectReport {
  image_id: ImageId;
  route: DetectRoute;
  platform: EvidencePlatform | null;
  platforms: EvidencePlatform[];
  evidence_type: string;
  is_backup: boolean;
  manufactor: string | null;
  display_platform_name: string;
  friend_platform_name: string;
  partitions: PartitionPlatform[];
  backup: BackupConclusion | null;
  warnings: string[];
}

/** Name of the detection-complete event. Payload: `AutoDetectReport`. */
export const AUTODETECT_FINISHED_EVENT = 'autodetect-finished';

/** Name of the detection failure or cancellation event. Payload: `AutoDetectFailure`. */
export const AUTODETECT_FAILED_EVENT = 'autodetect-failed';

export interface AutoDetectFailure {
  image_id: ImageId;
  /** Same shape as a command error. On cancellation, `code` is `cancelled`. */
  error: BackendAppError;
}

/** Manually trigger detection and update the evidence row if a case is open. */
export function autodetectEvidence(args: { imageId: ImageId }): Promise<AutoDetectReport> {
  return invokeCmd<AutoDetectReport>('autodetect_evidence', args);
}

export function onAutoDetectFinished(
  handler: Parameters<typeof onEvent<AutoDetectReport>>[1],
): Promise<UnlistenFn> {
  return onEvent<AutoDetectReport>(AUTODETECT_FINISHED_EVENT, handler);
}

export function onAutoDetectFailed(
  handler: Parameters<typeof onEvent<AutoDetectFailure>>[1],
): Promise<UnlistenFn> {
  return onEvent<AutoDetectFailure>(AUTODETECT_FAILED_EVENT, handler);
}
