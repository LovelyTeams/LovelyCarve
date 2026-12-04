// Global search IPC for background search tasks and persisted hits. The wire contract mirrors
// `commands/global_search.rs` and `core/global_search_store.rs` with plain snake_case fields passed
// through unchanged, like `FsNode` in `fs.ts` and `fs_tree.rs`.
//
// `globalSearchStart` registers a background task, cancellable with `taskCancel`, and records the
// task row immediately. Hits are persisted as the scan runs. The frontend pages through them with
// `globalSearchHitsPage`, polling incrementally with `afterSeq`. Progress arrives on
// `global-search-progress`. The task list is also the search history and includes running searches.
// Deleting a task deletes the whole search. `globalSearchHash` fills in the MD5 of the hit files of a
// finished search for hash deduplication and stores it for the file list too.
import { invokeCmd } from './client';
import { onEvent, type UnlistenFn } from './events';
import type { UnreadableDirectories } from './fs/types';
import type { ImageId, NodeId, VolumeKey } from './ids';

/** Code pages. An empty array searches all encodings supported by the backend. */
export type SearchCodePage = 'ASCII' | 'UTF-8' | 'UTF-16LE' | 'UTF-16BE' | 'GBK';

/** Search scope. Empty fields search the entire image. */
export interface GlobalSearchScope {
  /** Volume keys (`part:N`, with `lvm:N:M` also supported by the backend). */
  partitions: string[];
  /** Selected tag values. */
  tags: string[];
  /**
   * Selected tree nodes. A directory selects its subtree and a file selects only that file.
   */
  tree_nodes: string[];
}

/** Parameters for one global search, corresponding to the backend's `GlobalSearchOptions`. */
export interface GlobalSearchOptions {
  keys: string[];
  regexes: string[];
  codepages: SearchCodePage[];
  match_case: boolean;
  search_deleted: boolean;
  search_empty_space: boolean;
  calc_hash: boolean;
  scope: GlobalSearchScope;
  per_file_cap: number;
  stop_after_first: boolean;
  global_cap: number;
}

/** Summary returned by `global_search_start`, with status `success` or `cancelled`. */
export interface GlobalSearchSummary {
  search_id: string;
  status: string;
  keyword_list: string[];
  regex_list: string[];
  codepages: string[];
  matched_file_count: number;
  total_matches: number;
  record_count: number;
  elapsed_ms: number;
  files_scanned: number;
  files_total: number;
  /** Unreadable files and directories. */
  read_errors: number;
  /** Those directories. */
  unreadable?: UnreadableDirectories;
  /** The volumes in scope without a complete index, whose files were not all searched. */
  unindexed?: VolumeKey[];
  truncated: boolean;
}

/**
 * A single hit in the backend's `GlobalSearchHit` wire shape, with snake_case fields passed
 * through unchanged.
 */
export interface GlobalSearchHit {
  hit_seq: number;
  node_id: NodeId;
  volume_key: VolumeKey;
  file_path: string;
  file_name: string;
  file_size: number;
  /** Byte offset of the hit in its source. */
  file_offset: number;
  match_len: number;
  encoding: string;
  pattern: string;
  /** 'keyword' | 'regex'。 */
  pattern_kind: string;
  match_count: number;
  context_preview: string;
  context_full: string;
  md5: string;
  sha256: string;
  /** 'file' | 'unallocated' | 'diskgap'。 */
  source_kind: string;
}

/** Task or history entry, corresponding to the backend's `GlobalSearchMeta`. */
export interface GlobalSearchHistoryEntry {
  search_id: string;
  image_id: ImageId;
  keywords: string[];
  regexes: string[];
  codepages: string[];
  match_case: boolean;
  search_deleted: boolean;
  search_empty_space: boolean;
  calc_hash: boolean;
  scope_json: string;
  /** running | success | cancelled | failed。 */
  status: string;
  error: string | null;
  started_ms: number;
  finished_ms: number | null;
  files_total: number;
  files_scanned: number;
  matched_file_count: number;
  total_matches: number;
  record_count: number;
  read_errors: number;
  truncated: boolean;
  /** The volumes in scope that had no complete index. */
  unindexed?: VolumeKey[];
}

/**
 * Deduplication key for paginated hits. A hit whose file has no digest yet stays in its file's
 * group under `md5` and `sha256`.
 */
