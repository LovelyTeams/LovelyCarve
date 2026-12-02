<template>
  <section class="result-navigation" :aria-label="tr('分析结果目录')">
    <label class="ui-search directory-search"><Search :size="13" aria-hidden="true" /><input ref="searchInput" v-model="search" :aria-label="tr('搜索结果项')" :placeholder="tr('搜索结果项…')" @keydown.esc.stop.prevent="clearSearch" /><button v-if="search" class="ui-icon-btn sm" type="button" :title="tr('清除目录搜索')" :aria-label="tr('清除目录搜索')" @click="clearSearch"><X :size="12" aria-hidden="true" /></button></label>
    <div ref="scroller" class="directory-scroll">
      <div v-if="treeLoading && !hasResults" class="directory-state" role="status"><Loader2 :size="16" class="spin" aria-hidden="true" />{{ tr("正在读取分析结果…") }}</div>
      <div v-else-if="treeError" class="directory-state" role="alert"><span>{{ tr("分析结果读取失败：{0}", { 0: treeError }) }}</span><button class="ui-btn link sm" @click="reload">{{ tr("重试") }}</button></div>
      <div v-else-if="!hasResults" class="directory-state" role="status">{{ search ? tr("未找到结果项") : tr("暂无分析结果") }}</div>
      <template v-else>
      <BcpResultDirectory v-for="directory in visibleBcp" :key="directory.run.nodeId" :directory="directory"
        :selected-id="selectedNode?.nodeId" :searching="!!search.trim()" :node-label="nodeLabel" @select="openResult" />
      <!--
        Use evidence targets as section headings, whether detected systems, analyzed files, or
        entire evidence. Each category has a plugin icon and rows for record type icons and
        counts, with red deleted counts where available. A grouping field adds children for its
        values. Open run details from a record type.
      -->
      <section v-for="section in sections" :key="section.id" class="result-section">
        <h3 class="section-label" :title="section.target">{{ section.target }}</h3>
        <div v-for="group in section.groups" :key="group.id" class="result-group">
          <div class="run-row">
            <button class="run-toggle" type="button" :aria-expanded="isExpanded(group)" :title="isExpanded(group) ? tr('收起') : tr('展开')"
              :aria-label="isExpanded(group) ? tr('收起 {0}', { 0: runName(group) }) : tr('展开 {0}', { 0: runName(group) })" @click="toggleGroup(group.id)">
              <ChevronRight :size="14" class="chevron" :class="{ open: isExpanded(group) }" aria-hidden="true" />
            </button>
            <button class="run-open" type="button" :aria-expanded="isExpanded(group)" :title="runTitle(group)" @click="toggleGroup(group.id)">
              <PluginIcon class="run-icon" :svg="runIcon(group)" :size="22" />
              <span class="run-text"><span class="run-name">{{ group.label }}</span></span>
              <span v-if="group.legacy" class="ui-badge sm">{{ tr("旧版") }}</span>
              <span v-if="group.stale" class="ui-badge sm warn">{{ tr("依赖已更新") }}</span>
              <span v-if="group.warningCount" class="ui-badge sm warn run-warnings" :title="tr('{0} 条告警', { 0: group.warningCount.toLocaleString() })"><TriangleAlert :size="11" aria-hidden="true" />{{ group.warningCount.toLocaleString() }}</span>
            </button>
          </div>
          <UiTransition>
            <ul v-if="isExpanded(group)" class="result-list">
              <li v-for="node in group.results" :key="node.nodeId">
                <div class="result-row">
                  <button v-if="subItems(node).length" class="item-toggle" type="button" :aria-expanded="isResultOpen(node)"
                    :aria-label="isResultOpen(node) ? tr('收起 {0}', { 0: nodeLabel(node) }) : tr('展开 {0}', { 0: nodeLabel(node) })" @click="toggleResult(node)">
                    <ChevronRight :size="12" class="chevron" :class="{ open: isResultOpen(node) }" aria-hidden="true" />
                  </button>
                  <span v-else class="item-toggle" aria-hidden="true"></span>
                  <button class="result-item" :class="{ selected: isCurrent(node), empty: node.childCount === 0 }" :aria-current="isCurrent(node) ? 'true' : undefined" :title="nodeLabel(node)" @click="openResult(node)">
                    <PluginIcon class="result-icon" :svg="recordIcon(node)" :size="18" :fallback="Table2" />
                    <span class="result-name">{{ nodeLabel(node) }}</span>
                    <span class="result-count" :title="countTitle(node)"><template v-if="node.deletedCount"><span class="count-deleted">{{ node.deletedCount.toLocaleString() }}</span><span class="count-separator" aria-hidden="true">/</span></template>{{ node.childCount.toLocaleString() }}</span>
                  </button>
                </div>
                <UiTransition>
                  <ul v-if="subItems(node).length && isResultOpen(node)" class="sub-list">
                    <li v-for="item in subItems(node)" :key="item.nodeId">
                      <button class="result-item sub-item" :class="{ selected: isCurrent(item), empty: item.childCount === 0 }" :aria-current="isCurrent(item) ? 'true' : undefined" :title="scopeLabel(item)" @click="openResult(item)">
                        <PluginIcon class="result-icon" :svg="recordIcon(node)" :size="16" :fallback="Table2" />
                        <span class="result-name">{{ groupLabel(item) }}</span>
                        <span class="result-count" :title="countTitle(item)"><template v-if="item.deletedCount"><span class="count-deleted">{{ item.deletedCount.toLocaleString() }}</span><span class="count-separator" aria-hidden="true">/</span></template>{{ item.childCount.toLocaleString() }}</span>
                      </button>
                    </li>
                    <li v-if="node.groups?.truncated" class="group-empty">{{ tr("只列出前 {0} 项", { 0: node.groups.values.length.toLocaleString() }) }}</li>
                  </ul>
                </UiTransition>
              </li>
              <li v-if="!group.results.length" class="group-empty">{{ tr("没有记录") }}</li>
            </ul>
          </UiTransition>
        </div>
      </section>
      </template>
    </div>
  </section>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import PluginIcon from '../../../components/display/PluginIcon.vue';
