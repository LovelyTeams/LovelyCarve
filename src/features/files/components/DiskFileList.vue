<template>
  <div class="disk-file-list">
    <FileListToolbar :stack="stack" :current-directory-path="currentDirectoryPath" :loading="loading"
      :docked-preview-visible="dockedPreviewVisible" :preview-detached="previewDetached" :preview-placement="previewPlacement"
      v-model:tree-visible="treeVisible" v-model:search-keyword="searchKeyword"
      @go-up="goUp" @go-to="goTo" @copy-path="copyCurrentPath" @search-input="onSearchKeywordInput"
      @clear-search="clearSearchKeyword" @refresh="refresh" @toggle-preview="togglePreview"
    />

    <div v-if="indexOnly" class="ui-alert info offline-notice" role="status"><CircleAlert :size="16" /><span>{{ tr("离线索引：源镜像不可用") }}</span></div>

    <!--
      The directory tree, list, and preview share a grid. Put preview to the right of the list or
      below it, always leaving the tree full-height on the left. Changing layout moves grid areas
      without reopening files.
    -->
    <div ref="bodyRef" class="body" :class="{ 'preview-bottom': previewPlacement === 'bottom' }" @mouseup="onBodyMouseUp">
      <UiTransition kind="horizontal"><DiskFileTree
        :key="imageId + ':' + (volumeRevision ?? '')"
        v-show="treeVisible"
        class="file-tree-area"
        :image-id="imageId"
        :path-stack="stack"
        :exportable="!indexOnly"
        @navigate="onTreeNavigate"
        @open-file="onTreeOpenFile"
        @export="onTreeExport"
      /></UiTransition>
      <div class="right-area">
        <FileFilterBar
          :deepsearch="deepsearch" :index-only="indexOnly"
          :chips="filterChips" :hide-empty-dirs="emptyDirsHidden"
          :selection="exportSelection"
          v-model:columns-open="columnsOpen"
          @scope="setScope"
          @edit-filter="editColumnFilter" @remove-filter="clearColumnFilter" @show-empty-dirs="hideEmptyDirs = false"
          @clear-all="clearListConditions" @export-file="exportSelectedFile(activeRow, checkedFiles)"
          @export-directory="exportSelectedDir(activeRow, checkedDirs)"
        />

        <div class="content-row">
          <div class="left-col">
            <FileListTable
              :visible-columns="visibleColumns" :visible-items="visibleItems" :row-count="filteredEntries.length"
              :loading="loading" :filtered="listFiltered" :error="error" :deepsearch="deepsearch" :current-directory-path="currentDirectoryPath"
              :sort-busy-key="sortBusyKey" :sort-key="sortKey" :sort-dir="sortDir"
              :header-checked="headerChecked" :header-indeterminate="headerIndeterminate"
              :padding-top="paddingTop" :padding-bottom="paddingBottom" :selected-key="selectedKey" :checked-ids="checkedIds"
              :dir-counts="dirCounts" :digest-cache="digestCache" :ftype-cache="ftypeCache" :marquee-rect="marqueeRect"
              :full-path-of="fullPathOf" :tag-of-node="tagOfNode" :is-column-filtered="isColumnFiltered" :filter-summary-of="filterSummaryOf"
              @container-change="tableWrapRef = $event" @marquee-start="onMarqueeMouseDown" @keydown="onTableKeydown"
              @toggle-all="toggleAll" @sort="cycleSort" @filter="toggleFilterPopover" @row-click="onRowClick"
              @row-double-click="onRowDblClick" @row-mouse-down="onRowMouseDown" @context-menu="onRowContextMenu"
              @background-menu="onListBackgroundMenu" @header-menu="onHeaderContextMenu"
              @check-click="onCheckClick" @clear-filters="resetListView" @retry="refresh"
            />
          </div>

          <FileColumnSettings :open="columnsOpen" :columns="COLUMNS" :column-visible="columnVisible" @toggle="toggleColumn" />
        </div>

        <FileListFooter :deepsearch="deepsearch" :flat-total="flatTotal" :flat-truncated="flatTruncated" :flat-unreadable="flatUnreadable"
          :index-only="indexOnly" :matching="serverNarrowed"
          :directory-total="directoryTotal" :directory-cursor="directoryCursor" :loaded-count="entries.length"
          :displayed-count="filteredEntries.length" :snapshot-status="snapshotStatus"
          :checked-stats="checkedStats" @clear-checked="clearChecked"
        />

      </div>
      <UiTransition :kind="previewPlacement === 'bottom' ? 'collapse' : 'dock'">
      <FilePreviewDock v-if="dockedPreviewVisible" class="file-preview-area" :name="tr('文件预览')" :opening="previewOpening" :can-detach="!!activePreview"
        :placement="previewPlacement" :limit="previewLimit" can-move :move-locked="narrowWorkspace"
        @detach="detachPreview" @close="previewVisible = false" @move="setPlacementPreference">
        <template v-if="previewTabList.length" #tabs>
          <FilePreviewTabs :tabs="previewTabList" :active-id="activePreview?.id ?? null"
            @activate="previewTabs.activate" @close="previewTabs.close" @pin="previewTabs.pin"
            @close-others="previewTabs.closeOthers" @close-all="previewTabs.closeAll"
            @reveal="revealPreviewTab" @copy-path="copyPreviewTabPath" />
        </template>
        <!--
          Keep recent previews mounted but hidden below the current file. Returning to one
          restores its view, search state, and scroll position immediately.
        -->
        <div v-if="activePreview" ref="previewStack" class="preview-stack">
          <div v-for="tab in mountedPreviewTabs" :key="tab.id" class="preview-instance" :class="{ active: tab.id === activePreview.id }"
            :data-preview-tab="tab.id" :inert="tab.id !== activePreview.id || undefined" :aria-hidden="tab.id !== activePreview.id || undefined">
            <DiskFileDetail
              :ref="instance => registerPreview(tab.id, instance)"
              :image-id="imageId"
              :node="tab.node"
              :index-only="indexOnly"
              :reading-state="tab.readingState"
              :focus-target="tab.focus ?? undefined"
              :full-path="tab.fullPath"
              :digest="digestCache.get(tab.node.id)"
              :ident="ftypeCache.get(tab.node.id) ?? null"
              @identified="onDetailIdentified"
            />
          </div>
        </div>
        <div v-else class="ui-empty preview-empty"><span class="ui-empty-icon accent"><component :is="previewPlacement === 'bottom' ? PanelBottomOpen : PanelRightOpen" :size="26" /></span><p class="ui-empty-title">{{ tr("选择文件，即刻预览") }}</p></div>
      </FilePreviewDock>
      </UiTransition>
    </div>

    <DiskRowContextMenu
      v-model:open="rowMenu.open"
      :x="rowMenu.x"
      :y="rowMenu.y"
      :node="rowMenu.target?.node ?? null"
      :scope="rowMenu.target?.scope ?? 'row'"
      :summary="targetSummary"
      :index-only="!!indexOnly"
      :can-return-to-original-dir="canReturnToOriginalDir"
      :can-plugin-task="canPluginTask"
      :mount="rowMount"
      :hash-options="HASH_MENU_OPTIONS"
      @tag-pick="onTagPick"
      @open-node="onMenuOpenNode"
      @show-detail="onShowDetail"
      @open-as-evidence="onOpenAsEvidence"
      @preview-checked="onPreviewChecked"
      @return-to-original-dir="onReturnToOriginalDir"
      @toggle-mount="onToggleRowMount"
      @export-file="onExportFile"
      @export-dir="onExportDir"
      @compute-hash="onComputeHash"
      @identify-type="onIdentifyType"
      @plugin-task="onPluginTask"
      @copy-names="onCopyNames"
      @copy-paths="onCopyPaths"
      @copy-link="onCopyLink"
      @copy-forensic="onCopyForensic"
    />

    <FileListBackgroundMenu
      v-model:open="listMenu.open"
      :x="listMenu.x"
      :y="listMenu.y"
      :directory-name="currentDirectory?.name ?? '/'"
      :row-count="filteredEntries.length"
      :at-root="stack.length <= 1"
      :loading="loading"
      :all-checked="headerChecked"
      :checked-count="checkedStats.count"
      :recursive="deepsearch"
      :hide-empty-dirs="hideEmptyDirs"
      :index-only="!!indexOnly"
      @go-up="goUp"
      @refresh="refresh"
      @toggle-all="toggleAll"
      @clear-checked="clearChecked"
      @set-recursive="setScope($event ? 'recursive' : 'directory')"
      @set-hide-empty="hideEmptyDirs = $event"
      @show-columns="columnsOpen = true"
      @copy-path="copyCurrentPath"
      @export-directory="exportCurrentDirectory"
    />

    <FileColumnMenu
      v-model:open="headerMenu.open"
      :x="headerMenu.x"
      :y="headerMenu.y"
      :column="headerMenuColumn"
      :sort-key="sortKey"
      :sort-dir="sortDir"
      :sortable="headerMenuSortable"
      :filterable="headerMenuFilterable"
      :filtered="!!headerMenuColumn && isColumnFiltered(headerMenuColumn.key)"
      :visible-count="visibleColumns.length"
      @sort="sortHeaderMenuColumn"
      @filter="filterHeaderMenuColumn"
      @hide="headerMenuColumn && toggleColumn(headerMenuColumn.key)"
      @show-columns="columnsOpen = true"
      @reset-columns="resetColumns"
    />

    <PluginTaskDialog
      :visible="pluginTaskDialog.visible"
      :image-id="imageId"
      :node-id="pluginTaskDialog.node?.id ?? null"
      :file-name="pluginTaskDialog.node?.name ?? ''"
      @close="pluginTaskDialog.visible = false"
    />

    <FileColumnFilterPopover :controls="fileFilters" />

    <ExportModePicker :open="modePickerOpen" @choose="chooseExportMode" />

  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import UiTransition from '../../../components/ui/UiTransition.vue';
