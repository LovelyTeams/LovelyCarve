<template>
  <div class="evtx-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在索引事件日志…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法读取事件日志')" :description="error" mono-description />

    <template v-else-if="digest">
      <PreviewChromeSlot area="statusStart">
        <span class="ui-badge sm mono">EVTX {{ digest.version }}</span>
        <span v-if="digest.dirty" class="ui-badge sm warn">{{ tr("未正常关闭") }}</span>
        <span v-if="!digest.header_checksum_ok" class="ui-badge sm warn">{{ tr("文件头校验和不符") }}</span>
        <span v-if="digest.recovered" class="ui-badge sm info">{{ tr("已恢复 {0} 条", { 0: digest.recovered.toLocaleString() }) }}</span>
        <span v-if="digest.failed" class="ui-badge sm danger">{{ tr("{0} 条无法解析", { 0: digest.failed.toLocaleString() }) }}</span>
        <span v-if="digest.warning_count" class="ui-badge sm warn" :title="digest.warnings.join('\n')">
          <AlertTriangle :size="11" />{{ tr("{0} 条警告", { 0: digest.warning_count.toLocaleString() }) }}
        </span>
      </PreviewChromeSlot>
      <PreviewChromeSlot area="statusEnd">
        <span class="ui-footbar-stat">
          <Loader2 v-if="rowsLoading" :size="12" class="spin" />
          <strong>{{ total.toLocaleString() }}</strong> / {{ digest.records.toLocaleString() }} {{ tr("条事件") }}
        </span>
      </PreviewChromeSlot>

      <div class="ui-toolbar evtx-filters">
        <label class="ui-search filter-text">
          <Search :size="13" aria-hidden="true" />
          <input v-model="text" type="search" :placeholder="tr('关键字')" :aria-label="tr('关键字')" spellcheck="false" />
        </label>
        <input
          v-model="eventIds"
          class="ui-input sm mono filter-ids"
          :placeholder="tr('事件 ID')"
          :aria-label="tr('事件 ID')"
          :aria-invalid="eventIdsInvalid ? 'true' : undefined"
          :aria-describedby="eventIdsInvalid ? eventIdsErrorId : undefined"
          spellcheck="false"
        />
        <UiSelect v-model="provider" class="sm filter-provider" :options="providerOptions" :aria-label="tr('来源')" />
        <div class="level-chips" role="group" :aria-label="tr('级别')">
          <button
            v-for="level in digest.levels"
            :key="level.level"
            type="button"
            class="ui-btn sm level-chip"
            :aria-pressed="levels.includes(level.level)"
            @click="toggleLevel(level.level)"
          >
            <span v-if="evtxLevelTone(level.level)" class="ui-dot" :style="{ background: evtxLevelTone(level.level) ?? undefined }" />
            {{ evtxLevelLabel(level.level, tr) }}
            <span class="ui-count">{{ level.count.toLocaleString() }}</span>
          </button>
        </div>
        <div class="ui-toolbar-actions">
          <button v-if="hasFilters" type="button" class="ui-btn sm ghost" @click="resetFilters">{{ tr("重置筛选") }}</button>
        </div>
        <p v-if="eventIdsInvalid" :id="eventIdsErrorId" class="ui-field-error filter-error" role="alert">
          <CircleAlert :size="12" /><span>{{ tr("事件 ID 写法：4624, 4688-4690, -4634") }}</span>
        </p>
      </div>

      <div class="evtx-split">
        <div ref="tableWrap" class="evtx-table-wrap">
          <table class="data-table evtx-table">
            <colgroup><col class="col-time" /><col class="col-level" /><col class="col-id" /><col class="col-provider" /><col /></colgroup>
            <thead>
              <tr>
                <th :aria-sort="order === 'newest' ? 'descending' : 'ascending'">
                  <button type="button" class="sort-button" @click="toggleOrder">
                    {{ tr("时间") }}<component :is="order === 'newest' ? ArrowDown : ArrowUp" :size="12" />
                  </button>
                </th>
                <th>{{ tr("级别") }}</th>
                <th>{{ tr("事件 ID") }}</th>
                <th>{{ tr("来源") }}</th>
                <th>{{ tr("摘要") }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-if="paddingTop > 0" class="virtual-spacer" aria-hidden="true"><td colspan="5" :style="{ height: `${paddingTop}px` }"></td></tr>
              <tr
                v-for="{ item, index } in visibleItems"
                :key="item.index"
                :data-row="index"
                tabindex="0"
                :aria-selected="selected?.index === item.index"
                :class="{ recovered: item.recovered }"
                @click="select(item)"
                @keydown="onRowKeydown($event, index)"
              >
                <td class="mono" :title="evtxLocalTime(item.time)">{{ evtxTimeText(item.time) }}</td>
                <td>
                  <span v-if="evtxLevelTone(item.level_class)" class="ui-badge sm tone" :style="{ '--badge-tone': evtxLevelTone(item.level_class) ?? undefined }">
                    {{ evtxLevelLabel(item.level_class, tr) }}
                  </span>
                  <span v-else class="level-text">{{ evtxLevelLabel(item.level_class, tr) }}</span>
                </td>
                <td class="mono">{{ item.event_id ?? '—' }}</td>
                <td class="cell-text" :title="item.provider ?? ''">{{ item.provider ?? '—' }}</td>
                <td class="cell-text summary-cell" :title="item.summary">
                  <span v-if="item.recovered" class="ui-badge sm info row-badge">{{ tr("已恢复") }}</span>
                  <span v-if="item.unreadable" class="ui-badge sm danger row-badge">{{ tr("无法解析") }}</span>
                  {{ item.summary }}
                </td>
              </tr>
              <tr v-if="paddingBottom > 0" class="virtual-spacer" aria-hidden="true"><td colspan="5" :style="{ height: `${paddingBottom}px` }"></td></tr>
            </tbody>
          </table>
          <PreviewState v-if="!rows.length && !rowsLoading" class="table-empty" :icon="rowsError ? CircleAlert : ScrollText"
            :tone="rowsError ? 'error' : 'neutral'" :title="rowsError ? tr('读取事件失败') : tr('没有符合条件的事件')" :description="rowsError ?? ''" mono-description>
            <button v-if="hasFilters && !rowsError" type="button" class="ui-btn sm" @click="resetFilters">{{ tr("重置筛选") }}</button>
          </PreviewState>
        </div>
        <EvtxEventDetail v-if="selected" :key="selected.index" class="evtx-detail-pane" :image-id="imageId" :node-id="nodeId"
          :index="selected.index" :level-class="selected.level_class" />
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native Windows event-log preview. The backend indexes all records once. Filter by keyword, ID,
// provider, and level, sort by time, and load pages during scrolling. Selecting a row shows its
// fields and XML below the list or to its right on wider layouts.
import { computed, nextTick, onScopeDispose, ref, useId, watch } from 'vue';
import { AlertTriangle, ArrowDown, ArrowUp, CircleAlert, Loader2, ScrollText, Search } from 'lucide-vue-next';
import UiSelect, { type UiSelectOption } from '../../../../components/ui/UiSelect.vue';
import { useVirtualList } from '../../../../composables/useVirtualList';
import { fsEvtxPreview, fsEvtxRecords, type EvtxDigest, type EvtxLevelClass, type EvtxOrder, type EvtxRow } from '../../../../lib/ipc/evtx';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import { evtxLevelLabel, evtxLevelTone, evtxLocalTime, evtxTimeText, validEventIds } from '../../model/evtx';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';
import EvtxEventDetail from './EvtxEventDetail.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
}>();

