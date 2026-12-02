<template>
  <aside class="tree-rail">
    <div class="tree-header">
      <FolderTree :size="14" class="tree-header-icon" aria-hidden="true" />
      <span class="tree-header-label">{{ tr("目录树") }}</span>
      <button
        class="ui-icon-btn tree-header-toggle"
        :title="hideEmptyDirs ? tr('显示空目录') : tr('隐藏空目录（不含任何文件的目录，包括只含空子目录的目录）')"
        :aria-label="tr('隐藏空目录')"
        :aria-pressed="hideEmptyDirs"
        @click="hideEmptyDirs = !hideEmptyDirs"
      >
        <FolderX :size="16" />
      </button>
    </div>
    <div
      v-if="dockerFilesystemLoading"
      class="tree-docker-loading"
      role="status"
      aria-live="polite"
    >
      <div class="tree-docker-loading-copy">
        <Loader2 :size="12" class="spin" />
        <span>{{ tr("正在合并容器文件系统…") }}</span>
      </div>
      <div class="tree-docker-loading-track" aria-hidden="true"><span></span></div>
    </div>
    <div class="tree-panel">
      <div ref="treeScrollEl" class="tree-list">
        <div v-if="paddingTop > 0" :style="{ height: `${paddingTop}px` }" aria-hidden="true"></div>
        <button
          v-for="{ item: row } in renderedRows"
          :key="row.key"
          class="tree-row"
          :class="{ active: row.node.id === activeId || row.node.id === selectedLeafId, loading: row.node.loading }"
          :style="{ paddingLeft: 8 + row.depth * 14 + 'px' }"
          @click="onRowClick(row.node)"
          @contextmenu="onRowContextMenu($event, row.node)"
        >
          <span class="tree-chevron-wrap" @click.stop="toggleExpand(row.node)">
            <ChevronRight
              v-if="row.node.kind === 'dir'"
              :size="12"
              class="tree-chevron"
              :class="{ open: row.node.expanded }"
            />
            <span v-else class="tree-chevron-spacer"></span>
          </span>
          <FileNodeIcon
            :id="row.node.id"
            :kind="row.node.kind"
            :name="row.node.name"
            :expanded="row.node.expanded"
            :size="13"
            class="tree-node-icon"
          />
          <span
            v-if="row.depth === 0 && row.node.driveLetter"
            class="tree-drive-letter mono"
            :title="tr('源系统盘符 {0}', { 0: row.node.driveLetter })"
          >{{ row.node.driveLetter }}</span>
          <span class="tree-name" :title="row.node.name">{{ row.node.name }}</span>
          <span v-if="row.node.childCount != null && row.node.childCount > 0" class="tree-count">{{ row.node.childCount.toLocaleString() }}</span>
        </button>
        <div v-if="paddingBottom > 0" :style="{ height: `${paddingBottom}px` }" aria-hidden="true"></div>
        <div v-if="rootNodes.length === 0 && rootLoaded" class="tree-empty mono">
          {{ tr("没有可显示的目录") }}
        </div>
      </div>
    </div>
    <UiContextMenu
      v-model:open="rowMenu.open"
      :x="rowMenu.x"
      :y="rowMenu.y"
      :entries="menuEntries"
      :label="tr('目录树操作')"
      :heading="rowMenu.target?.name"
    >
      <template #heading-icon>
        <FileNodeIcon v-if="rowMenu.target" :id="rowMenu.target.id" :kind="rowMenu.target.kind" :name="rowMenu.target.name" :size="15" />
      </template>
    </UiContextMenu>
  </aside>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { ChevronDown, ChevronRight, ClipboardCopy, Copy, Eye, FileDown, FolderDown, FolderOpen, FolderTree, FolderX, List, Loader2 } from 'lucide-vue-next';
