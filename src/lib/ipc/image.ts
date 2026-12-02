import { invokeCmd } from './client';
import type { EncryptionScheme } from './encrypted';
import { type HashAlgo } from './fs/derived';
import type { ImageId, NodeId } from './ids';
// Wire types for a loaded evidence image, shared by the image-load, RAID and
// encrypted-volume commands. They live in the IPC layer so domain modules do
// not import from composables; consumers use this transport model directly.

export interface DiskPartition {
  id: number;
  kind: string;
  start_lba: number;
  length_lba: number;
  label: string | null;
  amiga_geometry?: {
    block_size: number;
    blocks: number;
    reserved: number;
    dos_type: number;
  };
  /**
   * On members other than the first in a multi-device filesystem (Btrfs, bcachefs, a ZFS pool,
   * APFS Fusion, or multi-disk VMFS), this identifies the partition that opens the entire
   * filesystem. These members are excluded from independent browsing, indexing, searching, and
   * mounting.
   */
  member_of?: number;
}

/** Optional display interpretation; raw acquisition fields remain unchanged. */
export interface EwfHeaderDate {
  display: string;
  /** Local wall time has no recorded offset; Unix seconds use the UTC epoch basis. */
  time_basis: 'local' | 'unix';
}

/** EWF acquisition metadata (E01 or Ex01). Missing fields are null. */
export interface EwfAcquiryInfo {
  case_number: string | null;
  evidence_number: string | null;
  examiner_name: string | null;
  description: string | null;
  notes: string | null;
  acquiry_date: string | null;
  system_date: string | null;
  acquiry_date_parsed?: EwfHeaderDate | null;
  system_date_parsed?: EwfHeaderDate | null;
  acquiry_operating_system: string | null;
  acquiry_software_version: string | null;
  model: string | null;
  serial_number: string | null;
  stored_md5: string | null;
  stored_sha1: string | null;
  format: string | null;
  media_type: string | null;
  compression: string | null;
  segment_count: number | null;
}

/** Source of a Volume Shadow Copy session image (`ImageInfo.shadow_copy`). */
export interface ShadowCopyOrigin {
  parent_image_id: ImageId;
  partition_id: number;
  /** Index in creation order, with the oldest copy at 0. */
  index: number;
  store_id: string;
  shadow_copy_id: string | null;
  created_unix_ms: number | null;
}

/**
 * Source of an image opened directly from within evidence (`ImageInfo.nested`), including the
 * parent evidence source, file node, and containing directory.
 */
export interface NestedOrigin {
  parent_image_id: ImageId;
  node_id: NodeId;
  directory_id: NodeId | null;
  name: string;
}

/** A source partition the session reads through its unlocked plaintext view. */
export interface UnlockedPartition {
  id: number;
  scheme: EncryptionScheme;
}

export interface ImageInfo {
  raw_read_mode?: 'strict' | 'force';
  unlocked_partitions?: UnlockedPartition[];
  /** Source unavailable; the session serves published case metadata indexes. */
  index_only?: boolean;
  id: ImageId;
  path: string;
  source_format: string;
  size_bytes: number;
  sector_size: number;
  partitions: DiskPartition[];
  /**
   * Partition table type (`gpt`, `mbr`, `apm`, `bsd`, `luks`, `mdadm`, `lvm2`, or `volume`). Null
   * if unrecognized.
   */
  table_scheme: string | null;
  /** GPT disk GUID or MBR disk signature (`0xXXXXXXXX`). */
  disk_id: string | null;
  /**
   * On-disk size of the source file, summed across all segments for E01. Null if unavailable.
   */
  on_disk_bytes: number | null;
  modified_unix_ms: number | null;
  created_unix_ms: number | null;
  /** EWF acquisition metadata. Null for non-EWF images. */
  ewf: EwfAcquiryInfo | null;
  /** Source of a Volume Shadow Copy session image. Null or omitted for other images. */
  shadow_copy?: ShadowCopyOrigin | null;
  ios_backup?: IosBackupInfo | null;
  optical_disc?: CueInfo | null;
  /**
   * Source of an image opened directly from within evidence. Null or omitted for other images.
   */
  nested?: NestedOrigin | null;
}

/** CUE file positions are physical bytes; indexes are relative to each FILE. */
export interface CueInfo {
  files: string[];
  tracks: {
    number: number;
    session: number;
    mode: string;
    file_index: number;
    sector_bytes: number;
    indexes: { number: number; file_sector: number }[];
    pregap_sectors: number;
    postgap_sectors: number;
    run_out_sector: number | null;
    source_offset: number;
    source_length: number;
  }[];
  lead_outs: { session: number; file_index: number; file_sector: number }[];
}

export interface IosBackupInfo {
  locked: boolean;
  declared_encrypted: boolean;
  observed_encrypted: boolean | null;
  device_name: string | null;
  product_type: string | null;
  product_version: string | null;
  serial_number: string | null;
  unique_identifier: string | null;
  snapshot_state: string | null;
  file_count: number | null;
  unreadable_rows: number | null;
  unresolved_sizes: number;
}


export function imageHashCompute<T>(args: {
  imageId: ImageId;
  algorithms: HashAlgo[];
  taskId: string;
  readFaultPolicy?: 'strict' | 'zeroFillAndReport';
}): Promise<T> {
  return invokeCmd<T>('image_hash_compute', args);
}

/** Minimal view of a loaded image for the manual-builder member picker. */
export interface LoadedImage {
  id: ImageId;
  /** `assembled://<label>` for synthetic RAID images (filtered out as members). */
  path: string;
  size_bytes: number;
}

/** List every loaded image (real + synthetic). The manual builder uses this to
 *  offer member candidates; `image_list` returns the full `ImageInfo`, of which
 *  only these fields are read. */
