<template>
  <section ref="panel" class="analysis-results" :aria-label="tr('分析结果')">
    <p class="sr-only" role="status">{{ statusText }}</p>
    <!--
      Put search, view mode, and export on one toolbar. Show the full result path and completion
      time in the footer.
    -->
    <div v-if="selectedNode" class="ui-toolbar results-toolbar" :class="{ records: selectedNode.kind === 'result' }">
      <span v-if="selectedNode.kind === 'result'" class="result-scope" :title="selectedNode.bcpPath ? crumbLabel : [scopeLabel(selectedNode), selectedNode.targetLabel].filter(Boolean).join(' · ')">
        <PluginIcon v-if="!selectedNode.bcpPath" :svg="recordIcon(selectedNode)" :size="18" :fallback="Table2" />
        <span>{{ selectedNode.bcpPath ? [...selectedNode.bcpPath.slice(1), nodeLabel(selectedNode)].join(' › ') : scopeLabel(selectedNode) }}</span>
        <small class="ui-count">{{ recordsTotal.toLocaleString() }}</small>
      </span>
      <form v-if="selectedNode.kind === 'result'" class="ui-search record-search" :class="{ applied: keyword }" @submit.prevent="applyKeyword(keywordInput)">
        <Search :size="14" />
        <input v-model="keywordInput" :aria-label="tr('搜索当前结果')" :placeholder="tr('搜索当前结果，回车确认…')" />
        <button v-if="keywordInput || keyword" class="ui-icon-btn sm" type="button" :aria-label="tr('清除搜索')" :title="tr('清除搜索')" @click="keywordInput = ''; applyKeyword('')"><X :size="13" /></button>
      </form>
      <button v-if="selectedNode.kind === 'result' && filtersActive" class="ui-btn ghost sm filter-chip" type="button" :title="filtersChipTitle" @click="clearFilters"><Funnel :size="12" /><span>{{ tr("筛选 {0} 列", { 0: filtersCount }) }}</span><X :size="12" /></button>
      <span v-else-if="selectedNode.kind !== 'result'" class="toolbar-title"><ClipboardList :size="14" />{{ tr("运行信息") }}</span>
      <div v-if="selectedNode.kind === 'result'" class="ui-seg reading-mode" role="group" :aria-label="tr('结果展示方式')">
        <button v-if="messageLayout" class="ui-seg-item" type="button" :aria-pressed="presentation === 'messages'" :title="tr('按对话阅读消息')" @click="setPresentation('messages')"><MessagesSquare :size="13" aria-hidden="true" />{{ tr("对话视图") }}</button>
        <button v-if="mediaCol" class="ui-seg-item" type="button" :aria-pressed="presentation === 'gallery'" :title="tr('按缩略图浏览媒体')" @click="setPresentation('gallery')"><Images :size="13" aria-hidden="true" />{{ tr("相册视图") }}</button>
        <button class="ui-seg-item" type="button" :aria-pressed="presentation === 'properties'" :title="tr('纵向阅读属性和值')" @click="setPresentation('properties')"><List :size="13" aria-hidden="true" />{{ tr("属性视图") }}</button>
        <button class="ui-seg-item" type="button" :aria-pressed="presentation === 'table'" :title="tr('横向对比多条记录')" @click="setPresentation('table')"><Table2 :size="13" aria-hidden="true" />{{ tr("表格视图") }}</button>
      </div>
      <div class="ui-toolbar-actions">
        <template v-if="selectedNode.kind === 'result'">
          <button v-if="runNode" class="ui-btn ghost" @click="selectNode(runNode)"><ClipboardList :size="14" />{{ tr("运行信息") }}</button>
          <button v-if="exporting && exportCanCancel" class="ui-btn ghost" @click="cancelExport">{{ tr("取消导出") }}</button>
          <button class="ui-btn" :disabled="exporting || treeLoading || !!treeError || recordsLoading || recordsTotal === 0" @click="exportCsv"><Loader2 v-if="exporting" :size="14" class="spin" /><Download v-else :size="14" />{{ exporting ? tr("导出中…") : tr("导出 CSV") }}</button>
          <button v-if="presentation === 'table' && columns.length" ref="columnsButton" class="ui-icon-btn" type="button" aria-haspopup="dialog" :aria-expanded="columnPickerOpen" :title="tr('显示列')" :aria-label="tr('显示列')" @click="columnPickerOpen = !columnPickerOpen"><Columns3 :size="16" /></button>
        </template>
        <button class="ui-icon-btn" :disabled="treeLoading" :aria-label="tr('刷新分析结果')" :title="tr('刷新')" @click="reload"><Loader2 v-if="treeLoading" :size="16" class="spin" /><RefreshCw v-else :size="16" /></button>
      </div>
    </div>
    <div v-if="treeError" class="ui-empty state-box error" role="alert"><span class="ui-empty-icon"><CircleAlert :size="24" /></span><p class="ui-empty-desc">{{ tr("分析结果读取失败：{0}", { 0: treeError }) }}</p><div class="ui-empty-actions"><button class="ui-btn" @click="reload">{{ tr("重试") }}</button></div></div>
    <WorkspaceStartState v-else-if="!selectedNode" :icon="ScanSearch" :loading="treeLoading"
      :title="treeLoading ? tr('正在读取分析结果…') : tree.length ? tr('选择一个结果项') : tr('当前检材还没有分析结果')"
      :action-label="tree.length ? undefined : tr('快速分析')" :action-icon="Zap" role="status" @action="emit('quickAnalysis')">
      <template #toolbar><button class="ui-btn ghost" :disabled="treeLoading" @click="reload"><RefreshCw :size="14" />{{ tr("刷新") }}</button></template>
    </WorkspaceStartState>
    <div v-else-if="selectedNode.kind === 'run'" class="results-body">
      <AnalysisRunOverview :node="selectedNode" :audit="audit" :loading="auditLoading" :error="auditError" :locating="locating" @open-file="target => emit('openFile', target)" @open-result="selectNode" @retry="retryAudit" />
    </div>
    <div v-else class="results-body">
      <div class="result-table">
        <div class="table-scroll" :class="{ sheet: presentation !== 'table' && records.length > 0 && !recordsLoading && !recordsError }" :aria-busy="recordsLoading">
          <div v-if="recordsLoading" class="ui-empty state-box" role="status"><span class="ui-empty-icon accent"><Loader2 :size="22" class="spin" /></span><p class="ui-empty-desc">{{ tr("正在读取记录…") }}</p></div>
          <div v-else-if="recordsError" class="ui-empty state-box error" role="alert"><span class="ui-empty-icon"><CircleAlert :size="22" /></span><p class="ui-empty-desc">{{ tr("记录读取失败：{0}", { 0: recordsError }) }}</p><div class="ui-empty-actions"><button class="ui-btn" @click="retryRecords">{{ tr("重试") }}</button></div></div>
          <div v-else-if="records.length === 0" class="ui-empty state-box" role="status"><span class="ui-empty-icon"><Inbox :size="24" /></span><p class="ui-empty-title">{{ keyword || filtersActive ? tr("没有匹配的记录") : tr("此结果项暂无记录") }}</p><div class="ui-empty-actions"><button v-if="keyword" class="ui-btn" @click="keywordInput = ''; applyKeyword('')">{{ tr("清除搜索") }}</button><button v-if="filtersActive" class="ui-btn" @click="clearFilters">{{ tr("清除筛选") }}</button><button v-if="!keyword && !filtersActive && runNode" class="ui-btn" @click="selectNode(runNode)"><ClipboardList :size="14" />{{ tr("查看运行信息") }}</button></div></div>
          <AnalysisMessageList v-else-if="presentation === 'messages' && messageLayout" :node="selectedNode" :records="records" :layout="messageLayout" :deleted-field="deletedField" :selected-record-id="selectedRecordId" :media-column="mediaCol" @open-record="openRecord" @record-menu="onPropertyContextMenu" />
          <AnalysisGallery v-else-if="presentation === 'gallery' && mediaCol" :records="records" :media-column="mediaCol" :caption-column="captionCol" :deleted-field="deletedField" :selected-record-id="selectedRecordId" @open-record="openRecord" @record-menu="onRecordContextMenu" />
          <AnalysisPropertyList v-else-if="presentation === 'properties'" :node="selectedNode" :records="records" :columns="columns" :properties="propertyLayout" :selected-record-id="selectedRecordId" @open-record="openRecord" @record-menu="onPropertyContextMenu" />
          <table v-else class="data-table records-table" :style="{ minWidth: `${tableWidth}px` }" :aria-label="nodeLabel(selectedNode)">
            <colgroup>
              <col :style="{ width: `${INDEX_WIDTH}px` }" />
              <col v-if="showTitleColumn" :style="{ width: `${TITLE_WIDTH}px` }" />
              <col v-for="column in tableColumns" :key="column.id" :style="columnStyle(column)" />
            </colgroup>
            <thead @contextmenu="onHeaderContextMenu" @keydown="onHeaderKeydown"><tr>
              <th class="row-number">{{ tr("序号") }}</th>
              <th v-if="showTitleColumn" :aria-sort="ariaSort('title')"><button class="sort-header" type="button" :title="tr('按名称排序')" @click="toggleSort('title')"><span>{{ tr("名称") }}</span><component :is="sortIcon('title')" :size="12" aria-hidden="true" /></button></th>
              <th v-for="column in tableColumns" :key="column.id" :data-column="column.id" :class="{ numeric: NUMERIC_KINDS.has(column.kind) }" :aria-sort="ariaSort(column.id)">
                <div class="head-inner">
                  <button class="sort-header" type="button" :title="`${columnLabel(selectedNode, column)} · ${column.id}`" @click="toggleSort(column.id)"><span>{{ columnLabel(selectedNode, column) }}</span><component :is="sortIcon(column.id)" :size="12" aria-hidden="true" /></button>
                  <button v-if="!selectedNode.legacy && !UNFILTERABLE_KINDS.has(column.kind)" class="head-funnel" type="button" :class="{ active: isColumnFiltered(column.id) }" :title="funnelTitle(column)" :aria-label="tr('筛选「{0}」', { 0: columnLabel(selectedNode, column) })" @click.stop="openColumnFilter($event, column)"><Funnel :size="12" /></button>
                </div>
              </th>
            </tr></thead>
            <tbody><tr v-for="(record, index) in records" :key="record.recordId" :data-record-id="record.recordId" :class="{ active: selectedRecordId === record.recordId, deleted: isDeleted(record) }" :aria-selected="selectedRecordId === record.recordId" tabindex="0" @click="openRecord(record.recordId)" @keydown.enter.prevent="openRecord(record.recordId)" @keydown.down.prevent="moveRow($event, index + 1)" @keydown.up.prevent="moveRow($event, index - 1)" @keydown="onRowKeydown($event, record)" @contextmenu="onRecordContextMenu($event, record)">
              <td class="row-number mono">{{ pageIndex * ANALYSIS_PAGE_SIZE + index + 1 }}</td>
              <td v-if="showTitleColumn" :title="record.title"><span class="title-cell"><span v-if="isDeleted(record)" class="ui-badge sm danger">{{ tr("已删除") }}</span><span v-if="record.severity" class="ui-badge sm" :class="severityTone(record.severity)">{{ severityLabel(record.severity, tr) }}</span><span class="title-text">{{ record.title }}</span></span></td>
              <td v-for="(column, columnIndex) in tableColumns" :key="column.id" :data-column="column.id" :class="{ mono: MONO_KINDS.has(column.kind), numeric: NUMERIC_KINDS.has(column.kind), empty: isEmptyValue(record.values[column.id]) }" :title="cellText(record, column, Infinity)"><RecordMedia v-if="isMediaKind(column.kind)" :media="cellMedia(record, column)" mode="thumb" /><span v-else-if="columnIndex === 0 && (record.severity || isDeleted(record))" class="title-cell"><span v-if="isDeleted(record)" class="ui-badge sm danger">{{ tr("已删除") }}</span><span v-if="record.severity" class="ui-badge sm" :class="severityTone(record.severity)">{{ severityLabel(record.severity, tr) }}</span><span class="title-text">{{ cellText(record, column) }}</span></span><template v-else>{{ cellText(record, column) }}</template></td>
            </tr></tbody>
          </table>
        </div>
      </div>
      <UiTransition kind="collapse" @after-enter="revealOpenRecord">
        <DetailDock v-if="selectedRecordId" placement="bottom" :label="tr('记录详情')" :close-label="tr('关闭详情')" :title="detail?.title || tr('记录详情')" :content-key="selectedRecordId" @close="closeDetail">
          <template #actions>
            <button class="ui-icon-btn" type="button" :disabled="detailIndex <= 0" :title="tr('上一条记录')" :aria-label="tr('上一条记录')" @click="openSibling(-1)"><ChevronUp :size="16" /></button>
            <button class="ui-icon-btn" type="button" :disabled="detailIndex < 0 || detailIndex >= records.length - 1" :title="tr('下一条记录')" :aria-label="tr('下一条记录')" @click="openSibling(1)"><ChevronDown :size="16" /></button>
          </template>
          <div v-if="detailLoading" class="ui-empty state-box" role="status"><span class="ui-empty-icon accent"><Loader2 :size="20" class="spin" /></span><p class="ui-empty-desc">{{ tr("加载中…") }}</p></div>
          <div v-else-if="detailError" class="ui-empty state-box error" role="alert"><p class="ui-empty-desc">{{ tr("详情读取失败：{0}", { 0: detailError }) }}</p><div class="ui-empty-actions"><button class="ui-btn" @click="openRecord(selectedRecordId)">{{ tr("重试") }}</button></div></div>
          <FileDetailLayout v-else-if="detail" :title="detail.title">
            <template #icon><PluginIcon :svg="recordIcon(selectedNode)" :size="24" :fallback="Table2" /></template>
            <template #badges><span class="ui-badge">{{ scopeLabel(selectedNode) }}</span><span v-if="isDeleted(detail)" class="ui-badge danger">{{ tr("已删除") }}</span><span v-if="detail.severity" class="ui-badge" :class="severityTone(detail.severity)">{{ severityLabel(detail.severity, tr) }}</span><span v-if="detail.legacy" class="ui-badge">{{ tr("旧版") }}</span></template>
            <FileDetailSection v-if="detailMedia.length" :title="tr('媒体')" wide>
              <div class="detail-media">
                <RecordMedia v-for="item in detailMedia" :key="mediaKey(item.media)" :media="item.media" mode="full" :caption="item.caption" />
              </div>
            </FileDetailSection>
            <FileDetailSection :title="tr('记录内容')" wide>
              <FileDetailFields :fields="detailFields" />
            </FileDetailSection>
            <FileDetailSection :title="tr('源文件')" wide>
              <div v-if="sources(detail).length" class="source-files">
                <div v-for="source in sources(detail)" :key="`${source.label}:${source.note}`" class="source-file">
                  <button class="ui-btn link sm" :disabled="locating" :title="source.label" @click="emit('openFile', source.target)"><LocateFixed :size="14" /><span>{{ source.label }}</span></button>
                  <span v-if="source.note" class="source-note">{{ source.note }}</span>
                </div>
              </div>
              <p v-else class="source-missing">{{ tr("此记录未提供源文件位置。") }}</p>
            </FileDetailSection>
            <FileDetailSection :key="selectedRecordId" :title="tr('技术信息')" collapsible wide>
              <FileDetailFields :fields="[
                { label: tr('记录 ID'), value: detail.recordId, mono: true, copyable: true },
                { label: tr('记录类型'), value: detail.recordType, mono: true, copyable: true },
                { label: tr('运行 ID'), value: detail.runId, mono: true, copyable: true },
              ]" />
            </FileDetailSection>
          </FileDetailLayout>
        </DetailDock>
      </UiTransition>
      <footer class="ui-footbar table-footer">
        <span class="footer-crumb" :title="crumbLabel"><Table2 :size="12" /><span>{{ crumbLabel }}</span></span>
        <span class="ui-footbar-stat"><strong :key="recordsTotal" class="ui-bump">{{ recordsTotal.toLocaleString() }}</strong> {{ keyword || filtersActive ? tr("条匹配记录") : tr("条记录") }}</span>
        <span v-if="completedLabel" class="ui-footbar-stat footer-completed">{{ tr("完成于（本地）") }} <strong>{{ completedLabel }}</strong></span>
        <span class="ui-footbar-spacer"></span>
        <div class="pager">
          <button v-if="pageCount > 2" class="ui-icon-btn sm" :disabled="pageIndex === 0 || recordsLoading" :aria-label="tr('第一页')" :title="tr('第一页')" @click="goToPage(0)"><ChevronsLeft :size="16" /></button>
          <button class="ui-icon-btn sm" :disabled="pageIndex === 0 || recordsLoading" :aria-label="tr('上一页')" :title="tr('上一页')" @click="goToPage(pageIndex - 1)"><ChevronLeft :size="16" /></button>
          <span class="mono">{{ pageIndex + 1 }} / {{ pageCount }}</span>
          <button class="ui-icon-btn sm" :disabled="pageIndex >= pageCount - 1 || recordsLoading" :aria-label="tr('下一页')" :title="tr('下一页')" @click="goToPage(pageIndex + 1)"><ChevronRight :size="16" /></button>
          <button v-if="pageCount > 2" class="ui-icon-btn sm" :disabled="pageIndex >= pageCount - 1 || recordsLoading" :aria-label="tr('最后一页')" :title="tr('最后一页')" @click="goToPage(pageCount - 1)"><ChevronsRight :size="16" /></button>
        </div>
      </footer>
    </div>
    <UiContextMenu
      v-model:open="recordMenu.open"
      :x="recordMenu.x"
      :y="recordMenu.y"
      :entries="recordMenuEntries"
      :label="tr('记录操作')"
      :heading="recordMenu.target?.record.title"
      :subheading="selectedNode ? nodeLabel(selectedNode) : undefined"
    />
    <UiContextMenu
      v-model:open="headerMenu.open"
      :x="headerMenu.x"
      :y="headerMenu.y"
      :entries="headerMenuEntries"
      :label="tr('列操作')"
      :heading="headerMenu.target ? columnLabel(selectedNode, headerMenu.target) : undefined"
    />
    <AnalysisColumnPicker
      :open="columnPickerOpen"
      :anchor="columnsButton"
      :columns="columns"
      :is-shown="isShown"
      :label="column => columnLabel(selectedNode, column)"
      :customized="customized"
      @close="columnPickerOpen = false"
      @toggle="setColumnShown"
      @reset="resetColumns"
    />
    <AnalysisColumnFilterPopover
      :open="columnFilter.visible"
      :x="columnFilter.x"
      :y="columnFilter.y"
      :width="columnFilter.width"
      :column="columnFilter.column"
      :label="columnFilter.column ? columnLabel(selectedNode, columnFilter.column) : ''"
      :selected="columnFilter.column ? (filters[columnFilter.column.id] ?? []) : []"
      :values="columnValues?.values ?? null"
      :total="columnValues?.total ?? 0"
      :loading="columnValuesLoading"
      :error="columnValuesError"
      :truncated="columnValues?.truncated ?? false"
      :filtered="columnFilter.column ? isColumnFiltered(columnFilter.column.id) : false"
      :choice-label="choice => columnFilter.column ? choiceLabel(selectedNode, columnFilter.column, choice) : choice"
      @close="hideColumnFilter"
      @toggle="(value, checked) => toggleColumnValue(value, checked)"
      @clear="columnFilter.column && clearColumnFilter(columnFilter.column.id)"
      @retry="columnFilter.column && loadColumnValues(columnFilter.column.id)"
    />
  </section>
