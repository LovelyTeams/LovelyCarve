
import { tr } from '../../../composables/useLocale';
import { computed, nextTick, onScopeDispose, ref, type Ref } from 'vue';
import { fsNodeLocate, fsSourceLocate } from '../../../lib/ipc/fs/query';
import type { FsLocateResult } from '../../../lib/ipc/fs/types';
import { rowKeyOf, type DiskFsNode as FsNode } from '../model/model';
import type { FileNavigationFrame as StackFrame, FileScrollRestore, FileByteFocus } from '../model/navigation';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

/** Breadcrumb/tree navigation and external source resolution have one panel owner. */
export function useFileNavigation(options: {
  imageId: () => ImageId;
  loadGeneration: () => number;
  entries: Ref<FsNode[]>;
  filteredRows: () => FsNode[];
  selectedKey: Ref<string | null>;
  detailNode: Ref<FsNode | null>;
  detailFocus: Ref<FileByteFocus | null>;
  previewVisible: Ref<boolean>;
  error: Ref<string | null>;
  container: () => HTMLElement | null;
  scrollToRow: (index: number) => void;
  rebasePath: () => void;
  loadCurrent: () => Promise<void>;
  prepareLocate: () => void;
}) {
  const { entries, selectedKey, detailNode, detailFocus, previewVisible, error } = options;
  const stack = ref<StackFrame[]>([{ id: 'root', name: '/' }]);
  const currentDirectoryPath = computed(() => {
    const path = stack.value.slice(1).map(frame => frame.name).join('/');
    return path ? `/${path}` : '/';
  });
  const pendingRestore = ref<FileScrollRestore | null>(null);
  const directoryTargetId = ref<string | null>(null);
  let locateGeneration = 0;
  let lastActivateAt = -Infinity;
  onScopeDispose(() => { locateGeneration++; });

  function onTreeNavigate(newStack: StackFrame[]) {
    // The tree emits a fresh stack rooted at "/" plus each ancestor down
    // to the clicked node. Replace the list view's stack and reload —
    // identical to clicking the breadcrumb.
    pendingRestore.value = null;
    stack.value = newStack.slice();
    options.rebasePath();
    options.loadCurrent();
  }

  // A file click in the tree navigates to its containing directory and opens its details, the same
  // as clicking it in the file list. The default preview is the native view.
  function onTreeOpenFile(newStack: StackFrame[], fileId: string) {
    // If already in the directory, select the row and open details without reloading, preserving
    // checks and scroll.
    const sameDir =
      stack.value.length === newStack.length &&
      stack.value.every((f, i) => f.id === newStack[i].id);
    if (sameDir) {
      // Find the file in the unfiltered entries. The detail panel can open independently of
      // filtering. Scroll to it only when filteredEntries still contains that row.
      const node = entries.value.find(n => n.id === fileId);
      if (node) {
        selectedKey.value = rowKeyOf(node);
        detailNode.value = node;
        previewVisible.value = true;
        // Scroll to the selected row by rowKey. A node ID search can find a different hard-link row
        // in flat view.
        const idx = options.filteredRows().findIndex(n => rowKeyOf(n) === rowKeyOf(node));
        if (idx >= 0) options.scrollToRow(idx);
        return;
      }
    }
    // Navigate to the parent directory and open the file after loading. Reuse the child-selection
    // flow from goUp and goTo with openDetail set.
    pendingRestore.value = { scrollTop: 0, childId: fileId, openDetail: true };
    stack.value = newStack.slice();
    options.rebasePath();
    options.loadCurrent();
  }

  /** Resolve search/timeline sources, reveal the row and optionally focus matched bytes.
   *  Unallocated clusters and disk gaps use the same virtual-node lookup. */
  async function openFileByNodeId(nodeId: NodeId, offset?: number, length = 1) {
    return openLocatedFile(() => fsNodeLocate({ imageId: options.imageId(), nodeId }), offset, length);
  }
  async function openFileBySource(rootId: string, path: string) {
    return openLocatedFile(() => fsSourceLocate({ imageId: options.imageId(), rootId, path }));
  }
  async function openLocatedFile(resolve: () => Promise<FsLocateResult>, offset?: number, length = 1) {
    const request = ++locateGeneration;
    const imageId = options.imageId();
    const initialLoad = options.loadGeneration();
    const current = () => request === locateGeneration && imageId === options.imageId();
    const located = await resolve();
    if (!current() || initialLoad !== options.loadGeneration()) return;
    const frames: StackFrame[] = [
      { id: 'root', name: '/' },
      ...located.frames.filter(frame => frame.id !== 'root').map(frame => ({ id: frame.id, name: frame.name })),
    ];
    // A result jump must not remain hidden by the previous search/category filters.
    options.prepareLocate();
    pendingRestore.value = null;
    stack.value = frames;
    options.rebasePath();
    directoryTargetId.value = located.file_id;
    const loadingRequest = options.loadCurrent();
    const targetLoad = options.loadGeneration();
    await loadingRequest;
    await nextTick();
    if (!current() || targetLoad !== options.loadGeneration()) return;
    if (error.value) throw new Error(error.value);
    if (!located.file_id) return;
    const node = entries.value.find(entry => entry.id === located.file_id);
    if (!node) throw new Error(tr("文件已不在原目录中，请刷新索引后重新定位"));
    selectedKey.value = rowKeyOf(node);
    detailNode.value = node;
    detailFocus.value = offset !== undefined && Number.isSafeInteger(offset) && offset >= 0
      ? { nodeId: node.id, offset, length: Number.isSafeInteger(length) && length > 0 ? length : 1 } : null;
    previewVisible.value = true;
    await nextTick();
    const index = options.filteredRows().findIndex(entry => rowKeyOf(entry) === selectedKey.value);
    if (index >= 0) options.scrollToRow(index);
  }

  function onActivate(node: FsNode) {
    if (node.kind !== 'dir') return;
    detailNode.value = null;
    lastActivateAt = performance.now();
    // Save scroll before leaving the level and restore it when goUp or goTo returns. This keeps
    // exploratory browsing anchored instead of resetting to the top.
    const top = stack.value[stack.value.length - 1];
    if (top) top.scrollTop = options.container()?.scrollTop ?? 0;
    pendingRestore.value = null;
    stack.value.push({ id: node.id, name: node.name });
    options.rebasePath();
    options.loadCurrent();
  }

  function withinActivateCooldown() {
    return performance.now() - lastActivateAt < 300;
  }

  function goUp() {
    if (stack.value.length <= 1) return;
    const popped = stack.value.pop();
    const target = stack.value[stack.value.length - 1];
    pendingRestore.value = { scrollTop: target?.scrollTop ?? 0, childId: popped?.id ?? null };
    options.rebasePath();
    options.loadCurrent();
  }

  function goTo(index: number) {
    if (index < 0 || index >= stack.value.length - 1) return;
    const childId = stack.value[index + 1]?.id ?? null;
    pendingRestore.value = { scrollTop: stack.value[index]?.scrollTop ?? 0, childId };
    stack.value = stack.value.slice(0, index + 1);
    options.rebasePath();
    options.loadCurrent();
  }

  return { stack, currentDirectoryPath, pendingRestore, directoryTargetId,
    onTreeNavigate, onTreeOpenFile, openFileByNodeId, openFileBySource,
    onActivate, withinActivateCooldown, goUp, goTo, invalidateLocate: () => { locateGeneration++; } };
}
