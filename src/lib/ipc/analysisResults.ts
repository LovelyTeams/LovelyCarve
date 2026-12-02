// IPC for browsing analysis results: the results tree, paginated tables, record details, and run
// audits. Node names, columns, and field types all come from plugin-declared schemas. Legacy
// results saved by older versions of LovelyCarve are read-only and lack field types and source
// paths.
import { invokeCmd } from './client';
import type { BadRegion } from './fs/export';
import type { ImageId, NodeId } from './ids';

/**
 * The results tree groups evidence into targets (detected systems, analyzed files, or the whole
 * evidence source), then categories and record types. Each record type carries its publishing run.
 * The UI groups record types from the same run under a synthetic `run` node to expose its audit.
 */
export type AnalysisNodeKind = 'evidence' | 'target' | 'class' | 'result' | 'run';

/** Rust `FieldKind`. Determines how values are displayed, sorted, and searched. */
export type RecordFieldKind =
  | 'text'
  | 'int'
  | 'float'
  | 'bool'
  | 'timestamp'
  | 'size'
  | 'duration'
  | 'path'
  | 'hash'
  | 'ip'
  | 'enum'
  | 'list'
  | 'json'
  /**
   * Another record, looked up by its key fields. The column's `references` specifies its record
   * type.
   */
  | 'ref'
  /**
   * A file or byte range in the evidence source: `{ root, path, offset?, length?, mime?, node? }`.
   */
  | 'file'
  /**
   * Bytes extracted by a plugin. The page carries `{ mime, size, sha256 }`. Fetch the bytes with
   * `analysisRecordBlob`.
   */
  | 'blob'
  /** Location: `{ lat, lon, accuracy? }`. */
  | 'geo'
  | 'url';

export interface RecordColumnChoice {
  id: string;
  label: string;
}

/** A record type's column, declared as a field by the plugin. */
export interface RecordColumn {
  id: string;
  label: string;
  kind: RecordFieldKind;
  /** Part of the record's identity. */
  key: boolean;
  /**
   * Left out of the table by default; the column chooser can show it. Record details always list
   * it.
   */
  hidden: boolean;
  /** Role of the timestamp field when projected to the timeline. */
  timeline: string | null;
  choices: RecordColumnChoice[];
  /** The record type referenced by a `ref` column. */
  references?: string;
}

/**
 * Record media layout, corresponding to Rust `MediaLayout`. Displays `file` or `blob` fields as
 * images, audio, or video.
 */
export interface RecordMediaLayout {
  field: string;
  caption?: string | null;
}

export interface AnalysisResultNode {
  nodeId: NodeId;
  kind: AnalysisNodeKind;
  label: string;
  imageId: ImageId;
  /** Result category (`baseinfo`, `vehicle`, and so on). */
  typeName: string;
  pluginId: string;
  analyzer: string;
  /** The analyzer's default name on a result node. */
  analyzerName?: string;
  /** `<plugin id>/<analyzer>`。 */
  function: string;
  /** The input file node for file analysis. */
  sourceNodeId: NodeId | null;
  /**
   * The run target, such as a system name or file name. Empty for the whole evidence source.
   */
  targetLabel: string;
  /** The result item's record type. */
  artifactType: string;
  /** The published run that owns the result item. */
  runId: string;
  /** When the result item's run was published. */
  completedAt: string;
  childCount: number;
  /** Number of warnings reported by the result item's run. */
  warningCount: number;
  /**
   * An upstream run read by this result item's run has since been rerun, updating the dependency.
   */
  stale: boolean;
  legacy: boolean;
  /** Record type icon on a result node, supplied as an SVG document in the plugin library. */
  icon?: string;
  /** Count of records marked as deleted, for record types that declare a deletion flag. */
  deletedCount?: number;
  /** Child items on a result node, split by the grouping field's value. */
  groups?: ResultGroups;
  bcpGroups?: BcpRowGroup[];
  /** Selection scope and breadcrumb attached to BCP directory leaves in the workspace. */
  bcpScope?: BcpRecordScope;
  bcpPath?: string[];
  /** The sub-item a workspace directory row selects within its record type. */
  group?: AnalysisGroupScope;
  children: AnalysisResultNode[];
}

/** Child items split by a record type's grouping field. Mirrors Rust `ResultGroups`. */
export interface ResultGroups {
  column: RecordColumn;
  /** Groups with more records come first. */
  values: ResultGroup[];
  /**
   * There are more values than are listed here. The record type still contains every record.
   */
  truncated: boolean;
}

