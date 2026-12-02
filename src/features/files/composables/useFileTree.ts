
import { tr } from '../../../composables/useLocale';
import { computed, onScopeDispose, reactive, ref, watch } from 'vue';
import { containerFsChildren as fsChildren, containerFsChildrenPage as fsChildrenPage } from './containerReads';
import type { FsNode } from '../../../lib/ipc/fs/types';
import { notifyError } from '../../../composables/useToast';
import { isHostDockerContainerRootId } from '../model/model';
import { fileTreePathFor, visibleFileTreeRows, type TreeNodeData, type TreeRow, type TreeStackFrame } from '../model/fileTree';
import { useFileTreeMetadata } from './useFileTreeMetadata';
import type { Ref } from 'vue';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';
interface FileTreeOptions {
  imageId: () => ImageId; pathStack: () => TreeStackFrame[]; caseId: () => string | null;
  hideEmptyDirs: Ref<boolean>; navigate: (stack: TreeStackFrame[]) => void; openFile: (stack: TreeStackFrame[], fileId: string) => void;
}
export function useFileTree(options: FileTreeOptions) {
  const TREE_FILE_CAP = 300;
  const TREE_PAGE_SIZE = 500;
  const MORE_PREFIX = '__tree_more__:';
  const hideEmptyDirs = options.hideEmptyDirs;
  let disposed = false; let navigationGeneration = 0;
  const nodes = reactive(new Map<string, TreeNodeData>());
  const childrenOf = reactive(new Map<string, string[]>());
  // Map node ID to whether the entire directory subtree contains no files. True means hideable,
  // false means it must remain visible. Only snapshot-backed decisions appear here. An undefined
  // value falls back to testing childCount===0. Fetch missing results when Hide Empty Folders is
  // enabled.
  const emptySubtreeOf = reactive(new Map<string, boolean>());
  const rootIds = ref<string[]>([]);
  const rootLoaded = ref(false);

  // Bumped whenever the image swaps so in-flight count probes know to drop
  // their results instead of writing into the new image's tree state.
  let loadGeneration = 0;
  let visibleCountIds: string[] = [];
  let countProbeGeneration: number | null = null;
  const attemptedCounts = new Set<string>();

  const activeId = computed(() => {
    const last = options.pathStack()[options.pathStack().length - 1];
    return last && last.id !== 'root' ? last.id : null;
  });

  // Remember the clicked file leaf separately from activeId, which comes from the directory
  // navigation stack. A file click navigates to its parent; the separate leaf ID keeps that file
  // highlighted.
  const selectedLeafId = ref<string | null>(null);


  const current = (generation: number) => !disposed && generation === loadGeneration;
  const { fetchDriveLetters, fetchChildCounts, fetchEmptySubtrees } = useFileTreeMetadata({
    imageId: options.imageId, current,
    publishCounts: counts => { for (const [id, count] of Object.entries(counts)) { const node = nodes.get(id); if (node) node.childCount = count; } },
    publishEmpty: values => { for (const [id, empty] of Object.entries(values)) emptySubtreeOf.set(id, empty); },
    publishLetters: letters => { for (const { id, letter } of letters) { const node = nodes.get(id); if (node) node.driveLetter = letter; } },
  });
  const visibleRows = computed(() => visibleFileTreeRows(nodes, childrenOf, emptySubtreeOf, rootIds.value, hideEmptyDirs.value));
  const pathFor = (id: string) => fileTreePathFor(nodes, id);
  const rootNodes = computed(() => rootIds.value);
  // Only one viewport probe runs at a time. Scrolling replaces the queued
  // targets, so offscreen directories do not accumulate background reads.
  function hydrateRows(rows: TreeRow[]) {
    visibleCountIds = rows.filter(row => row.node.kind === 'dir').map(row => row.node.id);
    void probeVisibleCounts();
  }
  async function probeVisibleCounts() {
    const generation = loadGeneration;
    if (countProbeGeneration === generation || disposed) return;
    countProbeGeneration = generation;
    try {
      while (current(generation)) {
        const ids = visibleCountIds.filter(id => nodes.get(id)?.childCount == null && !attemptedCounts.has(id));
        if (ids.length === 0) break;
        for (const id of ids) attemptedCounts.add(id);
        await fetchChildCounts(ids, generation);
      }
    } finally {
      if (countProbeGeneration === generation) countProbeGeneration = null;
    }
  }
  const dockerFilesystemLoading = computed(() =>
    Array.from(nodes.values()).some(
      node => node.loading && isHostDockerContainerRootId(node.id),
    ),
  );

  async function loadRoot() {
    loadGeneration += 1;
    const gen = loadGeneration;
    rootLoaded.value = false;
    nodes.clear();
    childrenOf.clear();
    emptySubtreeOf.clear();
    rootIds.value = [];
    visibleCountIds = [];
    attemptedCounts.clear();
    if (!options.imageId()) return;
    try {
      const fetched = await fsChildren({
        imageId: options.imageId(),
        parentId: 'root',
      });
      if (!current(gen)) return;
      const ids: string[] = [];
      for (const n of fetched) {
        if (n.deleted) continue;
        ids.push(n.id);
        nodes.set(n.id, {
          id: n.id,
          name: n.name,
          parentId: null,
          kind: n.kind,
          expanded: false,
          loaded: false,
          loading: false,
          childCount: null,
          driveLetter: null,
        });
      }
      rootIds.value = ids;
      // After publishing the initial root list, recover original Windows drive letters
      // asynchronously and add them to partition nodes. The SYSTEM hive may be tens of MiB and must
      // not block the first render.
      void fetchDriveLetters(gen);
    } catch (error) {
      if (current(gen)) notifyError(tr("读取目录树失败"), String(error));
    } finally {
      if (current(gen)) rootLoaded.value = true;
    }
  }

  /** The backend drops deleted entries and orders directories first, so the
   *  tree reads only the pages holding the subdirectories and its first
   *  TREE_FILE_CAP files instead of the whole directory. */
  async function fetchTreeChildren(parentId: NodeId) {
    const imageId = options.imageId();
    const query = { filter: { deleted: false } };
    const dirs: FsNode[] = [];
    const files: FsNode[] = [];
    let cursor: string | null = null;
    let total = 0;
    do {
      const page = await fsChildrenPage({ imageId, parentId, cursor, pageSize: TREE_PAGE_SIZE, query });
      if (page.nextCursor && page.nextCursor === cursor) throw new Error(tr("目录分页未前进，请刷新后重试"));
      for (const node of page.items) (node.kind === 'dir' ? dirs : files).push(node);
      cursor = page.nextCursor;
      total = page.total ?? dirs.length + files.length;
    } while (cursor && files.length < TREE_FILE_CAP);
    const shown = files.slice(0, TREE_FILE_CAP);
    return { nodes: [...dirs, ...shown], skippedFiles: Math.max(0, total - dirs.length - shown.length) };
  }

  async function loadChildren(parentId: NodeId) {
    const parent = nodes.get(parentId);
    if (!parent) return;
    if (parent.loaded || parent.loading) return;
    const gen = loadGeneration;
    parent.loading = true;
    try {
      const { nodes: fetched, skippedFiles } = await fetchTreeChildren(parentId);
      if (!current(gen)) return;
      const ids: string[] = [];
      const dirIds: string[] = [];
      for (const n of fetched) {
        if (n.kind === 'dir') dirIds.push(n.id);
        ids.push(n.id);
        const existing = nodes.get(n.id);
        if (existing) {
          // A node ID might already exist from an old snapshot that duplicates a subvolume or a
          // placeholder added by syncToPath. Preserve expanded and loaded state, but refresh name
          // and kind from the real listing.
          existing.name = n.name;
          existing.kind = n.kind;
        } else {
          nodes.set(n.id, {
            id: n.id,
            name: n.name,
            parentId,
            kind: n.kind,
            expanded: false,
            loaded: false,
            loading: false,
            childCount: null,
            driveLetter: null,
          });
        }
      }
      if (skippedFiles > 0) {
        const moreId = `${MORE_PREFIX}${parentId}`;
        ids.push(moreId);
        nodes.set(moreId, {
          id: moreId,
          name: tr("… 其余 {0} 项（见右侧列表）", { 0: skippedFiles }),
          parentId,
          kind: 'file',
          expanded: false,
          loaded: true,
          loading: false,
          childCount: null,
          driveLetter: null,
        });
      }
      // The initial pages exclude deleted entries and cannot determine a total that includes them.
      // Leave the parent's count to visible-row probes. When hiding empty folders, resolve this
      // batch before setting childrenOf so known empty folders do not flash during expansion.
      if (hideEmptyDirs.value) {
        await fetchEmptySubtrees(dirIds, gen);
        if (!current(gen)) return;
        // Snapshot subtree results already decide visibility. Only unresolved
        // directories need live counts to support the empty-directory filter.
        void fetchChildCounts(dirIds.filter(id => !emptySubtreeOf.has(id)), gen);
      }
      if (!current(gen)) return;
      childrenOf.set(parentId, ids);
      parent.loaded = true;
    } catch (_err) {
      // A locked BitLocker partition, unsupported filesystem, or transient IPC error can cause
      // this. Leave loaded false and childrenOf unset so expansion or syncToPath retries. Recording
      // a failure as a loaded empty list would leave only directory placeholders inserted by
      // syncToPath and no files.
    } finally {
      parent.loading = false;
    }
  }

  async function toggleExpand(row: TreeNodeData) {
    if (disposed || row.kind !== 'dir') return;
    const captured = loadGeneration;
    if (!row.expanded) {
      if (!row.loaded) await loadChildren(row.id);
      if (!current(captured)) return;
      row.expanded = true;
      // Subfolders may have loaded before Hide Empty Folders was enabled. Since loadChildren exits
      // when already loaded, check unknown subtrees on expansion so recursively empty ones
      // disappear here too. fetchEmptySubtrees is idempotent.
      if (hideEmptyDirs.value) {
        const kids = childrenOf.get(row.id);
        if (kids) {
          const need = kids.filter(id => {
            const child = nodes.get(id);
            return child?.kind === 'dir' && !emptySubtreeOf.has(id);
          });
          if (need.length > 0) await fetchEmptySubtrees(need, loadGeneration);
        }
      }
    } else {
      row.expanded = false;
    }
  }

  function onRowClick(row: TreeNodeData) {
    if (row.kind === 'dir') {
      selectedLeafId.value = null;
      options.navigate(pathFor(row.id));
      return;
    }
    // Files, symlinks, unallocated nodes, and synthetic overflow rows are leaves. Resolve the
    // navigation stack of their containing directory first.
    const dirStack = row.parentId != null ? pathFor(row.parentId) : [{ id: 'root', name: '/' }];
    // The "… N more items" row is an overflow placeholder. Navigate to its containing directory so
    // the file list can show those entries.
    if (row.id.startsWith(MORE_PREFIX)) {
      selectedLeafId.value = null;
      options.navigate(dirStack);
      return;
    }
    // For a real file, navigate to its directory, open its details as the file list would, and
    // highlight the tree leaf.
    selectedLeafId.value = row.id;
    options.openFile(dirStack, row.id);
  }

  // When the parent's path changes (user navigated via the list / breadcrumb),
  // walk down the new stack and expand each ancestor + load its children so
  // the tree mirrors where the list is.
  async function syncToPath() {
    if (disposed || !rootLoaded.value) return;
    const captured = loadGeneration;
    const navigation = ++navigationGeneration;
    const stack = [...options.pathStack()];
    for (let i = 1; i < stack.length; i++) {
      if (!current(captured) || navigation !== navigationGeneration) return;
      const frame = stack[i];
      if (!frame || frame.id === 'root') continue;
      // The frame may not be in the tree yet if the user descended via the
      // list without ever expanding here. Add it under its expected parent
      // (the previous frame in the stack) so subsequent navigation has a
      // home for it.
      if (!nodes.has(frame.id)) {
        const parentFrame = stack[i - 1];
        const parentId = parentFrame && parentFrame.id !== 'root' ? parentFrame.id : null;
        nodes.set(frame.id, {
          id: frame.id,
          name: frame.name,
          parentId,
          kind: 'dir',
          expanded: false,
          loaded: false,
          loading: false,
          childCount: null,
          driveLetter: null,
        });
        if (parentId) {
          const kids = childrenOf.get(parentId);
          if (kids && !kids.includes(frame.id)) {
            kids.push(frame.id);
          }
        } else if (!rootIds.value.includes(frame.id)) {
          rootIds.value.push(frame.id);
        }
      }
      const node = nodes.get(frame.id);
      if (!node) continue;
      // Expand every directory along the route, including the current one. This keeps the tree
      // synchronized and lets the user continue drilling down from the tree. It intentionally
      // overlaps the right-hand list as in a typical file manager.
      if (!node.loaded) await loadChildren(node.id);
      if (!current(captured) || navigation !== navigationGeneration) return;
      node.expanded = true;
    }
  }

  watch(
    () => options.imageId(),
    () => {
      void loadRoot().then(syncToPath);
    },
    { immediate: true, flush: 'sync' },
  );

  watch(
    () => options.pathStack(),
    () => {
      // Clear the selected leaf highlight if the file list navigates away from its parent. Keep it
      // when opening the file navigates to that same parent.
      if (selectedLeafId.value) {
        const leaf = nodes.get(selectedLeafId.value);
        if ((leaf?.parentId ?? null) !== activeId.value) selectedLeafId.value = null;
      }
      void syncToPath();
    },
    { deep: true },
  );

  // If evidence loaded before a case opened, its drive letters may exist only in memory. Resolve
  // them again so the backend persists them to the case directory. This is a cheap cache hit if
  // already stored. The imageId watcher covers ordinary reloads on case open.
  watch(
    options.caseId,
    caseId => {
      if (caseId && rootLoaded.value) void fetchDriveLetters(loadGeneration);
    },
  );

  // On enabling Hide Empty Folders, resolve all currently relevant child directories so the filter
  // takes effect promptly. emptySubtreeOf covers recursively empty descendants, with childCount as
  // a direct fallback. visibleRows recomputes when results arrive. Already resolved directories
  // cause no extra IPC.
  watch(hideEmptyDirs, async on => {
    if (!on) return;
    const gen = loadGeneration;
    // Choose targets before filtering visibleRows. The new filter may already have hidden unknown
    // directories, leaving them no opportunity to be resolved.
    const dirs = Array.from(nodes.values()).filter(
      node => node.parentId !== null && node.kind === 'dir',
    );
    const needEmpty = dirs
      .filter(node => !isHostDockerContainerRootId(node.id) && !emptySubtreeOf.has(node.id))
      .map(node => node.id);
    if (needEmpty.length > 0) await fetchEmptySubtrees(needEmpty, gen);
    if (!current(gen) || !hideEmptyDirs.value) return;
    const needCount = dirs.filter(node => node.childCount == null && !emptySubtreeOf.has(node.id)).map(node => node.id);
    if (needCount.length > 0) void fetchChildCounts(needCount, gen);
  });

  onScopeDispose(() => { disposed = true; loadGeneration++; navigationGeneration++; });
  /** Synthetic "… N more items" row representing files omitted from the tree. */
  const isOverflowRow = (id: string) => id.startsWith(MORE_PREFIX);
  return { activeId, selectedLeafId, visibleRows, rootNodes, rootLoaded, dockerFilesystemLoading, onRowClick, toggleExpand, hydrateRows, pathFor, isOverflowRow };
}
