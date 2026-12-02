<template>
  <div class="sqlite-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在解析 SQLite 数据库…')" />

    <!-- Credential form for an encrypted database. -->
    <div v-else-if="locked" class="lock-wrap">
      <form class="lock-card" @submit.prevent="submitKey">
        <div class="lock-head">
          <Lock :size="15" />
          <span>{{ tr("数据库已加密（SQLCipher）") }}</span>
        </div>

        <div class="ui-seg seg">
          <button type="button" class="ui-seg-item" :class="{ active: keyMode === 'passphrase' }" @click="keyMode = 'passphrase'">{{ tr("口令") }}</button>
          <button type="button" class="ui-seg-item" :class="{ active: keyMode === 'raw' }" @click="keyMode = 'raw'">Raw Key (hex)</button>
        </div>

        <input
          v-if="keyMode === 'passphrase'"
          ref="firstInput"
          v-model="passphrase"
          type="password"
          class="ui-input mono lock-input"
          :placeholder="tr('数据库口令')"
          autocomplete="off"
        />
        <input
          v-else
          ref="firstInput"
          v-model="rawHexKey"
          type="text"
          class="ui-input mono lock-input"
          :placeholder="tr('64 个十六进制字符（32 字节），可选再带 32 字符 salt')"
          autocomplete="off"
          spellcheck="false"
        />

        <details v-disclosure-motion class="ui-disclosure lock-adv" :open="showAdvanced">
          <summary><ChevronRight :size="13" class="ui-chevron" />{{ tr("高级参数") }}</summary>
          <div class="adv-grid">
            <label class="adv-field">
              <span class="adv-k">{{ tr("兼容版本") }}</span>
              <UiSelect v-model="compatibility" class="sm mono lock-input" :options="COMPATIBILITY_OPTIONS" />
            </label>
            <label class="adv-field">
              <span class="adv-k">{{ tr("页大小") }}</span>
              <input v-model.number="pageSize" type="number" min="512" step="512" class="ui-input sm mono lock-input" :placeholder="tr('默认')" />
            </label>
            <label class="adv-field">
              <span class="adv-k">kdf_iter</span>
              <input v-model.number="kdfIter" type="number" min="1" class="ui-input sm mono lock-input" :placeholder="tr('默认')" />
            </label>
          </div>
          <div class="adv-presets">
            <span class="adv-k">{{ tr("预设：") }}</span>
            <button type="button" class="ui-btn sm" @click="applyWechatPreset">{{ tr("微信 EnMicroMsg") }}</button>
          </div>
        </details>

        <p v-if="keyError" class="ui-field-error" role="alert"><CircleAlert :size="12" /><span>{{ keyError }}</span></p>

        <button type="submit" class="ui-btn primary lock-submit" :disabled="!canSubmit || unlocking">
          <Loader2 v-if="unlocking" :size="14" class="spin" />
          <KeyRound v-else :size="14" />
          {{ unlocking ? tr("解密中…") : tr("解密") }}
        </button>
      </form>
    </div>

    <template v-else-if="digest || error">
      <!--
        In narrow panels, use the view-bar dropdown to switch among tables, SQL Query, and Deleted
        Records.
      -->
      <PreviewChromeSlot area="tools">
        <UiSelect :model-value="sourceValue" class="sm mono source-picker" :options="sourceOptions" :aria-label="tr('数据表')"
          @update:model-value="selectSource" />
      </PreviewChromeSlot>
      <!-- Show database status such as decrypted and WAL replayed in the status bar. -->
      <PreviewChromeSlot area="statusStart">
        <span v-if="digest?.encrypted" class="ui-badge sm success"><LockOpen :size="11" />{{ tr("已解密（SQLCipher）") }}</span>
        <span v-if="digest?.sidecars.length" class="ui-badge sm info" :title="tr('预览是 SQLite 回放 WAL 中已提交事务后的状态，比主库文件更新')">
          <History :size="11" />{{ tr("已回放") }} {{ joinList(digest.sidecars, tr) }}
        </span>
      </PreviewChromeSlot>

      <!-- Table list on the left with Deleted Records at the end. -->
      <aside class="table-list">
        <button class="table-item" :class="{ active: showSql }" :aria-pressed="showSql" @click="openSql">
          <CodeXml :size="13" class="table-icon" />
          <span class="table-name">{{ tr("SQL 查询") }}</span>
        </button>
        <div class="list-sep" aria-hidden="true" />
        <button
          v-for="t in digest?.tables"
          :key="t.name"
          class="table-item"
          :class="{ active: !showDeleted && !showSql && t.name === activeName }"
          :title="t.name"
          @click="selectTable(t.name)"
        >
          <Table2 v-if="t.kind === 'table'" :size="13" class="table-icon" />
          <Eye v-else :size="13" class="table-icon" />
          <span class="table-name mono">{{ t.name }}</span>
          <span class="row-pill mono">{{ t.error ? '!' : t.row_count ?? '—' }}</span>
        </button>
        <div v-if="digest && !digest.tables.length" class="list-empty">{{ tr("没有用户表") }}</div>
        <div v-if="digest" class="list-sep" aria-hidden="true" />
        <button
          v-if="digest"
          class="table-item"
          :class="{ active: showDeleted }"
          :title="tr('从空闲页、页内空闲区、WAL 与回滚日志中恢复已删除的行')"
          @click="openDeleted"
        >
          <ArchiveRestore :size="13" class="table-icon" />
          <span class="table-name">{{ tr("已删除记录") }}</span>
          <span v-if="deletedCount !== null" class="row-pill mono">{{ deletedCount.toLocaleString() }}</span>
        </button>
      </aside>

      <!-- Selected table or recovery list on the right. -->
      <div class="grid-pane">
        <SqliteDeletedRecords
          v-if="digest && deletedOpened"
          v-show="showDeleted"
          :active="showDeleted"
          :image-id="imageId"
          :node-id="nodeId"
          :parent-id="parentId ?? null"
          :sqlite-key="activeKey"
          :tables="digest.tables"
          @counted="deletedCount = $event"
        />
        <SqliteQueryPanel
          v-if="sqlOpened"
          v-show="showSql"
          :active="showSql"
          :image-id="imageId"
          :node-id="nodeId"
          :parent-id="parentId ?? null"
          :sqlite-key="activeKey"
          :initial-table="sqlTable"
        />
        <template v-if="!showDeleted && !showSql">
          <PreviewState v-if="error" tone="error" :icon="CircleAlert" :title="tr('SQLite 解析失败')" :description="error" mono-description>
            <button type="button" class="ui-btn sm" @click="openSql"><CodeXml :size="13" />{{ tr("SQL 查询") }}</button>
          </PreviewState>
          <PreviewState v-else-if="!digest?.tables.length" :icon="Table2" :title="tr('没有用户表')">
            <button type="button" class="ui-btn sm" @click="openDeleted"><ArchiveRestore :size="13" />{{ tr("已删除记录") }}</button>
          </PreviewState>
          <PreviewState v-else-if="!activeName" :icon="Table2" :title="tr('选择一张表查看数据。')" />
          <PreviewState v-else-if="rowsLoading && !rows.length" tone="loading" :title="tr('加载中…')" />
          <PreviewState v-else-if="rowsError" tone="error" :icon="CircleAlert" :title="tr('读取表失败')" :description="rowsError" mono-description />
          <template v-else>
            <div ref="gridEl" class="grid-scroll">
              <table class="data-table db-table">
                <thead>
                  <tr>
                    <th class="rownum-th mono">{{ tr("序号") }}</th>
                    <th
                      v-for="c in columns"
                      :key="c.name"
                      class="sortable"
                      :class="{ sorted: orderBy === c.name }"
                      :title="tr('按 {0} 排序', { 0: c.name })"
                      @click="toggleSort(c.name)"
                    >
                      <span class="col-head">
                        <span class="col-text">
                          <span class="col-name mono">{{ c.name }}</span>
                          <span class="col-meta mono">
                            {{ c.type_name || '?' }}{{ c.pk ? ' · PK' : '' }}{{ c.notnull ? ' · NOT NULL' : '' }}
                          </span>
                        </span>
                        <ChevronUp v-if="orderBy === c.name && !descending" :size="12" class="sort-icon" />
                        <ChevronDown v-else-if="orderBy === c.name && descending" :size="12" class="sort-icon" />
                      </span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="(row, ri) in rows" :key="ri">
                    <td class="rownum mono">{{ offset + ri + 1 }}</td>
                    <td v-for="(cell, ci) in row" :key="ci" class="mono" :class="sqliteCellClass(cell)">
                      <span v-if="highlightedRows" v-html="highlightedRows.cells[ri][ci]"></span>
                      <template v-else>{{ sqliteCellText(cell) }}</template>
                    </td>
                  </tr>
                  <tr v-if="!rows.length">
                    <td class="mono dim empty-cell" :colspan="columns.length + 1">{{ tr("（无数据）") }}</td>
                  </tr>
                </tbody>
              </table>
            </div>

            <PreviewChromeSlot area="statusEnd">
              <span class="ui-footbar-stat pager-info">
                <Loader2 v-if="rowsLoading" :size="12" class="spin" />
                <strong>{{ rangeStart.toLocaleString() }}–{{ rangeEnd.toLocaleString() }}</strong> / {{ total.toLocaleString() }}
              </span>
              <div class="pager">
                <button type="button" class="ui-icon-btn sm" :title="tr('上一页')" :aria-label="tr('上一页')" :disabled="pageIndex <= 0 || rowsLoading" @click="prevPage">
                  <ChevronLeft :size="14" />
                </button>
                <span class="pager-page mono">{{ pageIndex + 1 }} / {{ pageCount }}</span>
                <button type="button" class="ui-icon-btn sm" :title="tr('下一页')" :aria-label="tr('下一页')" :disabled="pageIndex >= pageCount - 1 || rowsLoading" @click="nextPage">
                  <ChevronRight :size="14" />
                </button>
              </div>
            </PreviewChromeSlot>
          </template>
        </template>
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';
import { joinList } from '../../../../i18n/translate';

