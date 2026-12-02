<template>
  <div class="plist-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在解析属性列表…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法解析属性列表')" :description="error" mono-description />

    <template v-else-if="report">
      <PreviewChromeSlot area="statusStart">
        <span class="ui-badge sm mono">{{ encodingLabel }}</span>
        <span v-if="report.archive" class="ui-badge sm info">NSKeyedArchiver</span>
        <span v-if="report.truncated" class="ui-badge sm warn">{{ tr("节点过多，仅显示前 {0} 个", { 0: report.nodes.toLocaleString() }) }}</span>
      </PreviewChromeSlot>
      <PreviewChromeSlot area="statusEnd">
        <span class="ui-footbar-stat"><strong>{{ rows.length.toLocaleString() }}</strong> / {{ report.nodes.toLocaleString() }} {{ tr("个节点") }}</span>
      </PreviewChromeSlot>

      <div class="ui-toolbar plist-toolbar">
        <label class="ui-search plist-filter">
          <Search :size="13" aria-hidden="true" />
          <input v-model="filter" type="search" :placeholder="tr('筛选键 / 值')" :aria-label="tr('筛选键 / 值')" spellcheck="false" />
        </label>
        <div v-if="report.archive" class="ui-seg" role="tablist" :aria-label="tr('视图')">
          <button type="button" role="tab" class="ui-seg-item" :aria-selected="view === 'raw'" @click="view = 'raw'">{{ tr("原始") }}</button>
          <button type="button" role="tab" class="ui-seg-item" :aria-selected="view === 'archive'" @click="view = 'archive'">{{ tr("解档") }}</button>
        </div>
        <div class="ui-toolbar-actions">
          <button type="button" class="ui-btn sm ghost" :disabled="filtering" @click="expandAll"><ChevronsUpDown :size="13" />{{ tr("全部展开") }}</button>
          <button type="button" class="ui-btn sm ghost" :disabled="filtering" @click="collapseAll"><ChevronsDownUp :size="13" />{{ tr("全部折叠") }}</button>
        </div>
      </div>

      <div ref="tableWrap" class="plist-table-wrap">
        <table class="data-table plist-table">
          <colgroup><col class="col-key" /><col class="col-kind" /><col /></colgroup>
          <thead><tr><th>{{ tr("键") }}</th><th>{{ tr("类型") }}</th><th>{{ tr("值") }}</th></tr></thead>
          <tbody>
            <tr v-if="paddingTop > 0" class="virtual-spacer" aria-hidden="true"><td colspan="3" :style="{ height: `${paddingTop}px` }"></td></tr>
            <tr v-for="{ item } in visibleItems" :key="item.id" tabindex="0" :aria-selected="selected === item.id"
              :aria-expanded="item.expandable ? item.expanded : undefined"
              @click="selected = item.id" @dblclick="toggle(item)" @keydown="onRowKeydown($event, item)">
              <td :style="{ paddingLeft: `${8 + item.depth * 16}px` }">
                <span class="key-cell">
                  <button v-if="item.expandable" type="button" class="row-toggle" tabindex="-1" :disabled="filtering"
                    :aria-label="item.expanded ? tr('折叠') : tr('展开')" @click.stop="toggle(item)">
                    <ChevronRight :size="12" class="row-chevron" :class="{ open: item.expanded }" />
                  </button>
                  <span v-else class="row-toggle" aria-hidden="true"></span>
                  <span class="key-text mono" :class="{ match: item.match }" :title="item.node.key">{{ item.id === '' ? rootLabel : item.node.key }}</span>
                </span>
              </td>
              <td class="kind-cell">{{ plistKindLabel(item.node.kind, tr) }}</td>
              <td class="value-cell mono" :class="{ match: item.match }" :title="item.node.value">{{ plistValueText(item.node, tr) }}</td>
            </tr>
            <tr v-if="paddingBottom > 0" class="virtual-spacer" aria-hidden="true"><td colspan="3" :style="{ height: `${paddingBottom}px` }"></td></tr>
            <tr v-if="!rows.length"><td colspan="3" class="empty-cell">{{ tr("无匹配项") }}</td></tr>
          </tbody>
        </table>
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native binary or XML plist preview with a key, type, and value tree. Filtering retains matches
// and their ancestors. NSKeyedArchiver files also support a decoded object graph starting at $top
// with object class names.
import { computed, onScopeDispose, ref, watch } from 'vue';
import { ChevronRight, ChevronsDownUp, ChevronsUpDown, CircleAlert, Search } from 'lucide-vue-next';
import { useVirtualList } from '../../../../composables/useVirtualList';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import { fsPlistPreview, type PlistReport } from '../../../../lib/ipc/plist';
import { PLIST_ROOT_ROW, plistContainerIds, plistKindLabel, plistRows, plistValueText, type PlistRow } from '../../model/plistTree';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
}>();

