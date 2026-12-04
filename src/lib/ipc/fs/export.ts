import { invokeCmd } from '../client';
import type { ImageId, NodeId } from '../ids';



export interface BadRegion {
  offset: number;
  len: number;
}

export interface ReadFaultReport {
  bad_regions: BadRegion[];
  synthetic_bytes: number;
  read_faults_detected: boolean;
}

export interface FsExportResult extends ReadFaultReport {
  bytes_written: number;
}

/** A file or directory an export lacks because of an error. */
export interface FsExportFailure {
  node_id: NodeId;
  /** Path below the exported directory. */
  path: string;
  error: string;
}

export interface FsExportDirSummary {
  file_count: number;
  dir_count: number;
  bytes_written: number;
  /** Entries an export has no place for: links and unallocated space. */
  skipped_count: number;
  skipped_deleted: number;
  failed_count: number;
  /** The first 20 of them. */
  failures: FsExportFailure[];
  truncated: boolean;
  cancelled: boolean;
  bad_regions: BadRegion[];
  synthetic_bytes: number;
  read_faults_detected: boolean;
}

export interface FsExportDirProgress {
  task_id: string;
  files_done: number;
  dirs_done: number;
  bytes_written: number;
  skipped: number;
  skipped_deleted: number;
  current_path: string | null;
}

export type ExportDirMode = 'tree' | 'zip';

/**
 * Export one file as task `taskId`. Cancel with `task_cancel` to stop the export before the
 * destination file is written.
 */
export function fsExport(args: { imageId: ImageId; nodeId: NodeId; destination: string; taskId: string }): Promise<FsExportResult> {
  return invokeCmd<FsExportResult>('fs_export', args);
}

export function fsExportDir(args: {
  imageId: ImageId;
  nodeId: NodeId;
  destination: string;
  taskId: string;
  mode: ExportDirMode;
}): Promise<FsExportDirSummary> {
  return invokeCmd<FsExportDirSummary>('fs_export_dir', args);
}
