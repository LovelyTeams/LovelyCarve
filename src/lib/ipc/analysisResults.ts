// 分析结果浏览 IPC:结果树、分页表格、单条详情与运行审计。
// 节点名、列与字段类型都来自插件声明的记录结构,前端零硬编码;旧版本
// LovelyCarve 写下的结果(legacy)只读展示,没有字段类型与来源路径。
import { invokeCmd } from './client';
import type { BadRegion } from './fs/export';
import type { ImageId, NodeId } from './ids';

/** 结果树:检材 → 目标(识别出的系统、分析的文件或整个检材)→ 分类 → 记录类型。
 *  记录类型节点带着发布它的运行。`run` 不在后端的树里:界面把一次运行的记录类型
 *  合成一个运行节点,用来查看运行审计。 */
export type AnalysisNodeKind = 'evidence' | 'target' | 'class' | 'result' | 'run';

/** Rust `FieldKind`:值的显示、排序与检索方式。 */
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
  /** 另一条记录(按键字段取值;列的 `references` 是它的记录类型)。 */
  | 'ref'
  /** 检材里的文件或字节范围:`{ root, path, offset?, length?, mime?, node? }`。 */
  | 'file'
  /** 插件解出的字节:页里是 `{ mime, size, sha256 }`,字节用 `analysisRecordBlob` 取。 */
  | 'blob'
  /** 位置:`{ lat, lon, accuracy? }`。 */
  | 'geo'
  | 'url';

export interface RecordColumnChoice {
  id: string;
  label: string;
}

/** 记录类型的一列(插件声明的字段)。 */
export interface RecordColumn {
  id: string;
  label: string;
  kind: RecordFieldKind;
  /** 记录身份的一部分。 */
  key: boolean;
  /** 只在详情里显示,不占表格列。 */
  hidden: boolean;
  /** 时间戳字段进入时间线时的角色。 */
  timeline: string | null;
  choices: RecordColumnChoice[];
  /** `ref` 列指向的记录类型。 */
  references?: string;
}

/** 记录类型的媒体:作为图片、声音或视频显示的 `file` / `blob` 字段。Rust `MediaLayout`。 */
export interface RecordMediaLayout {
  field: string;
  caption?: string | null;
}

export interface AnalysisResultNode {
  nodeId: NodeId;
  kind: AnalysisNodeKind;
  label: string;
  imageId: ImageId;
  /** 结果分类(`baseinfo`、`vehicle`……)。 */
  typeName: string;
  pluginId: string;
  analyzer: string;
  /** 分析器的默认名称(结果节点)。 */
  analyzerName?: string;
  /** `<plugin id>/<analyzer>`。 */
  function: string;
  /** 文件分析的输入文件节点。 */
  sourceNodeId: NodeId | null;
  /** 运行的目标(系统名、文件名);整个检材为空。 */
  targetLabel: string;
  /** 结果项的记录类型。 */
  artifactType: string;
  /** 结果项所属的已发布运行。 */
  runId: string;
  /** 结果项的运行发布的时间。 */
  completedAt: string;
  childCount: number;
  /** 结果项的运行留下的告警数。 */
  warningCount: number;
  /** 结果项的运行读过的上游运行已被重跑(依赖已更新)。 */
  stale: boolean;
  legacy: boolean;
  /** 记录类型的图标(插件库内的 SVG 文档,结果节点)。 */
  icon?: string;
  /** 标为已删除的记录数(声明了删除标记的记录类型)。 */
  deletedCount?: number;
  /** 按分组字段取值拆出的子项(结果节点)。 */
  groups?: ResultGroups;
  bcpGroups?: BcpRowGroup[];
  /** Selection scope and breadcrumb attached to BCP directory leaves in the workspace. */
  bcpScope?: BcpRecordScope;
  bcpPath?: string[];
  /** The sub-item a workspace directory row selects within its record type. */
  group?: AnalysisGroupScope;
  children: AnalysisResultNode[];
}

/** 记录类型按分组字段拆出的子项。镜像 Rust `ResultGroups`。 */
export interface ResultGroups {
  column: RecordColumn;
  /** 记录多的在前。 */
  values: ResultGroup[];
  /** 取值多于列出的数目;记录类型本身仍含全部记录。 */
  truncated: boolean;
}

