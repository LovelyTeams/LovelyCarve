<template>
  <div class="registry-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在读取注册表配置单元…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法读取注册表配置单元')" :description="error" mono-description />

    <template v-else-if="digest">
      <PreviewChromeSlot area="statusStart">
        <span class="ui-badge sm mono" :title="digest.file_name">REGF {{ digest.version }}</span>
        <span v-if="digest.transaction_logs.length" class="ui-badge sm info"><History :size="11" />{{ tr("已回放 {0}", { 0: joinList(digest.transaction_logs, tr) }) }}</span>
        <span v-else-if="digest.dirty" class="ui-badge sm warn">{{ tr("未正常关闭") }}</span>
        <span v-if="!digest.checksum_ok" class="ui-badge sm warn">{{ tr("基本块校验和不符") }}</span>
        <span v-if="digest.warnings.length" class="ui-badge sm warn" :title="digest.warnings.join('\n')">
          <AlertTriangle :size="11" />{{ tr("{0} 条警告", { 0: digest.warnings.length.toLocaleString() }) }}
        </span>
      </PreviewChromeSlot>
      <PreviewChromeSlot area="statusEnd">
        <span v-if="search" class="ui-footbar-stat"><strong>{{ search.hits.length.toLocaleString() }}</strong> {{ tr("个命中") }}</span>
        <span v-if="digest.last_written" class="ui-footbar-stat mono" :title="evtxLocalTime(digest.last_written)">{{ evtxTimeText(digest.last_written) }}</span>
      </PreviewChromeSlot>

      <div class="ui-toolbar registry-toolbar">
        <label class="ui-search registry-search">
          <Search :size="13" aria-hidden="true" />
          <input v-model="query" type="search" :placeholder="tr('搜索键、值与数据')" :aria-label="tr('搜索键、值与数据')" spellcheck="false"
            @keydown.enter.prevent="runSearch" @keydown.esc="clearSearch" />
        </label>
        <button type="button" class="ui-btn sm" :disabled="!query.trim() || searching" @click="runSearch">
          <Loader2 v-if="searching" :size="13" class="spin" /><Search v-else :size="13" />{{ tr("搜索") }}
        </button>
        <button v-if="search" type="button" class="ui-btn sm ghost" @click="clearSearch"><X :size="13" />{{ tr("返回键树") }}</button>
        <span v-if="search?.truncated" class="ui-badge sm warn">{{ tr("仅列出前 {0} 个命中", { 0: search.hits.length.toLocaleString() }) }}</span>
        <span v-if="searchError" class="ui-field-error" role="alert"><CircleAlert :size="12" /><span>{{ searchError }}</span></span>
      </div>

      <div class="registry-split">
        <aside ref="treeEl" class="registry-tree" :role="search ? undefined : 'tree'" :aria-label="search ? tr('搜索结果') : tr('键')">
          <template v-if="search">
            <button v-for="(hit, index) in search.hits" :key="index" type="button" class="hit-row"
              :class="{ active: activeHit === index }" @click="openHit(index)">
              <component :is="hit.matched === 'key' ? Folder : FileText" :size="13" class="row-icon" />
              <span class="hit-main">
                <span class="hit-path mono" :class="{ deleted: hit.deleted }">{{ hit.path || digest.root_name }}</span>
                <span class="hit-text mono">{{ hit.value_name !== null ? `${registryValueName(hit.value_name, tr)}: ${hit.text}` : hit.text }}</span>
              </span>
            </button>
            <p v-if="!search.hits.length" class="tree-empty">{{ tr("没有命中") }}</p>
          </template>
          <template v-else>
            <div v-if="paddingTop > 0" :style="{ height: `${paddingTop}px` }" aria-hidden="true"></div>
            <div v-for="{ item } in visibleItems" :key="item.id" class="tree-row" role="treeitem" tabindex="0" :data-row-id="item.id"
              :aria-level="item.depth + 1" :aria-expanded="item.expandable ? item.expanded : undefined" :aria-selected="selectedRow === item.id"
              :class="{ active: selectedRow === item.id }" :style="{ paddingLeft: `${6 + item.depth * 14}px` }"
              :title="item.location ? tr('原位置：{0}', { 0: item.location }) : item.name"
              @click="selectRow(item)" @dblclick="toggle(item)" @keydown="onTreeKeydown($event, item)">
              <button v-if="item.expandable" type="button" class="tree-toggle" tabindex="-1" :aria-label="item.expanded ? tr('折叠') : tr('展开')" @click.stop="toggle(item)">
                <Loader2 v-if="expanding === item.id" :size="12" class="spin" />
                <ChevronRight v-else :size="12" class="tree-chevron" :class="{ open: item.expanded }" />
              </button>
              <span v-else class="tree-toggle" aria-hidden="true"></span>
              <component :is="rowIcon(item)" :size="13" class="row-icon" />
              <span class="tree-name" :class="{ deleted: item.deleted && item.address?.kind !== 'deletedValues' }">{{ item.name }}</span>
            </div>
            <div v-if="paddingBottom > 0" :style="{ height: `${paddingBottom}px` }" aria-hidden="true"></div>
          </template>
        </aside>

        <section class="registry-key">
          <PreviewState v-if="viewLoading" tone="loading" :title="tr('加载中…')" />
          <PreviewState v-else-if="viewError" tone="error" :icon="CircleAlert" :title="tr('读取键失败')" :description="viewError" mono-description />
          <PreviewState v-else-if="!view" :icon="FolderTree" :title="tr('选择一个键')" />
          <template v-else>
            <header class="key-head">
              <span class="key-path mono" :class="{ deleted: view.deleted }" :title="keyPath">{{ keyPath }}</span>
              <span v-if="view.deleted" class="ui-badge sm danger">{{ tr("已删除") }}</span>
              <span v-if="view.subkeys_truncated" class="ui-badge sm warn">{{ tr("子键过多，仅列出前 {0} 个", { 0: view.subkeys.length.toLocaleString() }) }}</span>
              <span v-if="view.last_written" class="key-time mono" :title="evtxLocalTime(view.last_written)">{{ evtxTimeText(view.last_written) }}</span>
            </header>
            <div class="values-split" :class="{ 'with-detail': selectedValue !== null }">
              <div class="values-scroll">
                <table class="data-table values-table">
                  <colgroup><col class="col-name" /><col class="col-type" /><col /></colgroup>
                  <thead><tr><th>{{ tr("名称") }}</th><th>{{ tr("类型") }}</th><th>{{ tr("数据") }}</th></tr></thead>
                  <tbody>
                    <tr v-for="row in view.values" :key="row.index" tabindex="0" :aria-selected="selectedValue === row.index"
                      @click="selectedValue = row.index" @keydown.enter="selectedValue = row.index">
                      <td class="mono cell" :title="registryValueName(row.name, tr)">
                        <span :class="{ deleted: row.deleted }">{{ registryValueName(row.name, tr) }}</span>
                        <span v-if="row.deleted" class="ui-badge sm danger row-badge">{{ tr("已删除") }}</span>
                      </td>
                      <td class="mono cell">{{ row.type_name }}</td>
                      <td class="mono cell data-cell" :title="row.data">{{ row.data }}</td>
                    </tr>
                    <tr v-if="!view.values.length"><td colspan="3" class="empty-cell">{{ tr("没有值") }}</td></tr>
                  </tbody>
                </table>
              </div>
              <RegistryValueDetail v-if="selectedValue !== null" :key="`${addressKey(view.address)}:${selectedValue}`" class="value-pane"
                :image-id="imageId" :node-id="nodeId" :parent-id="parentId ?? null" :address="view.address" :index="selectedValue" />
            </div>
          </template>
        </section>
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';
import { joinList } from '../../../../i18n/translate';