import { computed, ref, watch } from 'vue';
import { useVirtualList } from '../../../composables/useVirtualList';
import { useContextMenu } from '../../../composables/useContextMenu';
import { copyText } from '../../../composables/clipboard';
import FileNodeIcon from '../../../components/display/FileNodeIcon.vue';
import UiContextMenu, { type UiContextMenuEntry } from '../../../components/ui/UiContextMenu.vue';
import { compactMenuEntries } from '../../../utils/menuPlacement';
import { useCaseContext } from '../../cases/api';
import { useEmptyDirFilter } from '../composables/useEmptyDirFilter';
import { useFileTree } from '../composables/useFileTree';
import type { TreeNodeData, TreeStackFrame } from '../model/fileTree';
import type { ImageId } from '../../../lib/ipc/ids';
const props = defineProps<{ imageId: ImageId; pathStack: TreeStackFrame[]; exportable: boolean }>();
const emit = defineEmits<{
  navigate: [stack: TreeStackFrame[]];
  'open-file': [stack: TreeStackFrame[], fileId: string];
  export: [node: { id: string; name: string; kind: string }];
}>();
const { activeCase } = useCaseContext();
const { hideEmptyDirs } = useEmptyDirFilter();
const { activeId, selectedLeafId, visibleRows, rootNodes, rootLoaded, dockerFilesystemLoading, onRowClick, toggleExpand, hydrateRows, pathFor, isOverflowRow } = useFileTree({
  imageId: () => props.imageId, pathStack: () => props.pathStack, caseId: () => activeCase.value?.id ?? null, hideEmptyDirs,
  navigate: stack => emit('navigate', stack), openFile: (stack, fileId) => emit('open-file', stack, fileId),
});
const treeScrollEl = ref<HTMLElement | null>(null);
const { visibleItems: renderedRows, paddingTop, paddingBottom, scrollToIndex, scrollToTop } = useVirtualList({
  items: visibleRows, itemHeight: 26, containerRef: treeScrollEl, overscan: 8,
});
watch(renderedRows, rows => hydrateRows(rows.map(row => row.item)), { immediate: true });
// Path synchronization loads ancestors asynchronously. Reveal the active row
// once it enters the flattened tree, including navigation from the file list.
let revealedId: string | null = null;
watch(() => props.imageId, () => { revealedId = null; scrollToTop(); });
watch([activeId, visibleRows], ([id, rows]) => {
  if (id === revealedId) return;
  if (!id) { revealedId = null; return; }
  const index = rows.findIndex(row => row.node.id === id);
  if (index >= 0) { scrollToIndex(index); revealedId = id; }
}, { flush: 'post' });

// ── Context menu ── Right-click acts on the row. Clicking keeps the normal tree behavior for
// directories and file previews.
const { menu: rowMenu, openFromEvent } = useContextMenu<TreeNodeData>();
function onRowContextMenu(event: MouseEvent, node: TreeNodeData) {
  openFromEvent(event, node);
}

function fullPathOf(node: TreeNodeData): string {
  return `/${pathFor(node.id).slice(1).map(frame => frame.name).join('/')}`;
}

const menuEntries = computed<UiContextMenuEntry[]>(() => {
  const node = rowMenu.target;
  if (!node) return [];
  if (isOverflowRow(node.id)) return [{ id: 'open', label: tr('在列表中查看'), icon: List, action: () => onRowClick(node) }];
  const directory = node.kind === 'dir';
  const exportTitle = props.exportable ? undefined : tr('离线索引 · 需恢复源镜像');
  const list: UiContextMenuEntry[] = directory
    ? [
        { id: 'open', label: tr('打开'), icon: FolderOpen, hint: 'Enter', action: () => onRowClick(node) },
        { id: 'expand', label: node.expanded ? tr('折叠') : tr('展开'), icon: node.expanded ? ChevronDown : ChevronRight, action: () => void toggleExpand(node) },
      ]
    : [{ id: 'open', label: tr('预览'), icon: Eye, hint: 'Enter', action: () => onRowClick(node) }];
  list.push({ kind: 'separator' });
  if (directory || node.kind === 'file') {
    list.push({
      id: 'export', label: directory ? tr('导出文件夹') : tr('导出文件'), icon: directory ? FolderDown : FileDown,
      disabled: !props.exportable, title: exportTitle, action: () => emit('export', { id: node.id, name: node.name, kind: node.kind }),
    });
  }
  list.push(
    { kind: 'separator' },
    { id: 'copy-name', label: tr('复制名称'), icon: Copy, action: () => void copyText(node.name, tr('{0} 个名称', { 0: 1 })) },
    { id: 'copy-path', label: tr('复制完整路径'), icon: ClipboardCopy, action: () => void copyText(fullPathOf(node), tr('{0} 条完整路径', { 0: 1 })) },
  );
  return compactMenuEntries(list);
});
</script>

<style scoped>
.tree-rail {
  width: 240px;
  display: flex;
  flex-direction: column;
  align-items: stretch;
  border-right: 1px solid var(--border-color);
  background: var(--surface-secondary);
}

