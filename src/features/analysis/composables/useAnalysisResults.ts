
import { tr } from '../../../composables/useLocale';
// 分析结果页状态层:树 检材→目标→分类→记录类型,记录类型带着发布它的运行。选中
// 记录类型 → 服务端分页表格(列与字段类型来自插件声明,可按列排序),点行 → 右侧
// 详情;选中运行(由它的记录类型合成,`analysisRunNodes`)→ 运行审计(输入、选项、
// 画像事实、告警与读不出的源字节)。任务完成只"标脏",面板激活时整树重拉(WS 只发
// 信号不搬数据,前端无状态视图)。
import { computed, effectScope, ref, shallowRef, watch, type EffectScope } from 'vue';

import {
  analysisRecordDetail,
  analysisRecordValues,
  analysisRecordsPage,
  analysisResultTree,
  analysisRunGet,
  type AnalysisColumnFilter,
  type AnalysisRecord,
  type AnalysisRecordValues,
  type AnalysisResultNode,
  type AnalysisRunAudit,
  type RecordColumn,
  type RecordMediaLayout,
  type RecordMessageLayout,
  type RecordPropertyLayout,
} from '../../../lib/ipc/analysisResults';
import { allGroupNodes, analysisRunNodes, buildAnalysisGroups } from '../model/analysisResultView';
import { bcpDirectoryResults, buildBcpDirectories } from '../model/bcpDirectory';
import { analysisCaseDirectory, analysisCompletedRuns } from './analysisContext';
import type { ImageId } from '../../../lib/ipc/ids';

/** 分析结果表格的分页大小。 */
export const ANALYSIS_PAGE_SIZE = 100;

/** 筛选清单一次列出的去重值上限(与后端 facet 默认一致)。 */
export const ANALYSIS_FACET_LIMIT = 200;

/** Per-export cancellation and page progress, independent of the visible result selection. */
export interface AnalysisExportOptions {
  signal?: AbortSignal;
  onProgress?: (progress: { loaded: number; total: number }) => void;
}

/** The table order: a column id (or `title`) and its direction. */
export interface AnalysisSort {
  column: string;
  descending: boolean;
}

// ── 模块级单例状态(面板卸载后保留,激活时按脏标记重拉) ────────────────
const tree = shallowRef<AnalysisResultNode[]>([]);
const treeLoading = ref(false);
const treeError = ref<string | null>(null);
/** 任务事件置脏;激活/挂载时 `ensureFresh` 整树重拉。 */
const dirty = ref(true);

/** A record type (`result`, the table) or a run (`run`, its audit). */
const selectedNode = shallowRef<AnalysisResultNode | null>(null);
const records = shallowRef<AnalysisRecord[]>([]);
const columns = shallowRef<RecordColumn[]>([]);
const properties = shallowRef<RecordPropertyLayout | null>(null);
/** The conversation layout the record type declares. */
const messages = shallowRef<RecordMessageLayout | null>(null);
/** The `bool` field marking deleted records. */
const deletedField = ref<string | null>(null);
/** The `file` / `blob` field shown as each record's media. */
const media = shallowRef<RecordMediaLayout | null>(null);
const recordsTotal = ref(0);
const pageIndex = ref(0);
const keyword = ref('');
/** 每列勾选的值(column id → 值数组;'' = 空单元格),不同列之间且、同列内或。 */
const filters = ref<Record<string, string[]>>({});
const sort = shallowRef<AnalysisSort | null>(null);
const recordsLoading = ref(false);
const detail = shallowRef<AnalysisRecord | null>(null);
const detailColumns = shallowRef<RecordColumn[]>([]);
const recordsError = ref<string | null>(null);
const detailLoading = ref(false);
const detailError = ref<string | null>(null);
const selectedRecordId = ref<string | null>(null);
const audit = shallowRef<AnalysisRunAudit | null>(null);
const auditLoading = ref(false);
const auditError = ref<string | null>(null);
/** 筛选清单的去重值(打开气泡的那一列)。 */
const columnValues = shallowRef<AnalysisRecordValues | null>(null);
const columnValuesColumn = ref('');
const columnValuesLoading = ref(false);
const columnValuesError = ref<string | null>(null);
const currentImageId = ref<string | null>(null);
let treeRequestId = 0;
let recordsRequestId = 0;
let detailRequestId = 0;
let auditRequestId = 0;
let columnValuesRequestId = 0;
let caseVersion = 0;
/** Run ID or fully qualified function whose results the next tree load opens (任务中心「查看分析结果」). */
let requestedAnalyzer: string | null = null;