</template>

<script setup lang="ts">
import { tr, useLocale } from '../../../composables/useLocale';

import UiTransition from '../../../components/ui/UiTransition.vue';
import WorkspaceStartState from '../../../components/layout/WorkspaceStartState.vue';
import DetailDock from '../../../components/layout/DetailDock.vue';
import FileDetailLayout from '../../../components/layout/FileDetailLayout.vue';
import FileDetailSection from '../../../components/layout/FileDetailSection.vue';
import FileDetailFields, { type FileDetailField } from '../../../components/layout/FileDetailFields.vue';
import AnalysisRunOverview from './AnalysisRunOverview.vue';
import AnalysisPropertyList from './AnalysisPropertyList.vue';
import AnalysisMessageList from './AnalysisMessageList.vue';
import AnalysisGallery from './AnalysisGallery.vue';
import RecordMedia from './RecordMedia.vue';
import AnalysisColumnFilterPopover from './AnalysisColumnFilterPopover.vue';
import AnalysisColumnPicker from './AnalysisColumnPicker.vue';
import PluginIcon from '../../../components/display/PluginIcon.vue';
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, reactive, ref, watch } from 'vue';
import { ArrowDown, ArrowUp, ArrowUpDown, ChevronDown, ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight, ChevronUp, CircleAlert, ClipboardList, Columns3, Copy, Download, EyeOff, Funnel, Images, Inbox, Link, List, Loader2, LocateFixed, MessagesSquare, PanelBottomOpen, RefreshCw, RotateCcw, ScanSearch, Search, Table2, X, Zap } from 'lucide-vue-next';
import UiContextMenu, { type UiContextMenuEntry } from '../../../components/ui/UiContextMenu.vue';
import { copyPending, copyText } from '../../../composables/clipboard';
import { caseLink } from '../../../lib/ipc/cases';
import { isContextMenuKey, useContextMenu } from '../../../composables/useContextMenu';
import { tsvEscape } from '../../../utils/exportFormat';
import { compactMenuEntries } from '../../../utils/menuPlacement';
import { ANALYSIS_PAGE_SIZE, useAnalysisResults } from '../composables/useAnalysisResults';
import { useAnalysisColumns } from '../composables/useAnalysisColumns';
import { useAnalysisLabels } from '../composables/useAnalysisLabels';
import { useAnalysisPresentation } from '../composables/useAnalysisPresentation';
import { saveTextWithDialog } from '../../../composables/export';
import { notifyError, notifyInfo, pushPersistentToast } from '../../../composables/useToast';
import { recordsToCsv, sanitizeExportFilename } from '../../../utils/exportFormat';
import type { AnalysisRecord, AnalysisResultNode, RecordColumn, RecordFieldKind } from '../../../lib/ipc/analysisResults';
import { analysisRunNodes } from '../model/analysisResultView';
import { columnWidth, FLEXIBLE_COLUMN_WIDTH } from '../model/analysisPresentation';
import { analysisSources } from '../model/analysisSource';
import { isEmptyValue, recordCsvValue, recordValueText, severityLabel, severityTone, truncateText } from '../model/analysisValue';
import { mediaColumn, mediaKey, recordMedia, type RecordMediaValue } from '../model/recordMedia';
import type { FileLocationTarget } from '../../../lib/models/fileLocation';
import type { ImageId } from '../../../lib/ipc/ids';
const props = defineProps<{ imageId: ImageId; locating?: boolean }>();
const emit = defineEmits<{ quickAnalysis: []; openFile: [target: FileLocationTarget] }>();
const sources = (record: AnalysisRecord) => analysisSources(record, selectedNode.value?.imageId || props.imageId);
function locateRecord(record: AnalysisRecord) {
  const source = sources(record)[0];
  if (source && !props.locating) emit('openFile', source.target);
}
const { tree, treeLoading, treeError, dirty, selectedNode, records, columns, properties, messages, deletedField, media, recordsTotal,
  pageIndex, pageCount, keyword, filters, sort, recordsLoading, recordsError, detail, detailColumns, detailLoading,
  detailError, selectedRecordId, audit, auditLoading, auditError, closeDetail: clearDetail, retryRecords, retryAudit,
  setImageId, ensureFresh, selectNode, goToPage, applyKeyword, applyColumnFilter, clearColumnFilter, clearFilters,
  loadColumnValues, columnValues, columnValuesLoading, columnValuesError, toggleSort, openRecord: loadRecord, exportRecords, reload } = useAnalysisResults();