import UiTransition from '../../../components/ui/UiTransition.vue';
import BcpResultDirectory from './BcpResultDirectory.vue';
import { computed, nextTick, ref, watch } from 'vue';
import { ChevronRight, Loader2, Search, Table2, TriangleAlert, X } from 'lucide-vue-next';
import { useAnalysisResults } from '../composables/useAnalysisResults';
import { useAnalysisLabels } from '../composables/useAnalysisLabels';
import { analysisGroupNodes, buildAnalysisGroups, groupOfNode, sectionAnalysisGroups, type AnalysisResultGroup } from '../model/analysisResultView';
import { buildBcpDirectories, searchBcpDirectory } from '../model/bcpDirectory';
import type { AnalysisResultNode } from '../../../lib/ipc/analysisResults';
import type { ImageId } from '../../../lib/ipc/ids';
const props = defineProps<{ imageId: ImageId }>();
const emit = defineEmits<{ select: [] }>();
const { tree, treeLoading, treeError, selectedNode, selectNode, reload, setImageId, ensureFresh } = useAnalysisResults();
const { nodeLabels, nodeLabel, groupLabel, scopeLabel, recordIcon, pluginIcon } = useAnalysisLabels();
function openResult(node: AnalysisResultNode) { selectNode(node); emit('select'); }
const search = ref('');
const searchInput = ref<HTMLInputElement | null>(null);
const scroller = ref<HTMLElement | null>(null);
const collapsedGroups = ref(new Set<string>());
/** Record types whose sub-items are open. */
const openResults = ref(new Set<string>());
const bcp = computed(() => buildBcpDirectories(tree.value, props.imageId, tr));
const visibleBcp = computed(() => bcp.value.flatMap(directory => searchBcpDirectory(directory, search.value, nodeLabel) ?? []));
const groups = computed(() => {
  const groupedRuns = new Set(bcp.value.map(directory => directory.run.runId));
  return buildAnalysisGroups(tree.value, props.imageId, search.value, nodeLabels)
    .map(group => ({ ...group, results: group.results.filter(result => !groupedRuns.has(result.runId)) }))
    .filter(group => group.results.length > 0);
});
const hasResults = computed(() => groups.value.length > 0 || visibleBcp.value.length > 0);
const sections = computed(() => sectionAnalysisGroups(groups.value));
const query = computed(() => search.value.trim().toLocaleLowerCase());
/** A record type's sub-items; while searching, the ones that match unless the record type itself does. */
function subItems(node: AnalysisResultNode): AnalysisResultNode[] {
  const items = analysisGroupNodes(node);
  const text = query.value;
  if (!text || nodeLabel(node).toLocaleLowerCase().includes(text)) return items;
  const matching = items.filter(item => groupLabel(item).toLocaleLowerCase().includes(text));
  return matching.length ? matching : items;
}
const isCurrent = (node: AnalysisResultNode | null) => !!node && selectedNode.value?.nodeId === node.nodeId;
const isExpanded = (group: AnalysisResultGroup) => !!search.value || !collapsedGroups.value.has(group.id);
const isResultOpen = (node: AnalysisResultNode) => !!query.value || openResults.value.has(node.nodeId);
const runName = (group: AnalysisResultGroup) => [group.label, group.target].filter(Boolean).join(' · ');
const runTitle = (group: AnalysisResultGroup) => [group.target, group.label].filter(Boolean).join(' › ');
const runIcon = (group: AnalysisResultGroup) => pluginIcon(group.results[0]?.pluginId ?? '');
function countTitle(node: AnalysisResultNode): string {
  return node.deletedCount === undefined
    ? tr("{0} 条记录", { 0: node.childCount.toLocaleString() })
    : tr("已删除 {0} 条，共 {1} 条", { 0: node.deletedCount.toLocaleString(), 1: node.childCount.toLocaleString() });
}
function clearSearch() { search.value = ''; searchInput.value?.focus(); }
function toggleGroup(id: string) {
  if (collapsedGroups.value.has(id)) collapsedGroups.value.delete(id);
  else collapsedGroups.value.add(id);
}
function toggleResult(node: AnalysisResultNode) {
  if (openResults.value.has(node.nodeId)) openResults.value.delete(node.nodeId);
  else openResults.value.add(node.nodeId);
}
/** Selections made elsewhere (the run overview, the task center) open their
 *  group and scroll it into this column without moving the page. */