import { vDisclosureMotion } from '../../../../composables/uiMotionDirectives';
// Native SQLite browser. Show table names and counts in the navigation and page the selected table
// on demand. Sort by clicking a header. SQLCipher opens with a credential form. Reuse the preview
// VFS session when paging or sorting. Start recovery scanning on the first Deleted Records
// activation and retain results across table switches.
import { computed, nextTick, ref, watch } from 'vue';
import {
  ArchiveRestore, ChevronDown, ChevronLeft, ChevronRight, ChevronUp, CircleAlert, CodeXml,
  Eye, History, KeyRound, Loader2, Lock, LockOpen, Table2,
} from 'lucide-vue-next';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';
import { fsSqlitePreview, fsSqliteTableRows, SQLITE_LOCKED, type SqliteCell, type SqliteColumn, type SqliteDigest, type SqliteKey } from '../../../../lib/ipc/sqlite';
import { highlightHtml } from '../../../../utils/highlight';
import { sqliteCellClass, sqliteCellText } from '../../model/sqliteCell';
import SqliteDeletedRecords from './SqliteDeletedRecords.vue';
import SqliteQueryPanel from './SqliteQueryPanel.vue';
import UiSelect, { type UiSelectOption } from '../../../../components/ui/UiSelect.vue';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  /** Parent directory node for finding sibling WAL and rollback journal files. */
  parentId?: NodeId | null;
  query: string;
}>();
const emit = defineEmits<{ resetMatch: [] }>();