const { nodeLabel, nodeLabels, columnLabel, choiceLabel, groupLabel, scopeLabel, recordIcon } = useAnalysisLabels();
/** The field each record shows as its image, sound or video, and its caption. */
const mediaCol = computed(() => mediaColumn(media.value, columns.value));
const captionCol = computed(() => columns.value.find(column => column.id === media.value?.caption) ?? null);
const { propertyLayout, messageLayout, presentation, setPresentation } = useAnalysisPresentation(selectedNode, columns, properties, messages, computed(() => !!mediaCol.value));
/** `file` and `blob` columns show their media instead of text. */
function isMediaKind(kind: RecordFieldKind): boolean {
  return kind === 'file' || kind === 'blob';
}
function cellMedia(record: AnalysisRecord, column: RecordColumn): RecordMediaValue | null {
  return recordMedia(record.values[column.id], column, { imageId: record.imageId || props.imageId, recordId: record.recordId });
}
/** The media of the open record: every `file` / `blob` field with a value. */
const detailMedia = computed(() => {
  const record = detail.value;
  if (!record) return [];
  return detailColumns.value.flatMap(column => {
    const value = isMediaKind(column.kind) ? cellMedia(record, column) : null;
    if (!value) return [];
    const caption = column.id === mediaCol.value?.id && captionCol.value
      ? recordValueText(record.values[captionCol.value.id], captionCol.value.kind, { tr })
      : columnLabel(selectedNode.value, column);
    return [{ media: value, caption }];
  });
});
/** Records the record type's deletion flag marks. */
function isDeleted(record: AnalysisRecord): boolean {
  return !!deletedField.value && record.values[deletedField.value] === true;
}
const panel = ref<HTMLElement | null>(null);
let detailReturnFocus: HTMLElement | null = null;
function openRecord(recordId: string) {
  const focused = document.activeElement;
  if (focused instanceof HTMLElement && !focused.closest('.detail-dock')) detailReturnFocus = focused;
  return loadRecord(recordId);
}
/** Closing returns focus to the control the record was opened from, or to
 *  the record shown last when the dock stepped to another one. */
