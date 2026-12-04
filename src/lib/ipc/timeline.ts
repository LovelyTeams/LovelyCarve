// IPC for the materialized timeline projection. The wire contract mirrors `commands/timeline.rs`,
// `core/timeline_store.rs`, and `core/timeline_project.rs`. Plain snake_case fields pass through
// unchanged, following the precedent of
// search.ts ↔ global_search_store.rs）。
//
// Timelines are stored per evidence source. Every query carries an `imageId` and returns an empty
// result if the evidence has no timeline yet.
//
// `timelineStatus` returns build state (`buildRequired`, `running`, `stale`, or `ready`) and time
// range. `timelineStart` starts a rebuild with `TaskKind=timelineBuild`. Cancel it with
// `taskCancel({ taskId: 'timeline-build-<imageId>' })`. Progress arrives via `timeline-progress`.
// `timelineCount` aggregates strftime buckets for the drill-down histogram, `timelineDatas` pages
// through rows in `tl_time desc` order by default, and `timelineTypes` lists the two-level
// application and data type dimensions. The backend projects changes incrementally when a plugin
// task finalizes.
import { invokeCmd } from './client';
import { onEvent, type UnlistenFn } from './events';
import type { UnreadableDirectories } from './fs/types';
import type { ImageId, VolumeKey } from './ids';

/** Time bucket granularity: year, month, day, hour, minute, or second. Defaults to year. */
export type TimelineUnit = 'year' | 'month' | 'day' | 'hour' | 'minute' | 'second';

/**
 * One selected pair in the two-level dimension tree. The configuration dialog filters by exact
 * application and data type pairs.
 */
export interface TimelineTypePair {
  from_app: string;
  data_type: number;
}

/**
 * Shared parameters for bucket, detail, and export queries. Each command identifies the evidence
 * source with `imageId`.
 */
export interface TimelineQuery {
  /** Inclusive interval in Unix seconds. */
  start?: number;
  end?: number;
  /** Aggregation time zone offset in hours, used with the strftime `'%+d hours'` modifier. */
  time_zone_hours: number;
  time_unit: TimelineUnit;
  /** `from_app` filter. Empty includes all values. Ignored when `pairs` is nonempty. */
  from_apps: string[];
  /** `datatype` ID filter. Empty includes all values. Ignored when `pairs` is nonempty. */
  data_types: number[];
  /** Filter on `(from_app, data_type)` pairs selected in the configuration dialog. */
  pairs: TimelineTypePair[];
  /** SQL `LIKE` filter on `content`. */
  text?: string;
  /** Whether to include rows whose sources were deleted. */
  show_delete: boolean;
}

/** One projected timeline row. */
export interface TimelineRow {
  id: number;
  /**
   * Source record key: a filedb node ID for files, `event_id` for `plugin_event`, or a volume key
   * and journal offset for a historical USN reference.
   */
  oid: string;
  /** Source task. `plugin_event` carries `run_id`, while file rows leave this empty. */
  tid: string;
  /** Owning evidence source, identified by image ID. */
  eid: string;
  deleted: boolean;
  /** Unix seconds. */
  tl_time: number;
  from_app: string;
  /** 1 for file metadata, 2 for plugin timeline events, and 3 for the NTFS change journal. */
  data_type: number;
  /**
   * Timestamp meaning, such as creation, modification, or access. File events always use
   * modification.
   */
  tl_flag: string;
  /** FullDesc summary. */
  content: string;
  extra: string;
}

/** One aggregation bucket, represented by a bar in the histogram. */
export interface TimelineBucket {
  date_str: string;
  count: number;
}

/** One page of detail rows. */
export interface TimelineDataPage {
  items: TimelineRow[];
  total: number;
}

/** Data type entry from `/timeline/types`. */
export interface TimelineTypeInfo {
  data_type: number;
  data_type_name: string;
  count: number;
}

/** Two-level application and data type dimensions from `/timeline/types`. */
export interface TimelineTypeGroup {
  from_app: string;
  types: TimelineTypeInfo[];
}

/** Build state of the timeline projection. */
export type TimelineBuildStatus =
  | 'buildRequired' // Not created (1)
  | 'running' // Building (2)
  | 'stale' // New data pending (4)
  | 'ready'; // Ready