import { ref, computed, watch, reactive, shallowRef, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, onScopeDispose } from 'vue';
import { menuPointBelow } from '../../../composables/useContextMenu';
import { type FsTypeIdent, type StoredDigest } from '../../../lib/ipc/fs/derived';
import {
  PanelBottomOpen,
  PanelRightOpen,
  CircleAlert,
} from 'lucide-vue-next';
import DiskFileDetail from '../../preview/components/DiskFileDetail.vue';
import FilePreviewDock, { type FilePreviewPlacement } from '../../preview/components/FilePreviewDock.vue';
import FilePreviewTabs from './FilePreviewTabs.vue';
import { useFilePreviewBridge } from '../composables/useFilePreviewBridge';
import { useFilePreviewTabs } from '../composables/useFilePreviewTabs';
import { PREVIEW_BATCH_LIMIT } from '../model/previewTabs';
import { copyText } from '../../../composables/clipboard';
import type { FilePreviewReadingState } from '../../../lib/models/filePreviewReadingState';
import { useFileRowMenu } from '../composables/useFileRowMenu';
import DiskFileTree from './DiskFileTree.vue';
import FileFilterBar from './FileFilterBar.vue';
import FileListTable from './FileListTable.vue';
import FileListFooter from './FileListFooter.vue';
import FileListToolbar from './FileListToolbar.vue';
import FileColumnSettings from './FileColumnSettings.vue';
import DiskRowContextMenu from './DiskRowContextMenu.vue';
import { openNestedEvidence } from '../composables/nestedEvidence';
import FileListBackgroundMenu from './FileListBackgroundMenu.vue';
import FileColumnMenu from './FileColumnMenu.vue';
import PluginTaskDialog from '../../tasks/components/PluginTaskDialog.vue';
import ExportModePicker from './ExportModePicker.vue';
import { useFileExports } from '../composables/useFileExports';
import { projectFileRows } from '../model/clientRows';
import { activeFilterChips } from '../model/filterChips';
import { notifyError, notifyInfo } from '../../../composables/useToast';
import { type FileTag } from '../model/tags';
import { useFileTags } from '../composables/useFileTags';
import { useEmptyDirFilter } from '../composables/useEmptyDirFilter';
import {
  COLUMNS,
  DEFAULT_VISIBLE,
  formatBytes,
  pathFromStack,
  rowKeyOf,
  type DiskFsNode,
} from '../model/model';
import {
  FLAT_PREFETCH_ROWS,
  FLAT_SERVER_FILTER_COLUMNS,
  buildFlatFilter,
  flatSortColumn,
} from '../model/flatQuery';
import { useFileFilters } from '../composables/useFileFilters';
import FileColumnFilterPopover from './FileColumnFilterPopover.vue';
import { useMarqueeSelection } from '../composables/useMarqueeSelection';
import { useVolumeSnapshotStatus } from '../composables/useVolumeSnapshotStatus';
import { useUiPreferences } from '../../../composables/useUiPreferences';
import { useReadonlyMountSupport } from '../../../composables/useReadonlyMountSupport';
import { useDirectoryQuery } from '../composables/useDirectoryQuery';
import { useFlatFileQuery } from '../composables/useFlatFileQuery';
import { useDirectoryMetadata } from '../composables/useDirectoryMetadata';
import { useFileDerivedData } from '../composables/useFileDerivedData';
import { useFileDerivedActions } from '../composables/useFileDerivedActions';
import { useFileSelection } from '../composables/useFileSelection';
import { useFileActions } from '../composables/useFileActions';
import { useFileBrowseMode } from '../composables/useFileBrowseMode';
import { useFileTableViewport } from '../composables/useFileTableViewport';
import { useFileNavigation } from '../composables/useFileNavigation';
import { useFileTableKeyboard } from '../composables/useFileTableKeyboard';
import { useReadonlyMountActions } from '../composables/useReadonlyMountActions';
import { HASH_MENU_OPTIONS } from '../model/derivedData';
import type { FileByteFocus } from '../model/navigation';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