const PAGE_SIZE = 100;

const loading = ref(false);
const error = ref<string | null>(null);
const digest = ref<SqliteDigest | null>(null);
const activeName = ref<string | null>(null);
const showSql = ref(false);
const sqlOpened = ref(false);
const sqlTable = ref<string | null>(null);
let digestSequence = 0;

// Decryption form state.
const locked = ref(false);
const unlocking = ref(false);
const keyError = ref<string | null>(null);
const keyMode = ref<'passphrase' | 'raw'>('passphrase');
const passphrase = ref('');
const rawHexKey = ref('');
const compatibility = ref<number | ''>('');
const COMPATIBILITY_OPTIONS: UiSelectOption<number | ''>[] = [
  { value: '', get label() { return tr("默认（4）"); } },
  ...[4, 3, 2, 1].map(version => ({ value: version, label: `SQLCipher ${version}` })),
];
const pageSize = ref<number | ''>('');
const kdfIter = ref<number | ''>('');
const showAdvanced = ref(false);
const firstInput = ref<HTMLInputElement | null>(null);
// Retain successful key material to reuse when paging so earlier authentication need not be
// repeated.
const activeKey = ref<SqliteKey | null>(null);

const rowsLoading = ref(false);
const rowsError = ref<string | null>(null);
const columns = ref<SqliteColumn[]>([]);
const rows = ref<SqliteCell[][]>([]);
const total = ref(0);
const offset = ref(0);
const orderBy = ref<string | null>(null);
const descending = ref(false);
const gridEl = ref<HTMLDivElement | null>(null);
// Increasing request ID to discard stale replies after fast table switches or paging.
let reqSeq = 0;