const PAGE_SIZE = 200;
const ROW_HEIGHT = 36;
const TYPING_DELAY_MS = 300;

const digest = ref<EvtxDigest | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);

const text = ref('');
const eventIds = ref('');
const provider = ref('');
const levels = ref<EvtxLevelClass[]>([]);
const order = ref<EvtxOrder>('newest');
const eventIdsErrorId = `evtx-ids-${useId()}`;
const eventIdsInvalid = computed(() => !validEventIds(eventIds.value));
const hasFilters = computed(() => text.value.trim() !== '' || eventIds.value.trim() !== '' || provider.value !== '' || levels.value.length > 0);

const providerOptions = computed<UiSelectOption<string>[]>(() => [
  { value: '', label: tr('全部来源') },
  ...(digest.value?.providers ?? []).map(entry => ({ value: entry.name, label: entry.name })),
]);

const rows = ref<EvtxRow[]>([]);
const total = ref(0);
const rowsLoading = ref(false);
const rowsError = ref<string | null>(null);
const selected = ref<EvtxRow | null>(null);
let generation = 0;
let digestSequence = 0;
let typingTimer: ReturnType<typeof setTimeout> | null = null;

const tableWrap = ref<HTMLElement | null>(null);
const { visibleItems, paddingTop, paddingBottom, range } = useVirtualList({
  items: rows, itemHeight: ROW_HEIGHT, containerRef: tableWrap, overscan: 10, virtualCount: total,
});

function currentQuery() {
  return {
    levels: levels.value,
    eventIds: eventIdsInvalid.value ? null : eventIds.value,
    provider: provider.value || null,
    text: text.value,
    order: order.value,
  };
}

async function fetchPage(offset: number, current: number) {
  rowsLoading.value = true;
  try {
    const page = await fsEvtxRecords({
      imageId: props.imageId, nodeId: props.nodeId, query: currentQuery(), offset, limit: PAGE_SIZE,
    });
    if (current !== generation || offset !== rows.value.length) return;
    rows.value = rows.value.concat(page.rows);
    total.value = page.total;
    rowsError.value = null;
  } catch (err) {
    if (current === generation) rowsError.value = String(err);
  } finally {
    if (current === generation) rowsLoading.value = false;
  }
}