type FsNode = DiskFsNode;

// Keep the component name stable for AppShell's KeepAlive. Switching to image information and back
// preserves the navigation stack, scroll position, and checked rows. Explicit naming also helps
// identify it in devtools.
defineOptions({ name: 'DiskFileList' });

const props = defineProps<{ imageId: ImageId; indexOnly?: boolean; volumeRevision?: string; activatePreview?: (imageId: ImageId) => boolean }>();
const { mountTarget, mountFolderRoot } = useUiPreferences();

const {
  modePickerOpen,
  chooseExportMode,
  exportFile: exportSelectedFile,
  exportDir: exportSelectedDir,
} = useFileExports({
  imageId: () => props.imageId,
  formatBytes,
});

// Use shallowRef for directories that can contain hundreds of thousands of entries. Deep proxies
// add overhead when filtering and sorting. Updates replace the array, including flat-view appends
// by concatenation, so shallow tracking is sufficient.
const entries = shallowRef<FsNode[]>([]);

const loading = ref(false);
const error = ref<string | null>(null);
// Use each row's unique rowKey for the single-selection cursor. In flat view, hard links appear
// once per file and parent edge and can share one MFT record ID. Keying selection by ID would
// highlight all linked rows at once. Directory browsing can fall back to ID because each node is
// represented once.
const selection = useFileSelection({ rows: () => filteredEntries.value, marqueeJustEnded: () => marqueeJustEnded() });
const { selectedKey, checkedIds, headerChecked, headerIndeterminate, toggleAll, onCheckClick,
  checkedFiles, checkedDirs, checkedStats, clearChecked } = selection;
// Share the Hide Empty Folders preference with the tree. Cache whether each displayed folder's
// subtree contains no files, keyed by node ID. Fall back to dirCounts===0 until a subtree result is
// present.
const { hideEmptyDirs } = useEmptyDirFilter();

// ── Preview tabs ──
// Open several files from the same evidence item. Single-click uses a temporary italic preview tab
// and the next single-click replaces it. Double-click, Enter, or Preview keeps the tab open.
// Navigation leaves open tabs available, and each evidence item remembers its own set.
const previewInstances = new Map<string, { getReadingState: () => FilePreviewReadingState }>();
const previewTabs = useFilePreviewTabs({
  imageId: () => props.imageId,
  readingStateOf: id => previewInstances.get(id)?.getReadingState(),
});
const { tabs: previewTabList, active: activePreview, mounted: mountedPreviewTabs } = previewTabs;
function registerPreview(id: string, instance: unknown) {
  const viewer = instance as { getReadingState?: () => FilePreviewReadingState } | null;
  if (typeof viewer?.getReadingState === 'function') previewInstances.set(id, viewer as { getReadingState: () => FilePreviewReadingState });
  else previewInstances.delete(id);
}
const previewVisible = ref(false);
/** The file in the active preview tab. Assigning a node shows it in the preview
 *  slot (or its open tab) and the preview; null means the list moved away from
 *  its cursor row, which only lets a directory in the preview slot go. */
const detailNode = computed<FsNode | null>({
  get: () => activePreview.value?.node ?? null,
  set: node => {
    if (!node) {
      previewTabs.release();
      return;
    }
    previewTabs.show({ node, fullPath: fullPathOf(node) });
    previewVisible.value = true;
  },
});
const detailFocus = computed<FileByteFocus | null>({
  get: () => activePreview.value?.focus ?? null,
  set: focus => previewTabs.setFocus(focus),
});
/** Double click, Enter or the menu: the file stays open when another one is clicked. */
function keepOpen(node: FsNode) {
  previewTabs.show({ node, fullPath: fullPathOf(node), pin: true });
  previewVisible.value = true;
}
const treeVisible = ref(true);
const columnsOpen = ref(false);
const activeRow = computed(() => {
  const list = filteredEntries.value;
  return list[selectedIndexIn(list)] ?? null;
});
const { previewOpening, previewDetached, dockedPreviewVisible, togglePreview: togglePreviewVisibility, detachPreview, onDetailIdentified } = useFilePreviewBridge({
  indexOnly: () => props.indexOnly === true,
  imageId: () => props.imageId, activate: imageId => props.activatePreview?.(imageId) ?? true,
  node: () => activePreview.value?.node ?? null,
  focusTarget: () => activePreview.value?.focus ?? null,
  fullPath: () => activePreview.value?.fullPath ?? '',
  visible: previewVisible,
  restore: (node, focus, readingState) => previewTabs.show({ node, fullPath: fullPathOf(node), focus, readingState }),
  snapshotReadingState: () => {
    const tab = activePreview.value;
    return tab ? previewInstances.get(tab.id)?.getReadingState() ?? tab.readingState : undefined;
  },
  digest: nodeId => digestCache.get(nodeId), ident: nodeId => ftypeCache.get(nodeId),
  identified: (imageId, nodeId, ident) => {
    ftypeCache.set(nodeId, ident);
    columnVisible.ftype = true;
    persistFtypes(imageId, { [nodeId]: ident });
  },
});
function togglePreview() {
  // Opening the preview explicitly shows the current cursor row, including directories.
  if (!previewDetached.value && !previewVisible.value && activeRow.value) previewTabs.show({ node: activeRow.value, fullPath: fullPathOf(activeRow.value) });
  togglePreviewVisibility();
}
// Hiding the preview unmounts its viewers: their tabs keep the reading context.
watch(dockedPreviewVisible, (visible, wasVisible) => { if (wasVisible && !visible) previewTabs.captureAll(); });
// A hidden viewer must not keep playing.
const previewStack = ref<HTMLElement | null>(null);
watch(() => activePreview.value?.id, () => {
  void nextTick(() => {
    for (const media of previewStack.value?.querySelectorAll<HTMLMediaElement>('.preview-instance:not(.active) :is(video, audio)') ?? []) media.pause();
  });
});

/** Opening one file of the list beside another keeps the list out of the way:
 *  below it in a narrow workspace, or wherever the user put it. */