function closeDetail() {
  const recordId = selectedRecordId.value;
  const origin = detailReturnFocus;
  detailReturnFocus = null;
  clearDetail();
  void nextTick(() => {
    const holder = (element: Element | null | undefined) => element?.closest<HTMLElement>('[data-record-id]');
    if (origin?.isConnected && holder(origin)?.dataset.recordId === recordId) { origin.focus(); return; }
    const row = [...(panel.value?.querySelectorAll<HTMLElement>('[data-record-id]') ?? [])].find(element => element.dataset.recordId === recordId);
    const target = row ? (row.tabIndex >= 0 ? row : row.querySelector<HTMLElement>('button')) : origin;
    if (target?.isConnected) target.focus();
  });
}
/** The dock opens below the table: bring the record it shows back into view once it has. */
function revealOpenRecord() {
  const recordId = selectedRecordId.value;
  const holder = [...(panel.value?.querySelectorAll<HTMLElement>('.table-scroll [data-record-id]') ?? [])].find(element => element.dataset.recordId === recordId);
  holder?.scrollIntoView({ block: 'nearest' });
}
/** Position of the open record on this page (the dock steps through it). */
const detailIndex = computed(() => records.value.findIndex(record => record.recordId === selectedRecordId.value));
function openSibling(step: number) {
  const record = records.value[detailIndex.value + step];
  if (record) void loadRecord(record.recordId);
}
/** Arrow keys walk the table rows; with the dock open the record follows. */
function moveRow(event: KeyboardEvent, index: number) {
  const record = records.value[index];
  const row = (event.currentTarget as HTMLElement).parentElement?.children[index];
  if (!record || !(row instanceof HTMLElement)) return;
  row.focus();
  if (selectedRecordId.value) void openRecord(record.recordId);
}
const panelActive = ref(false);
function activatePanel() { panelActive.value = true; setImageId(props.imageId); ensureFresh(); }
onMounted(activatePanel);
onActivated(activatePanel);
onDeactivated(() => { panelActive.value = false; detailReturnFocus = null; });
watch(() => props.imageId, () => { if (panelActive.value) activatePanel(); });
watch(dirty, value => { if (value && panelActive.value && !treeLoading.value) reload(); });
const keywordInput = ref(keyword.value);
const exporting = ref(false);
const exportCanCancel = ref(false);
let exportController: AbortController | null = null;
function cancelExport() {
  exportCanCancel.value = false;
  exportController?.abort();
}
onBeforeUnmount(() => exportController?.abort());