// Native registry hive view. Expand keys on demand in the left tree and list deleted keys and
// values recovered from free cells separately at the root. Show the selected key's values and
// details on the right. Search key names, value names, and data, including deleted items. Hits
// replace the tree during search.
import { computed, nextTick, ref, watch, type Component } from 'vue';
import {
  AlertTriangle, ChevronRight, CircleAlert, FileText, Folder, FolderOpen, FolderTree, FolderX, History, ListX,
  Loader2, Search, X,
} from 'lucide-vue-next';
import { useVirtualList } from '../../../../composables/useVirtualList';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import {
  fsRegistryKey, fsRegistryPreview, fsRegistrySearch,
  type RegistryDigest, type RegistryKeyAddress, type RegistryKeyView, type RegistrySearchResult, type RegistrySubkey,
} from '../../../../lib/ipc/registry';
import { evtxLocalTime, evtxTimeText } from '../../model/evtx';
import { ROOT_ROW, addressKey, registryTreeRows, registryValueName, type RegistryTreeRow } from '../../model/registryTree';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';
import RegistryValueDetail from './RegistryValueDetail.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  /** Directory containing the hive, used to locate sibling .LOG1 and .LOG2 files. */
  parentId?: NodeId | null;
}>();

const ROW_HEIGHT = 28;

const digest = ref<RegistryDigest | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);

const children = ref(new Map<string, RegistrySubkey[]>());
const expanded = ref(new Set<string>([ROOT_ROW]));
const expanding = ref<string | null>(null);
const selectedRow = ref<string | null>(ROOT_ROW);
const view = ref<RegistryKeyView | null>(null);
const viewLoading = ref(false);
const viewError = ref<string | null>(null);
const selectedValue = ref<number | null>(null);