const PLACEMENT_KEY = 'lovelycarve-preview-placement';
const placementPreference = ref<FilePreviewPlacement>((() => {
  try { return localStorage.getItem(PLACEMENT_KEY) === 'bottom' ? 'bottom' : 'right'; }
  catch { return 'right'; }
})());
function setPlacementPreference(placement: FilePreviewPlacement) {
  placementPreference.value = placement;
  try { localStorage.setItem(PLACEMENT_KEY, placement); }
  catch { /* Keep the choice for this session. */ }
}
/** Beside the list the preview needs the tree and the default columns (880px) plus its own 320px. */
const SIDE_BY_SIDE_MIN_WIDTH = 1200;
/** Below the list, the list keeps its filter bar, header, a few rows and its footer. */
const LIST_MIN_HEIGHT = 240;
const bodyRef = ref<HTMLElement | null>(null);
const workspaceSize = ref({ width: 0, height: 0 });
const narrowWorkspace = computed(() => workspaceSize.value.width > 0 && workspaceSize.value.width <= SIDE_BY_SIDE_MIN_WIDTH);
const previewPlacement = computed<FilePreviewPlacement>(() => narrowWorkspace.value ? 'bottom' : placementPreference.value);
const previewLimit = computed(() => {
  const { width, height } = workspaceSize.value;
  if (!width || !height) return undefined;
  return previewPlacement.value === 'bottom' ? height - LIST_MIN_HEIGHT : Math.min(width * 0.4, width - 880);
});
let bodyObserver: ResizeObserver | undefined;
onMounted(() => {
  if (typeof ResizeObserver === 'undefined' || !bodyRef.value) return;
  bodyObserver = new ResizeObserver(([entry]) => {
    if (!entry) return;
    workspaceSize.value = { width: Math.round(entry.contentRect.width), height: Math.round(entry.contentRect.height) };
  });
  bodyObserver.observe(bodyRef.value);
});
onUnmounted(() => bodyObserver?.disconnect());
let loadGeneration = 0;
const navigation = useFileNavigation({
  imageId: () => props.imageId, loadGeneration: () => loadGeneration,
  entries, selectedKey, detailNode, detailFocus, previewVisible, error,
  filteredRows: () => filteredEntries.value,
  container: () => tableWrapRef.value,
  scrollToRow: index => scrollRowIntoView(index),
  rebasePath: () => rebasePathFilterToStack(), loadCurrent: () => loadCurrent(),
  prepareLocate: () => { closeDeepSearch(); browseMode.consumeReload(); clearAllFilters(); hideFilterPopover(); },
});
const { stack, currentDirectoryPath, pendingRestore, directoryTargetId, onTreeNavigate, onTreeOpenFile,
  openFileByNodeId, openFileBySource, onActivate, withinActivateCooldown, goUp, goTo } = navigation;

const derivedData = useFileDerivedData({
  imageId: () => props.imageId,
  queryGeneration: () => loadGeneration,
  revealTypeColumn: () => { columnVisible.ftype = true; },
});
const { digestCache, ftypeCache, hydrateDigests, hydrateFtypes, persistDigests, persistFtypes } = derivedData;
const { digestCheckedFiles, identifyCheckedFiles } = useFileDerivedActions({
  imageId: () => props.imageId,
  data: derivedData,
  revealColumns: keys => { for (const key of keys) columnVisible[key] = true; },
});
const { tagOf, setTag, hydrateTagsForNodes, resetHydration } = useFileTags();
const { rowMenu, listMenu, headerMenu, anyMenuOpen, hideMenus, showRowMenu, onRowContextMenu, showListMenu, showHeaderMenu } = useFileRowMenu({
  selectedKey, previewVisible, isChecked: id => checkedIds.value.has(id),
  filterVisible: () => filterPopover.visible, closeFilter: () => hideFilterPopover(),
  exportModeOpen: () => modePickerOpen.value, cancelExportMode: () => chooseExportMode(null),
  hasChecked: () => checkedIds.value.size > 0, clearChecked,
  refreshMounts: () => refreshReadonlyMounts(),
});

function hydrateDerivedForNodes(nodes: FsNode[], gen: number) {
  void hydrateDigests(nodes, gen);
  void hydrateFtypes(nodes, gen);
  void hydrateTagsForNodes(
    props.imageId,
    nodes.map(node => node.id),
  );
}

function tagOfNode(n: FsNode): FileTag | undefined {
  return tagOf(props.imageId, n.id);
}

// ── Flat file view (`deepsearch` / `allowAllFiles`) ──
// Enable recursive flattening below the current node using the frontend deepsearch and backend
// allowAllFiles flags. The server runs keyword, column filtering, and sorting over the index and
// returns each page and its total. Virtual scrolling fetches pages on demand instead of loading the
// whole subtree. Directories stay in the tree and breadcrumbs.
const browseMode = useFileBrowseMode({
  filters: () => filters, effectiveFilters: () => effectiveFilters,
  rebasePath: () => rebasePathFilterToStack(), loadCurrent,
});
const { deepsearch, searchKeyword, appliedKeyword, toggleDeepsearch, onSearchKeywordInput,
  clearSearchKeyword, closeDeepSearch } = browseMode;

/**
 * Choose the current directory for directory browsing or its whole subtree for flat view. Keyword
 * search already spans subdirectories. Returning to the current directory clears the keyword.
 */
function setScope(mode: 'directory' | 'recursive') {
  if (mode === 'recursive') {
    if (!deepsearch.value) toggleDeepsearch();
    return;
  }
  if (searchKeyword.value || appliedKeyword.value) clearSearchKeyword();
  if (deepsearch.value) toggleDeepsearch();
}

const { activeCase, snapshotStatus } = useVolumeSnapshotStatus({
  imageId: () => props.imageId,
  stack,
});

const currentDirectory = computed(() => stack.value[stack.value.length - 1]);

/** Open a directory from its menu by navigating into it. */
function onMenuOpenNode() {
  const node = rowMenu.target?.node;
  if (node?.kind === 'dir') onActivate(node);
}

// If a case opens after the image was loaded, save digests from the session because earlier
// persistence had no case destination. Hydrate any saved digests and types for current rows. Listen
// separately for case switches because the imageId watcher does not rerun when the image is
// unchanged.
watch(
  () => activeCase.value?.id ?? null,
  (caseId, previousCaseId) => {
    navigation.invalidateLocate();
    // Another case: the files kept open for its evidence no longer apply.
    if (previousCaseId && caseId !== previousCaseId) previewTabs.reset();
    if (!caseId) return;
    if (digestCache.size > 0) {
      const entries: Record<string, StoredDigest> = {};
      for (const [nodeId, digest] of digestCache) entries[nodeId] = digest;
      persistDigests(props.imageId, entries);
    }
    derivedData.clearHydration();
    void hydrateDigests(entries.value, loadGeneration);
    // After switching cases, persist session type findings into the new case and hydrate its
    // previously saved results.
    if (ftypeCache.size > 0) {
      const entries: Record<string, FsTypeIdent> = {};
      for (const [nodeId, ident] of ftypeCache) entries[nodeId] = ident;
      persistFtypes(props.imageId, entries);
    }
    void hydrateFtypes(entries.value, loadGeneration);
    // On a case switch, invalidate tag hydration and reload only the visible nodes. Reconcile local
    // changes with incremental upserts so unhydrated case tags are preserved.
    resetHydration();
    void hydrateTagsForNodes(
      props.imageId,
      entries.value.map(node => node.id),
      true,
    );
  },
);

defineExpose({ openFileByNodeId, openFileBySource, imageId: computed(() => props.imageId) });