const ROW_HEIGHT = 36;

const report = ref<PlistReport | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);
const view = ref<'raw' | 'archive'>('raw');
const filter = ref('');
const appliedFilter = ref('');
const expanded = ref(new Set<string>([PLIST_ROOT_ROW]));
const selected = ref<string | null>(null);
let sequence = 0;
let filterTimer: ReturnType<typeof setTimeout> | null = null;

const tree = computed(() => (view.value === 'archive' ? report.value?.archive : report.value?.root) ?? null);
const encodingLabel = computed(() => {
  switch (report.value?.encoding) {
    case 'binary': return 'bplist00';
    case 'ascii': return 'OpenStep plist';
    default: return 'XML plist';
  }
});
const rootLabel = computed(() => (view.value === 'archive' ? '$top' : tr('根')));
const filtering = computed(() => appliedFilter.value.trim() !== '');
const rows = computed<PlistRow[]>(() => (tree.value ? plistRows(tree.value, expanded.value, appliedFilter.value) : []));

const tableWrap = ref<HTMLElement | null>(null);
const { visibleItems, paddingTop, paddingBottom } = useVirtualList({
  items: rows, itemHeight: ROW_HEIGHT, containerRef: tableWrap, overscan: 12,
});

watch(filter, text => {
  if (filterTimer) clearTimeout(filterTimer);
  filterTimer = setTimeout(() => {
    filterTimer = null;
    appliedFilter.value = text;
  }, 150);
});

onScopeDispose(() => { if (filterTimer) clearTimeout(filterTimer); });

watch(view, () => {
  expanded.value = new Set([PLIST_ROOT_ROW]);
  selected.value = null;
});

function toggle(row: PlistRow) {
  if (!row.expandable || filtering.value) return;
  const next = new Set(expanded.value);
  if (next.has(row.id)) next.delete(row.id);
  else next.add(row.id);
  expanded.value = next;
}

function expandAll() {
  if (tree.value) expanded.value = plistContainerIds(tree.value);
}

function collapseAll() {
  expanded.value = new Set([PLIST_ROOT_ROW]);
}

function onRowKeydown(event: KeyboardEvent, row: PlistRow) {
  if ((event.key === 'ArrowRight' && !row.expanded) || (event.key === 'ArrowLeft' && row.expanded) || event.key === 'Enter') {
    event.preventDefault();
    toggle(row);
  }
}

async function load() {
  const current = ++sequence;
  loading.value = true;
  error.value = null;
  report.value = null;
  view.value = 'raw';
  filter.value = '';
  appliedFilter.value = '';
  expanded.value = new Set([PLIST_ROOT_ROW]);
  selected.value = null;
  try {
    const loaded = await fsPlistPreview({ imageId: props.imageId, nodeId: props.nodeId });
    if (current === sequence) report.value = loaded;
  } catch (err) {
    if (current === sequence) error.value = String(err);
  } finally {
    if (current === sequence) loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId], load, { immediate: true });
</script>

<style scoped src="../../../../styles/data-table.css"></style>
<style scoped>
.plist-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.plist-toolbar {
  min-height: 44px;
}

.plist-filter {
  width: min(260px, 40cqw);
  height: 28px;
}

.plist-table-wrap {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

.plist-table {
  table-layout: fixed;
}

.col-key {
  width: 38%;
}

.col-kind {
  width: 96px;
}

.key-cell {
  display: flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
  overflow: hidden;
}

.row-toggle {
  display: inline-flex;
  flex: 0 0 16px;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  padding: 0;
  border: 0;
  background: none;
  color: var(--text-secondary);
  cursor: pointer;
}

.row-chevron {
  transition: rotate var(--transition-fast);
}

.row-chevron.open {
  rotate: 90deg;
}

.key-text,
.value-cell {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.kind-cell {
  color: var(--text-secondary);
}

.value-cell {
  color: var(--text-secondary);
}

.match {
  color: var(--primary-color);
  font-weight: 600;
}

.empty-cell {
  padding: 12px 14px;
  color: var(--text-secondary);
}
</style>
