// Lay out variable-size nodes from left to right using a Reingold–Tilford-style tidy tree.
// - Allocate one column per depth, sized to its widest visible node, with MAIN_GAP between columns.
// - Compute each subtree's required height bottom-up. Then center each node and its child block
//   top-down within separate vertical bands.
// Exclude collapsed nodes and their descendants from childrenOf. The parent row and its disclosure
// remain visible, and the root is always visible. Edges go from a parent row's right-hand port to
// the child on the next column's left.
import type { GNode } from './graph';

export interface LayoutOpts {
  collapsed: Set<string>;
}

export interface LayoutBounds {
  width: number;
  height: number;
  /** IDs of nodes visible in the current layout. Omit collapsed descendants. */
  visible: Set<string>;
}

const MAIN_GAP = 90; // Horizontal gap between depth columns.
const CROSS_GAP = 18; // Vertical gap between sibling subtrees.
const MARGIN = 48; // Canvas padding.

export function layoutGraph(nodes: GNode[], opts: LayoutOpts): LayoutBounds {
  const { collapsed } = opts;
  const map = new Map(nodes.map((n) => [n.id, n] as const));

  const childrenOf = (n: GNode): GNode[] =>
    n.childIds
      .map((id) => map.get(id))
      .filter((c): c is GNode => c !== undefined && !collapsed.has(c.id));

  // ── First pass: compute required subtree heights ──
  const req = new Map<string, number>();
  function computeReq(n: GNode): number {
    const kids = childrenOf(n);
    let r: number;
    if (kids.length === 0) {
      r = n.height;
    } else {
      let sum = 0;
      for (const k of kids) sum += computeReq(k);
      sum += CROSS_GAP * (kids.length - 1);
      r = Math.max(n.height, sum);
    }
    req.set(n.id, r);
    return r;
  }

  const roots = nodes.filter((n) => n.parentId === null);
  for (const root of roots) computeReq(root);

  // ── Second pass: center the node and child block in its vertical band ──
  const visible = new Set<string>();
  const yOf = new Map<string, number>();
  function place(n: GNode, top: number): void {
    visible.add(n.id);
    const r = req.get(n.id) ?? n.height;
    yOf.set(n.id, top + (r - n.height) / 2);
    const kids = childrenOf(n);
    if (kids.length === 0) return;
    let total = 0;
    for (const k of kids) total += req.get(k.id) ?? k.height;
    total += CROSS_GAP * (kids.length - 1);
    let cursor = top + (r - total) / 2;
    for (const k of kids) {
      place(k, cursor);
      cursor += (req.get(k.id) ?? k.height) + CROSS_GAP;
    }
  }
  let rootCursor = 0;
  for (const root of roots) {
    place(root, rootCursor);
    rootCursor += (req.get(root.id) ?? root.height) + CROSS_GAP;
  }

  // ── Column positions: use each visible column's maximum node width ──
  let maxDepth = 0;
  for (const id of visible) maxDepth = Math.max(maxDepth, map.get(id)!.depth);
  const colW = new Array<number>(maxDepth + 1).fill(0);
  for (const id of visible) {
    const n = map.get(id)!;
    colW[n.depth] = Math.max(colW[n.depth], n.width);
  }
  const colX = new Array<number>(maxDepth + 1).fill(0);
  for (let d = 1; d <= maxDepth; d++) colX[d] = colX[d - 1] + colW[d - 1] + MAIN_GAP;

  // ── Assign coordinates and compute bounds ──
  let w = 0;
  let h = 0;
  for (const id of visible) {
    const n = map.get(id)!;
    n.x = colX[n.depth] + MARGIN;
    n.y = (yOf.get(id) ?? 0) + MARGIN;
    w = Math.max(w, n.x + n.width);
    h = Math.max(h, n.y + n.height);
  }
  return { width: w + MARGIN, height: h + MARGIN, visible };
}