const columnVisible = reactive<Record<string, boolean>>(
  Object.fromEntries(COLUMNS.map(c => [c.key, DEFAULT_VISIBLE.has(c.key)])),
);

const fileFilters = useFileFilters({
  imageId: () => props.imageId, entries, stack, flatMode: deepsearch, loading,
  container: () => tableWrapRef.value, fullPathOf, loadCurrent, closeRowMenu: hideMenus,
});
const { filters, effectiveFilters, sizeFilter, timeFilters, activeTimeFilterKeys, appliedSizePredicate, matchesTimeFilter,
  resetSizeFilter, resetTimeFilter, activeFilterCount, isColumnFiltered, filterSummaryOf, clearAllFilters, clearColumnFilter,
  filterPopover, toggleFilterPopover, hideFilterPopover,
  rebasePathFilterToStack, resolveAbsoluteDirStack, invalidatePathLevels, invalidatePathFollow } = fileFilters;

// Show one chip per active column filter. Click a chip to edit it in the same popover used by the
// column funnel.
const filterChips = computed(() => activeFilterChips({ isFiltered: isColumnFiltered, summaryOf: filterSummaryOf }, tr));
function editColumnFilter(event: MouseEvent, key: string) {
  const column = COLUMNS.find(c => c.key === key);
  if (column) toggleFilterPopover(event, column);
}
/**
 * Clear All removes column filters and turns off Hide Empty Folders when it appears as an active
 * condition. Keep a remembered preference that is not shown in the filter bar.
 */
function clearListConditions() {
  if (emptyDirsHidden.value) hideEmptyDirs.value = false;
  clearAllFilters();
}
/** Clear Filters in an empty state also clears the keyword and restores the full list. */
function resetListView() {
  clearListConditions();
  if (searchKeyword.value || appliedKeyword.value) clearSearchKeyword();
}
// Hide Empty Folders applies only to non-root directory browsing. Flat view already lists files
// only, so count it as a condition only when it applies.
const emptyDirsHidden = computed(() => hideEmptyDirs.value && stack.value.length > 1 && !deepsearch.value);
// If any condition restricts the list, an empty result means no matches. A server-filtered empty
// page also has zero loaded rows, so the loaded count alone cannot determine the empty state.
const listFiltered = computed(() => activeFilterCount.value > 0 || Boolean(appliedKeyword.value) || emptyDirsHidden.value);

const sortKey = ref<string | null>(null);
const sortDir = ref<'asc' | 'desc'>('asc');

const visibleColumns = computed(() => COLUMNS.filter(c => columnVisible[c.key]));

async function loadCurrent() {
  if (!props.imageId) {
    entries.value = [];
    return;
  }
  loadGeneration += 1;
  // Any load, including navigation, refresh, or evidence switch, invalidates a pending path-follow
  // request. Otherwise slow results could restore stale breadcrumbs after the user navigates. The
  // path-follow flow calls loadCurrent only as its final step, so incrementing the generation there
  // is safe.
  invalidatePathFollow();
  const gen = loadGeneration;
  const parentId = stack.value[stack.value.length - 1].id;
  loading.value = true;
  error.value = null;
  selection.reset();
  // Cancel active drag selections. Loading replaces rows and clears checks, so another mousemove
  // using the old anchor could accidentally recheck new rows.
  cancelMarquee();
  detailNode.value = null;
  // Close context menus during a reload. Their actions refer to the previous list's nodes.
  hideMenus();
  directoryMetadata.clear();
  directoryCursor.value = null;
  try {
    if (deepsearch.value) {
      await loadFlatFirstPage(parentId, gen);
    } else {
      const targetId = directoryTargetId.value ?? pendingRestore.value?.childId;
      directoryTargetId.value = null;
      await loadDirectoryFirstPage(parentId, gen, { targetId, scrollTop: pendingRestore.value?.scrollTop });

    }
  } catch (e) {
    if (gen !== loadGeneration) return;
    error.value = String(e);
    entries.value = [];
  } finally {
    if (gen === loadGeneration) {
      loading.value = false;
      sortBusyKey.value = null;
    }
  }
}

// Derived fields (hashes, tags, identified types), path filters and client-only
// sort keys require the complete directory: fetch bounded pages before applying
// those legacy predicates. "Hide empty directories" is judged by the backend
// from the volume snapshot, so the server-paged list keeps paging with it on.
const directoryClientFilter = computed(() => Boolean(effectiveFilters.path?.trim())
  || Object.entries(effectiveFilters).some(([key, value]) => value && !FLAT_SERVER_FILTER_COLUMNS.has(key))
  || Boolean(sortKey.value && !flatSortColumn(sortKey.value)));
// For backend-filtered pages, the total already counts matches and the footer uses the matching
// count. For client-side filters, the response contains the directory and the footer reports the
// separate displayed count.
const serverNarrowed = computed(() => deepsearch.value
  ? activeFilterCount.value > 0 || Boolean(appliedKeyword.value)
  : !directoryClientFilter.value && activeFilterCount.value > 0);
const directoryRequest = computed(() => directoryClientFilter.value ? {} : {
  filter: buildFlatRequest().filter,
  sort: flatSortColumn(sortKey.value), descending: sortDir.value === 'desc',
  ...(hideEmptyDirs.value ? { hideEmptyDirs: true } : {}),
});
const directoryRequestSignature = computed(() => JSON.stringify({
  request: directoryRequest.value, client: directoryClientFilter.value,
  filters: effectiveFilters, hideEmpty: hideEmptyDirs.value,
}));

// ── Flat-view page loading ──

/**
 * Server request for flat view: keyword, structured column filters, sort field, and direction.
 */
function buildFlatRequest() {
  return {
    keyword: appliedKeyword.value || null,
    filter: buildFlatFilter({
      keyword: '',
      columnFilters: effectiveFilters,
      sizeFilter,
      timeFilters,
    }),
    sort: flatSortColumn(sortKey.value),
    sortdesc: sortDir.value === 'desc',
  };
}

// Changing keyword, filters, or sort invalidates loaded pages and starts again at the first page.
const flatRequestSignature = computed(() => JSON.stringify(buildFlatRequest()));

/**
 * Prefix paths relative to the query root with breadcrumbs to obtain the same absolute path as
 * directory browsing. Include the global row index in the row key because hard links can share a
 * node ID.
 */