function reload() {
  const current = ++generation;
  rows.value = [];
  total.value = 0;
  selected.value = null;
  // Until the log is indexed there is nothing to page; loadDigest reloads then.
  if (!digest.value) return;
  tableWrap.value?.scrollTo({ top: 0 });
  void fetchPage(0, current);
}

// Load the next page once the visible range nears the loaded rows.
watch(range, ({ end }) => {
  if (rowsLoading.value || rowsError.value || rows.value.length >= total.value) return;
  if (end + PAGE_SIZE / 2 >= rows.value.length) void fetchPage(rows.value.length, generation);
});

function reloadSoon() {
  if (typingTimer) clearTimeout(typingTimer);
  typingTimer = setTimeout(() => {
    typingTimer = null;
    reload();
  }, TYPING_DELAY_MS);
}

watch(text, reloadSoon);
watch(eventIds, () => { if (!eventIdsInvalid.value) reloadSoon(); });
watch([provider, levels, order], reload);
onScopeDispose(() => { if (typingTimer) clearTimeout(typingTimer); });

function toggleLevel(level: EvtxLevelClass) {
  levels.value = levels.value.includes(level) ? levels.value.filter(entry => entry !== level) : [...levels.value, level];
}

function toggleOrder() {
  order.value = order.value === 'newest' ? 'oldest' : 'newest';
}

function resetFilters() {
  text.value = '';
  eventIds.value = '';
  provider.value = '';
  levels.value = [];
}

function select(row: EvtxRow) {
  selected.value = row;
}

function onRowKeydown(event: KeyboardEvent, index: number) {
  if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
  event.preventDefault();
  const next = rows.value[index + (event.key === 'ArrowDown' ? 1 : -1)];
  if (!next) return;
  select(next);
  const target = index + (event.key === 'ArrowDown' ? 1 : -1);
  void nextTick(() => tableWrap.value?.querySelector<HTMLElement>(`tr[data-row="${target}"]`)?.focus());
}

async function loadDigest() {
  const sequence = ++digestSequence;
  loading.value = true;
  error.value = null;
  digest.value = null;
  rows.value = [];
  total.value = 0;
  selected.value = null;
  text.value = '';
  eventIds.value = '';
  provider.value = '';
  levels.value = [];
  order.value = 'newest';
  try {
    const loaded = await fsEvtxPreview({ imageId: props.imageId, nodeId: props.nodeId });
    if (sequence !== digestSequence) return;
    digest.value = loaded;
    reload();
  } catch (err) {
    if (sequence === digestSequence) error.value = String(err);
  } finally {
    if (sequence === digestSequence) loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId], loadDigest, { immediate: true });
</script>

<style scoped src="../../../../styles/data-table.css"></style>
<style scoped>
.evtx-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.evtx-filters {
  min-height: 44px;
}

.filter-text {
  width: min(220px, 34cqw);
  height: 28px;
}

.filter-ids {
  width: 150px;
  height: 28px;
}

.filter-provider {
  max-width: 240px;
  height: 28px;
}

.level-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.level-chip {
  gap: 6px;
}

.level-chip[aria-pressed='true'] {
  background: var(--primary-soft);
  color: var(--primary-color);
}

.filter-error {
  flex-basis: 100%;
  margin: 0;
}

.evtx-split {
  display: grid;
  flex: 1;
  grid-template-rows: minmax(160px, 1fr);
  min-height: 0;
}

.evtx-split:has(.evtx-detail-pane) {
  grid-template-rows: minmax(160px, 56%) minmax(0, 1fr);
}

.evtx-table-wrap {
  position: relative;
  min-height: 0;
  overflow: auto;
}

.evtx-detail-pane {
  min-height: 0;
  border-top: 1px solid var(--border-color);
}

@container file-preview (min-width: 1100px) {
  .evtx-split:has(.evtx-detail-pane) {
    grid-template-columns: minmax(0, 1fr) minmax(360px, 40%);
    grid-template-rows: minmax(0, 1fr);
  }

  .evtx-detail-pane {
    border-top: none;
    border-left: 1px solid var(--border-color);
  }
}

.evtx-table {
  table-layout: fixed;
}

.col-time {
  width: 184px;
}

.col-level {
  width: 92px;
}

.col-id {
  width: 76px;
}

.col-provider {
  width: 26%;
}

.sort-button {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0;
  border: 0;
  background: none;
  color: inherit;
  font: inherit;
  cursor: pointer;
}

.cell-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.summary-cell {
  color: var(--text-secondary);
}

.level-text {
  color: var(--text-secondary);
}

.row-badge {
  margin-right: 6px;
}

.table-empty {
  position: absolute;
  inset: 34px 0 0;
}
</style>
