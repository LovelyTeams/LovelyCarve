import { shouldShowDirectoryWithEmptyFilter } from './emptyDirectoryFilter';
import { isHostDockerContainerRootId } from './model';
import type { NodeId } from '../../../lib/ipc/ids';
export interface TreeStackFrame {
  id: string;
  name: string;
}

export interface TreeNodeData {
  id: string;
  name: string;
  parentId: NodeId | null;
  kind: 'dir' | 'file' | 'symlink' | 'unallocated';
  expanded: boolean;
  loaded: boolean;
  loading: boolean;
  childCount: number | null;
  /**
   * Original source Windows drive letter such as "C:". `fetchDriveLetters` populates partition
   * roots asynchronously and other nodes remain null.
   */
  driveLetter: string | null;
}

/** One render row. Depth and the v-for key derive from the RENDER PATH, not
 *  the node: the store is flat by id, and the same id can legitimately hang
 *  under two parents (e.g. a subvolume root listed both nested and at the
 *  partition root by an older snapshot) — per-node depth/key would collide. */
export interface TreeRow {
  node: TreeNodeData;
  depth: number;
  key: string;
}

export function visibleFileTreeRows(nodes: ReadonlyMap<string, TreeNodeData>, childrenOf: ReadonlyMap<string, string[]>, emptySubtreeOf: ReadonlyMap<string, boolean>, roots: readonly string[], hideEmpty: boolean): TreeRow[] {
  const out: TreeRow[] = [];
  // Track onPath during rendering to prevent corrupt self-referential childrenOf entries from
  // creating a cycle.
  const onPath = new Set<string>();
  const walk = (ids: string[], depth: number, prefix: string) => {
    for (const id of ids) {
      const node = nodes.get(id);
      if (!node || onPath.has(id)) continue;
      // Hide child directories with no files anywhere below them. Prefer the backend emptySubtreeOf
      // result, including recursive emptiness. Until subtree and child-count data arrive, briefly
      // hide unknown directories to prevent flicker. Keep partition roots and file leaves visible
      // even when a root reports empty because it is locked or unsupported.
      if (
        hideEmpty
        && depth > 0
        && node.kind === 'dir'
        && !isHostDockerContainerRootId(id)
      ) {
        if (!shouldShowDirectoryWithEmptyFilter(emptySubtreeOf.get(id), node.childCount)) continue;
      }
      const key = `${prefix}/${id}`;
      out.push({ node, depth, key });
      if (node.expanded) {
        const kids = childrenOf.get(id);
        if (kids) {
          onPath.add(id);
          walk(kids, depth + 1, key);
          onPath.delete(id);
        }
      }
    }
  };
  walk([...roots], 0, '');
  return out;
}

export function fileTreePathFor(nodes: ReadonlyMap<string, TreeNodeData>, id: string): TreeStackFrame[] {
  const frames: TreeStackFrame[] = [];
  let cur: TreeNodeData | undefined = nodes.get(id);
  const seen = new Set<string>();
  while (cur && !seen.has(cur.id)) {
    seen.add(cur.id);
    frames.unshift({ id: cur.id, name: cur.name });
    if (cur.parentId == null) break;
    cur = nodes.get(cur.parentId);
  }
  return [{ id: 'root', name: '/' }, ...frames];
}
