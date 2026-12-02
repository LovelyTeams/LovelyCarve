import type { ZipPreviewEntry } from '../../../lib/ipc/zip';
export interface ZipTreeNode {
  name: string;
  path: string;
  isDir: boolean;
  entry: ZipPreviewEntry | null;
  children: Map<string, ZipTreeNode>;
}

function newNode(name: string, path: string, isDir: boolean): ZipTreeNode {
  return { name, path, isDir, entry: null, children: new Map() };
}

export function buildZipTree(entries: readonly ZipPreviewEntry[]): ZipTreeNode {
  const root = newNode('', '', true);
  for (const e of entries) {
    const segs = e.path.split('/').filter(Boolean);
    let cur = root;
    for (let i = 0; i < segs.length; i++) {
      const seg = segs[i];
      const isLast = i === segs.length - 1;
      const segPath = segs.slice(0, i + 1).join('/');
      let child = cur.children.get(seg);
      if (!child) {
        child = newNode(seg, segPath, !isLast || e.kind === 'dir');
        cur.children.set(seg, child);
      }
      if (isLast) {
        child.entry = e;
        // Prefer directories when paths conflict. A ZIP member named `a` can coexist with entries
        // beneath `a/`, which normalizes to the same path. Keep nodes with children and explicit
        // directories expandable. The conflicting file remains available through flat path
        // filtering.
        child.isDir = child.isDir || child.children.size > 0 || e.kind === 'dir';
      } else {
        child.isDir = true;
      }
      cur = child;
    }
  }
  return root;
}

// dirs first, then case-insensitive name order.
export function sortedChildren(node: ZipTreeNode): ZipTreeNode[] {
  return [...node.children.values()].sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
  });
}


export type ZipListRow =
  | { mode: 'match'; key: string; entry: ZipPreviewEntry }
  | { mode: 'tree'; key: string; node: ZipTreeNode; depth: number };
