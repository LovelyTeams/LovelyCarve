<template>
  <section class="global-search-panel" :aria-label="tr('全局搜索')">
    <!--
      Search history groups tasks under evidence items and sorts running tasks first. Deleting a
      task deletes its search and hits.
    -->
    <UiTransition kind="horizontal"><SearchHistoryList v-show="historyVisible" :tasks="tasks" :loading-tasks="loadingTasks" :history-error="historyError"
      :selected-search-id="selectedSearchId" :deleting-task-id="deletingTaskId" :progress="runningProgress"
      @close="historyVisible = false" @select="selectTask" @delete="deleteTask" /></UiTransition>

    <!-- The right panel shows hit rows with server-side paging, filters, and deduplication. -->
    <div class="result-pane">
      <div v-if="historyError && selectedTask" class="ui-alert danger result-read-error" role="alert"><CircleAlert :size="14" /><span>{{ tr("读取搜索记录失败：{0}", { 0: historyError }) }}</span><button class="ui-btn sm" :disabled="loadingTasks" @click="history.refreshTasks()">{{ tr("重试") }}</button></div>
      <template v-if="selectedTask">
        <!--
          Use a top toolbar with filters on the left and actions on the right. The bottom status
          bar shows the current pattern, status, and hit count.
        -->
        <form class="ui-toolbar result-toolbar result-filters" @submit.prevent="applyFilters">
          <button
            class="ui-btn ghost icon history-switch"
            type="button"
            :aria-pressed="historyVisible"
            :title="historyVisible ? tr('收起搜索记录') : tr('展开搜索记录')"
            :aria-label="tr('搜索记录')"
            @click="historyVisible = !historyVisible"
          ><PanelLeft :size="15" /></button>
          <label class="ui-search filter-input" :class="{ applied: filterKeyword }">
            <Filter :size="14" />
            <input
              v-model="filterKeywordDraft"
              type="text"
              :placeholder="tr('在结果中筛选内容、文件名或路径，回车应用')"
              :aria-label="tr('筛选搜索结果')"
              :disabled="selectedRunning || loadingHits"
              @keydown.enter.prevent="applyFilters"
            />
            <button v-if="filterKeyword || filterKeywordDraft" class="ui-icon-btn sm" type="button" :title="tr('清除筛选')" :aria-label="tr('清除筛选')" :disabled="selectedRunning || loadingHits" @click="clearResultFilter"><X :size="13" /></button>
          </label>
          <UiSelect
            v-model="distinctMode"
            class="distinct-select"
            :class="{ applied: distinctMode !== 'none' }"
            :options="distinctOptions"
            :disabled="selectedRunning || loadingHits"
            :title="tr('去重显示（不影响已存结果）')"
            :aria-label="tr('结果去重方式')"
            @change="changeDistinct"
          />
          <div class="ui-toolbar-actions">
            <button
              v-if="selectedRunning"
              class="ui-btn danger-soft"
              type="button"
              :disabled="cancelling"
              @click="cancelSelectedTask"
            >
              <Loader2 v-if="cancelling" :size="13" class="spin" />
              <X v-else :size="13" />
              <span>{{ cancelling ? tr("正在取消") : tr("取消搜索") }}</span>
            </button>
            <button
              class="ui-btn"
              type="button"
              :disabled="exporting || hits.length === 0"
              @click="exportResults"
            >
              <Loader2 v-if="exporting" :size="13" class="spin" />
              <Download v-else :size="13" />
              <span>{{ tr("导出") }}</span>
            </button>
            <button class="ui-btn primary" type="button" @click="openCreateDialog"><Plus :size="14" />{{ tr("新建搜索") }}</button>
          </div>
        </form>

        <!--
          Status strips and the table fill the page; the selected hit's details open below the
          table, and the status bar stays at the foot of the page.
        -->
        <div class="result-body dock-bottom">
          <div class="result-main">
            <div v-if="hitsError" class="ui-alert danger result-read-error" role="alert">
              <CircleAlert :size="14" /><span>{{ tr("读取搜索结果失败：{0}", { 0: hitsError }) }}</span>
              <button class="ui-btn sm" @click="retryHits">{{ tr("重试") }}</button>
            </div>
            <SearchTaskFeedback :selected-task="selectedTask" :selected-running="selectedRunning" :progress-percent="progressPercent"
              :files-done-label="filesDoneLabel" :files-total-label="filesTotalLabel" :total-matches-label="totalMatchesLabel"
              :hash-run="hashRun" :hash-outcome="distinctMode === 'md5' ? hashOutcome : null" @cancel-hash="cancelHash" />
            <SearchHitTable ref="hitTable" :hits="hits" :hits-total="hitsTotal" :loading-hits="loadingHits" :selected-running="selectedRunning"
              :filter-keyword="filterKeyword" :read-error="hitsError" :selected-hit-seq="selectedHitSeq" :locating="locating" :context-key="`${imageId}:${selectedSearchId}`"
              @select="selectedHitSeq = $event" @open="openHit" @copy-link="copyHitLink" @load-through="ensureHitsThrough" @clear-filter="clearResultFilter" />
          </div>
          <UiTransition kind="collapse" @after-enter="hitTable?.revealSelected()"><SearchHitDetail v-if="selectedHit" :hit="selectedHit" :locating="locating" @open="openHit" @close="selectedHitSeq = null" /></UiTransition>
        </div>
        <SearchResultsFooter :selected-task="selectedTask" :selected-patterns="selectedPatterns" :search-status-tone="searchStatusTone"
          :scanned-label="scannedLabel" :matched-file-count-label="matchedFileCountLabel" :total-matches-label="totalMatchesLabel"
          :loading-hits="loadingHits" :hits-total="hitsTotal" />
      </template>

      <WorkspaceStartState v-else :icon="Search" :loading="loadingTasks"
        :title="historyError ? tr('读取搜索记录失败') : loadingTasks ? tr('正在读取搜索记录…') : tr('还没有搜索记录')"
        :description="historyError || undefined"
        :action-label="historyError ? tr('重试') : tr('新建搜索')" :action-icon="historyError ? RefreshCw : Plus" @action="historyError ? history.refreshTasks() : openCreateDialog()">
        <template #toolbar><button class="ui-btn ghost" :aria-pressed="historyVisible" @click="historyVisible = !historyVisible"><PanelLeft :size="14" />{{ tr("搜索记录") }}</button></template>
      </WorkspaceStartState>
    </div>

    <SearchCreateDialog :open="configuration.dialogVisible.value" :draft="configuration.dialog" :elements="configuration.elements"
      :starting="configuration.starting.value" :loading-partitions="configuration.loadingPartitions.value" :partition-options="configuration.partitionOptions.value"
      :scope-summary="configuration.scopeSummary.value" :advanced-summary="configuration.advancedSummary.value" :dialog-error="configuration.dialogError.value"
      @close="configuration.closeCreateDialog" @submit="configuration.submitCreateDialog" @toggle-code-page="configuration.toggleCodePage" />
  </section>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { computed, ref } from 'vue';
