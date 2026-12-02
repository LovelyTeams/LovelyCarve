import { sourceText, type Translator } from '../../../../i18n/translate';
// Convert the ordered PValue tree to a jsoncrack-style graph. Each object or array becomes a
// multiline node with scalar values inline and edges from container rows to child nodes. A scalar
// root becomes one node.
//
// Share geometry constants with layout.ts and StructuredViewer.vue. Edges start at the vertical
// center of a parent row, so row height and padding must agree.
import type { PValue } from './parse';

export type PType = 'object' | 'array' | 'string' | 'number' | 'boolean' | 'null';

/** One row. A container row links through childId and a scalar row has a null childId. */
export interface GRow {
  /** Object key or array index as a string. Null for the scalar root. */
  key: string | null;
  /**
   * Formatted scalar value, which may be truncated, or a container summary such as {N} or [N].
   */
  preview: string;
  valueType: PType;
  childId: string | null;
}

export interface GNode {
  id: string;
  parentId: string | null;
  depth: number;
  kind: 'object' | 'array' | 'primitive';
  rows: GRow[];
  /** Child IDs in row order. They are the edge targets and determine subtree placement. */
  childIds: string[];
  hasChildren: boolean;
  width: number;
  height: number;
  // Set by layout.ts.
  x: number;
  y: number;
}

export interface GEdge {
  id: string;
  from: string;
  to: string;
  /** Origin row index within the parent node for aligning the edge. */
  fromRowIndex: number;
}

export interface GraphResult {
  nodes: GNode[];
  edges: GEdge[];
  nodeCount: number;
  /**
   * NODE_CAP was reached. Deep containers become nonexpandable leaves and the view should report
   * truncation.
   */
  overCap: boolean;
}

// ── Geometry ──
export const ROW_H = 22;
export const NODE_PAD_Y = 6;
const CHAR_PX = 7.2; // Approximate character width for Cascadia Mono at 13px.
const PAD_X = 26; // Horizontal row padding plus room for the disclosure icon.
const MIN_W = 140;
const MAX_W = 460;
const PREVIEW_MAX = 60;

/** Center Y of row i in the node's local coordinates. */
export function rowCenterY(i: number): number {
  return NODE_PAD_Y + i * ROW_H + ROW_H / 2;
}

/** Bound the total graph size by stopping descent after the node cap. */
export const NODE_CAP = 2000;

/** Render at most ROW_CAP rows of a large flat container plus an overflow row. */
const ROW_CAP = 200;

export function buildGraph(value: PValue, tr: Translator = sourceText): GraphResult {
  const ctx: BuildCtx = { nodes: [], edges: [], idSeq: 0, overCap: false };

  if (value.t === 'object' || value.t === 'array') {
    buildContainer(ctx, value, 0, null, tr);
  } else {
    const id = `n${ctx.idSeq++}`;
    const node: GNode = {
      id,
      parentId: null,
      depth: 0,
      kind: 'primitive',
      rows: [{ key: null, preview: primitiveText(value), valueType: value.t, childId: null }],
      childIds: [],
      hasChildren: false,
      width: 0,
      height: 0,
      x: 0,
      y: 0,
    };
    sizeNode(node);
    ctx.nodes.push(node);
  }

  return { nodes: ctx.nodes, edges: ctx.edges, nodeCount: ctx.nodes.length, overCap: ctx.overCap };
}

interface BuildCtx {
  nodes: GNode[];
  edges: GEdge[];
  idSeq: number;
  overCap: boolean;
}

function buildContainer(
  ctx: BuildCtx,
  v: Extract<PValue, { t: 'object' | 'array' }>,
  depth: number,
  parentId: string | null,
  tr: Translator = sourceText,
): GNode {
  const id = `n${ctx.idSeq++}`;
  const node: GNode = {
    id,
    parentId,
    depth,
    kind: v.t,
    rows: [],
    childIds: [],
    hasChildren: false,
    width: 0,
    height: 0,
    x: 0,
    y: 0,
  };
  ctx.nodes.push(node);

  const allItems: [string, PValue][] =
    v.t === 'object' ? v.entries : v.items.map((it, i) => [String(i), it]);
  // Cap rows per node so a flat object or array with tens of thousands of values does not produce a
  // gigantic graph node. Rows outside the cap do not trigger descent. Add a trailing overflow row.
  const truncated = allItems.length > ROW_CAP;
  const items = truncated ? allItems.slice(0, ROW_CAP) : allItems;
  if (truncated) ctx.overCap = true;

  items.forEach(([key, val], rowIndex) => {
    if (val.t === 'object' || val.t === 'array') {
      const len = val.t === 'object' ? val.entries.length : val.items.length;
      const expandable = len > 0 && ctx.nodes.length < NODE_CAP;
      if (expandable) {
        const child = buildContainer(ctx, val, depth + 1, id, tr);
        ctx.edges.push({ id: `e_${id}_${child.id}`, from: id, to: child.id, fromRowIndex: rowIndex });
        node.childIds.push(child.id);
        node.hasChildren = true;
        node.rows.push({ key, preview: summary(val), valueType: val.t, childId: child.id });
      } else {
        if (len > 0) ctx.overCap = true; // Nonempty container truncated at the cap.
        node.rows.push({ key, preview: summary(val), valueType: val.t, childId: null });
      }
    } else {
      node.rows.push({ key, preview: primitiveText(val), valueType: val.t, childId: null });
    }
  });

  if (truncated) {
    node.rows.push({
      key: null,
      preview: tr("… 其余 {0} 项已省略", { 0: (allItems.length - ROW_CAP).toLocaleString() }),
      valueType: 'null',
      childId: null,
    });
  }

  sizeNode(node);
  return node;
}

function summary(v: Extract<PValue, { t: 'object' | 'array' }>): string {
  return v.t === 'object' ? `{${v.entries.length}}` : `[${v.items.length}]`;
}

function primitiveText(v: PValue): string {
  switch (v.t) {
    case 'string':
      return truncate(v.v, PREVIEW_MAX);
    case 'number':
      return String(v.v);
    case 'boolean':
      return v.v ? 'true' : 'false';
    case 'null':
      return 'null';
    case 'object':
      return `{${v.entries.length}}`;
    case 'array':
      return `[${v.items.length}]`;
  }
}

function truncate(s: string, max: number): string {
  const oneLine = s.replace(/\s+/g, ' ');
  return oneLine.length > max ? `${oneLine.slice(0, max)}…` : oneLine;
}

function sizeNode(node: GNode): void {
  let maxChars = 1;
  for (const r of node.rows) {
    const keyPart = r.key !== null ? `${r.key}: ` : '';
    maxChars = Math.max(maxChars, keyPart.length + r.preview.length);
  }
  node.width = Math.min(MAX_W, Math.max(MIN_W, Math.round(maxChars * CHAR_PX + PAD_X)));
  node.height = node.rows.length * ROW_H + NODE_PAD_Y * 2;
}
