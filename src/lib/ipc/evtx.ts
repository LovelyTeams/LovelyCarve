// IPC for the native-format view of Windows Event Logs (EVTX). These types mirror the snake_case
// serialized output of `src-tauri/src/core/preview/evtx.rs`. Query conditions use camelCase.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/**
 * Event Viewer levels. Keywords classify security audit events as audit success or audit failure.
 */
export type EvtxLevelClass =
  | 'critical'
  | 'error'
  | 'warning'
  | 'information'
  | 'verbose'
  | 'auditSuccess'
  | 'auditFailure'
  | 'other';

export type EvtxOrder = 'newest' | 'oldest';

export interface EvtxCount {
  name: string;
  count: number;
}

export interface EvtxLevelCount {
  level: EvtxLevelClass;
  count: number;
}

export interface EvtxIdCount {
  event_id: number;
  count: number;
}

export interface EvtxDigest {
  file_size: number;
  version: string;
  dirty: boolean;
  full: boolean;
  header_checksum_ok: boolean;
  header_chunks: number;
  chunks: number;
  next_record_id: number;
  records: number;
  /** Records recovered from unallocated space in a chunk. */
  recovered: number;
  /** Records that could not be read or rendered. */
  failed: number;
  first_time: string | null;
  last_time: string | null;
  channels: string[];
  computers: string[];
  providers: EvtxCount[];
  levels: EvtxLevelCount[];
  event_ids: EvtxIdCount[];
  warnings: string[];
  warning_count: number;
}

export interface EvtxRow {
  /** Stable position of a record in the log, used to fetch its details. */
  index: number;
  record_id: number;
  /** ISO 8601 in UTC with 100 ns precision. */
  time: string | null;
  level: number | null;
  level_class: EvtxLevelClass;
  event_id: number | null;
  provider: string | null;
  summary: string;
  recovered: boolean;
  unreadable: boolean;
}

export interface EvtxPage {
  total: number;
  offset: number;
  rows: EvtxRow[];
}

export interface EvtxField {
  name: string;
  value: string;
}

export interface EvtxEvent {
  index: number;
  record_id: number;
  chunk: number;
  file_offset: number;
  time: string | null;
  recovered: boolean;
  system: EvtxField[];
  data_section: string | null;
  data: EvtxField[];
  message: string | null;
  xml: string;
}

/**
 * Query filters. Empty fields impose no constraint. `eventIds` uses Event Viewer syntax, such as
 * `4624, 4688-4690, -4634`.
 */
export interface EvtxQuery {
  levels?: EvtxLevelClass[];
  eventIds?: string | null;
  provider?: string | null;
  text?: string | null;
  order?: EvtxOrder;
}

/** Build or reuse the log index and return its summary. */
export function fsEvtxPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<EvtxDigest> {
  return invokeCmd<EvtxDigest>('fs_evtx_preview', args);
}

/** One page of matching records. */
export function fsEvtxRecords(args: {
  imageId: ImageId;
  nodeId: NodeId;
  query: EvtxQuery;
  offset: number;
  limit: number;
}): Promise<EvtxPage> {
  return invokeCmd<EvtxPage>('fs_evtx_records', args);
}

/** All fields and the XML for one event. */
export function fsEvtxEvent(args: { imageId: ImageId; nodeId: NodeId; index: number }): Promise<EvtxEvent> {
  return invokeCmd<EvtxEvent>('fs_evtx_event', args);
}
