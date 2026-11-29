// Windows 事件日志（EVTX）原类型视图 IPC。类型镜像 src-tauri/src/core/preview/evtx.rs
// 的 Serialize 输出（snake_case）；查询条件按 camelCase 传入。
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/** Event Viewer 的级别；安全审核事件按关键字归为审核成功 / 失败。 */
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
  /** 从块的未分配空间恢复的记录。 */
  recovered: number;
  /** 读不出或渲染失败的记录。 */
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
  /** 记录在日志中的固定位置，取详情用。 */
  index: number;
  record_id: number;
  /** ISO 8601 UTC，100 ns 精度。 */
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

/** 筛选条件；空字段不筛选。`eventIds` 用 Event Viewer 的写法：`4624, 4688-4690, -4634`。 */
export interface EvtxQuery {
  levels?: EvtxLevelClass[];
  eventIds?: string | null;
  provider?: string | null;
  text?: string | null;
  order?: EvtxOrder;
}

/** 建立（或复用）日志索引并返回概况。 */
export function fsEvtxPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<EvtxDigest> {
  return invokeCmd<EvtxDigest>('fs_evtx_preview', args);
}

/** 符合条件的一页记录。 */
export function fsEvtxRecords(args: {
  imageId: ImageId;
  nodeId: NodeId;
  query: EvtxQuery;
  offset: number;
  limit: number;
}): Promise<EvtxPage> {
  return invokeCmd<EvtxPage>('fs_evtx_records', args);
}

/** 一条事件的全部字段与 XML。 */
export function fsEvtxEvent(args: { imageId: ImageId; nodeId: NodeId; index: number }): Promise<EvtxEvent> {
  return invokeCmd<EvtxEvent>('fs_evtx_event', args);
}