export interface ResultGroup {
  /** 表格单元格同口径的值;null 为没有值的记录。 */
  value: unknown;
  /** 记录查询的 `group` 参数('' 为没有值的记录)。 */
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

/** 记录的来源:卷内路径(`root` + `path`)或文件树节点,可带字节范围。 */
export interface RecordSource {
  /** 卷键(`part:2`)。 */
  root?: string;
  /** 卷内路径。 */
  path?: string;
  nodeId?: NodeId;
  offset?: number;
  length?: number;
  /** 记录在来源里的位置(`第 12 行`)。 */
  note?: string;
}

export type RecordSeverity = 'info' | 'low' | 'medium' | 'high' | 'critical';

export interface AnalysisRecord {
  recordId: string;
  runId: string;
  recordType: string;
  title: string;
  severity: RecordSeverity | null;
  /** 按列 id 的值。 */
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
  /** 消息正文(text 字段)。 */
  body: string;
  /** 收发时间(timestamp 字段)。 */
  time?: string | null;
  /** 发送方(text / enum 字段)。 */
  sender?: string | null;
  /** 为 true 的是本机发出的消息(bool 字段)。 */
  outgoing?: string | null;
}

export interface AnalysisRecordsPage {
  total: number;
  columns: RecordColumn[];
  properties?: RecordPropertyLayout | null;
  messages?: RecordMessageLayout | null;
  /** 拆分子项的分组字段。 */
  group?: string | null;
  /** 标记已删除记录的 bool 字段。 */
  deleted?: string | null;
  /** 作为记录媒体显示的字段。 */
  media?: RecordMediaLayout | null;
  /** 记录类型实现的特征:特征 → 角色 → 字段 id(含 `message`)。 */
  traits?: Record<string, Record<string, string>>;
  items: AnalysisRecord[];
}

export interface AnalysisRecordDetail {
  record: AnalysisRecord;
  columns: RecordColumn[];
}

export interface AnalysisRunTarget {
  kind: 'files' | 'system' | 'evidence';
  /** 系统 id、输入文件节点,整个检材为空。 */
  id: string;
  label: string;
}

/** 运行拿到的一个输入文件。 */
export interface AnalysisRunInput {
  /** 视图内路径(文件分析为文件名)。 */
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

/** 一次运行的审计:输入、选项、画像事实、告警与读不出而以零填充的源字节。 */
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
  /** 运行的插件库的 SHA-256;内置导入(BCP)为 null。 */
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
  /** 运行读过记录的上游运行;`current` 为它仍是所在作业已发布的运行。 */
  upstream: AnalysisRunUpstream[];
  /** 有上游运行已被重跑(依赖已更新)。 */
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

/** 记录 `blob` 字段的字节(插件解出的媒体)。 */
export function analysisRecordBlob(args: { imageId: ImageId; recordId: string; field: string }): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('analysis_record_blob', args);
}

/** 检材 → 分类 → 分析器运行 → 记录类型 整树(未开案件返回空)。 */
export function analysisResultTree(): Promise<AnalysisResultNode[]> {
  return invokeCmd<AnalysisResultNode[]>('analysis_result_tree');
}

export function importBcpAnalysis(imageId: ImageId): Promise<{ runId: string; recordCount: number; reused: boolean }> {
  return invokeCmd('bcp_import', { imageId });
}

/** 一列勾选的值:单元格等于其中任一个即匹配,空串表示空单元格。镜像 Rust `ColumnFilter`。 */
export interface AnalysisColumnFilter {
  column: string;
  values: string[];
}

/** 按选中结果项的 runId 服务端分页读取一种记录,翻页期间不切换运行。 */
export function analysisRecordsPage(args: {
  imageId: ImageId;
  runId: string;
  recordType: string;
  legacy: boolean;
  keyword?: string;
  /** 列值筛选:同列内或,跨列且。 */
  filters?: AnalysisColumnFilter[];
  bcpScope?: BcpRecordScope;
  /** 只取分组字段的这个子项(`ResultGroup.filter`)。 */
  group?: string;
  /** 列 id,或 `title`。 */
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

/** 一列的去重值与计数(筛选清单的候选),按关键词与其它列的筛选计算。 */
export interface AnalysisRecordValueCount {
  /** 值本身(字符串/数字/布尔/null,与表格单元格同口径);null 为空单元格。 */
  value: unknown;
  count: number;
}

/** 一列的去重值统计。 */
export interface AnalysisRecordValues {
  total: number;
  /** 去重值多于返回的条数。 */
  truncated: boolean;
  values: AnalysisRecordValueCount[];
}

/** 统计一列的去重值(筛选清单的数据源)。 */
export function analysisRecordValues(args: {
  imageId: ImageId;
  runId: string;
  recordType: string;
  legacy: boolean;
  keyword?: string;
  bcpScope?: BcpRecordScope;
  /** 只统计分组字段的这个子项。 */
  group?: string;
  column: string;
  /** 已生效的列值筛选(同 recordsPage 口径);本列自己的筛选不参与统计。 */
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

/** 单条记录详情(表格行 → 右侧预览),带它所属类型的列。 */
export function analysisRecordDetail(args: {
  imageId: ImageId;
  recordId: string;
}): Promise<AnalysisRecordDetail | null> {
  return invokeCmd<AnalysisRecordDetail | null>('analysis_record_detail', args);
}

/** 一次运行的审计(旧版结果没有审计,返回 null)。 */
export function analysisRunGet(args: {
  imageId: ImageId;
  runId: string;
}): Promise<AnalysisRunAudit | null> {
  return invokeCmd<AnalysisRunAudit | null>('analysis_run_get', args);
}
