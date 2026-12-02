
import { tr } from '../../../composables/useLocale';
// State for the analysis results page. The tree groups evidence, target, category, and record type
// and pins each record type's publishing run. A selected type loads a server-paged and sortable
// table using the plugin schema. A selected row shows details. A selected run from
// `analysisRunNodes` loads its audit, with inputs, options, profile facts, warnings, and unreadable
// source bytes. Completion events only mark the view dirty. Reload the whole tree when the panel
// activates.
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

/** Page size for the analysis results table. */
export const ANALYSIS_PAGE_SIZE = 100;

/** Maximum distinct values shown by a filter popover, matching the backend facet default. */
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

// ── Module-level state survives panel unload and reloads on activation when dirty ──
const tree = shallowRef<AnalysisResultNode[]>([]);
const treeLoading = ref(false);
const treeError = ref<string | null>(null);
/** Task events mark the view dirty. `ensureFresh` reloads the tree on mount or activation. */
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
/**
 * Checked values keyed by column ID. Empty strings match empty cells. Combine columns with AND and
 * a column's own values with OR.
 */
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
/** Distinct options for the column with an active popover. */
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
/**
 * Run ID or fully qualified function to open when the next tree load finishes, requested from the
 * task center's View Analysis Results action.
 */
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

/** Check whether the current node still exists so selection can survive a reload. */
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

/** IPC filter entries, one per column. Omit columns without checked values. */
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
  // Mark the tree dirty on completion and wait until panel activation to reload.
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

  /** On mount or activation, reload only if the tree is dirty. */
  function ensureFresh(): void {
    if (dirty.value && !treeLoading.value) void refreshTree();
  }

  /**
   * A record type selection resets page and sort and loads the table. A run selection loads its
   * audit.
   */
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

  /** Keyword filtering shared with export. */
  function applyKeyword(value: string): void {
    keyword.value = value.trim();
    pageIndex.value = 0;
    void loadRecords();
  }

  /**
   * Update a column's selected values and requery from the first page. An empty list clears it.
   */
  function applyColumnFilter(column: string, values: string[]): void {
    const next = { ...filters.value };
    if (values.length) next[column] = [...values];
    else delete next[column];
    filters.value = next;
    pageIndex.value = 0;
    void loadRecords();
  }

  /** Clear the filter for one column. */
  function clearColumnFilter(column: string): void {
    if (!filters.value[column]) return;
    applyColumnFilter(column, []);
  }

  /** Clear every column filter. */
  function clearFilters(): void {
    if (!Object.keys(filters.value).length) return;
    filters.value = {};
    pageIndex.value = 0;
    void loadRecords();
  }

  /**
   * Read distinct values for one column under the current keyword and other column filters.
   */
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
    // Load the record from the evidence item associated with this result. Each evidence item has
    // its own result database.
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

  /**
   * Export the current type with the selected keyword and sort order. Fetch every page to build
   * the CSV.
   */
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

  /** Force a whole-tree reload from the manual refresh button. */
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
