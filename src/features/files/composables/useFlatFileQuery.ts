
import { tr } from '../../../composables/useLocale';
import { onScopeDispose, ref, type Ref } from 'vue';
import { containerFsFlatPage as fsFlatPage } from './containerReads';
import { notifyError } from '../../../composables/useToast';
import type { FlatFileFilter, FlatSortColumn, FsWalkEntry, UnreadableDirectories } from '../../../lib/ipc/fs/types';
import type { DiskFsNode as FsNode } from '../model/model';
import { FLAT_PAGE_SIZE, FLAT_CATCHUP_PAGE_SIZE, flatRowKey } from '../model/flatQuery';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

export interface FlatQueryRequest {
  keyword: string | null;
  filter: FlatFileFilter;
  sort: FlatSortColumn | null;
  sortdesc: boolean;
}

/** Recursive server-filtered pagination, including scroll catch-up. */
export function useFlatFileQuery(options: {
  imageId: () => ImageId;
  parentId: () => NodeId;
  pathPrefix: () => string;
  generation: () => number;
  enabled: () => boolean;
  request: () => FlatQueryRequest;
  signature: () => string;
  entries: Ref<FsNode[]>;
  loading: Ref<boolean>;
  hydrated: (nodes: FsNode[], generation: number) => void;
  beforeAppend: () => void;
}) {
  const { entries, loading } = options;
  const flatTotal = ref(0);
  const flatTruncated = ref(false);
  const flatUnreadable = ref<UnreadableDirectories>();
  let flatFetching = false;
  let flatWantedThrough = -1;
  let flatRefreshRequested = false;
  let lastLoadedFlatSignature: string | null = null;
  let disposed = false;
  onScopeDispose(() => { disposed = true; });
  const current = (generation: number) => !disposed && generation === options.generation();

  function flatRowsFromPage(items: FsWalkEntry[], skip: number): FsNode[] {
    const prefix = options.pathPrefix();
    return items.map((entry, i) => ({
      ...entry.node,
      path: `${prefix}${entry.path}`,
      rowKey: flatRowKey(skip + i, entry.node.id),
    }));
  }

  async function loadFlatFirstPage(parentId: NodeId, gen: number) {
    if (!current(gen) || !options.enabled()) return;
    const signature = options.signature();
    lastLoadedFlatSignature = signature;
    flatWantedThrough = -1;
    const refresh = flatRefreshRequested;
    flatRefreshRequested = false;
    const request = options.request();
    const page = await fsFlatPage({
      imageId: options.imageId(),
      parentId,
      deepsearch: true,
      keyword: request.keyword,
      sort: request.sort,
      sortdesc: request.sortdesc,
      skip: 0,
      limit: FLAT_PAGE_SIZE,
      filter: request.filter,
      refresh,
    });
    if (!current(gen) || !options.enabled() || signature !== options.signature()) return;
    flatTotal.value = page.total;
    flatTruncated.value = page.truncated;
    flatUnreadable.value = page.unreadable;
    const rows = flatRowsFromPage(page.items, 0);
    entries.value = rows;
    options.hydrated(rows, gen);
  }

  /**
   * Load pages through global row `through` inclusive as visibility approaches the loaded tail, or
   * a scrollbar or keyboard jump passes it. Keep only one page request in flight and advance
   * flatWantedThrough to the furthest target. Use a larger page when crossing a long unloaded gap.
   */
  async function ensureFlatLoadedThrough(through: number) {
    if (disposed || !options.enabled() || loading.value) return;
    flatWantedThrough = Math.max(flatWantedThrough, through);
    if (flatFetching) return;
    flatFetching = true;
    const gen = options.generation();
    const parentId = options.parentId();
    // A superseded load loop may exit before serving a target recorded during the new first-page
    // load. On completion, recheck current state and cover flatWantedThrough.
    let supersededByReload = false;
    try {
      while (options.enabled() && entries.value.length <= flatWantedThrough) {
        if (!current(gen) || options.signature() !== lastLoadedFlatSignature) {
          // Skip paging while the first page is reloading or filters changed. Otherwise, appending
          // could combine rows from different queries.
          supersededByReload = true;
          return;
        }
        if (entries.value.length >= flatTotal.value) return;
        const skip = entries.value.length;
        const gap = flatWantedThrough - skip + 1;
        const limit = gap > FLAT_PAGE_SIZE ? FLAT_CATCHUP_PAGE_SIZE : FLAT_PAGE_SIZE;
        const request = options.request();
        const page = await fsFlatPage({
          imageId: options.imageId(),
          parentId,
          deepsearch: true,
          keyword: request.keyword,
          sort: request.sort,
          sortdesc: request.sortdesc,
          skip,
          limit,
          filter: request.filter,
        });
        if (!current(gen) || !options.enabled() || options.signature() !== lastLoadedFlatSignature) {
          supersededByReload = true;
          return;
        }
        flatTotal.value = page.total;
        flatTruncated.value = page.truncated;
        flatUnreadable.value = page.unreadable;
        // The total shrank between pages, for example after a source changed. Stop if there are no
        // more rows to append.
        if (page.items.length === 0) return;
        const rows = flatRowsFromPage(page.items, skip);
        options.beforeAppend();
        entries.value = entries.value.concat(rows);
        options.hydrated(rows, gen);
      }
    } catch (err) {
      if (current(gen)) notifyError(tr("加载更多全显结果失败"), String(err));
    } finally {
      flatFetching = false;
      if (!disposed && supersededByReload && !loading.value && options.signature() === lastLoadedFlatSignature && flatWantedThrough >= entries.value.length) {
        void ensureFlatLoadedThrough(flatWantedThrough);
      }
    }
  }

  return { flatTotal, flatTruncated, flatUnreadable, loadFlatFirstPage, ensureFlatLoadedThrough, loadedSignature: () => lastLoadedFlatSignature, requestRefresh: () => { flatRefreshRequested = true; } };
}