const query = ref('');
const search = ref<RegistrySearchResult | null>(null);
const searching = ref(false);
const searchError = ref<string | null>(null);
const activeHit = ref<number | null>(null);

let digestSequence = 0;
let viewSequence = 0;
let searchSequence = 0;

const hive = () => ({ imageId: props.imageId, nodeId: props.nodeId, parentId: props.parentId ?? null });

const rows = computed<RegistryTreeRow[]>(() => {
  const loaded = digest.value;
  if (!loaded) return [];
  return registryTreeRows({
    rootName: loaded.root_name,
    rootChildren: loaded.root.subkeys,
    deletedKeys: loaded.deleted_keys,
    deletedValues: loaded.deleted_values,
    children: children.value,
    expanded: expanded.value,
  }, tr);
});

const treeEl = ref<HTMLElement | null>(null);
const { visibleItems, paddingTop, paddingBottom, scrollToIndex } = useVirtualList({
  items: rows, itemHeight: ROW_HEIGHT, containerRef: treeEl, overscan: 12,
});

const keyPath = computed(() => {
  const current = view.value;
  if (!current) return '';
  if (current.address.kind === 'deletedValues') return tr('已删除的值');
  const root = digest.value?.root_name ?? '';
  return current.path ? `${root}\\${current.path}` : root;
});

function rowIcon(row: RegistryTreeRow): Component {
  if (row.address?.kind === 'deletedValues') return ListX;
  if (row.deleted) return FolderX;
  return row.expanded ? FolderOpen : Folder;
}

function remember(address: RegistryKeyAddress, subkeys: RegistrySubkey[]) {
  if (address.kind !== 'key') return;
  const next = new Map(children.value);
  next.set(addressKey(address), subkeys);
  children.value = next;
}

async function loadView(address: RegistryKeyAddress, value: number | null = null) {
  const current = ++viewSequence;
  viewLoading.value = true;
  viewError.value = null;
  selectedValue.value = null;
  try {
    const loaded = await fsRegistryKey({ ...hive(), address });
    if (current !== viewSequence) return;
    view.value = loaded;
    remember(address, loaded.subkeys);
    selectedValue.value = value;
  } catch (err) {
    if (current === viewSequence) {
      view.value = null;
      viewError.value = String(err);
    }
  } finally {
    if (current === viewSequence) viewLoading.value = false;
  }
}

function selectRow(row: RegistryTreeRow) {
  if (!row.address) {
    toggle(row);
    return;
  }
  selectedRow.value = row.id;
  if (row.id === ROOT_ROW && digest.value) {
    viewSequence++;
    viewLoading.value = false;
    viewError.value = null;
    view.value = digest.value.root;
    selectedValue.value = null;
    return;
  }
  void loadView(row.address);
}

async function toggle(row: RegistryTreeRow) {
  if (!row.expandable) return;
  const next = new Set(expanded.value);
  if (next.has(row.id)) {
    next.delete(row.id);
    expanded.value = next;
    return;
  }
  next.add(row.id);
  expanded.value = next;
  if (!row.address || row.address.kind !== 'key' || children.value.has(row.id)) return;
  expanding.value = row.id;
  try {
    const loaded = await fsRegistryKey({ ...hive(), address: row.address });
    remember(row.address, loaded.subkeys);
  } catch (err) {
    viewError.value = String(err);
  } finally {
    if (expanding.value === row.id) expanding.value = null;
  }
}

function rowElement(id: string): HTMLElement | null {
  return treeEl.value?.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(id)}"]`) ?? null;
}

/** Moves focus to a row, scrolling it into the rendered window first. */
function focusRow(id: string) {
  void nextTick(() => {
    const element = rowElement(id);
    if (element) {
      element.focus();
      return;
    }
    scrollToIndex(rows.value.findIndex(row => row.id === id), 'center');
    void nextTick(() => rowElement(id)?.focus());
  });
}

function onTreeKeydown(event: KeyboardEvent, row: RegistryTreeRow) {
  const index = rows.value.findIndex(candidate => candidate.id === row.id);
  if (event.key === 'ArrowRight' && row.expandable && !row.expanded) {
    event.preventDefault();
    void toggle(row);
  } else if (event.key === 'ArrowLeft' && row.expanded) {
    event.preventDefault();
    void toggle(row);
  } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    const next = rows.value[index + (event.key === 'ArrowDown' ? 1 : -1)];
    if (next) {
      selectRow(next);
      focusRow(next.id);
    }
  } else if (event.key === 'Enter') {
    selectRow(row);
  }
}

async function runSearch() {
  const text = query.value.trim();
  if (!text) return;
  const current = ++searchSequence;
  searching.value = true;
  searchError.value = null;
  try {
    const result = await fsRegistrySearch({ ...hive(), query: text });
    if (current !== searchSequence || result.incomplete) return;
    search.value = result;
    activeHit.value = null;
  } catch (err) {
    if (current === searchSequence) searchError.value = String(err);
  } finally {
    if (current === searchSequence) searching.value = false;
  }
}