/** `timeline_status` response with state, time range, counts, and build metadata. */
export interface TimelineStatusInfo {
  status: TimelineBuildStatus;
  start_time: number | null;
  end_time: number | null;
  record_count: number;
  meta: TimelineMetaRow | null;
  /** The directories whose files have no events. */
  unreadable?: UnreadableDirectories;
  /** The volumes without a complete index, whose files do not all have events. */
  unindexed?: VolumeKey[];
}

/** Build metadata row, corresponding to the backend's `TimelineMetaRow`. */
export interface TimelineMetaRow {
  /** running | success | cancelled | failed。 */
  status: string;
  error: string | null;
  started_ms: number;
  finished_ms: number | null;
  file_rows: number;
  event_rows: number;
  source_file_watermark: string;
  source_event_watermark: string;
}

/** Rebuild summary with status `success` or `cancelled`. */
export interface TimelineBuildSummary {
  status: string;
  files_total: number;
  file_rows: number;
  events_total: number;
  event_rows: number;
  skipped_invalid_time: number;
  /** The directories whose files have no events. */
  unreadable?: UnreadableDirectories;
  /** The volumes without a complete index, whose files do not all have events. */
  unindexed?: VolumeKey[];
}

/** Payload of the `timeline-progress` event. */
export interface TimelineProgress {
  image_id: ImageId;
  done: number;
  total: number;
  rows: number;
}

/** Evidence timeline's time range. Null if the timeline has no rows. */
export interface TimelineRange {
  start_time: number;
  end_time: number;
}

/** Result of `timeline_export`, which writes a CSV. */
export interface TimelineExportResult {
  output_path: string;
  record_count: number;
}

/** Fetch build state and time range when first entering the page. */
export function timelineStatus(args: { imageId: ImageId }): Promise<TimelineStatusInfo> {
  return invokeCmd<TimelineStatusInfo>('timeline_status', args);
}

/**
 * Start a rebuild that projects all existing source data again. Cancel this long-running task with
 * `taskCancel({ taskId: 'timeline-build-' + imageId })`.
 */
export function timelineStart(args: { imageId: ImageId }): Promise<TimelineBuildSummary> {
  return invokeCmd<TimelineBuildSummary>('timeline_start', args);
}

/** List the two-level application and data type dimensions. */
export function timelineTypes(args: { imageId: ImageId }): Promise<TimelineTypeGroup[]> {
  return invokeCmd<TimelineTypeGroup[]>('timeline_types', args);
}

/** Aggregate strftime time buckets. Omit `limit` to include all buckets. */
export function timelineCount(args: {
  imageId: ImageId;
  query: TimelineQuery;
  limit?: number;
  offset?: number;
}): Promise<TimelineBucket[]> {
  return invokeCmd<TimelineBucket[]>('timeline_count', args);
}

/** Page through details. Defaults to `tl_time desc`. `order` accepts `'asc'` or `'desc'`. */
export function timelineDatas(args: {
  imageId: ImageId;
  query: TimelineQuery;
  skip?: number;
  limit?: number;
  order?: 'asc' | 'desc';
}): Promise<TimelineDataPage> {
  return invokeCmd<TimelineDataPage>('timeline_datas', args);
}

/** Evidence timeline time range, given by the minimum and maximum values of `tl_time`. */
export function timelineRange(args: { imageId: ImageId }): Promise<TimelineRange | null> {
  return invokeCmd<TimelineRange | null>('timeline_range', args);
}

/** Export to CSV using the same filters as the detail table. */
export function timelineExport(args: {
  imageId: ImageId;
  query: TimelineQuery;
  destination: string;
}): Promise<TimelineExportResult> {
  return invokeCmd<TimelineExportResult>('timeline_export', args);
}

/** Subscribe to `timeline-progress` events and filter by `image_id` in the callback. */
export function onTimelineProgress(
  handler: Parameters<typeof onEvent<TimelineProgress>>[1],
): Promise<UnlistenFn> {
  return onEvent<TimelineProgress>('timeline-progress', handler);
}