export type GlobalSearchDistinct = 'none' | 'file' | 'md5' | 'sha256';

/** Result of `global_search_hash`, the MD5 pass over a finished search's hit files. */
export interface GlobalSearchHashSummary {
  search_id: string;
  /** `success` | `cancelled`. */
  status: string;
  /** Hit files without an MD5 when the pass began. */
  files: number;
  /** Files whose MD5 the file list already held. */
  reused: number;
  /** Files read and hashed now. */
  hashed: number;
  /** Files that could not be read. */
  failed: number;
  /** Files whose read met unreadable sectors filled with zeroes; no digest is stored for them. */
  read_faults: number;
}

/** Page of hits. `total` counts all hits under the same filters and deduplication. */
export interface GlobalSearchPage {
  search_id: string;
  items: GlobalSearchHit[];
  total: number;
}

/** Payload of the `global-search-progress` event. */
export interface GlobalSearchProgress {
  search_id: string;
  image_id: ImageId;
  files_done: number;
  files_total: number;
  hits: number;
  matched_files: number;
}

/** Result of `global_search_export`, which exports hits as CSV. */
export interface GlobalSearchExportResult {
  output_path: string;
  record_count: number;
}

/**
 * Start a global search. The caller creates `searchId` for filtering progress events and
 * cancelling the task. The command returns a summary when the scan ends, including partial results
 * with `status=cancelled` if stopped. Cancel with `taskCancel({ taskId: searchId })`.
 */
export function globalSearchStart(args: {
  imageId: ImageId;
  searchId: string;
  options: GlobalSearchOptions;
}): Promise<GlobalSearchSummary> {
  return invokeCmd<GlobalSearchSummary>('global_search_start', args);
}

/**
 * Page through hits using server-side filtering, deduplication, and incremental polling. With the
 * `afterSeq` cursor, return only new hits whose `hit_seq` exceeds it.
 */
export function globalSearchHitsPage(args: {
  imageId: ImageId;
  searchId: string;
  skip?: number;
  limit?: number;
  keyword?: string;
  distinct?: GlobalSearchDistinct;
  afterSeq?: number;
}): Promise<GlobalSearchPage> {
  return invokeCmd<GlobalSearchPage>('global_search_hits_page', args);
}

/** Task list, also used as history, including tasks still running. Newest first. */
export function globalSearchHistoryList(args: {
  imageId: ImageId;
  limit?: number;
}): Promise<GlobalSearchHistoryEntry[]> {
  return invokeCmd<GlobalSearchHistoryEntry[]>('global_search_history_list', args);
}

/** Delete an entire search. Cancel a running search before deleting its task and all hits. */
export function globalSearchHistoryDelete(args: {
  imageId: ImageId;
  searchId: string;
}): Promise<boolean> {
  return invokeCmd<boolean>('global_search_history_delete', args);
}

/** Export hits as CSV using the same filters and deduplication as the table. */
export function globalSearchExport(args: {
  imageId: ImageId;
  searchId: string;
  destination: string;
  keyword?: string;
  distinct?: GlobalSearchDistinct;
}): Promise<GlobalSearchExportResult> {
  return invokeCmd<GlobalSearchExportResult>('global_search_export', args);
}

/** Task id of a search's MD5 pass, mirroring `commands::search::global_search::hash_task_id`. */
export function globalSearchHashTaskId(searchId: string): string {
  return `search-hash:${searchId}`;
}

/**
 * Compute the MD5 of every file a finished search hit that has none yet, so `distinct: 'md5'`
 * groups identical files. MD5 values the file list already holds are reused; new ones are saved for
 * the file list too. Runs as task `globalSearchHashTaskId(searchId)`, reporting files done and in
 * all on `task-progress`; cancel it with `taskCancel`. Resolves when the pass ends, with
 * `status=cancelled` after a cancellation, and rejects while the search or the same pass runs.
 */
export function globalSearchHash(args: {
  imageId: ImageId;
  searchId: string;
}): Promise<GlobalSearchHashSummary> {
  return invokeCmd<GlobalSearchHashSummary>('global_search_hash', args);
}

/** Subscribe to `global-search-progress` events and filter by `search_id` in the callback. */
export function onGlobalSearchProgress(
  handler: Parameters<typeof onEvent<GlobalSearchProgress>>[1],
): Promise<UnlistenFn> {
  return onEvent<GlobalSearchProgress>('global-search-progress', handler);
}