function clearSearch() {
  searchSequence++;
  searching.value = false;
  search.value = null;
  searchError.value = null;
  activeHit.value = null;
}

function openHit(index: number) {
  const hit = search.value?.hits[index];
  if (!hit) return;
  activeHit.value = index;
  selectedRow.value = addressKey(hit.address);
  void loadView(hit.address, hit.value_index);
}

async function loadDigest() {
  const sequence = ++digestSequence;
  viewSequence++;
  clearSearch();
  query.value = '';
  loading.value = true;
  error.value = null;
  digest.value = null;
  view.value = null;
  children.value = new Map();
  expanded.value = new Set([ROOT_ROW]);
  selectedRow.value = ROOT_ROW;
  selectedValue.value = null;
  try {
    const loaded = await fsRegistryPreview(hive());
    if (sequence !== digestSequence) return;
    digest.value = loaded;
    children.value = new Map([[ROOT_ROW, loaded.root.subkeys]]);
    view.value = loaded.root;
  } catch (err) {
    if (sequence === digestSequence) error.value = String(err);
  } finally {
    if (sequence === digestSequence) loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId, props.parentId], loadDigest, { immediate: true });
</script>

<style scoped src="../../../../styles/data-table.css"></style>
<style scoped>
.registry-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.registry-toolbar {
  min-height: 44px;
}

.registry-search {
  width: min(320px, 50cqw);
  height: 28px;
}

.registry-split {
  display: grid;
  flex: 1;
  grid-template-columns: minmax(200px, 32%) minmax(0, 1fr);
  min-height: 0;
}

@container file-preview (max-width: 639px) {
  .registry-split {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: minmax(140px, 38%) minmax(0, 1fr);
  }

  .registry-tree {
    border-right: none;
    border-bottom: 1px solid var(--border-color);
  }
}

.registry-tree {
  min-height: 0;
  overflow: auto;
  padding: 4px;
  border-right: 1px solid var(--border-color);
  background: var(--surface-primary);
}

.tree-row,
.hit-row {
  display: flex;
  align-items: center;
  gap: 4px;
  width: 100%;
  box-sizing: border-box;
  border: 0;
  border-radius: var(--radius-md);
  background: none;
  color: var(--text-primary);
  font-size: 12px;
  text-align: left;
  cursor: pointer;
  transition: background var(--transition-fast), color var(--transition-fast);
}

.tree-row {
  height: 28px;
  padding-right: 6px;
}

.hit-row {
  align-items: flex-start;
  gap: 8px;
  padding: 6px 8px;
}

.tree-row:hover,
.hit-row:hover {
  background: var(--hover-bg);
}

.tree-row.active,
.hit-row.active {
  background: var(--sidebar-active-bg);
  color: var(--primary-color);
}

.tree-row:focus-visible,
.hit-row:focus-visible {
  outline: 2px solid var(--primary-color);
  outline-offset: -2px;
}

.tree-toggle {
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

.tree-chevron {
  transition: rotate var(--transition-fast);
}

.tree-chevron.open {
  rotate: 90deg;
}

.row-icon {
  flex: 0 0 auto;
  color: var(--text-secondary);
}

.tree-row.active .row-icon,
.hit-row.active .row-icon {
  color: var(--primary-color);
}

.tree-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.deleted {
  color: var(--sev-critical-fg);
  text-decoration: line-through;
}

.hit-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.hit-path,
.hit-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hit-text {
  color: var(--text-secondary);
  font-size: 11px;
}

.tree-empty {
  margin: 0;
  padding: 10px;
  color: var(--text-secondary);
  font-size: 12px;
}

.registry-key {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}

.key-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
  min-height: 36px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--border-color);
}

.key-path {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  color: var(--text-primary);
  font-size: 12px;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.key-time {
  flex-shrink: 0;
  color: var(--text-secondary);
  font-size: 11px;
}

.values-split {
  display: grid;
  flex: 1;
  grid-template-rows: minmax(0, 1fr);
  min-height: 0;
}

.values-split.with-detail {
  grid-template-rows: minmax(120px, 52%) minmax(0, 1fr);
}

.values-scroll {
  min-height: 0;
  overflow: auto;
}

.value-pane {
  min-height: 0;
  border-top: 1px solid var(--border-color);
}

.values-table {
  table-layout: fixed;
}

.col-name {
  width: 30%;
}

.col-type {
  width: 150px;
}

.cell {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.data-cell {
  color: var(--text-secondary);
}

.row-badge {
  margin-left: 6px;
}

.empty-cell {
  padding: 12px 14px;
  color: var(--text-secondary);
}
</style>