const directoryMetadata = useDirectoryMetadata({ imageId: () => props.imageId, generation: () => loadGeneration });
const { dirCounts, emptySubtree, fetchEmptySubtrees } = directoryMetadata;
const directoryQuery = useDirectoryQuery({
  imageId: () => props.imageId,
  parentId: () => stack.value.at(-1)!.id,
  generation: () => loadGeneration,
  enabled: () => !deepsearch.value,
  query: () => directoryRequest.value,
  signature: () => directoryRequestSignature.value,
  clientFilter: () => directoryClientFilter.value,
  entries, loading,
  hydrated: hydrateDerivedForNodes,
  firstPageLoaded: async (nodes, generation) => { if (hideEmptyDirs.value && directoryClientFilter.value) await fetchEmptySubtrees(nodes, generation); },
  beforeAppend: () => viewport.beforeAppend(),
  wantedThrough: () => range.value.end + FLAT_PREFETCH_ROWS,
});
const { directoryTotal, directoryCursor, loadDirectoryFirstPage } = directoryQuery;
const flatQuery = useFlatFileQuery({
  imageId: () => props.imageId,
  parentId: () => stack.value.at(-1)!.id,
  pathPrefix: () => currentDirectoryPath.value === '/' ? '' : currentDirectoryPath.value,
  generation: () => loadGeneration,
  enabled: () => deepsearch.value,
  request: buildFlatRequest,
  signature: () => flatRequestSignature.value,
  entries, loading,
  hydrated: hydrateDerivedForNodes,
  beforeAppend: () => viewport.beforeAppend(),
});
const { flatTotal, flatTruncated, flatUnreadable, loadFlatFirstPage } = flatQuery;

/** Export checked files and folders when available, otherwise export the cursor row. */
const exportSelection = computed(() => {
  const kind = activeRow.value?.kind;
  return {
    files: checkedFiles.value.length,
    dirs: checkedDirs.value.length,
    cursorKind: kind === 'file' || kind === 'dir' ? kind : null,
    cursorName: activeRow.value?.name ?? '',
  };
});

// In server-paged mode, include the preference in the request signature and let the backend decide
// which folders are empty. In client-filtered mode, filteredEntries reads the preference directly.
// When enabled, fill in subtree results for the current entries so filtering takes effect
// immediately.
watch(hideEmptyDirs, on => {
  if (on && directoryClientFilter.value) void fetchEmptySubtrees(entries.value, loadGeneration);
});

const sortContext = {
  digestOf: (nodeId: NodeId) => digestCache.get(nodeId),
  tagOf: (node: FsNode) => tagOfNode(node),
  ftypeLabelOf: (nodeId: NodeId) => ftypeCache.get(nodeId)?.label ?? '',
  fullPathOf,
};

const filteredEntries = computed(() => projectFileRows({
  entries: entries.value, deepsearch: deepsearch.value, directoryClientFilter: directoryClientFilter.value,
  effectiveFilters, digestCache, ftypeCache, tagOfNode, fullPathOf, sizeFilter, appliedSizePredicate,
  activeTimeFilterKeys: activeTimeFilterKeys.value, matchesTimeFilter,
  hideEmptyDirs: hideEmptyDirs.value, stackDepth: stack.value.length, emptySubtree, dirCounts,
  sortKey: sortKey.value, sortDir: sortDir.value, sortContext,
}, tr));

// Virtualize the table body so a 10k-entry directory renders only the visible
// rows of DOM instead of 10k <tr>. Row height is pinned in CSS (.disk-file-row
// > td) so this fixed itemHeight stays exact and rows don't drift against the
// scroll position.
const ROW_HEIGHT = 36;
const tableWrapRef = ref<HTMLElement | null>(null);
// Size the virtual scroll area from the backend total in flat view. Leave unloaded rows blank and
// fetch additional pages when the viewport reaches them.
const flatVirtualCount = computed(() => deepsearch.value ? flatTotal.value : directoryClientFilter.value ? 0 : directoryTotal.value);
const viewport = useFileTableViewport({
  entries, rows: filteredEntries, loading, flatMode: deepsearch, container: tableWrapRef, rowHeight: ROW_HEIGHT,
  virtualCount: flatVirtualCount, selectedKey, detailNode, pendingRestore, sortKey, sortDir,
  flatSignature: flatRequestSignature, directorySignature: directoryRequestSignature, flatQuery, directoryQuery,
  generation: () => loadGeneration, loadCurrent, hydrateVisible: directoryMetadata.hydrateVisible,
  scrollToRow: index => scrollRowIntoView(index),
});
const { visibleItems, paddingTop, paddingBottom, range, sortBusyKey, cycleSort, setSort } = viewport;

// Click selects a row. File clicks show details, and directory clicks update attributes if preview
// is open or split. Ctrl+click toggles one check and Shift+click checks a range without opening
// preview. Double-click or Enter enters a directory or opens a file preview. Ignore these events
// for 300 ms after navigation so a fast reload cannot direct a trailing click or dblclick at a row
// in the new view. Keep the whole time window rather than consuming only the first stray event.
function onRowClick(event: MouseEvent, node: FsNode) {
  // Ending a drag selection in its starting row can synthesize a click. Ignore it so it does not
  // replace the checked range with one selected row.
  if (marqueeJustEnded()) return;
  if (withinActivateCooldown()) return;
  if (event.shiftKey || event.ctrlKey || event.metaKey) {
    if (event.shiftKey) selection.checkRange(node.id, activeRow.value?.id ?? null);
    else selection.toggleChecked(node.id);
    selectedKey.value = rowKeyOf(node);
    if (previewVisible.value || previewDetached.value) {
      detailNode.value = node;
      previewVisible.value = true;
    }
    return;
  }
  selectedKey.value = rowKeyOf(node);
  if (node.kind !== 'dir' || previewVisible.value || previewDetached.value) {
    detailNode.value = node;
    previewVisible.value = true;
  }
}

function onRowDblClick(node: FsNode) {
  // Two quick drags within a row can synthesize a dblclick. Suppress navigation in that case.
  if (marqueeJustEnded()) return;
  if (withinActivateCooldown()) return;
  if (node.kind === 'dir') {
    onActivate(node);
    return;
  }
  keepOpen(node);
}

/** The mouse Back button returns to the parent directory. Ignore it in previews. */
function onBodyMouseUp(event: MouseEvent) {
  if (event.button !== 3) return;
  event.preventDefault();
  if (loading.value || (event.target as Element | null)?.closest('.preview-dock')) return;
  goUp();
}

// ── Context menu ──
// A row menu acts on the clicked row or all checked rows when that row is checked, as in
// useFileRowMenu. Empty table space targets the current directory and view. Column headers offer
// sorting, filtering, and column controls.

function onListBackgroundMenu(event: MouseEvent) {
  event.preventDefault();
  showListMenu({ x: event.clientX, y: event.clientY });
}

function onHeaderContextMenu(event: MouseEvent) {
  const cell = (event.target as Element | null)?.closest<HTMLElement>('th[data-column]');
  showHeaderMenu({ x: event.clientX, y: event.clientY }, cell?.dataset.column ?? null);
}

/**
 * The ContextMenu key or Shift+F10 opens the menu under the cursor row. If no row has focus, open
 * the current directory's menu.
 */