/* Match the filter bar and preview header at 48px so the three dividers align. */
.tree-header {
  display: flex;
  align-items: center;
  gap: 8px;
  box-sizing: border-box;
  height: 48px;
  padding: 0 10px 0 14px;
  border-bottom: 1px solid var(--border-color);
  background: var(--surface-primary);
  flex-shrink: 0;
}

.tree-header-icon {
  color: var(--text-secondary);
}

.tree-header-label {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
  user-select: none;
}

.tree-header-toggle {
  margin-left: auto;
}

.tree-docker-loading {
  flex-shrink: 0;
  padding: 7px 10px 8px;
  border-bottom: 1px solid var(--border-color);
  background: var(--surface-secondary);
}

.tree-docker-loading-copy {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--text-secondary);
  font-size: 11px;
}

.tree-docker-loading-copy svg {
  flex-shrink: 0;
  color: var(--primary-color);
}

.tree-docker-loading-track {
  position: relative;
  height: 3px;
  margin-top: 6px;
  overflow: hidden;
  border-radius: 999px;
  background: var(--primary-glow);
}

.tree-docker-loading-track span {
  position: absolute;
  inset: 0 auto 0 0;
  width: 42%;
  border-radius: inherit;
  background: var(--primary-color);
  animation: tree-docker-loading-slide 1.15s ease-in-out infinite;
}

@keyframes tree-docker-loading-slide {
  from { transform: translateX(-110%); }
  to { transform: translateX(250%); }
}

:root[data-motion='reduced'] .tree-docker-loading-track span {
  inset: 0;
  width: 100%;
  opacity: 0.45;
  animation: none;
}

.tree-panel {
  flex: 1;
  display: flex;
  flex-direction: column;
  min-width: 0;
  overflow: hidden;
}

.tree-list {
  flex: 1;
  overflow-y: auto;
  overflow-anchor: none;
  padding: 4px;
}

.tree-row {
  display: flex;
  align-items: center;
  gap: 4px;
  width: 100%;
  box-sizing: border-box;
  height: 26px;
  padding: 2px 8px 2px 0;
  background: transparent;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  cursor: pointer;
  text-align: left;
  font-family: var(--font-ui);
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  transition: background var(--transition-fast), color var(--transition-fast);
}

.tree-row:hover {
  background: var(--hover-bg);
}

.tree-row.active {
  background: var(--sidebar-active-bg);
  color: var(--primary-color);
  font-weight: 500;
}

.tree-row:focus-visible {
  outline: 2px solid var(--primary-color);
  outline-offset: -2px;
}

.tree-chevron-wrap {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 14px;
  height: 14px;
  flex-shrink: 0;
  border-radius: var(--radius-sm);
  color: var(--text-secondary);
}

.tree-chevron-wrap:hover {
  background: var(--active-bg);
  color: var(--text-primary);
}

.tree-chevron {
  transition: transform 120ms ease-out;
}

.tree-chevron.open {
  transform: rotate(90deg);
}

.tree-chevron-spacer {
  display: inline-block;
  width: 12px;
}

.tree-node-icon {
  flex-shrink: 0;
}

.tree-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* Show child counts as right-aligned monospaced numbers without a badge. */
.tree-count {
  flex-shrink: 0;
  margin-left: auto;
  padding-left: 8px;
  color: var(--text-secondary);
  font-family: var(--font-mono);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}

.tree-row.active .tree-count {
  color: var(--primary-color);
}

/*
 * Show the source Windows drive letter as a small leading accent badge on partition roots only.
 */
.tree-drive-letter {
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 600;
  color: var(--primary-color);
  background: color-mix(in srgb, var(--primary-color) 14%, transparent);
  border-radius: var(--radius-sm);
  padding: 0 4px;
  margin-right: 2px;
}

.tree-row.loading {
  /* Subtle "in-flight" cue without a spinner — pulses the row's bg
   *  using the same 150ms transition family the rest of the UI uses. */
  background: color-mix(in srgb, var(--surface-tertiary) 60%, transparent);
  animation: tree-row-pulse 1.2s ease-in-out infinite;
}

@keyframes tree-row-pulse {
  0%, 100% {
    opacity: 0.65;
  }
  50% {
    opacity: 1;
  }
}

.tree-empty {
  padding: 16px;
  text-align: center;
  font-size: 11px;
  color: var(--text-secondary);
}
</style>