watch(keyword, value => { keywordInput.value = value; });

/** Values set in the monospace face: offsets, hashes, addresses, paths and counts. */
const MONO_KINDS = new Set<RecordFieldKind>(['int', 'float', 'size', 'duration', 'hash', 'ip', 'path', 'timestamp']);
const NUMERIC_KINDS = new Set<RecordFieldKind>(['int', 'float', 'size', 'duration']);
/** Lists and JSON reach the table parsed, so their cells cannot be matched back by value. */
const UNFILTERABLE_KINDS = new Set<RecordFieldKind>(['list', 'json']);
// The plugin's declared fields, as the user chose to show them. Sources are not a column: they are
// in the record menu and the details.
const { tableColumns, customized, isShown, setColumnShown, resetColumns } = useAnalysisColumns(selectedNode, columns);
// Schema fields already describe the record; keep a title fallback for results without visible fields.
const showTitleColumn = computed(() => tableColumns.value.length === 0);
/** Fixed widths of the row number and the title fallback. */
const INDEX_WIDTH = 56;
const TITLE_WIDTH = 240;
/** Fixed columns keep their kind's width and free text shares the rest; below
 *  this width the table scrolls sideways instead of squeezing a column. */
const tableWidth = computed(() => INDEX_WIDTH + (showTitleColumn.value ? TITLE_WIDTH : 0)
  + tableColumns.value.reduce((sum, column) => sum + (columnWidth(column.kind) ?? FLEXIBLE_COLUMN_WIDTH), 0));
function columnStyle(column: RecordColumn) {
  const width = columnWidth(column.kind);
  return width === null ? undefined : { width: `${width}px` };
}

/** The run the selected record type belongs to (its audit). */
const runNode = computed(() => {
  const node = selectedNode.value;
  if (!node || node.kind !== 'result') return null;
  return analysisRunNodes(tree.value, node.imageId).find(run => run.runId === node.runId) ?? null;
});

const statusText = computed(() => {
  const node = selectedNode.value;
  if (treeError.value || recordsError.value || !node) return '';
  if (node.kind === 'run') return auditLoading.value ? tr("正在读取运行信息…") : nodeLabel(node);
  if (recordsLoading.value) return tr("正在读取记录…");
  return tr("{0}，共 {1} 条{2}，第 {3} 页", { 0: scopeLabel(node), 1: recordsTotal.value.toLocaleString(), 2: keyword.value || filtersActive.value ? tr("匹配记录") : tr("记录"), 3: pageIndex.value + 1 });
});

function ariaSort(column: string): 'ascending' | 'descending' | 'none' {
  if (sort.value?.column !== column) return 'none';
  return sort.value.descending ? 'descending' : 'ascending';
}

function sortIcon(column: string) {
  if (sort.value?.column !== column) return ArrowUpDown;
  return sort.value.descending ? ArrowDown : ArrowUp;
}

// ── Column filters ── The funnel opens the distinct-value picker. Combine columns with AND and
// checked values in one column with OR.
const filtersActive = computed(() => Object.keys(filters.value).length > 0);
const filtersCount = computed(() => Object.keys(filters.value).length);
const filtersChipTitle = computed(() => Object.entries(filters.value)
  .map(([id, values]) => {
    const column = columns.value.find(candidate => candidate.id === id);
    return `${column ? columnLabel(selectedNode.value, column) : id}: ${values.map(value => filterValueText(column, value)).join('、')}`;
  })
  .join('\n'));
