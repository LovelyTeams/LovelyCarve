// Case + volume-snapshot IPC. Typed wrappers over the `case_*` / `snapshot_*`
// backend commands. Interfaces mirror the Rust serde structs in
// `core::case` / `commands::case` / `commands::case_snapshot` (snake_case
// field names on the wire).
//
// Cases use the `case.db` ledger. See the case database section of `docs/ARCHITECTURE.md`.
// `case_create` creates the directory and ledger, `case_open` acquires the process lock and repairs
// the case as needed, and `case_close` records an audit entry before releasing it. `case_lock` and
// `case_unlock` control the logical lock. `case_remove` deletes only the case's own files, and
// `case_list` reads the local registry.
import type { EvidencePlatform } from './autodetect';
import { invokeCmd } from './client';
import { onEvent } from './events';
import type { UnreadableDirectories } from './fs/types';
import type { ImageId, VolumeKey } from './ids';
import type { FileLocationTarget } from '../models/fileLocation';

/** Disk-image source format (matches Rust `ImageFormat`, serde snake_case). */
export type ImageFormat =
  | 'raw'
  | 'ewf'
  | 'vmdk'
  | 'qcow2'
  | 'phdi'
  | 'vdi'
  | 'vhd'
  | 'vhdx'
  | 'dmg'
  | 'pmfx'
  | 'xiaomi_firmware'
  | 'firmware'
  | 'ldplayer'
  | 'docker'
  | 'tar'
  | 'zip'
  | 'sevenz'
  | 'ad1'
  | 'physical_disk'
  | 'folder'
  | 'assembled';

export interface EvidenceRef {
  image_id: ImageId;
  path: string;
  source_format: ImageFormat;
  size_bytes: number;
  added_at: string;
  /**
   * Effective platform: the manual selection if present, otherwise the autodetection result. Null
   * if neither exists.
   */
  platform?: string | null;
  /**
   * Platform manually assigned by the examiner. If null, `platform` comes from autodetection.
   */
  manual_platform?: EvidencePlatform | null;
  /**
   * Evidence type written back by autodetection (`disk`, `compressfile`, or a backup type enum
   * value).
   */
  evidence_type?: string | null;
  /**
   * Parent evidence source containing an image opened directly from within it. Null or omitted for
   * other sources.
   */
  parent_image_id?: ImageId | null;
}

/** One walked volume of an evidence and where its index is kept. */
export interface SnapshotRef {
  volume_key: VolumeKey;
  image_id: ImageId;
  entry_count: number;
  truncated: boolean;
  built_at: string;
  source_volume_size: number;
  /** The index is published as a file of the case. `false`: the file could
   *  not be written, and the index is served from memory until the case
   *  closes. */
  indexed: boolean;
  /** The directories whose contents the index lacks. */
  unreadable?: UnreadableDirectories;
}

/** A `SnapshotRef` plus a computed freshness flag (backend flattens these). */
export interface SnapshotInfo extends SnapshotRef {
  stale: boolean;
}

/** The active case: ledger profile + evidence + published volumes. */
export interface CaseInfo {
  /** Case uid, generated at creation; stays the same when the directory moves. */
  id: string;
  case_number: string;
  name: string;
  dir: string;
  examiner: string;
  description: string;
  /** Logical lock: editing is refused while set. */
  locked: boolean;
  /** Case ledger structure version. */
  schema_version: number;
  created_at: string;
  updated_at: string;
  evidence: EvidenceRef[];
  snapshots: SnapshotRef[];
}

/** One entry of the local case registry, enriched with the ledger profile.
 *  `missing` marks a directory/ledger that can no longer be read. */
export interface CaseListItem {
  dir: string;
  /** Case uid; empty when the ledger cannot be read. */
  id: string;
  case_number: string;
  name: string;
  examiner: string;
  locked: boolean;
  created_at: string;
  updated_at: string;
  opened_at: string;
  missing: boolean;
}

/** One case-level setting. */
export interface CaseOption {
  key: string;
  value: string;
}

/** Payload of the `snapshot-build-progress` event. */
export interface SnapshotProgress {
  task_id: string;
  image_id: ImageId;
  volume_key: VolumeKey;
  /** started | reused | walking | indexing | done | cancelled | error */
  phase: 'started' | 'reused' | 'walking' | 'indexing' | 'done' | 'cancelled' | 'error';
  entries: number;
  truncated: boolean;
  /** The directories whose contents the finished index lacks. */
  unreadable?: UnreadableDirectories;
  message: string | null;
}