import { CircleAlert, RefreshCw, PanelLeft, Filter, Download, Loader2, Plus, Search, X } from 'lucide-vue-next';
import UiSelect from '../../../components/ui/UiSelect.vue';
import UiTransition from '../../../components/ui/UiTransition.vue';
import WorkspaceStartState from '../../../components/layout/WorkspaceStartState.vue';
import SearchCreateDialog from './SearchCreateDialog.vue';
import SearchHistoryList from './SearchHistoryList.vue';
import SearchHitTable from './SearchHitTable.vue';
import SearchTaskFeedback from './SearchTaskFeedback.vue';
import SearchResultsFooter from './SearchResultsFooter.vue';
import SearchHitDetail from './SearchHitDetail.vue';
import { useSearchConfiguration } from '../composables/useSearchConfiguration';
import { useSearchHistory } from '../composables/useSearchHistory';
import { useSearchHits } from '../composables/useSearchHits';
import { useSearchExecution } from '../composables/useSearchExecution';
import { useSearchExport } from '../composables/useSearchExport';
import { useSearchHashes } from '../composables/useSearchHashes';
import { copyPending } from '../../../composables/clipboard';
import { caseLink } from '../../../lib/ipc/cases';
import type { GlobalSearchHit } from '../../../lib/ipc/search';
import type { FileLocationTarget } from '../../../lib/models/fileLocation';
import type { ImageId } from '../../../lib/ipc/ids';
const props = defineProps<{ imageId: ImageId; locating?: boolean }>();
const emit = defineEmits<{ close: []; 'open-file': [target: FileLocationTarget] }>();
const history = useSearchHistory({ imageId: () => props.imageId });
const { historyVisible, tasks, loadingTasks, historyError, selectedSearchId, deletingTaskId, runningProgress,
  selectedTask, selectedRunning, progressPercent, filesDoneLabel, filesTotalLabel, totalMatchesLabel,
  scannedLabel, selectedPatterns, matchedFileCountLabel, searchStatusTone, cancelling,
  selectTask, deleteTask, cancelSelectedTask } = history;