export interface ResultGroup {
  /**
   * Value in the same representation used by table cells. Null represents records with no value.
   */
  value: unknown;
  /** The record query's `group` parameter. Use `''` for records without a value. */
  filter: string;
  count: number;
  deleted: number;
}

/** A directory row's sub-item of a record type (frontend only). */
export interface AnalysisGroupScope {
  /** The record type's own node. */
  resultNodeId: NodeId;
  /** `ResultGroup.filter`. */
  filter: string;
  value: unknown;
  column: RecordColumn;
}

export interface BcpRowGroup {
  application: string;
  identifiedApplication?: string;
  account: string;
  accountLabel: string | null;
  total: number;
  deleted: number;
}

export interface BcpRecordScope {
  applications: string[];
  account?: string;
}

/**
 * Record source: a path within a volume (`root` and `path`) or a file-tree node, optionally with a
 * byte range.
 */
export interface RecordSource {
  /** Volume key (`part:2`). */
  root?: string;
  /** Path within the volume. */
  path?: string;
  nodeId?: NodeId;
  offset?: number;
  length?: number;
  /** Position of the record in its source, such as line 12. */
  note?: string;
}

export type RecordSeverity = 'info' | 'low' | 'medium' | 'high' | 'critical';

export interface AnalysisRecord {
  recordId: string;
  runId: string;
  recordType: string;
  title: string;
  severity: RecordSeverity | null;
  /** Values keyed by column ID. */
  values: Record<string, unknown>;
  sources: RecordSource[];
  imageId: ImageId;
  legacy: boolean;
}

/** Plugin-declared roles for one property per record; ids refer to visible columns. */
export interface RecordPropertyLayout {
  value: string;
  label?: string | null;
  secondary?: string | null;
}

/** Plugin-declared roles of a conversation: one message bubble per record. Rust `MessageLayout`. */
export interface RecordMessageLayout {
  /** Message body (text field). */
  body: string;
  /** Time sent or received (timestamp field). */
  time?: string | null;
  /** Sender (text or enum field). */
  sender?: string | null;
  /** True for messages sent by this device (bool field). */
  outgoing?: string | null;
}

export interface AnalysisRecordsPage {
  total: number;
  columns: RecordColumn[];
  properties?: RecordPropertyLayout | null;
  messages?: RecordMessageLayout | null;
  /** Field used to split results into child groups. */
  group?: string | null;
  /** Boolean field that marks deleted records. */
  deleted?: string | null;
  /** Fields displayed as record media. */
  media?: RecordMediaLayout | null;
  /**
   * Traits the record type implements, mapped from trait to role to field ID, including `message`.
   */
  traits?: Record<string, Record<string, string>>;
  items: AnalysisRecord[];
}

export interface AnalysisRecordDetail {
  record: AnalysisRecord;
  columns: RecordColumn[];
}

export interface AnalysisRunTarget {
  kind: 'files' | 'system' | 'evidence';
  /** System ID or input file node. Empty for the whole evidence source. */
  id: string;
  label: string;
}

/** An input file supplied to the run. */
export interface AnalysisRunInput {
  /** Path within the view. For file analysis this is the file name. */
  path: string;
  root: string | null;
  rootPath: string | null;
  nodeId: NodeId | null;
  size: number;
}

export interface AnalysisRunWarning {
  code: string;
  message: string;
  path: string | null;
  nodeId: NodeId | null;
}

export interface AnalysisRunRecordType {
  recordType: string;
  label: string;
  count: number;
}

/**
 * Audit of a run's inputs, options, profile facts, warnings, and unreadable source bytes replaced
 * with zeroes.
 */
export interface AnalysisRunAudit {
  runId: string;
  state: 'published' | 'superseded';
  pluginId: string;
  pluginVersion: string;
  analyzer: string;
  analyzerName: string;
  target: AnalysisRunTarget;
  options: Record<string, unknown>;
  profile: Record<string, unknown>;
  inputs: AnalysisRunInput[];
  inputCount: number;
  schemaHash: string;
  /** SHA-256 of the run's plugin library. Null for built-in imports (BCP). */
  librarySha256: string | null;
  summary: string | null;
  recordCount: number;
  recordTypes: AnalysisRunRecordType[];
  warningCount: number;
  warnings: AnalysisRunWarning[];
  badRegions: BadRegion[];
  syntheticBytes: number;
  startedAt: string;
  finishedAt: string | null;
  publishedAt: string | null;
  /**
   * Upstream runs whose records this run read. `current` indicates that the run is still the
   * published run for its job.
   */
  upstream: AnalysisRunUpstream[];
  /** An upstream run has been rerun, updating the dependency. */
  stale: boolean;
}