// After opening Deleted Records once, keep it mounted and hide it while a normal table is active.
const showDeleted = ref(false);
const deletedOpened = ref(false);
const deletedCount = ref<number | null>(null);

// Find scans previewed cell values on the current page in table render order. Recount on page
// changes.
const highlightedRows = computed(() => {
  const query = props.query;
  if (!query || showDeleted.value) return null;
  let count = 0;
  const cells = rows.value.map(row => row.map(cell => {
    const highlighted = highlightHtml(sqliteCellText(cell), query);
    count += highlighted.count;
    return highlighted.html;
  }));
  return { cells, count };
});
const matchCount = computed(() => gridEl.value ? highlightedRows.value?.count ?? 0 : null);

function focusMatch(index: number) {
  const grid = gridEl.value;
  grid?.querySelector('mark.current')?.classList.remove('current');
  if (index < 0 || !grid) return;
  const target = grid.querySelectorAll('mark')[index];
  target?.classList.add('current');
  target?.scrollIntoView({ block: 'center', inline: 'nearest' });
}

watch([rows, showDeleted, showSql], () => emit('resetMatch'));
defineExpose({ matchCount, focusMatch });

const activeMeta = computed(() => digest.value?.tables.find((t) => t.name === activeName.value) ?? null);

// On narrow panels, replace the nav with a dropdown for SQL Query, tables with counts, and Deleted
// Records. Table names cannot contain NUL.
const SQL_SOURCE = '\u0000sql';
const DELETED_SOURCE = '\u0000deleted';
const sourceValue = computed(() => (showSql.value ? SQL_SOURCE : showDeleted.value ? DELETED_SOURCE : activeName.value ?? ''));
const sourceOptions = computed<UiSelectOption<string>[]>(() => [
  ...(sourceValue.value === '' ? [{ value: '', label: tr('选择数据表'), disabled: true }] : []),
  { value: SQL_SOURCE, label: tr('SQL 查询') },
  ...(digest.value?.tables ?? []).map((table) => ({
    value: table.name,
    label: table.error ? tr('{0}（解析失败）', { 0: table.name })
      : table.row_count === null ? tr('{0}（视图）', { 0: table.name })
        : tr('{0}（{1} 行）', { 0: table.name, 1: table.row_count.toLocaleString() }),
  })),
  ...(digest.value ? [{
    value: DELETED_SOURCE,
    label: deletedCount.value === null ? tr('已删除记录') : tr('已删除记录（{0}）', { 0: deletedCount.value.toLocaleString() }),
  }] : []),
]);

function selectSource(value: string) {
  if (value === SQL_SOURCE) openSql();
  else if (value === DELETED_SOURCE) openDeleted();
  else if (value) selectTable(value);
}
const pageIndex = computed(() => Math.floor(offset.value / PAGE_SIZE));
const pageCount = computed(() => Math.max(1, Math.ceil(total.value / PAGE_SIZE)));
const rangeStart = computed(() => (total.value === 0 ? 0 : offset.value + 1));
const rangeEnd = computed(() => offset.value + rows.value.length);
const canSubmit = computed(() =>
  keyMode.value === 'passphrase' ? passphrase.value.length > 0 : rawHexKey.value.trim().length > 0,
);

