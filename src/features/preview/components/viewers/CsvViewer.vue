<template>
  <div class="csv-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在解析表格…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法解析为表格')" :description="error" mono-description />
    <PreviewState v-else-if="isEmpty" :icon="Sheet" :title="tr('空文档')" />

    <template v-else>
      <!--
        Place header and delimiter controls in the view bar. Changing the delimiter reparses on
        the backend. Put row and column counts and sorting in the status bar.
      -->
      <PreviewChromeSlot area="tools">
        <button
          type="button"
          class="ui-btn sm ghost"
          :aria-pressed="headerMode"
          :title="tr('把首行当作表头')"
          @click="headerMode = !headerMode"
        >
          <Heading :size="13" /> {{ tr("首行表头") }}
        </button>
        <UiSelect v-model="manualDelim" class="sm mono delim-select" :options="delimiterOptions" :aria-label="tr('分隔符')" />
      </PreviewChromeSlot>
      <PreviewChromeSlot area="statusStart">
        <span class="ui-footbar-stat"><strong>{{ totalDataRows.toLocaleString() }}</strong> {{ tr("行") }}</span>
        <span class="ui-footbar-stat"><strong>{{ colCount.toLocaleString() }}</strong> {{ tr("列") }}</span>
        <button v-if="sortCol !== null" type="button" class="ui-badge sm sort-badge" :title="tr('清除排序')" @click="clearSort">
          {{ sortDir === 'asc' ? tr("按「{0}」升序", { 0: headerCells[sortCol] }) : tr("按「{0}」降序", { 0: headerCells[sortCol] }) }}
          <X :size="11" />
        </button>
      </PreviewChromeSlot>

      <!-- Table. -->
      <div class="grid-scroll" ref="rootEl">
        <table class="data-table csv-table">
          <thead>
            <tr>
              <th class="rownum-th mono">{{ tr("行") }}</th>
              <th
                v-for="(h, ci) in rendered.header"
                :key="ci"
                class="col-th mono"
                :class="{ sorted: sortCol === ci }"
                :title="tr('{0}（点击排序）', { 0: headerCells[ci] })"
                @click="toggleSort(ci)"
              >
                <span class="th-inner">
                  <span class="th-label" v-html="h"></span>
                  <ArrowUp v-if="sortCol === ci && sortDir === 'asc'" :size="12" class="sort-ico on" />
                  <ArrowDown v-else-if="sortCol === ci" :size="12" class="sort-ico on" />
                  <ChevronsUpDown v-else :size="12" class="sort-ico" />
                </span>
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="(r, ri) in rendered.rows" :key="ri">
              <td class="rownum mono">{{ visibleRows[ri].num }}</td>
              <td v-for="(cell, ci) in r" :key="ci" class="mono" :title="visibleRows[ri].cells[ci]">
                <span v-html="cell"></span>
              </td>
            </tr>
            <tr v-if="!rendered.rows.length">
              <td class="dim empty-cell mono" :colspan="colCount + 1">{{ tr("（无数据行）") }}</td>
            </tr>
          </tbody>
        </table>
      </div>

      <p v-if="capNotes.length" class="ui-alert warn cap-note" role="note">
        <AlertTriangle :size="14" />
        <span>{{ capNotes.join(' ') }}</span>
      </p>
    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native CSV and TSV preview. fs_csv_preview reads the evidence file and parses it in
// core/csv_table.rs. The frontend manages header selection, delimiter controls, sorting,
// highlighting, counts, and match navigation. Like SqliteViewer and PeViewer, it fetches its own
// data using only image ID and node ID from the parent.
import { computed, ref, watch, onBeforeUnmount } from 'vue';
import { AlertTriangle, ArrowDown, ArrowUp, ChevronsUpDown, CircleAlert, Heading, Sheet, X } from 'lucide-vue-next';
import { DELIMITERS, type Delimiter } from '../../model/csv';
import { fsCsvPreview, type CsvTable } from '../../../../lib/ipc/csv';
import { escapeHtml } from '../../../../utils/safeHtml';
import { highlightHtml } from '../../../../utils/highlight';
import UiSelect, { type UiSelectOption } from '../../../../components/ui/UiSelect.vue';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  /**
   * Use a separator hint from extension or detection, such as tab for .tsv. Without one, the
   * backend detects from file contents.
   */
  delimiter?: Delimiter;
  query?: string;
}>();