export interface AnalysisRunUpstream {
  recordType: string;
  runId: string;
  pluginId: string;
  pluginVersion: string;
  librarySha256: string | null;
  count: number;
  current: boolean;
}

/** Bytes for a record's `blob` field, such as media extracted by a plugin. */
export function analysisRecordBlob(args: { imageId: ImageId; recordId: string; field: string }): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('analysis_record_blob', args);
}

/**
 * Full results tree from evidence to category, analyzer run, and record type. Returns an empty
 * tree when no case is open.
 */
export function analysisResultTree(): Promise<AnalysisResultNode[]> {
  return invokeCmd<AnalysisResultNode[]>('analysis_result_tree');
}

export function importBcpAnalysis(imageId: ImageId): Promise<{ runId: string; recordCount: number; reused: boolean }> {
  return invokeCmd('bcp_import', { imageId });
}

/**
 * Selected values for one column. A cell matches if it equals any selected value. An empty string
 * matches an empty cell. Mirrors Rust `ColumnFilter`.
 */
export interface AnalysisColumnFilter {
  column: string;
  values: string[];
}

/**
 * Page through one record type on the server using the selected result item's runId. Keep the same
 * run across pages.
 */
export function analysisRecordsPage(args: {
  imageId: ImageId;
  runId: string;
  recordType: string;
  legacy: boolean;
  keyword?: string;
  /** Column value filters are ORed within a column and ANDed across columns. */
  filters?: AnalysisColumnFilter[];
  bcpScope?: BcpRecordScope;
  /** Restrict the query to this child of the grouping field (`ResultGroup.filter`). */
  group?: string;
  /** Column ID or `title`. */
  sort?: string;
  descending?: boolean;
  skip: number;
  limit: number;
}): Promise<AnalysisRecordsPage> {
  return invokeCmd<AnalysisRecordsPage>('analysis_records_page', {
    imageId: args.imageId,
    runId: args.runId,
    recordType: args.recordType,
    legacy: args.legacy,
    keyword: args.keyword ?? null,
    filters: args.filters ?? null,
    ...(args.bcpScope ? { bcpScope: args.bcpScope } : {}),
    group: args.group ?? null,
    sort: args.sort ?? null,
    descending: args.descending ?? false,
    skip: args.skip,
    limit: args.limit,
  });
}

/**
 * Distinct values and counts for one column, used as filter choices and computed using the keyword
 * and filters on other columns.
 */
export interface AnalysisRecordValueCount {
  /**
   * The value itself, with the same representation as a table cell (string, number, boolean, or
   * null). Null represents an empty cell.
   */
  value: unknown;
  count: number;
}

/** Distinct-value statistics for one column. */
export interface AnalysisRecordValues {
  total: number;
  /** There are more distinct values than the response contains. */
  truncated: boolean;
  values: AnalysisRecordValueCount[];
}

/** Count distinct values for one column to populate its filter choices. */
export function analysisRecordValues(args: {
  imageId: ImageId;
  runId: string;
  recordType: string;
  legacy: boolean;
  keyword?: string;
  bcpScope?: BcpRecordScope;
  /** Count only records in this child of the grouping field. */
  group?: string;
  column: string;
  /**
   * Active column value filters, interpreted as in recordsPage. Exclude this column's own filter
   * from the counts.
   */
  filters?: AnalysisColumnFilter[];
  limit?: number;
}): Promise<AnalysisRecordValues> {
  return invokeCmd<AnalysisRecordValues>('analysis_record_values', {
    imageId: args.imageId,
    runId: args.runId,
    recordType: args.recordType,
    legacy: args.legacy,
    keyword: args.keyword ?? null,
    ...(args.bcpScope ? { bcpScope: args.bcpScope } : {}),
    group: args.group ?? null,
    column: args.column,
    filters: args.filters ?? null,
    limit: args.limit ?? null,
  });
}

/**
 * Details for one record, opened from the table row in the right-hand preview, with the columns
 * for its record type.
 */
export function analysisRecordDetail(args: {
  imageId: ImageId;
  recordId: string;
}): Promise<AnalysisRecordDetail | null> {
  return invokeCmd<AnalysisRecordDetail | null>('analysis_record_detail', args);
}

/** Audit of a single run. Returns null for legacy results with no audit. */
export function analysisRunGet(args: {
  imageId: ImageId;
  runId: string;
}): Promise<AnalysisRunAudit | null> {
  return invokeCmd<AnalysisRunAudit | null>('analysis_run_get', args);
}