function buildKey(): SqliteKey {
  const k: SqliteKey = {};
  if (keyMode.value === 'raw') k.rawHexKey = rawHexKey.value.trim();
  else k.passphrase = passphrase.value;
  if (compatibility.value !== '') k.compatibility = compatibility.value;
  if (pageSize.value !== '') k.pageSize = pageSize.value;
  if (kdfIter.value !== '') k.kdfIter = kdfIter.value;
  return k;
}

// Android WeChat EnMicroMsg.db commonly uses SQLCipher v1 with HMAC disabled, 1024-byte pages, 4000
// KDF iterations, and cipher_compatibility=1. This preset sets only the compatibility parameters.
// The text passphrase is derived separately as the first seven characters of MD5(IMEI+UIN).
function applyWechatPreset() {
  keyMode.value = 'passphrase';
  compatibility.value = 1;
  pageSize.value = 1024;
  kdfIter.value = 4000;
  showAdvanced.value = true;
}

function submitKey() {
  if (!canSubmit.value) return;
  unlocking.value = true;
  loadDigest(buildKey());
}

function openDeleted() {
  showSql.value = false;
  showDeleted.value = true;
  deletedOpened.value = true;
}

function openSql() {
  showDeleted.value = false;
  if (!sqlOpened.value) sqlTable.value = activeName.value;
  sqlOpened.value = true;
  showSql.value = true;
}

function selectTable(name: string) {
  showSql.value = false;
  showDeleted.value = false;
  if (name === activeName.value) return;
  activeName.value = name;
  orderBy.value = null;
  descending.value = false;
  rows.value = [];
  loadRows(0);
}

function toggleSort(col: string) {
  if (orderBy.value === col) {
    descending.value = !descending.value;
  } else {
    orderBy.value = col;
    descending.value = false;
  }
  loadRows(0);
}

function prevPage() {
  if (pageIndex.value > 0) loadRows(offset.value - PAGE_SIZE);
}
function nextPage() {
  if (pageIndex.value < pageCount.value - 1) loadRows(offset.value + PAGE_SIZE);
}

async function loadRows(nextOffset: number) {
  const name = activeName.value;
  if (!name) return;
  const my = ++reqSeq;
  const meta = activeMeta.value;
  // If the digest records a table parse error such as a corrupt page or virtual table, show the
  // error without requesting rows.
  if (meta?.error) {
    rowsLoading.value = false;
    rowsError.value = meta.error;
    columns.value = meta.columns;
    rows.value = [];
    total.value = 0;
    offset.value = 0;
    return;
  }
  rowsLoading.value = true;
  rowsError.value = null;
  try {
    const res = await fsSqliteTableRows({
      imageId: props.imageId,
      nodeId: props.nodeId,
      parentId: props.parentId ?? null,
      table: name,
      offset: nextOffset,
      limit: PAGE_SIZE,
      orderBy: orderBy.value,
      descending: descending.value,
      key: activeKey.value ?? undefined,
    });
    if (my !== reqSeq) return;
    columns.value = res.columns;
    rows.value = res.rows;
    total.value = res.total;
    offset.value = res.offset;
  } catch (err) {
    if (my !== reqSeq) return;
    rowsError.value = String(err);
  } finally {
    if (my === reqSeq) rowsLoading.value = false;
  }
}

