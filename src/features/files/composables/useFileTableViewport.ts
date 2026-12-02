import { nextTick, onDeactivated, onScopeDispose, ref, watch, type Ref } from 'vue';
import { useVirtualList } from '../../../composables/useVirtualList';
import { rowKeyOf, type DiskFsNode as FsNode } from '../model/model';
import type { FileScrollRestore } from '../model/navigation';
import { FLAT_PREFETCH_ROWS, flatSortColumn } from '../model/flatQuery';
import { LARGE_FILE_LIST as LARGE_LIST } from '../model/filters';
import type { useDirectoryQuery } from './useDirectoryQuery';
import type { useFlatFileQuery } from './useFlatFileQuery';

/** Virtual viewport, scroll restoration and query-reload scheduling are panel-local. */
export function useFileTableViewport(options: {
  entries: Ref<FsNode[]>; rows: Ref<FsNode[]>; loading: Ref<boolean>; flatMode: Ref<boolean>;
  container: Ref<HTMLElement | null>; rowHeight: number; virtualCount: Ref<number>;
  selectedKey: Ref<string | null>; detailNode: Ref<FsNode | null>; pendingRestore: Ref<FileScrollRestore | null>;
  sortKey: Ref<string | null>; sortDir: Ref<'asc' | 'desc'>;
  flatSignature: Ref<string>; directorySignature: Ref<string>;
  flatQuery: Pick<ReturnType<typeof useFlatFileQuery>, 'flatTotal' | 'ensureFlatLoadedThrough' | 'loadedSignature'>;
  directoryQuery: Pick<ReturnType<typeof useDirectoryQuery>, 'loadDirectoryNextPage' | 'loadedSignature'>;
  generation: () => number;
  loadCurrent: () => Promise<void>;
  hydrateVisible: (nodes: FsNode[]) => void;
  scrollToRow: (index: number) => void;
}) {
  const { entries, rows: filteredEntries, loading, flatMode: deepsearch, container: tableWrapRef,
    rowHeight: ROW_HEIGHT, virtualCount: flatVirtualCount, selectedKey, detailNode, pendingRestore,
    sortKey, sortDir, flatSignature: flatRequestSignature, directorySignature: directoryRequestSignature,
    flatQuery, directoryQuery, loadCurrent } = options;
  const { flatTotal, ensureFlatLoadedThrough } = flatQuery;
  const { loadDirectoryNextPage } = directoryQuery;
  let disposed = false;
  let sortFrame: number | null = null;
  const { visibleItems, paddingTop, paddingBottom, scrollToTop, range } = useVirtualList<FsNode>({
    items: filteredEntries,
    itemHeight: ROW_HEIGHT,
    containerRef: tableWrapRef,
    overscan: 6,
    virtualCount: flatVirtualCount,
  });
  // Prefetch a page when visibility nears the loaded tail, or fetch enough to catch up after a jump
  // into an unloaded range.
  watch([range, () => entries.value.length, loading], ([{ end }]) => {
    if (!deepsearch.value) {
      if (end + FLAT_PREFETCH_ROWS >= entries.value.length) void loadDirectoryNextPage();
      return;
    }
    if (loading.value) return;
    if (entries.value.length >= flatTotal.value) return;
    const wanted = Math.min(flatTotal.value - 1, end + FLAT_PREFETCH_ROWS);
    if (wanted >= entries.value.length) void ensureFlatLoadedThrough(wanted);
  });
  // Reload from page one when the keyword, filters, or sort changes. Debounce rapid input and skip
  // an identical signature when showAllFiles already loaded it.
  let flatReloadTimer: number | null = null;
  watch(flatRequestSignature, () => {
    if (!deepsearch.value) return;
    if (flatReloadTimer !== null) window.clearTimeout(flatReloadTimer);
    flatReloadTimer = window.setTimeout(() => {
      flatReloadTimer = null;
      if (!deepsearch.value || flatRequestSignature.value === flatQuery.loadedSignature()) return;
      loadCurrent();
    }, 200);
  });
  onScopeDispose(() => {
    if (flatReloadTimer !== null) window.clearTimeout(flatReloadTimer);
  });
  let directoryReloadTimer: ReturnType<typeof setTimeout> | null = null;
  watch(directoryRequestSignature, () => {
    if (deepsearch.value) return;
    if (directoryReloadTimer) clearTimeout(directoryReloadTimer);
    directoryReloadTimer = setTimeout(() => {
      if (!deepsearch.value && directoryQuery.loadedSignature() !== directoryRequestSignature.value) void loadCurrent();
    }, 200);
  });
  onScopeDispose(() => { if (directoryReloadTimer) clearTimeout(directoryReloadTimer); });
  watch(visibleItems, rows => {
    if (!deepsearch.value) options.hydrateVisible(rows.map(row => row.item));
  });
  // Reset the virtual scroll to the top when navigating into a new directory —
  // unless a goUp/goTo armed a position restore (put the user back where they
  // left, highlight the directory just exited), or the change is a flat-mode
  // page append (loading the next page must not yank the scroll).
  let suppressScrollReset = false;
  watch(entries, () => {
    if (suppressScrollReset) {
      suppressScrollReset = false;
      return;
    }
    const restore = pendingRestore.value;
    pendingRestore.value = null;
    const generation = options.generation();
    const loadedEntries = entries.value;
    nextTick(() => {
      if (disposed || generation !== options.generation() || loadedEntries !== entries.value) return;
      if (!restore) {
        scrollToTop();
        return;
      }
      if (tableWrapRef.value) tableWrapRef.value.scrollTop = restore.scrollTop;
      const childNode = restore.childId
        ? entries.value.find(n => n.id === restore.childId) ?? null
        : null;
      if (childNode) {
        selectedKey.value = rowKeyOf(childNode);
        if (restore.openDetail) {
          // For a file selected in the tree, open details after selection and scroll the row into
          // view.
          detailNode.value = childNode;
          const idx = filteredEntries.value.findIndex(n => rowKeyOf(n) === rowKeyOf(childNode));
          if (idx >= 0) options.scrollToRow(idx);
        }
      }
    });
  });

  // On a large list, paint the sorting spinner and wait cursor one frame before triggering
  // recomputation so the UI shows feedback before the expensive work.
  const sortBusyKey = ref<string | null>(null);
  function cancelPendingSort() {
    if (sortFrame !== null) cancelAnimationFrame(sortFrame);
    sortFrame = null;
    sortBusyKey.value = null;
  }
  onDeactivated(cancelPendingSort);
  onScopeDispose(() => { disposed = true; cancelPendingSort(); });

  /** Repeated header clicks cycle ascending, descending, then original order. */
  function cycleSort(key: string) {
    if (sortKey.value !== key) setSort(key, 'asc');
    else setSort(key, sortDir.value === 'asc' ? 'desc' : null);
  }

  /** Sort column `key` in `direction`. A null direction clears its sort. */
  function setSort(key: string, direction: 'asc' | 'desc' | null) {
    // Ignore extra clicks during the preceding sort's two-frame window to avoid running full sorts
    // back-to-back without feedback.
    if (disposed || sortBusyKey.value !== null) return;
    // A request that leaves sorting unchanged does not reload and would leave a flat-view header
    // spinner with nothing to clear it.
    if (direction === null ? sortKey.value !== key : sortKey.value === key && sortDir.value === direction) return;
    const apply = () => {
      if (direction === null) {
        sortKey.value = null;
        return;
      }
      sortKey.value = key;
      sortDir.value = direction;
    };
    if (deepsearch.value) {
      // The backend sorts flat view. Ignore derived columns such as hashes and tags. Other changes
      // update the signature and reload, and the reload clears the header spinner on completion.
      if (!flatSortColumn(key)) return;
      apply();
      sortBusyKey.value = key;
      return;
    }
    if (entries.value.length <= LARGE_LIST) {
      apply();
      return;
    }
    sortBusyKey.value = key;
    const generation = options.generation();
    // Use two animation frames: paint busy feedback first, then recompute.
    sortFrame = requestAnimationFrame(() => {
      sortFrame = requestAnimationFrame(() => {
        sortFrame = null;
        if (disposed || generation !== options.generation()) {
          sortBusyKey.value = null;
          return;
        }
        apply();
        nextTick(() => {
          if (disposed || generation !== options.generation()) return;
          sortBusyKey.value = null;
        });
      });
    });
  }

  return { visibleItems, paddingTop, paddingBottom, range, sortBusyKey, cycleSort, setSort,
    beforeAppend: () => { suppressScrollReset = true; } };
}