function revealSelection() {
  const container = scroller.value;
  const item = container?.querySelector<HTMLElement>('[aria-current="true"]');
  if (!container || !item) return;
  const top = item.offsetTop;
  const bottom = top + item.offsetHeight;
  if (top < container.scrollTop) container.scrollTop = Math.max(0, top - 36);
  else if (bottom > container.scrollTop + container.clientHeight) container.scrollTop = bottom - container.clientHeight + 8;
}
watch(() => selectedNode.value?.nodeId, async () => {
  const group = groupOfNode(groups.value, selectedNode.value);
  if (group) collapsedGroups.value.delete(group.id);
  const owner = selectedNode.value?.group?.resultNodeId;
  if (owner) openResults.value.add(owner);
  await nextTick();
  revealSelection();
});
watch(() => props.imageId, imageId => {
  search.value = '';
  collapsedGroups.value.clear();
  openResults.value.clear();
  setImageId(imageId);
  ensureFresh();
}, { immediate: true });
</script>

<style scoped>
.result-navigation { display: flex; flex-direction: column; flex: 1; min-width: 0; min-height: 0; color: var(--text-primary); }
.directory-search { flex-shrink: 0; margin: 12px 12px 4px; padding-right: 4px; }
.directory-scroll { position: relative; flex: 1; min-height: 0; overflow-y: auto; padding: 0 8px 16px; }
.result-section + .result-section { margin-top: 8px; }
.section-label { margin: 0; padding: 12px 8px 4px; overflow: hidden; color: var(--text-secondary); font-size: 11px; font-weight: 600; line-height: 16px; text-overflow: ellipsis; white-space: nowrap; }