function openMenuFromKeyboard(node: FsNode | null) {
  // After scrolling to the cursor row, wait for virtualization to render it before positioning the
  // menu.
  void nextTick(() => {
    const wrap = tableWrapRef.value;
    if (!wrap) return;
    const row = node ? wrap.querySelector('tr[data-selected]') : null;
    if (node) showRowMenu(menuPointBelow((row ?? wrap).getBoundingClientRect()), node);
    else {
      const rect = wrap.getBoundingClientRect();
      showListMenu({ x: rect.left + 24, y: rect.top + 40 });
    }
  });
}

const headerMenuColumn = computed(() => COLUMNS.find(column => column.key === headerMenu.target) ?? null);
const headerMenuSortable = computed(() => !!headerMenuColumn.value && (!deepsearch.value || flatSortColumn(headerMenuColumn.value.key) !== null));
const headerMenuFilterable = computed(() => !!headerMenuColumn.value
  && headerMenuColumn.value.filterMode !== 'none'
  && !(deepsearch.value && !FLAT_SERVER_FILTER_COLUMNS.has(headerMenuColumn.value.key)));

function sortHeaderMenuColumn(direction: 'asc' | 'desc' | null) {
  const column = headerMenuColumn.value;
  if (column) setSort(column.key, direction);
}

/** Open the filter popover through its column-header funnel anchor. */
function filterHeaderMenuColumn() {
  const key = headerMenuColumn.value?.key;
  if (!key) return;
  tableWrapRef.value?.querySelector<HTMLButtonElement>(`th[data-column="${key}"] .head-funnel`)?.click();
}

function resetColumns() {
  for (const column of COLUMNS) {
    if (columnVisible[column.key] !== DEFAULT_VISIBLE.has(column.key)) toggleColumn(column.key);
  }
}

const canReturnToOriginalDir = computed(() => activeFilterCount.value > 0 || deepsearch.value);

/** Export This Folder on empty table space uses the current directory itself. */
function exportCurrentDirectory() {
  const frame = currentDirectory.value;
  if (!frame || stack.value.length <= 1 || props.indexOnly) return;
  void exportSelectedDir({ id: frame.id, name: frame.name, kind: 'dir', size: 0 }, []);
}

function onTreeExport(node: { id: string; name: string; kind: string }) {
  if (props.indexOnly) return;
  const target = { ...node, size: 0 };
  if (node.kind === 'dir') void exportSelectedDir(target, []);
  else void exportSelectedFile(target, []);
}

function onRowMouseDown(e: MouseEvent) {
  // Double-click is the primary gesture for entering a folder. Suppress default word selection on
  // the second mousedown. Ordinary drag checks rows, while Alt+drag selects text for copying.
  if (e.detail > 1) e.preventDefault();
}

// ── Left-button drag selection ──
const { marqueeRect, onMarqueeMouseDown, cancelMarquee, marqueeJustEnded } = useMarqueeSelection({
  container: tableWrapRef,
  rows: filteredEntries,
  rowHeight: ROW_HEIGHT,
  checkedIds,
  isBlocked: () => loading.value,
});

// When going up, restore scroll and highlight the directory just left as a visual anchor. Forward
// navigation and tree or address-bar jumps return to the top. For openDetail from a file clicked in
// the tree, select the row and open its details after loading.
function refresh() {
  // Refresh by rereading disk because the snapshot may have changed. Invalidate cached tree levels
  // and ask the backend to discard the starting root's live walk in flat view.
  invalidatePathLevels();
  if (deepsearch.value) flatQuery.requestRefresh();
  loadCurrent();
}
watch(() => props.volumeRevision, () => refresh());

// ── Keyboard navigation ──
// Handle keys only when the tabindex=0 table container has focus. Dialogs and filter popovers
// teleport to body, so navigation cannot capture their input. Arrow keys, PageUp, PageDown, Home,
// and End move the cursor. Enter opens, Backspace or Alt+Left goes up, Space checks, and Ctrl+A
// selects all. Buffer printable characters briefly for wraparound prefix navigation without
// changing filters.
const { selectedIndexIn, scrollRowIntoView, onTableKeydown } = useFileTableKeyboard({
  rows: () => filteredEntries.value,
  selectedKey, checkedIds, container: tableWrapRef, rowHeight: ROW_HEIGHT,
  menuOpen: anyMenuOpen,
  loading: () => loading.value,
  toggleAll, goUp, activate: onActivate,
  preview: keepOpen,
  setAnchor: selection.setAnchor,
  openMenu: openMenuFromKeyboard,
});

function toggleColumn(key: string) {
  columnVisible[key] = !columnVisible[key];
  // Clear a column's filter when hiding it. Its funnel disappears with the column, so retaining the
  // filter would silently restrict the forensic list without a direct way to clear it.
  if (!columnVisible[key]) {
    if (filters[key]) filters[key] = '';
    if (key === 'size') resetSizeFilter();
    resetTimeFilter(key);
    if (filterPopover.visible && filterPopover.key === key) hideFilterPopover();
  }
}

// Use the same FileNodeIcon mapping for category icon and color in the tree and file list.

function fullPathOf(n: FsNode): string {
  return pathFromStack(n, stack.value);
}

function parentDirectoryPathOf(node: FsNode): string {
  const fullPath = fullPathOf(node);
  const normalized = fullPath.length > 1 ? fullPath.replace(/\/+$/, '') : fullPath;
  const cut = normalized.lastIndexOf('/');
  return cut <= 0 ? '/' : normalized.slice(0, cut);
}

const { mountBusy, rowCanMount, rowMountView, rowMountLabel, refreshReadonlyMounts, onToggleRowMount } = useReadonlyMountActions({
  supported: useReadonlyMountSupport(),
  imageId: () => props.imageId,
  node: () => rowMenu.target?.node ?? null,
  target: () => mountTarget.value,
  folderRoot: () => mountFolderRoot.value,
  caseDirectory: () => activeCase.value?.dir ?? null,
  closeMenu: hideMenus,
});

watch(
  () => props.imageId,
  () => {
    // Node IDs are local to one evidence. Drop the old page synchronously,
    // before viewport/count watchers can combine it with the new image ID.
    entries.value = [];
    stack.value = [{ id: 'root', name: '/' }];
    invalidatePathLevels();
    // Cache hashes and analysis results by node ID within this image only.
    derivedData.reset();
    // loadCurrent hydrates previously persisted hashes, types, and tags for the visible node IDs
    // after loading rows. Fetching tags by node avoids reading an entire image's tag set on a
    // switch. Clear the previous image's path filter explicitly because KeepAlive retains the
    // component and the old path could hide the new root.
    if ((filters.path ?? '').trim().startsWith('/')) filters.path = '';
    // Reset flat view and its keyword when switching images, returning to directory browsing.
    browseMode.reset();
    void refreshReadonlyMounts();
    loadCurrent();
  },
  { immediate: true, flush: 'sync' },
);