/** Display filter values like record cells. An empty string represents an empty cell. */
function filterValueText(column: RecordColumn | undefined, value: string): string {
  if (!value) return tr("(空)");
  if (!column) return value;
  const json = column.kind === 'bool' ? value === 'true' : value;
  return recordValueText(json, column.kind, { choice: id => choiceLabel(selectedNode.value, column, id), tr });
}
function isColumnFiltered(columnId: string): boolean {
  return !!filters.value[columnId]?.length;
}
function funnelTitle(column: RecordColumn): string {
  const values = filters.value[column.id];
  if (!values?.length) return tr("筛选「{0}」", { 0: columnLabel(selectedNode.value, column) });
  return tr("筛选「{0}」：{1}", { 0: columnLabel(selectedNode.value, column), 1: values.map(value => filterValueText(column, value)).join('、') });
}
const columnFilter = reactive<{ visible: boolean; column: RecordColumn | null; x: number; y: number; width: number }>({
  visible: false, column: null, x: 0, y: 0, width: 264,
});
function openColumnFilter(event: MouseEvent, column: RecordColumn) {
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
  columnFilter.width = 264;
  columnFilter.x = Math.max(8, Math.min(rect.left, window.innerWidth - columnFilter.width - 8));
  columnFilter.y = rect.bottom + 6;
  columnFilter.column = column;
  columnFilter.visible = true;
  void loadColumnValues(column.id);
}
function hideColumnFilter() {
  columnFilter.visible = false;
}
function toggleColumnValue(value: string, checked: boolean) {
  const column = columnFilter.column;
  if (!column) return;
  const current = filters.value[column.id] ?? [];
  applyColumnFilter(column.id, checked ? [...current, value] : current.filter(item => item !== value));
}
// Refresh an open filter popover when the keyword or a different column changes. This column's own
// checked values are excluded from its counts, so they do not trigger a refresh and flicker.
watch(() => JSON.stringify([keyword.value, Object.entries(filters.value).filter(([id]) => id !== columnFilter.column?.id)]), () => {
  if (columnFilter.visible && columnFilter.column) void loadColumnValues(columnFilter.column.id);
});
watch(() => props.imageId, () => hideColumnFilter());

function valueText(value: unknown, column: RecordColumn, detailed = false): string {
  return recordValueText(value, column.kind, { choice: id => choiceLabel(selectedNode.value, column, id), detailed, tr });
}

function cellText(record: AnalysisRecord, column: RecordColumn, maxLength = 120): string {
  return truncateText(valueText(record.values[column.id], column), maxLength);
}

// ── Record context menu ── The table and property views share actions to inspect, locate, and copy
// the clicked cell or whole record.
const { menu: recordMenu, openFromEvent: openRecordMenu, openBelow: openRecordMenuBelow } = useContextMenu<{ record: AnalysisRecord; columnId: string | null }>();
function onRecordContextMenu(event: MouseEvent, record: AnalysisRecord) {
  const columnId = (event.target as Element | null)?.closest<HTMLElement>('[data-column]')?.dataset.column ?? null;
  openRecordMenu(event, { record, columnId });
}
/** The ContextMenu key and Shift+F10 open the focused row's menu below it. */
function onRowKeydown(event: KeyboardEvent, record: AnalysisRecord) {
  if (!isContextMenuKey(event)) return;
  event.preventDefault();
  openRecordMenuBelow(event.currentTarget as Element, { record, columnId: null });
}
function onPropertyContextMenu(event: MouseEvent, recordId: string, columnId: string | null) {
  const record = records.value.find(candidate => candidate.recordId === recordId);
  if (record) openRecordMenu(event, { record, columnId });
}
/**
 * Copy visible headers and values as tab-delimited text for spreadsheets. tsvEscape neutralizes
 * formula prefixes and control characters.
 */
function recordTsv(record: AnalysisRecord): string {
  const node = selectedNode.value;
  const visible = tableColumns.value;
  const header = visible.length ? visible.map(column => columnLabel(node, column)) : [tr("名称")];
  const values = visible.length ? visible.map(column => valueText(record.values[column.id], column, true)) : [record.title];
  return [header, values].map(cells => cells.map(tsvEscape).join('\t')).join('\n');
}
const recordMenuEntries = computed<UiContextMenuEntry[]>(() => {
  const target = recordMenu.target;
  const node = selectedNode.value;
  if (!target || !node) return [];
  const { record } = target;
  const column = columns.value.find(candidate => candidate.id === target.columnId) ?? null;
  const recordSources = sources(record);
  const entries: UiContextMenuEntry[] = [
    { id: 'detail', label: tr("查看详情"), icon: PanelBottomOpen, hint: 'Enter', action: () => void openRecord(record.recordId) },
    {
      id: 'locate', label: tr("定位源文件"), icon: LocateFixed, disabled: props.locating || !recordSources.length,
      title: recordSources[0]?.label ?? tr("此记录未提供源文件位置"), action: () => locateRecord(record),
    },
    { kind: 'separator' },
  ];
  if (column) {
    const label = columnLabel(node, column);
    entries.push({ id: 'copy-value', label: tr("复制「{0}」", { 0: label }), icon: Copy, action: () => void copyText(valueText(record.values[column.id], column, true), label) });
  }
  entries.push({ id: 'copy-record', label: tr("复制整条记录"), icon: ClipboardList, action: () => void copyText(recordTsv(record), tr("{0} 条记录", { 0: 1 })) });
  const source = recordSources[0];
  if (source) {
    entries.push({ id: 'copy-link', label: tr("复制源文件链接"), icon: Link, action: () => void copyPending(caseLink(source.target), tr("链接")) });
  }
  return entries;
});