export function listLoadedImages(): Promise<LoadedImage[]> {
  return invokeCmd<LoadedImage[]>('image_list');
}

/** The slice of `ImageInfo` this domain needs when resolving an assembled
 *  array's synthetic image (full shape is declared above). */
export interface LoadedImageSummary {
  id: ImageId;
  /** `assembled://<label>` for synthetic RAID images. */
  path: string;
  source_format: string;
  size_bytes: number;
}

/** Look up an already-loaded image (incl. synthetic assembled ones) by id. */
export function imageInfoById(args: { imageId: ImageId }): Promise<LoadedImageSummary> {
  return invokeCmd<LoadedImageSummary>('image_info', args);
}

/** Legacy QCOW credentials stay in the invocation only; no case persistence. */
export type ImageLoadArgs = {
  path: string;
  taskId?: string;
  /** Reject delayed desktop requests after their originating case has closed. */
  caseDir?: string;
  qcowPassword?: string;
  qcowKeyHex?: string;
  /** Session-only compatibility mode for incomplete RAW; source bytes remain audited. */
  rawReadMode?: 'strict' | 'force';
};

/** Load an image / folder by path WITHOUT touching the active file session —
 *  registers it in the backend (and the active case, if any) so a subsequent
 *  `raid_auto_detect` can see it. Used to background-load RAID member disks
 *  before reconstruction, so the members never open as their own tabs. */
export function imageLoad(args: ImageLoadArgs): Promise<LoadedImageSummary> {
  return invokeCmd<LoadedImageSummary>('image_load', args);
}

export function imageUnload(args: { imageId: ImageId }): Promise<void> {
  return invokeCmd<void>('image_unload', args);
}

/** The `nested://` path that opens a disk image stored as a file of loaded
 *  evidence, read in place without exporting it. Load it like any evidence
 *  path; `directoryId` is the folder where further segments and extents are found. */
export function imageNestedPath(args: {
  imageId: ImageId;
  nodeId: NodeId;
  directoryId: NodeId | null;
  name: string;
}): Promise<string> {
  return invokeCmd<string>('image_nested_path', args);
}

/** One attached physical disk, mirroring the Rust `core::physical_disk::PhysicalDisk`
 *  serde struct (snake_case on the wire). `path` is the OS-native device path
 *  (`\\.\PhysicalDriveN`) that loads through `imageLoad` / `image_load`. */
export interface PhysicalDiskInfo {
  path: string;
  display: string;
  size_bytes: number;
  sector_size: number;
  model: string | null;
  is_removable: boolean;
}

/** Enumerate the physical disks attached to the host (best-effort — disks the
 *  process can't open without elevation are silently skipped, so an unelevated
 *  app may get an empty/partial list). Backed by `physical_disks_list`. */
export function physicalDisksList(): Promise<PhysicalDiskInfo[]> {
  return invokeCmd<PhysicalDiskInfo[]>('physical_disks_list');
}

/** One partition as reported by `image_load` (subset of the backend `ImageInfo`
 *  — only the fields the auto-mount flow reads). */
export interface ImageLoadPartition {
  id: number;
  kind: string;
  label: string | null;
  /** See `DiskPartition.member_of`. */
  member_of?: number;
}

/** Full result of `image_load`: the (stable) image id plus its detected
 *  partitions. Same command as `imageLoad`, typed for callers that need the
 *  partition list (e.g. auto-mount). Extra `ImageInfo` fields are ignored. */
export interface ImageLoadDetail {
  id: ImageId;
  partitions: ImageLoadPartition[];
}

export function imageLoadDetail(args: ImageLoadArgs): Promise<ImageLoadDetail> {
  return invokeCmd<ImageLoadDetail>('image_load', args);
}

/** Transitional full-shape loader for callers that own their local `ImageInfo`
 *  view model. Keeps `image_load` behind the IPC boundary without forcing all
 *  image metadata types into this RAID-focused module in one refactor. */
export function imageLoadFull<T>(args: ImageLoadArgs): Promise<T> {
  return invokeCmd<T>('image_load', args);
}

/** Event emitted by `image_export_raw` for each written chunk (and an initial
 *  0-byte tick). Filter on `task_id` to attribute it to a specific export. */
export const IMAGE_EXPORT_PROGRESS_EVENT = 'image-export-progress';

/** Payload of {@link IMAGE_EXPORT_PROGRESS_EVENT}. Mirrors the Rust
 *  `ImageExportProgress` serde struct (`commands::image`). */
export interface ImageExportProgress {
  task_id: string;
  bytes_done: number;
  bytes_total: number;
}

export interface ImageExportResult {
  bytes_written: number;
  bad_regions: Array<{ offset: number; len: number }>;
  synthetic_bytes: number;
  read_faults_detected: boolean;
}

/** Stream a loaded image — real OR an assembled (reconstructed) RAID device —
 *  to a raw `.dd`/`.img` file at `destination`, returning total bytes written.
 *  Emits throttled {@link IMAGE_EXPORT_PROGRESS_EVENT} updates and aborts
 *  (with a retained partial file) when `task_cancel({ taskId })` is called. */
export function imageExportRaw(args: {
  imageId: ImageId;
  destination: string;
  taskId: string;
  readFaultPolicy?: 'strict' | 'zeroFillAndReport';
  /** Preserve source bytes by default; optionally project unlocked partitions as plaintext. */
  mode?: 'source' | 'unlockedPartitions';
}): Promise<ImageExportResult> {
  return invokeCmd<ImageExportResult>('image_export_raw', args);
}

export function imageBadRegions(args: { imageId: ImageId }): Promise<Omit<ImageExportResult, 'bytes_written'>> {
  return invokeCmd<Omit<ImageExportResult, 'bytes_written'>>('image_bad_regions', args);
}