/*
 * The left disclosure and the wider title area both toggle the category. Show the plugin icon
 * before the category name.
 */
.run-row { display: flex; align-items: stretch; min-width: 0; border-radius: var(--radius-md); transition: background var(--transition-fast); }
.run-row:hover { background: var(--sidebar-hover-bg); }
.run-toggle { display: grid; place-items: center; flex: none; width: 24px; padding: 0; border: 0; border-radius: var(--radius-md) 0 0 var(--radius-md); background: transparent; color: var(--text-secondary); cursor: pointer; }
.run-toggle:hover { color: var(--text-primary); }
.chevron { transition: transform var(--motion-normal) var(--ease-out); }
.chevron.open { transform: rotate(90deg); }
.run-open { display: flex; align-items: center; gap: 8px; flex: 1; min-width: 0; padding: 6px 8px 6px 2px; border: 0; border-radius: 0 var(--radius-md) var(--radius-md) 0; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.run-icon { color: var(--text-secondary); }
.run-text { display: flex; flex: 1; flex-direction: column; gap: 2px; min-width: 0; }
.run-name { overflow: hidden; color: var(--text-primary); font-size: 12px; font-weight: 600; line-height: 16px; text-overflow: ellipsis; white-space: nowrap; }
.run-open .ui-badge { flex-shrink: 0; }
.run-warnings { gap: 3px; font-family: var(--font-mono); }

/*
 * Use a neutral tree guide for record types. Show the disclosure, icon, name, and right-aligned
 * monospaced count. Deleted counts use red, zero-record rows use secondary text, and group
 * children are indented one level further.
 */
.result-list { margin: 2px 0 6px 12px; padding: 0 0 0 4px; border-left: 1px solid var(--border-color); list-style: none; }
.sub-list { margin: 0 0 2px 22px; padding: 0 0 0 4px; border-left: 1px solid var(--border-color); list-style: none; }
.result-row { display: flex; align-items: center; min-width: 0; }
.item-toggle { display: grid; place-items: center; flex: none; width: 18px; height: 30px; padding: 0; border: 0; border-radius: var(--radius-sm); background: transparent; color: var(--text-secondary); cursor: pointer; }
.item-toggle:hover { color: var(--text-primary); }
span.item-toggle { cursor: default; }
.result-item { display: flex; align-items: center; gap: 8px; flex: 1; width: 100%; min-width: 0; height: 30px; padding: 0 8px 0 4px; border: 0; border-radius: var(--radius-md); background: transparent; color: var(--text-primary); font: inherit; font-size: 12px; text-align: left; cursor: pointer; transition: background var(--transition-fast), color var(--transition-fast); }
.result-item.sub-item { height: 28px; }
.result-icon { color: var(--text-secondary); }
.result-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.result-count { flex-shrink: 0; color: var(--text-secondary); font-family: var(--font-mono); font-size: 11px; font-variant-numeric: tabular-nums; }
.count-deleted { color: var(--sev-critical-fg); }
.count-separator { margin: 0 1px; }
.result-item.empty { color: var(--text-secondary); }
.result-item:hover { background: var(--sidebar-hover-bg); }
.result-item.selected { background: var(--sidebar-active-bg); color: var(--primary-color); font-weight: 500; }
.result-item.selected .result-count { color: var(--primary-color); }
.result-item.selected .count-deleted { color: var(--sev-critical-fg); }
.run-toggle:focus-visible, .run-open:focus-visible, .item-toggle:focus-visible, .result-item:focus-visible { outline: 2px solid var(--primary-color); outline-offset: -2px; }
.group-empty { padding: 4px 8px 6px; color: var(--text-secondary); font-size: 11px; line-height: 1.5; }
.directory-state { padding: 20px 10px; display: flex; flex-direction: column; align-items: center; gap: 8px; font-size: 12px; color: var(--text-secondary); overflow-wrap: anywhere; }
</style>