const query = useSearchHits({ imageId: () => props.imageId, searchId: () => selectedSearchId.value, running: () => selectedRunning.value });
const { hits, hitsTotal, loadingHits, hitsError, retryHits, selectedHitSeq, selectedHit, filterKeywordDraft, filterKeyword,
  distinctMode, clearResultFilter, applyFilters, ensureHitsThrough } = query;
const distinctOptions = [
  { value: 'none' as const, get label() { return tr("全部记录"); } },
  { value: 'file' as const, get label() { return tr("按文件去重"); } },
  { value: 'md5' as const, get label() { return tr("按哈希去重"); } },
];
const hitTable = ref<InstanceType<typeof SearchHitTable> | null>(null);
// Hash deduplication first fills in the MD5 of the hit files that have none (the file list keeps
// them too), then reloads the page grouped by it.
const hashes = useSearchHashes({
  finished: (searchId, summary) => {
    if (searchId !== selectedSearchId.value || distinctMode.value !== 'md5') return;
    if (summary && summary.reused + summary.hashed > 0) void query.loadHitsFirstPage(true);
  },
});
const hashRun = computed(() => (selectedSearchId.value ? hashes.runs.get(selectedSearchId.value) : undefined) ?? null);
const hashOutcome = computed(() => (selectedSearchId.value ? hashes.outcomes.get(selectedSearchId.value) : undefined) ?? null);
function changeDistinct() {
  applyFilters();
  const searchId = selectedSearchId.value;
  if (distinctMode.value === 'md5' && searchId && !selectedRunning.value) hashes.hash(props.imageId, searchId);
}
function cancelHash() {
  const searchId = selectedSearchId.value;
  if (searchId) void hashes.cancel(searchId);
}
const { startSearch } = useSearchExecution({
  imageId: () => props.imageId, selectedSearchId: () => selectedSearchId.value,
  refreshTasks: history.refreshTasks, acceptProgress: history.acceptProgress,
  pollIncremental: query.pollIncremental, loadFirstPage: query.loadHitsFirstPage,
});
const configuration = useSearchConfiguration({ imageId: () => props.imageId, onSubmit: startSearch });
const { openCreateDialog } = configuration;
const { exporting, exportResults } = useSearchExport({
  imageId: () => props.imageId, selectedTask: () => selectedTask.value,
  keyword: () => filterKeyword.value, distinct: () => distinctMode.value,
});
/** A hit's file, with the matched bytes to highlight. */
function hitLocation(hit: GlobalSearchHit): FileLocationTarget {
  return { imageId: props.imageId, nodeId: hit.node_id, offset: hit.file_offset, length: hit.match_len };
}
function openHit(hit: GlobalSearchHit) {
  if (props.locating) return;
  emit('open-file', hitLocation(hit));
}
function copyHitLink(hit: GlobalSearchHit) {
  void copyPending(caseLink(hitLocation(hit)), tr("链接"));
}
</script>
<style scoped src="../../../styles/analysis-workspace.css"></style>