// ── Columns ── The toolbar button opens the column chooser; a header's menu hides that column.
const columnPickerOpen = ref(false);
const columnsButton = ref<HTMLButtonElement | null>(null);
watch(() => [selectedNode.value, presentation.value, props.imageId], () => { columnPickerOpen.value = false; });
onDeactivated(() => { columnPickerOpen.value = false; });
const { menu: headerMenu, openFromEvent: openHeaderMenu, openBelow: openHeaderMenuBelow } = useContextMenu<RecordColumn | null>();
/** The column under a header cell; null on the row number and the title fallback. */
function headerColumn(target: EventTarget | null): RecordColumn | null {
  const id = target instanceof Element ? target.closest<HTMLElement>('th[data-column]')?.dataset.column : undefined;
  return tableColumns.value.find(column => column.id === id) ?? null;
}
/** A record type without declared fields has no columns to choose. */
function onHeaderContextMenu(event: MouseEvent) {
  if (columns.value.length) openHeaderMenu(event, headerColumn(event.target));
}
function onHeaderKeydown(event: KeyboardEvent) {
  const cell = event.target instanceof Element ? event.target.closest('th') : null;
  if (!cell || !columns.value.length || !isContextMenuKey(event)) return;
  event.preventDefault();
  openHeaderMenuBelow(cell, headerColumn(cell));
}
const headerMenuEntries = computed<UiContextMenuEntry[]>(() => {
  const column = headerMenu.target;
  return compactMenuEntries<UiContextMenuEntry>([
    ...(column ? [
      { id: 'hide', label: tr("隐藏此列"), icon: EyeOff, disabled: tableColumns.value.length <= 1, title: tableColumns.value.length <= 1 ? tr("至少保留一列") : undefined, action: () => setColumnShown(column, false) },
      { kind: 'separator' as const },
    ] : []),
    { id: 'columns', label: tr("显示列…"), icon: Columns3, action: () => { columnPickerOpen.value = true; } },
    { id: 'reset', label: tr("恢复默认列"), icon: RotateCcw, disabled: !customized.value, action: resetColumns },
  ]);
});

const selectedCrumb = computed<string[]>(() => {
  const node = selectedNode.value;
  if (!node) return [];
  if (node.bcpPath) return [...node.bcpPath, nodeLabel(node)];
  // A sub-item hangs below its record type, a run below the target of its first
  // record type; categories are named through the selected node's plugin.
  const target = node.group?.resultNodeId ?? (node.kind === 'run' ? node.children[0]?.nodeId : node.nodeId);
  const label = (item: AnalysisResultNode) => {
    if (item.kind === 'class') return nodeLabels.category({ ...item, pluginId: node.pluginId });
    return node.kind === 'run' && item.kind === 'result' ? nodeLabel(node) : nodeLabel(item);
  };
  const crumb: string[] = [];
  const walk = (nodes: AnalysisResultNode[]): boolean => {
    for (const item of nodes) {
      crumb.push(label(item));
      if (item.nodeId === target) return true;
      if (walk(item.children)) return true;
      crumb.pop();
    }
    return false;
  };
  if (walk(tree.value) && node.group) crumb.push(groupLabel(node));
  return crumb;
});

/**
 * Status bar path shows evidence, target, category, and record type. In a run overview the path
 * ends with the analyzer name.
 */
const crumbLabel = computed(() => selectedCrumb.value.join(' › ') || (selectedNode.value ? nodeLabel(selectedNode.value) : ''));
const { locale } = useLocale();
const completedLabel = computed(() => {
  const completedAt = runNode.value?.completedAt;
  if (!completedAt) return '';
  const completed = new Date(completedAt);
  return Number.isNaN(completed.getTime()) ? '' : completed.toLocaleString(locale.value, { hour12: false });
});

/**
 * List declared fields first, including detail-only fields, and append undeclared values
 * afterward.
 */
const detailFields = computed<FileDetailField[]>(() => {
  const record = detail.value;
  if (!record) return [];
  const declared = detailColumns.value;
  const declaredIds = new Set(declared.map(column => column.id));
  const fields: FileDetailField[] = declared.map(column => ({
    key: column.id,
    label: columnLabel(selectedNode.value, column),
    value: valueText(record.values[column.id], column, true),
    mono: MONO_KINDS.has(column.kind),
    copyable: true,
  }));
  for (const key of Object.keys(record.values).filter(key => !declaredIds.has(key)).sort()) {
    fields.push({ key, label: key, value: recordValueText(record.values[key], null, { tr }), copyable: true });
  }
  return fields;
});

async function exportCsv(): Promise<void> {
  const node = selectedNode.value;
  if (!node || node.kind !== 'result' || exporting.value) return;
  const label = scopeLabel(node);
  const controller = new AbortController();
  exportController = controller;
  exporting.value = true;
  exportCanCancel.value = true;
  const progress = pushPersistentToast({
    title: tr("正在导出分析结果"),
    detail: tr("{0} · 正在读取记录…", { 0: label }),
    progress: 0,
    action: {
      get label() { return tr("取消"); },
      onClick: cancelExport,
    },
  });
  controller.signal.addEventListener('abort', () => {
    progress.update({ detail: tr("{0} · 正在取消…", { 0: label }), action: { get label() { return tr("取消中…"); }, onClick: () => {}, disabled: true } });
  }, { once: true });
  try {
    const count = await exportRecords(
      (items, exportColumns) => {
        const nameColumn = tr("名称");
        // Headers key the CSV rows: a label that repeats gets its column id.
        const used = new Set([nameColumn]);
        const fields = exportColumns.map(column => {
          let label = columnLabel(node, column);
          if (used.has(label)) label = `${label} (${column.id})`;
          used.add(label);
          return { id: column.id, label };
        });
        const headers = [nameColumn, ...fields.map(field => field.label)];
        return recordsToCsv(
          items.map(item => ({
            [nameColumn]: item.title,
            ...Object.fromEntries(fields.map(field => [field.label, recordCsvValue(item.values[field.id])])),
          })),
          headers,
        );
      },
      csv => {
        exportCanCancel.value = false;
        progress.update({ detail: tr("{0} · 请选择保存位置", { 0: label }), progress: 100, action: undefined });
        return saveTextWithDialog({
          title: tr("导出分析结果"),
          defaultPath: tr("分析结果-{0}.csv", { 0: sanitizeExportFilename(label) }),
          filters: [{ name: 'CSV', extensions: ['csv'] }],
          content: csv,
        });
      },
      {
        signal: controller.signal,
        onProgress: ({ loaded, total }) => progress.update({
          detail: tr("{0} · 已读取 {1} / {2} 条记录", { 0: label, 1: loaded.toLocaleString(), 2: total.toLocaleString() }),
          progress: total ? loaded / total * 100 : 100,
        }),
      },
    );
    if (count === 0) notifyInfo(tr("没有可导出的记录"), tr("请刷新分析结果后重试。"));
  } catch (error) {
    if (controller.signal.aborted) notifyInfo(tr("已取消导出"), label);
    else notifyError(tr("导出失败"), String(error));
  } finally {
    progress.dismiss();
    exportController = null;
    exportCanCancel.value = false;
    exporting.value = false;
  }
}
</script>