/** Show one run or fully qualified function's results instead of the default first populated item.
 *  Marks the tree dirty, so the panel reloads it and the new run is included. */
export function focusAnalysisResult(analyzer: string): void {
  requestedAnalyzer = analyzer;
  dirty.value = true;
}

function closeDetail(): void {
  detailRequestId += 1;
  detail.value = null;
  detailColumns.value = [];
  detailLoading.value = false;
  detailError.value = null;
  selectedRecordId.value = null;
}

function clearSelection(): void {
  recordsRequestId += 1;
  auditRequestId += 1;
  columnValuesRequestId += 1;
  selectedNode.value = null;
  records.value = [];
  columns.value = [];
  properties.value = null;
  messages.value = null;
  deletedField.value = null;
  media.value = null;
  recordsTotal.value = 0;
  pageIndex.value = 0;
  keyword.value = '';
  filters.value = {};
  sort.value = null;
  recordsError.value = null;
  recordsLoading.value = false;
  columnValues.value = null;
  columnValuesColumn.value = '';
  columnValuesLoading.value = false;
  columnValuesError.value = null;
  audit.value = null;
  auditLoading.value = false;
  auditError.value = null;
  closeDetail();
}

/** Scope the shared directory and table to the active evidence tab. */
function setImageId(imageId: ImageId): void {
  if (currentImageId.value === imageId) return;
  currentImageId.value = imageId;
  treeRequestId += 1;
  treeLoading.value = false;
  clearSelection();
  dirty.value = true;
}

let subscriptions: EffectScope | null = null;

/** 树里是否还有当前选中节点(重拉后保持选中)。 */
function findNode(
  nodes: AnalysisResultNode[],
  nodeId: string,
): AnalysisResultNode | null {
  for (const node of nodes) {
    if (node.nodeId === nodeId) return node;
    const child = findNode(node.children, nodeId);
    if (child) return child;
  }
  return null;
}

/** Loads what the selected node shows: its records or its run's audit. */
async function loadSelection(): Promise<void> {
  const node = selectedNode.value;
  if (node?.kind === 'run') await loadAudit();
  else await loadRecords();
}

async function refreshTree(): Promise<void> {
  const requestId = ++treeRequestId;
  const analyzer = requestedAnalyzer;
  treeLoading.value = true;
  treeError.value = null;
  try {
    const next = await analysisResultTree();
    if (requestId !== treeRequestId) return;
    tree.value = next;
    dirty.value = false;
    if (requestedAnalyzer === analyzer) requestedAnalyzer = null;
    const imageId = currentImageId.value;
    const groups = imageId ? buildAnalysisGroups(next, imageId) : [];
    const runs = imageId ? analysisRunNodes(next, imageId) : analysisRunNodes(next);
    const bcp = imageId ? buildBcpDirectories(next, imageId, tr) : [];
    const bcpResults = bcp.flatMap(bcpDirectoryResults);
    const representedRuns = new Set(bcp.map(directory => directory.run.runId));
    const results = groups.flatMap(group => group.results).filter(result => !representedRuns.has(result.runId));
    const focusedRun = analyzer ? runs.find(run => run.runId === analyzer || run.function === analyzer) : undefined;
    const focusedBcp = bcp.find(directory => directory.run.runId === focusedRun?.runId);
    const focused = focusedBcp?.run
      ?? (focusedRun ? focusedRun.children.find(node => node.childCount > 0) ?? focusedRun : null);
    // Without records anywhere, the run that kept warnings explains why.
    const populated = results.find(node => node.childCount > 0);
    const explaining = results[0] ? runs.find(run => run.runId === results[0]?.runId) : undefined;
    const current = selectedNode.value;
    const again = current
      ? (findNode(next, current.nodeId)
        ?? bcpResults.find(node => node.nodeId === current.nodeId)
        ?? allGroupNodes(next).find(node => node.nodeId === current.nodeId)
        ?? runs.find(node => node.nodeId === current.nodeId))
      : null;
    if (focused) {
      clearSelection();
      selectedNode.value = focused;
      await loadSelection();
    } else if (again && (!imageId || again.imageId === imageId)) {
      selectedNode.value = again;
      await loadSelection();
    } else {
      clearSelection();
      selectedNode.value = populated ?? bcp[0]?.run ?? explaining ?? runs[0] ?? null;
      if (selectedNode.value) await loadSelection();
    }
  } catch (error) {
    if (requestId === treeRequestId) treeError.value = String(error);
  } finally {
    if (requestId === treeRequestId) treeLoading.value = false;
  }
}