// Report rendered `<mark>` matches so DiskFileDetail shows counts and navigation consistent with
// the visible highlighted rows.
const emit = defineEmits<{ (e: 'matches', count: number): void }>();
const rootEl = ref<HTMLElement | null>(null);

// Render only the first ROW_CAP sorted rows to bound DOM work. Sort and count over all parsed rows.
// The backend independently caps returned rows at 50,000 with core/csv_table::MAX_ROWS.
const ROW_CAP = 2000;
const MAX_ROWS = 50_000;
const READ_CAP_LABEL = '16 MiB';

const DELIM_LABELS: Record<Delimiter, string> = {
  get ','() { return tr("逗号 ,"); },
  get ';'() { return tr("分号 ;"); },
  get '\t'() { return tr("制表符 ⇥"); },
  get '|'() { return tr("竖线 |"); },
};

const loading = ref(true);
const error = ref<string | null>(null);
const table = ref<CsvTable | null>(null);

const headerMode = ref(true);
// `auto` uses a hint or backend detection. A manual selection triggers reparsing. The node ID keys
// the component and resets state on file changes.
const manualDelim = ref<Delimiter | 'auto'>('auto');

// Guard against publishing after unmount or an old delimiter request finishing after a newer one.
// Use a monotonically increasing request ID.
let disposed = false;
let loadSeq = 0;

// Send the manually selected delimiter. In auto mode, send the hint if present, such as tab for
// .tsv, or leave it undefined so the backend detects it.
const delimArg = computed<string | undefined>(() =>
  manualDelim.value !== 'auto' ? manualDelim.value : props.delimiter,
);

async function load(): Promise<void> {
  const my = ++loadSeq;
  loading.value = true;
  error.value = null;
  try {
    const t = await fsCsvPreview({ imageId: props.imageId, nodeId: props.nodeId, delimiter: delimArg.value });
    if (disposed || my !== loadSeq) return;
    table.value = t;
    // Reparsing can reduce the column count. Clear an out-of-bounds sort so the header highlight
    // and status label do not refer to a missing column.
    if (sortCol.value !== null && sortCol.value >= (t.colCount ?? 0)) clearSort();
    loading.value = false;
  } catch (e) {
    if (disposed || my !== loadSeq) return;
    error.value = String(e);
    table.value = null;
    loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId, delimArg.value], () => load(), { immediate: true });
onBeforeUnmount(() => {
  disposed = true;
});

const colCount = computed(() => table.value?.colCount ?? 0);
const isEmpty = computed(() => colCount.value === 0);
const allRows = computed(() => table.value?.rows ?? []);

// In auto mode, prefer the backend's detected delimiter, then the extension hint, then a generic
// Detect label.
const charToDelim = (s: string): Delimiter =>
  (DELIMITERS as readonly string[]).includes(s) ? (s as Delimiter) : ',';
const autoDelimLabel = computed(() => {
  if (table.value && manualDelim.value === 'auto') return DELIM_LABELS[charToDelim(table.value.delimiter)];
  if (props.delimiter) return DELIM_LABELS[props.delimiter];
  return tr("嗅探");
});
const delimiterOptions = computed<UiSelectOption<Delimiter | 'auto'>[]>(() => [
  { value: 'auto', get label() { return tr("自动（{0}）", { 0: autoDelimLabel.value }); } },
  ...DELIMITERS.map(delimiter => ({ value: delimiter, label: DELIM_LABELS[delimiter] })),
]);