<style scoped src="../../../styles/data-table.css"></style>

<style scoped>
.analysis-results { height: 100%; min-height: 0; display: flex; flex-direction: column; background: var(--surface-secondary); color: var(--text-primary); container: analysis-results / inline-size; }
.result-scope { display: flex; align-items: center; gap: 8px; min-width: 0; max-width: 240px; font-size: 13px; font-weight: 600; }
.result-scope > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.result-scope > small { flex-shrink: 0; }
.result-scope > :first-child { flex-shrink: 0; color: var(--text-secondary); }
.reading-mode { flex-shrink: 0; }
.reading-mode button { gap: 6px; }
.record-search { flex: 0 1 320px; min-width: 180px; padding-right: 4px; }
.record-search.applied { border-color: color-mix(in srgb, var(--primary-color) 55%, var(--border-color)); background: color-mix(in srgb, var(--primary-color) 5%, var(--surface-secondary)); }
.record-search.applied > svg { color: var(--primary-color); opacity: 1; }
.toolbar-title { display: inline-flex; align-items: center; gap: 6px; color: var(--text-secondary); font-size: 12px; font-weight: 500; }

.records-table { table-layout: fixed; }
.records-table .numeric { text-align: right; font-variant-numeric: tabular-nums; }
.records-table .numeric .sort-header, .records-table .numeric .title-cell { justify-content: flex-end; }
.records-table td.empty { color: var(--text-secondary); }
/*
 * Use normal fill, hover, and selection feedback for deleted records. Color the text red and put a
 * strikethrough and badge on the first name.
 */
.records-table tr.deleted td { color: var(--sev-critical-fg); }
.records-table tr.deleted .title-text { text-decoration: line-through; }
.sort-header { display: flex; align-items: center; gap: 4px; width: 100%; min-width: 0; padding: 0; border: 0; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.head-inner { display: flex; align-items: center; gap: 2px; width: 100%; min-width: 0; }
.head-inner .sort-header { width: auto; flex: 1; min-width: 0; }
/*
 * Fade the column funnel in when the pointer enters the header. Keep a filled icon visible while
 * that column has active filters.
 */
.head-funnel { display: inline-grid; place-items: center; flex-shrink: 0; width: 20px; height: 20px; padding: 0; background: transparent; border: none; border-radius: var(--radius-sm); color: var(--text-secondary); cursor: pointer; opacity: 0; transition: color var(--transition-fast), background var(--transition-fast), opacity var(--transition-fast); }
thead:hover .head-funnel { opacity: 0.55; }
.head-funnel:hover { color: var(--primary-color); background: var(--hover-bg); opacity: 1; }
.head-funnel:focus-visible { outline: 2px solid var(--primary-color); outline-offset: -2px; opacity: 1; }
.head-funnel.active, thead:hover .head-funnel.active { color: var(--primary-color); background: var(--sidebar-active-bg); opacity: 1; }
.head-funnel.active svg { fill: currentColor; }
/* Clicking the toolbar's filter summary clears all column filters. */
.filter-chip { gap: 4px; color: var(--primary-color); }
.filter-chip > span { max-width: 160px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sort-header > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sort-header > svg { flex-shrink: 0; color: var(--text-secondary); opacity: 0.6; }
th[aria-sort='ascending'] .sort-header > svg, th[aria-sort='descending'] .sort-header > svg { color: var(--primary-color); opacity: 1; }
.sort-header:hover > svg { opacity: 1; }
.sort-header:focus-visible { outline: 2px solid var(--primary-color); outline-offset: 2px; }
.title-cell { display: flex; align-items: center; gap: 6px; min-width: 0; }
.title-cell .ui-badge { flex-shrink: 0; }
.title-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.records-table td.mono { font-family: var(--font-mono); font-size: 12px; }
.source-files { display: flex; flex-direction: column; align-items: flex-start; gap: 8px; }
.source-file { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 8px; max-width: 100%; }
.source-file .ui-btn { max-width: 100%; height: auto; text-align: left; }
.source-file .ui-btn span { overflow-wrap: anywhere; white-space: normal; }
.source-note { color: var(--text-secondary); font-size: 11px; }
.source-missing { margin: 0; color: var(--text-secondary); font-size: 12px; }
.records-table th { overflow: hidden; text-overflow: ellipsis; }
.records-table tr { cursor: pointer; }
.records-table .row-number { text-align: right; font-variant-numeric: tabular-nums; }
.records-table td.row-number { color: var(--text-secondary); font-size: 12px; }

/* The records fill the page; the open record's details sit below them and the status bar at the
   foot. The table keeps at least 120px however tall the dock gets. */
.results-body { position: relative; display: flex; flex-direction: column; flex: 1; min-height: 0; }
.detail-media { display: flex; flex-direction: column; gap: 12px; }
.result-table { flex: 1; min-width: 0; min-height: 120px; display: flex; flex-direction: column; container: analysis-records / inline-size; }
.table-scroll { flex: 1; min-height: 0; overflow: auto; }
.table-scroll.sheet { background: var(--surface-primary); }
.state-box { flex: 1; min-height: 180px; overflow-wrap: anywhere; }
.state-box.error { color: var(--sev-critical-fg); }
.state-box.error .ui-empty-icon { background: var(--sev-critical-bg); color: var(--sev-critical-fg); }

.table-footer { padding-right: 10px; }
.footer-crumb { display: inline-flex; align-items: center; gap: 4px; min-width: 0; max-width: 55%; overflow: hidden; color: var(--text-primary); font-weight: 500; white-space: nowrap; }
.footer-crumb > svg { flex-shrink: 0; color: var(--primary-color); }
.footer-crumb > span { overflow: hidden; text-overflow: ellipsis; }
.pager { display: flex; align-items: center; gap: 2px; margin-left: auto; white-space: nowrap; }
.pager .mono { min-width: 56px; padding: 0 4px; color: var(--text-primary); text-align: center; font-variant-numeric: tabular-nums; }

@container analysis-results (max-width: 760px) {
  .footer-completed { display: none; }
  .result-scope { max-width: 140px; }
  .record-search { flex: 1; }
  .results-toolbar.records .ui-toolbar-actions { width: 100%; }
}
</style>