/** 筛选状态的 IPC 形式:每列一项,没有勾选时省略。 */
function filtersToIpc(entries: [string, string[]][]): AnalysisColumnFilter[] | undefined {
  const filters = entries.filter(([, values]) => values.length > 0).map(([column, values]) => ({ column, values }));
  return filters.length ? filters : undefined;
}

async function loadRecords(): Promise<void> {
  const node = selectedNode.value;
  if (!node || node.kind !== 'result') return;
  const requestId = ++recordsRequestId;
  recordsLoading.value = true;
  recordsError.value = null;
  records.value = [];
  closeDetail();
  try {
    const page = await analysisRecordsPage({
      imageId: node.imageId, runId: node.runId, recordType: node.artifactType, legacy: node.legacy,
      keyword: keyword.value.trim() || undefined,
      filters: filtersToIpc(Object.entries(filters.value)),
      bcpScope: node.bcpScope,
      group: node.group?.filter,
      sort: sort.value?.column, descending: sort.value?.descending,
      skip: pageIndex.value * ANALYSIS_PAGE_SIZE, limit: ANALYSIS_PAGE_SIZE,
    });
    if (requestId !== recordsRequestId) return;
    records.value = page.items;
    columns.value = page.columns;
    properties.value = page.properties ?? null;
    messages.value = page.messages ?? null;
    deletedField.value = page.deleted ?? null;
    media.value = page.media ?? null;
    recordsTotal.value = page.total;
  } catch (error) {
    if (requestId !== recordsRequestId) return;
    recordsTotal.value = 0;
    recordsError.value = String(error);
  } finally {
    if (requestId === recordsRequestId) recordsLoading.value = false;
  }
}

async function loadAudit(): Promise<void> {
  const node = selectedNode.value;
  if (!node || node.kind !== 'run') return;
  const requestId = ++auditRequestId;
  audit.value = null;
  auditError.value = null;
  if (node.legacy) {
    auditLoading.value = false;
    return;
  }
  auditLoading.value = true;
  try {
    const found = await analysisRunGet({ imageId: node.imageId, runId: node.runId });
    if (requestId !== auditRequestId) return;
    audit.value = found;
    if (!found) auditError.value = tr("该运行已不存在，请刷新结果。");
  } catch (error) {
    if (requestId === auditRequestId) auditError.value = String(error);
  } finally {
    if (requestId === auditRequestId) auditLoading.value = false;
  }
}