// Use the first row for headers when enabled. Otherwise label columns by index and use index labels
// for missing header cells.
const headerCells = computed<string[]>(() => {
  const cols = colCount.value;
  const base = headerMode.value ? allRows.value[0] ?? [] : [];
  return Array.from({ length: cols }, (_, i) => base[i] ?? tr("列 {0}", { 0: i + 1 }));
});

// Carry each data row's original number through sorting for forensic reference.
interface DataRow {
  num: number;
  cells: string[];
}
const dataRows = computed<DataRow[]>(() => {
  const cols = colCount.value;
  const body = headerMode.value ? allRows.value.slice(1) : allRows.value;
  return body.map((r, i) => ({ num: i + 1, cells: Array.from({ length: cols }, (_, c) => r[c] ?? '') }));
});

// Use the backend's total parsed rows within the read window for the overview and truncation
// notice. It can exceed the number returned.
const totalDataRows = computed(() => {
  const total = table.value?.totalRows ?? 0;
  return headerMode.value ? Math.max(0, total - 1) : total;
});

// ── Frontend sort over all parsed data rows ──
const sortCol = ref<number | null>(null);
const sortDir = ref<'asc' | 'desc'>('asc');

function toggleSort(ci: number): void {
  if (sortCol.value !== ci) {
    sortCol.value = ci;
    sortDir.value = 'asc';
  } else if (sortDir.value === 'asc') {
    sortDir.value = 'desc';
  } else {
    clearSort(); // On the third click, clear the sort and restore file order.
  }
}
function clearSort(): void {
  sortCol.value = null;
  sortDir.value = 'asc';
}

// Compare only decimal strings numerically, including signs, decimals, thousands separators, and
// exponents. This excludes forms such as `0x1f` or `Infinity` accepted by Number. Compare other
// values as localized strings.
function toNum(s: string): number | null {
  const t = s.trim().replace(/,/g, '');
  if (t === '' || !/^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/.test(t)) return null;
  const n = Number(t);
  return Number.isFinite(n) ? n : null;
}

const sortedRows = computed<DataRow[]>(() => {
  const base = dataRows.value;
  const col = sortCol.value;
  if (col === null || col >= colCount.value) return base;
  const dir = sortDir.value === 'asc' ? 1 : -1;
  // Use slice() to avoid modifying computed data in place. Stable Array.sort preserves original
  // file order for ties.
  return base.slice().sort((a, b) => {
    const av = a.cells[col] ?? '';
    const bv = b.cells[col] ?? '';
    // Place missing values last in both directions.
    const ae = av === '';
    const be = bv === '';
    if (ae && be) return 0;
    if (ae) return 1;
    if (be) return -1;
    const an = toNum(av);
    const bn = toNum(bv);
    if (an !== null && bn !== null) return (an - bn) * dir;
    return av.localeCompare(bv, undefined, { numeric: true, sensitivity: 'base' }) * dir;
  });
});

// Render only the first ROW_CAP rows after sorting. Export or reorder to inspect further rows.
const visibleRows = computed(() => sortedRows.value.slice(0, ROW_CAP));

const q = computed(() => (props.query ?? '').trim());

// Render the headers and visible cells and count matches in one computed pass. Use safeHtml to
// escape all input and add `<mark>` tags only for matched terms. Recompute on data, header, sort,
// or keyword changes so v-html receives only escaped text and generated markup.
interface RenderedTable {
  header: string[];
  rows: string[][];
  matchCount: number;
}
const rendered = computed<RenderedTable>(() => {
  const query = q.value;
  let matchCount = 0;
  const cell = (s: string): string => {
    if (!query) return escapeHtml(s);
    const r = highlightHtml(s, query);
    matchCount += r.count;
    return r.html;
  };
  const header = headerCells.value.map(cell);
  const rows = visibleRows.value.map((r) => r.cells.map(cell));
  return { header, rows, matchCount };
});

// Report count changes and the initial count to the parent.
watch(() => rendered.value.matchCount, (n) => emit('matches', n), { immediate: true });