async function loadDigest(key?: SqliteKey) {
  const sequence = ++digestSequence;
  reqSeq++;
  rowsLoading.value = false;
  loading.value = true;
  error.value = null;
  locked.value = false;
  digest.value = null;
  activeName.value = null;
  rows.value = [];
  columns.value = [];
  total.value = 0;
  offset.value = 0;
  orderBy.value = null;
  descending.value = false;
  rowsError.value = null;
  showDeleted.value = false;
  deletedOpened.value = false;
  deletedCount.value = null;
  showSql.value = false;
  sqlOpened.value = false;
  try {
    const d = await fsSqlitePreview({
      imageId: props.imageId,
      nodeId: props.nodeId,
      parentId: props.parentId ?? null,
      key,
    });
    if (sequence !== digestSequence) return;
    digest.value = d;
    activeKey.value = key ?? null;
    const first = d.tables[0]?.name ?? null;
    if (first) {
      activeName.value = first;
      loadRows(0);
    }
  } catch (err) {
    if (sequence !== digestSequence) return;
    const msg = String(err);
    if (msg.includes(SQLITE_LOCKED)) {
      // Prompt for a key for encrypted databases. A failure after supplying a key indicates an
      // incorrect key or parameter set.
      locked.value = true;
      keyError.value = key ? tr("密钥或兼容参数不正确，请检查后重试。") : null;
      nextTick(() => firstInput.value?.focus());
    } else {
      // A complex schema or view can exhaust the preview budget. A targeted
      // SQL query still uses its own connection and execution budget.
      activeKey.value = key ?? null;
      error.value = msg;
    }
  } finally {
    if (sequence === digestSequence) {
      loading.value = false;
      unlocking.value = false;
    }
  }
}

// On a file change, clear the form and key and retry without a key to detect encryption.
watch(
  () => [props.imageId, props.nodeId, props.parentId],
  () => {
    passphrase.value = '';
    rawHexKey.value = '';
    compatibility.value = '';
    pageSize.value = '';
    kdfIter.value = '';
    keyError.value = null;
    activeKey.value = null;
    loadDigest();
  },
  { immediate: true },
);
</script>

<style scoped src="../../../../styles/data-table.css"></style>

<style scoped src="../../../../styles/db-browser.css"></style>
<style scoped>
.db-table { width: max-content; min-width: 100%; }
.db-table td { max-width: 360px; }
.db-table td:has(mark.current) { white-space: normal; overflow-wrap: anywhere; }

.sqlite-viewer {
  display: flex;
  align-items: stretch;
  min-height: 0;
  overflow: hidden;
  box-sizing: border-box;
}

/* ── Decryption form ── */
.lock-wrap {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  overflow: auto;
}
.lock-card {
  width: 100%;
  max-width: 420px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 18px 20px;
  background: var(--surface-secondary);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-lg);
  box-shadow: var(--card-shadow);
}
.lock-head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
}
.seg { align-self: flex-start; }

.lock-adv { font-size: 12px; }
.lock-adv summary {
  color: var(--text-secondary);
  font-size: 12px;
  padding: 2px 0;
}
.lock-adv summary:hover { color: var(--text-primary); }
.adv-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(110px, 1fr));
  gap: 8px;
  margin-top: 8px;
}
.adv-field { display: flex; flex-direction: column; gap: 4px; }
.adv-field .ui-select { width: 100%; }
.adv-k { font-size: 11px; color: var(--text-secondary); }
.adv-presets {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
}

.lock-submit { align-self: stretch; }

/* ── Left navigation ── */
.list-empty {
  padding: 6px 8px;
  font-size: 11px;
  color: var(--text-secondary);
}
.list-sep {
  flex: 0 0 auto;
  height: 1px;
  margin: 4px 2px;
  background: var(--border-color);
}

/* ── Right data grid ── */
.db-table th.sortable { cursor: pointer; user-select: none; }
.db-table th.sortable:hover { background: var(--hover-bg); }
.db-table th.sorted { color: var(--primary-color); }

.col-head {
  display: inline-flex;
  align-items: flex-end;
  gap: 4px;
}
.sort-icon { color: var(--primary-color); margin-bottom: 1px; }

.col-text { display: inline-flex; flex-direction: column; }
.db-table th.sorted .col-name { color: var(--primary-color); }

.cell-null { color: var(--text-secondary); opacity: 0.65; }
.cell-blob { color: var(--sev-info-fg); }
.empty-cell { padding: 10px 14px; }

.dim { color: var(--text-secondary); font-size: 11px; }
</style>