export function useAnalysisResults() {
  // 任务完成时只标脏,激活面板时才整树重拉。
  if (!subscriptions) {
    subscriptions = effectScope(true);
    subscriptions.run(() => {
      watch(analysisCaseDirectory, () => {
        caseVersion += 1;
        treeRequestId += 1;
        requestedAnalyzer = null;
        tree.value = [];
        treeLoading.value = false;
        treeError.value = null;
        clearSelection();
        dirty.value = true;
      }, { flush: 'sync' });
      const seenRunIds = new Set<string>();
      watch(analysisCompletedRuns, list => {
        for (const runId of list) {
          if (!runId || seenRunIds.has(runId)) continue;
          seenRunIds.add(runId);
          dirty.value = true;
        }
      });
    });
  }

  const pageCount = computed(() =>
    Math.max(1, Math.ceil(recordsTotal.value / ANALYSIS_PAGE_SIZE)),
  );

  /** 面板激活/挂载时调用:脏了才整树重拉。 */
  function ensureFresh(): void {
    if (dirty.value && !treeLoading.value) void refreshTree();
  }

  /** 选中记录类型 → 重置分页与排序加载表格;选中运行 → 读取运行审计。 */
  async function selectNode(node: AnalysisResultNode): Promise<void> {
    if (node.kind !== 'result' && node.kind !== 'run') return;
    if (selectedNode.value?.nodeId === node.nodeId) return;
    clearSelection();
    selectedNode.value = node;
    await loadSelection();
  }

  function goToPage(index: number): void {
    const clamped = Math.min(Math.max(index, 0), pageCount.value - 1);
    if (clamped === pageIndex.value) return;
    pageIndex.value = clamped;
    void loadRecords();
  }

  /** 关键词过滤,复用于导出。 */
  function applyKeyword(value: string): void {
    keyword.value = value.trim();
    pageIndex.value = 0;
    void loadRecords();
  }

  /** 勾选/取消一列的值(空数组即清除该列);回到第一页重查。 */
  function applyColumnFilter(column: string, values: string[]): void {
    const next = { ...filters.value };
    if (values.length) next[column] = [...values];
    else delete next[column];
    filters.value = next;
    pageIndex.value = 0;
    void loadRecords();
  }

  /** 清除一列的筛选。 */
  function clearColumnFilter(column: string): void {
    if (!filters.value[column]) return;
    applyColumnFilter(column, []);
  }

  /** 清除全部列筛选。 */
  function clearFilters(): void {
    if (!Object.keys(filters.value).length) return;
    filters.value = {};
    pageIndex.value = 0;
    void loadRecords();
  }

  /** 读取筛选清单的一列去重值(按当前关键词与其它列的筛选统计)。 */
  async function loadColumnValues(column: string): Promise<void> {
    const node = selectedNode.value;
    if (!node || node.kind !== 'result') return;
    const requestId = ++columnValuesRequestId;
    columnValuesColumn.value = column;
    columnValuesLoading.value = true;
    columnValuesError.value = null;
    columnValues.value = null;
    const others = filtersToIpc(Object.entries(filters.value).filter(([id]) => id !== column));
    try {
      const found = await analysisRecordValues({
        imageId: node.imageId, runId: node.runId, recordType: node.artifactType, legacy: node.legacy,
        keyword: keyword.value.trim() || undefined,
        bcpScope: node.bcpScope,
        group: node.group?.filter,
        column,
        filters: others, limit: ANALYSIS_FACET_LIMIT,
      });
      if (requestId !== columnValuesRequestId) return;
      columnValues.value = found;
    } catch (error) {
      if (requestId !== columnValuesRequestId) return;
      columnValuesError.value = String(error);
    } finally {
      if (requestId === columnValuesRequestId) columnValuesLoading.value = false;
    }
  }

  /** Orders the table by a column (`title` for the name): ascending first, then descending, then stored order. */
  function toggleSort(column: string): void {
    const current = sort.value;
    sort.value = current?.column !== column
      ? { column, descending: false }
      : current.descending ? null : { column, descending: true };
    pageIndex.value = 0;
    void loadRecords();
  }

  async function openRecord(recordId: string): Promise<void> {
    const requestId = ++detailRequestId;
    selectedRecordId.value = recordId;
    detail.value = null;
    detailColumns.value = [];
    detailError.value = null;
    detailLoading.value = true;
    // 记录属于当前结果项所在的检材(结果按检材分库存放)。
    const imageId = selectedNode.value?.imageId ?? currentImageId.value ?? '';
    try {
      const found = await analysisRecordDetail({ imageId, recordId });
      if (requestId !== detailRequestId) return;
      detail.value = found?.record ?? null;
      detailColumns.value = found?.columns ?? [];
      if (!found) detailError.value = tr("该记录已不存在，请刷新结果。");
    } catch (error) {
      if (requestId === detailRequestId) detailError.value = String(error);
    } finally {
      if (requestId === detailRequestId) detailLoading.value = false;
    }
  }

  /** 导出当前记录类型(带当前关键词与排序),逐页拉全量后拼 CSV。 */
  async function exportRecords(
    buildCsv: (items: AnalysisRecord[], columns: RecordColumn[]) => string,
    writeCsv: (csv: string) => Promise<unknown>,
    options: AnalysisExportOptions = {},
  ): Promise<number> {
    const node = selectedNode.value;
    if (!node || node.kind !== 'result') return 0;
    const exportKeyword = keyword.value.trim() || undefined;
    const exportSort = sort.value;
    const exportFilters = filtersToIpc(Object.entries(filters.value));
    const exportCaseVersion = caseVersion;
    const collected: AnalysisRecord[] = [];
    let exportColumns: RecordColumn[] = [];
    let total: number | undefined;
    const assertActive = () => {
      if (options.signal?.aborted) throw new DOMException(tr("已取消导出"), 'AbortError');
      if (exportCaseVersion !== caseVersion) throw new Error(tr("案件已切换，导出已停止。"));
    };
    while (total === undefined || collected.length < total) {
      assertActive();
      const page = await analysisRecordsPage({
        imageId: node.imageId,
        runId: node.runId,
        recordType: node.artifactType,
        legacy: node.legacy,
        keyword: exportKeyword,
        filters: exportFilters,
        bcpScope: node.bcpScope,
        group: node.group?.filter,
        sort: exportSort?.column,
        descending: exportSort?.descending,
        skip: collected.length,
        limit: ANALYSIS_PAGE_SIZE,
      });
      assertActive();
      if (total !== undefined && total !== page.total) {
        throw new Error(tr("分析结果数量已变化，请刷新后重新导出。"));
      }
      total = page.total;
      exportColumns = page.columns;
      if (page.items.some(item => item.runId !== node.runId)) {
        throw new Error(tr("分析结果已更新，请刷新后重新导出。"));
      }
      if ((!page.items.length && collected.length < total) || collected.length + page.items.length > total) {
        throw new Error(tr("分析结果读取不完整，请刷新后重新导出。"));
      }
      collected.push(...page.items);
      options.onProgress?.({ loaded: collected.length, total });
    }
    assertActive();
    if (collected.length > 0) {
      const csv = buildCsv(collected, exportColumns);
      assertActive();
      await writeCsv(csv);
    }
    return collected.length;
  }

  /** 强制整树重拉(手动刷新按钮)。 */
  function reload(): void {
    void refreshTree();
  }

  return {
    tree,
    treeLoading,
    treeError,
    dirty,
    selectedNode,
    records,
    columns,
    properties,
    messages,
    deletedField,
    media,
    recordsTotal,
    pageIndex,
    pageCount,
    keyword,
    filters,
    sort,
    recordsLoading,
    recordsError,
    detailLoading,
    detailError,
    detailColumns,
    selectedRecordId,
    audit,
    auditLoading,
    auditError,
    closeDetail,
    setImageId,
    retryRecords: loadRecords,
    retryAudit: loadAudit,
    detail,
    ensureFresh,
    selectNode,
    goToPage,
    applyKeyword,
    applyColumnFilter,
    clearColumnFilter,
    clearFilters,
    loadColumnValues,
    columnValues,
    columnValuesColumn,
    columnValuesLoading,
    columnValuesError,
    toggleSort,
    openRecord,
    exportRecords,
    reload,
  };
}

/** Release workspace observers and invalidate in-flight result queries. */
export function disposeAnalysisResults(): void {
  caseVersion++;
  treeRequestId += 1;
  requestedAnalyzer = null;
  clearSelection();
  currentImageId.value = null;
  tree.value = [];
  treeLoading.value = false;
  treeError.value = null;
  dirty.value = true;
  subscriptions?.stop();
  subscriptions = null;
}

export function resetAnalysisResultsForTests(): void { disposeAnalysisResults(); }