const { targetSummary, copyCurrentPath, onCopyNames, onCopyPaths, onCopyLink, onCopyForensic,
  canPluginTask, pluginTaskDialog, onPluginTask,
  onExportFile, onExportDir, onComputeHash, onIdentifyType, onTagPick } = useFileActions({
  imageId: () => props.imageId, rows: () => filteredEntries.value,
  node: () => rowMenu.target?.node ?? null, scope: () => rowMenu.target?.scope ?? 'row',
  currentPath: () => currentDirectoryPath.value, fullPathOf, selection, closeMenu: hideMenus,
  exportFile: exportSelectedFile, exportDirectory: exportSelectedDir, digest: digestCheckedFiles, identify: identifyCheckedFiles,
  setTag, revealTagColumn: () => { columnVisible.tag = true; },
});

const rowMount = computed(() => ({
  available: !props.indexOnly && rowCanMount.value,
  busy: mountBusy.value,
  mounted: !!rowMountView.value,
  label: rowMountLabel.value,
}));

/** Open the image file under the menu as evidence of its own, read in place. */
function onOpenAsEvidence() {
  const node = rowMenu.target?.node;
  hideMenus();
  if (!node || node.kind !== 'file') return;
  void openNestedEvidence(props.imageId, node);
}

function onShowDetail() {
  const node = rowMenu.target?.node;
  hideMenus();
  if (!node) return;
  selectedKey.value = rowKeyOf(node);
  if (node.kind === 'dir') detailNode.value = node;
  else keepOpen(node);
}

/**
 * Preview Checked Files opens a tab for each selected file up to PREVIEW_BATCH_LIMIT and activates
 * the first.
 */
function onPreviewChecked() {
  hideMenus();
  const files = checkedFiles.value;
  if (files.length === 0) return;
  const opened = files.slice(0, PREVIEW_BATCH_LIMIT);
  for (const node of opened) previewTabs.show({ node, fullPath: fullPathOf(node), pin: true });
  const first = previewTabList.value.find(tab => tab.node.id === opened[0]?.id);
  if (first) previewTabs.activate(first.id);
  previewVisible.value = true;
  if (files.length > opened.length) {
    notifyInfo(tr("已打开前 {0} 个文件", { 0: opened.length }), tr("一次最多在预览中打开 {0} 个文件，共勾选 {1} 个。", { 0: PREVIEW_BATCH_LIMIT, 1: files.length.toLocaleString() }));
  }
}

/**
 * Locate in File List navigates to this preview's parent directory and selects it while retaining
 * its byte location.
 */
async function revealPreviewTab(id: string) {
  const tab = previewTabList.value.find(item => item.id === id);
  if (!tab) return;
  try {
    await openFileByNodeId(tab.node.id, tab.focus?.offset, tab.focus?.length);
  } catch (error) {
    notifyError(tr("定位失败"), String(error));
  }
}

function copyPreviewTabPath(id: string) {
  const tab = previewTabList.value.find(item => item.id === id);
  if (tab) void copyText(tab.fullPath, tr("{0} 条完整路径", { 0: 1 }));
}

let originalDirectoryRequest = 0;
watch(() => props.imageId, () => { originalDirectoryRequest++; }, { flush: 'sync' });
onScopeDispose(() => { originalDirectoryRequest++; });
async function onReturnToOriginalDir() {
  const request = ++originalDirectoryRequest;
  const node = rowMenu.target?.node;
  hideMenus();
  if (!node) return;
  const parentPath = parentDirectoryPathOf(node);
  const targetStack = await resolveAbsoluteDirStack(parentPath);
  if (request !== originalDirectoryRequest) return;
  if (!targetStack) {
    notifyError(tr("回到原始目录失败"), tr("无法定位目录：{0}", { 0: parentPath }));
    return;
  }
  clearAllFilters();
  // Restore the original directory by leaving flat view and locating the file in its directory.
  deepsearch.value = false;
  searchKeyword.value = '';
  appliedKeyword.value = '';
  pendingRestore.value = { scrollTop: 0, childId: node.id };
  stack.value = targetStack;
  loadCurrent();
}

// KeepAlive does not destroy this panel on navigation. Attach document keyboard listeners only
// while it is active so Escape in another panel cannot close file details or uncheck rows here.
onActivated(() => {
  void refreshReadonlyMounts();
  // Digests saved while another page was shown, such as the MD5 values hash deduplication in
  // global search fills in, reach the rows listed again.
  derivedData.forgetDigestHydration();
  // If deactivation left flat view, reload the current directory in directory mode next time it
  // becomes active.
  if (browseMode.consumeReload()) loadCurrent();
  else void hydrateDigests(entries.value, loadGeneration, algos => { for (const algo of algos) columnVisible[algo] = true; });
});

onDeactivated(() => {
  originalDirectoryRequest++;
  navigation.invalidateLocate();
  // Close context menus and filter popovers on deactivation so they do not overlay another panel.
  hideMenus();
  hideFilterPopover();
  // Reset flat view when navigating away and defer the reload until activation.
  closeDeepSearch();
});

onUnmounted(() => {
  navigation.invalidateLocate();
  hideFilterPopover();
});
</script>

<style scoped>

.disk-file-list {
  display: flex;
  flex-direction: column;
  height: 100%;
  font-family: var(--font-ui);
  color: var(--text-primary);
  background: var(--surface-secondary);
}

.offline-notice { flex-shrink: 0; margin: 8px 12px 0; }
.offline-notice > svg { flex-shrink: 0; }

/*
 * ── Body ──
 * Keep the directory tree full-height on the left. Preview can sit to the right of the list, with
 * its own width, or below it in a vertical split. Grid tracks follow the element sizes so preview
 * animations resize the list with them.
 */
.body {
  position: relative;
  container: file-workspace / inline-size;
  overflow: hidden;
  flex: 1;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  grid-template-rows: minmax(0, 1fr);
  grid-template-areas: 'tree main preview';
  min-height: 0;
}

.body.preview-bottom {
  grid-template-columns: auto minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr) auto;
  grid-template-areas: 'tree main' 'tree preview';
}

.file-tree-area { grid-area: tree; }
.file-preview-area { grid-area: preview; }

/* Central workspace keeps navigation, actions, and file results together. */
.right-area {
  grid-area: main;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}

/*
 * Stack open previews and render only the current one. Keep the others mounted, hidden, and
 * unfocusable so their views and scroll positions survive switching.
 */
.preview-stack {
  position: relative;
  flex: 1;
  min-height: 0;
}

.preview-instance {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.preview-instance:not(.active) {
  visibility: hidden;
  content-visibility: hidden;
  pointer-events: none;
}

.content-row {
  flex: 1;
  display: flex;
  min-width: 0;
  min-height: 0;
  /* Anchor + clip the floating settings rail: it's absolutely positioned and
   *  slides in/out past the right edge, so clip the spill here. The table's own
   *  scroll lives in `.table-wrap`, so this doesn't affect column scrolling. */
  position: relative;
  overflow: hidden;
}

.left-col {
  flex: 1;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}

.mono { font-size: 12px; }

.preview-empty {
  flex: 1;
}

</style>