// Independent truncation notices for byte limits, backend row caps, and the rendered ROW_CAP.
const capNotes = computed<string[]>(() => {
  const t = table.value;
  if (!t) return [];
  const notes: string[] = [];
  if (t.truncatedBytes) notes.push(tr("文件大于 {0}，仅解析前 {1} 字节。", { 0: READ_CAP_LABEL, 1: READ_CAP_LABEL }));
  if (t.truncatedRows) {
    notes.push(tr("仅解析前 {0} 行（共约 {1} 行）", { 0: MAX_ROWS.toLocaleString(), 1: t.totalRows.toLocaleString() }));
  } else if (sortedRows.value.length > ROW_CAP) {
    notes.push(tr("仅渲染前 {0} 行（共 {1} 行）", { 0: ROW_CAP.toLocaleString(), 1: sortedRows.value.length.toLocaleString() }));
  }
  return notes;
});

// Scroll to the ith hit in document order, with headers before visible row-major data, and mark it
// active. A negative index just clears the active state. Changing keyword or sort replaces the old
// marks during rendering.
function focusMatch(i: number): void {
  const root = rootEl.value;
  if (!root) return;
  const marks = root.querySelectorAll('mark');
  marks.forEach((el) => el.classList.remove('current'));
  const target = marks[i] as HTMLElement | undefined;
  if (target) {
    target.classList.add('current');
    target.scrollIntoView({ block: 'center', inline: 'nearest' });
  }
}

defineExpose({ focusMatch });
</script>

<style scoped src="../../../../styles/data-table.css"></style>

<style scoped>
.csv-table { width: max-content; min-width: 100%; }
.csv-table th, .csv-table td { max-width: 360px; overflow: hidden; text-overflow: ellipsis; }

.csv-viewer {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--surface-secondary);
}

/* Match the delimiter selector height to ghost buttons in the view bar. */
.delim-select {
  height: 26px;
}

/* Click the current-sort status to restore file order. */
.sort-badge {
  cursor: pointer;
}

.sort-badge:hover {
  color: var(--text-primary);
}

/* ── Table ── */
.grid-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
/* Clickable column headers show hover feedback and highlight the current sort. */
.col-th {
  cursor: pointer;
  user-select: none;
  transition: background var(--transition-fast), color var(--transition-fast);
}
.col-th:hover {
  background: var(--hover-bg);
}
.col-th.sorted {
  color: var(--primary-color);
}
.th-inner {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
}
.th-label {
  overflow: hidden;
  text-overflow: ellipsis;
}
.sort-ico {
  flex: none;
  color: var(--text-secondary);
  opacity: 0;
  transition: opacity var(--transition-fast);
}
.col-th:hover .sort-ico {
  opacity: 0.6;
}
.sort-ico.on {
  opacity: 1;
  color: var(--primary-color);
}

.rownum-th {
  min-width: 44px;
  color: var(--text-secondary);
  /* Keep the top-left cell sticky in both axes, above other header cells. */
  position: sticky;
  left: 0;
  z-index: 3;
}
.rownum {
  color: var(--text-secondary);
  text-align: right;
  /*
   * Keep row numbers sticky on the left during horizontal scrolling and above data cells with
   * z-index 1.
   */
  position: sticky;
  left: 0;
  background: var(--surface-secondary);
  z-index: 1;
}
.csv-table tbody tr:hover .rownum {
  background: var(--surface-tertiary);
}

.dim {
  color: var(--text-secondary);
}
.empty-cell {
  padding: 10px 14px;
}

/* ── Truncation notices ── */
.cap-note {
  flex: none;
  margin: 8px 12px;
}

/*
 * Style the generated `<mark>` consistently with other previews and use the accent color for the
 * active match.
 */
.csv-viewer :deep(mark) {
  background: var(--sev-warn-bg-hover);
  color: inherit;
  border-radius: 2px;
}
.csv-viewer :deep(mark.current) {
  background: var(--primary-solid);
  color: var(--accent-contrast);
}
</style>