/** Event name carrying snapshot-build progress (matches the Rust constant). */
export const SNAPSHOT_PROGRESS_EVENT = 'snapshot-build-progress';

export function caseCreate(args: {
  dir: string;
  name: string;
  caseNumber?: string;
  description?: string;
  examiner?: string;
}): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_create', args);
}

export function caseOpen(args: { dir: string }): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_open', args);
}

/** Exit the active case: flush, release the process lock, unload its images. */
export function caseClose(): Promise<void> {
  return invokeCmd<void>('case_close');
}

export function caseActive(): Promise<CaseInfo | null> {
  return invokeCmd<CaseInfo | null>('case_active');
}

/** Locally registered cases, most recently opened first. */
export function caseList(): Promise<CaseListItem[]> {
  return invokeCmd<CaseListItem[]>('case_list');
}

/** Delete a case's own files (ledger, evidence and staging directories) and
 *  drop it from the registry; other files in the directory are kept. Closes
 *  the case first when it is the active one. */
export function caseRemove(args: { dir: string }): Promise<void> {
  return invokeCmd<void>('case_remove', args);
}

/** Set the logical lock on the active case. Returns the refreshed case info. */
export function caseLock(): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_lock');
}

export function caseUnlock(): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_unlock');
}

export function caseRename(args: { name: string }): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_rename', args);
}

export function caseOptionQuery(args: { prefix?: string } = {}): Promise<CaseOption[]> {
  return invokeCmd<CaseOption[]>('case_option_query', args);
}

export function caseOptionSave(args: { entries: CaseOption[] }): Promise<void> {
  return invokeCmd<void>('case_option_save', args);
}

export function caseEvidenceList(): Promise<EvidenceRef[]> {
  return invokeCmd<EvidenceRef[]>('case_evidence_list');
}

/** A place `caseLink` links to: a file location, or an evidence root. */
export type CaseLinkPlace = FileLocationTarget | { imageId: ImageId };

/** The `lovelycarve://` link of the active case, or of a place in one of its
 *  evidence items; opening it in the desktop app shows and highlights it. */
export function caseLink(place?: CaseLinkPlace): Promise<string> {
  if (!place) return invokeCmd<string>('case_link');
  const location = place as Partial<FileLocationTarget>;
  const wire = location.nodeId
    ? { imageId: place.imageId, nodeId: location.nodeId, offset: location.offset, length: location.length }
    : location.rootId && location.path !== undefined
      ? { imageId: place.imageId, rootId: location.rootId, path: location.path }
      : { imageId: place.imageId };
  return invokeCmd<string>('case_link', { place: wire });
}

/** Remove an evidence image from the active case (cascades to its volumes,
 *  tags, tasks and analysis data). Returns the refreshed case info. */
export function caseEvidenceRemove(args: { imageId: ImageId }): Promise<CaseInfo> {
  return invokeCmd<CaseInfo>('case_evidence_remove', args);
}

/** Set the examiner's platform for an evidence of the active case. It outranks
 *  automatic detection and survives re-detection; `auto` clears it. Locked
 *  cases refuse. Returns the updated evidence. */
export function caseEvidencePlatformSet(args: {
  imageId: ImageId;
  platform: EvidencePlatform | 'auto';
}): Promise<EvidenceRef> {
  return invokeCmd<EvidenceRef>('case_evidence_platform_set', args);
}

/** Start (or force-rebuild) a volume snapshot. `taskId` doubles as the
 *  cancellation token id — pass it to `task_cancel` to abort. */
export function snapshotBuild(args: {
  imageId: ImageId;
  volumeKey: VolumeKey;
  taskId: string;
}): Promise<void> {
  return invokeCmd<void>('snapshot_build', args);
}

export function snapshotList(): Promise<SnapshotInfo[]> {
  return invokeCmd<SnapshotInfo[]>('snapshot_list');
}

export function snapshotDrop(args: { imageId: ImageId; volumeKey: VolumeKey }): Promise<void> {
  return invokeCmd<void>('snapshot_drop', args);
}

/** Deterministic cancellation-token id for an auto-build (mirrors the Rust
 *  `format!("snapshot:{image_id}:{volume_key}")`). */
export function autoSnapshotTaskId(imageId: ImageId, volumeKey: VolumeKey): string {
  return `snapshot:${imageId}:${volumeKey}`;
}

export function onSnapshotProgress(handler: Parameters<typeof onEvent<SnapshotProgress>>[1]) {
  return onEvent<SnapshotProgress>(SNAPSHOT_PROGRESS_EVENT, handler);
}
