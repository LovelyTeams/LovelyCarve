<template>
  <div class="structured-viewer">
    <!--
      Put the graph/tree switch in the view bar and format and node count in the status bar.
    -->
    <PreviewChromeSlot area="tools">
      <div class="ui-seg structure-mode" role="group" :aria-label="tr('结构视图')">
        <button type="button" class="ui-seg-item" :aria-pressed="view === 'graph'" :title="tr('节点图')" @click="view = 'graph'">
          <Network :size="13" /> {{ tr("图") }}
        </button>
        <button type="button" class="ui-seg-item" :aria-pressed="view === 'tree'" :title="tr('树视图')" @click="view = 'tree'">
          <ListTree :size="13" /> {{ tr("树") }}
        </button>
      </div>
    </PreviewChromeSlot>
    <PreviewChromeSlot area="statusStart">
      <span class="ui-badge sm mono">{{ format.toUpperCase() }}</span>
      <span v-if="okScene" class="ui-footbar-stat"><strong>{{ nodeCount.toLocaleString() }}</strong> {{ tr("节点") }}</span>
    </PreviewChromeSlot>

    <!-- Error and empty states. -->
    <PreviewState v-if="scene.kind === 'error'" tone="error" :icon="CircleAlert" :title="tr('无法解析为 {0} 结构', { 0: format.toUpperCase() })"
      :description="scene.message" mono-description />
    <PreviewState v-else-if="scene.kind === 'empty'" :icon="Braces" :title="tr('空文档')" />

    <!-- Graph view. -->
    <div
      v-else-if="view === 'graph'"
      ref="canvasEl"
      class="canvas"
      :class="{ panning: isPanning }"
      @wheel="onWheel"
      @pointerdown="onPointerDown"
      @pointermove="onPointerMove"
      @pointerup="onPointerUp"
      @pointerleave="onPointerUp"
    >
      <div v-if="overCap" class="cap-banner mono">
        <AlertTriangle :size="12" /> {{ tr("超过 {0} 个节点，部分深层分支已折叠", { 0: NODE_CAP.toLocaleString() }) }}
      </div>

      <div class="viewport" :style="viewportStyle">
        <svg class="edges" :width="bounds.width" :height="bounds.height">
          <path v-for="e in edges" :key="e.id" :d="edgePath(e)" class="edge" />
        </svg>

        <div
          v-for="n in nodes"
          :key="n.id"
          class="node"
          :class="{ prim: n.kind === 'primitive', match: matched.ids.has(n.id) }"
          :style="nodeStyle(n)"
        >
          <div
            v-for="(r, i) in n.rows"
            :key="i"
            class="row"
            :class="{ hit: matched.rows.has(`${n.id}:${i}`) }"
            :title="rowTitle(r)"
          >
            <span class="row-lead">
              <button
                v-if="r.childId"
                class="row-toggle"
                @pointerdown.stop
                @click.stop="toggle(r.childId!)"
                :title="collapsed.has(r.childId) ? tr('展开') : tr('折叠')"
              >
                <Plus v-if="collapsed.has(r.childId)" :size="11" />
                <Minus v-else :size="11" />
              </button>
            </span>
            <span v-if="r.key !== null" class="r-key">{{ r.key }}</span>
            <span v-if="r.key !== null" class="r-colon">:</span>
            <span class="r-val" :class="`t-${r.valueType}`">{{ r.preview }}</span>
          </div>
        </div>
      </div>

      <!--
        Float canvas controls at the lower right. Expansion and zoom apply only to the graph.
      -->
      <div class="canvas-controls" @pointerdown.stop>
        <button type="button" class="ui-icon-btn sm" :title="tr('全部展开')" :aria-label="tr('全部展开')" @click="expandAll"><ChevronsUpDown :size="14" /></button>
        <button type="button" class="ui-icon-btn sm" :title="tr('全部折叠')" :aria-label="tr('全部折叠')" @click="collapseAll"><ChevronsDownUp :size="14" /></button>
        <span class="ui-divider-v"></span>
        <button type="button" class="ui-icon-btn sm" :title="tr('缩小')" :aria-label="tr('缩小')" @click="zoomOut"><ZoomOut :size="14" /></button>
        <button type="button" class="zoom-reset mono" :title="tr('重置缩放')" @click="resetView">{{ Math.round(zoom * 100) }}%</button>
        <button type="button" class="ui-icon-btn sm" :title="tr('放大')" :aria-label="tr('放大')" @click="zoomIn"><ZoomIn :size="14" /></button>
        <button type="button" class="ui-icon-btn sm" :title="tr('适应窗口')" :aria-label="tr('适应窗口')" @click="doFit"><Scan :size="14" /></button>
      </div>
    </div>

    <!-- Tree view. -->
    <div v-else class="tree-wrap">
      <StructuredTreeNode :label="null" :value="scene.value" :depth="0" :query="query" />
    </div>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native JSON, YAML, and XML preview with a collapsible node graph and indented tree inspired by
// jsoncrack. Parse in the frontend through parse.ts. The parent supplies decodedText via text, as
// it does for CodeViewer.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import {
  AlertTriangle,
  Braces,
  ChevronsDownUp,
  ChevronsUpDown,
  CircleAlert,
  ListTree,
  Minus,
  Network,
  Plus,
  Scan,
  ZoomIn,
  ZoomOut,
} from 'lucide-vue-next';
import PreviewChromeSlot from '../PreviewChromeSlot.vue';
import PreviewState from '../PreviewState.vue';
import { parseStructured, type PFormat } from '../../model/structured/parse';
import { buildGraph, NODE_CAP, rowCenterY, type GEdge, type GNode, type GRow } from '../../model/structured/graph';
import { layoutGraph } from '../../model/structured/layout';
import { useGraphPanZoom } from '../../../../composables/useGraphPanZoom';
import StructuredTreeNode from './StructuredTreeNode.vue';

const props = defineProps<{
  text: string;
  format?: PFormat;
  query?: string;
}>();

const view = ref<'graph' | 'tree'>('graph');
const collapsed = ref<Set<string>>(new Set());
const canvasEl = ref<HTMLElement | null>(null);

const { panX, panY, zoom, isPanning, onWheel, onPointerDown, onPointerMove, onPointerUp, fit, zoomByButton, reset } =
  useGraphPanZoom();

// Parse text into the complete graph. Rebuild when text or format changes, independently of
// expansion.
const parsed = computed(() => parseStructured(props.text ?? '', props.format, tr));
const fullGraph = computed(() => (parsed.value.value ? buildGraph(parsed.value.value, tr) : null));

// Lay out the graph according to expansion and select visible nodes. layoutGraph assigns positions
// in place.
const scene = computed(() => {
  const p = parsed.value;
  if (p.error === 'empty') return { kind: 'empty' as const, format: p.format };
  if (!p.value || !fullGraph.value) {
    return { kind: 'error' as const, format: p.format, message: p.error ?? tr("解析失败") };
  }
  const g = fullGraph.value;
  const b = layoutGraph(g.nodes, { collapsed: collapsed.value });
  const visNodes = g.nodes.filter((n) => b.visible.has(n.id));
  const visEdges = g.edges.filter((e) => b.visible.has(e.from) && b.visible.has(e.to));
  return {
    kind: 'ok' as const,
    format: p.format,
    value: p.value,
    nodes: visNodes,
    edges: visEdges,
    nodeById: new Map(visNodes.map((n) => [n.id, n] as const)),
    bounds: { width: b.width, height: b.height },
    nodeCount: g.nodeCount,
    overCap: g.overCap,
  };
});

const okScene = computed(() => (scene.value.kind === 'ok' ? scene.value : null));
const format = computed<PFormat>(() => scene.value.format);
const nodes = computed<GNode[]>(() => okScene.value?.nodes ?? []);
const edges = computed<GEdge[]>(() => okScene.value?.edges ?? []);
const bounds = computed(() => okScene.value?.bounds ?? { width: 0, height: 0 });
const nodeCount = computed(() => okScene.value?.nodeCount ?? 0);
const overCap = computed(() => okScene.value?.overCap ?? false);

const viewportStyle = computed(() => ({
  transform: `translate(${panX.value}px, ${panY.value}px) scale(${zoom.value})`,
}));

const q = computed(() => (props.query ?? '').trim().toLowerCase());
// Cache match highlighting by term and visible nodes. Panning uses O(1) Set.has lookups without
// rescanning all node rows each frame.
const matched = computed(() => {
  const ids = new Set<string>();
  const rows = new Set<string>();
  const query = q.value;
  if (!query) return { ids, rows };
  for (const n of nodes.value) {
    let nodeHit = false;
    n.rows.forEach((r, i) => {
      const inRow =
        (r.key !== null && r.key.toLowerCase().includes(query)) ||
        r.preview.toLowerCase().includes(query);
      if (inRow) {
        rows.add(`${n.id}:${i}`);
        nodeHit = true;
      }
    });
    if (nodeHit) ids.add(n.id);
  }
  return { ids, rows };
});

function nodeStyle(n: GNode) {
  return { left: `${n.x}px`, top: `${n.y}px`, width: `${n.width}px` };
}

function rowTitle(r: GRow): string {
  const k = r.key !== null ? `${r.key}: ` : '';
  return `${k}${r.preview}`;
}

function edgePath(e: GEdge): string {
  const map = okScene.value?.nodeById;
  const from = map?.get(e.from);
  const to = map?.get(e.to);
  if (!from || !to) return '';
  const x1 = from.x + from.width;
  const y1 = from.y + rowCenterY(e.fromRowIndex);
  const x2 = to.x;
  const y2 = to.y + to.height / 2;
  const dx = Math.max(36, (x2 - x1) * 0.5);
  return `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
}

// ── Expand and collapse ──
function toggle(childId: string): void {
  const s = new Set(collapsed.value);
  if (s.has(childId)) s.delete(childId);
  else s.add(childId);
  collapsed.value = s;
}
function expandAll(): void {
  collapsed.value = new Set();
  nextTick(doFit);
}
function collapseAll(): void {
  const g = fullGraph.value;
  if (!g) return;
  const s = new Set<string>();
  for (const n of g.nodes) if (n.parentId !== null) s.add(n.id);
  collapsed.value = s;
  nextTick(doFit);
}

// ── Zoom and fit ──
function viewportSize() {
  const r = canvasEl.value?.getBoundingClientRect();
  return { width: r?.width ?? 0, height: r?.height ?? 0 };
}
/** The view the last fit produced. While the user has not zoomed or panned away
 *  from it, a resized canvas fits again — the preview may open while its pane is
 *  still growing, and a kept-open tab must not stay fitted to that first size. */
let fitted: { zoom: number; panX: number; panY: number } | null = null;
function doFit(): void {
  if (!okScene.value || !canvasEl.value) return;
  fit(okScene.value.bounds, viewportSize());
  fitted = { zoom: zoom.value, panX: panX.value, panY: panY.value };
}
function refitAfterResize(): void {
  const last = fitted;
  if (last && last.zoom === zoom.value && last.panX === panX.value && last.panY === panY.value) doFit();
}
const canvasObserver = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(refitAfterResize);
watch(canvasEl, (element, previous) => {
  if (previous) canvasObserver?.unobserve(previous);
  if (element) canvasObserver?.observe(element);
});
onBeforeUnmount(() => canvasObserver?.disconnect());
function zoomIn(): void {
  zoomByButton(1.2, viewportSize());
}
function zoomOut(): void {
  zoomByButton(1 / 1.2, viewportSize());
}
function resetView(): void {
  reset();
}

function fitIfGraph(): void {
  if (view.value === 'graph') doFit();
}

onMounted(() => nextTick(fitIfGraph));
watch(
  () => [props.text, props.format],
  () => {
    collapsed.value = new Set();
    nextTick(fitIfGraph);
  },
);
watch(view, (v) => {
  if (v === 'graph') nextTick(fitIfGraph);
});
</script>

<style scoped>
.structured-viewer {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--surface-primary);
}
/* ── Canvas ── */
.canvas {
  position: relative;
  flex: 1;
  min-height: 0;
  overflow: hidden;
  cursor: grab;
  background-color: var(--surface-primary);
  background-image: radial-gradient(var(--border-color) 1px, transparent 1px);
  background-size: 22px 22px;
}
.canvas.panning {
  cursor: grabbing;
}
.viewport {
  position: absolute;
  top: 0;
  left: 0;
  transform-origin: 0 0;
  will-change: transform;
}
.edges {
  position: absolute;
  top: 0;
  left: 0;
  overflow: visible;
  pointer-events: none;
}
.edge {
  fill: none;
  stroke: var(--border-color);
  stroke-width: 1.5;
}

.node {
  position: absolute;
  box-sizing: border-box;
  /*
   * Use the same six-pixel vertical padding as NODE_PAD_Y so node height and rowCenterY align edge
   * ports.
   */
  padding: 6px 0;
  background: var(--surface-secondary);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  box-shadow: var(--card-shadow);
  overflow: hidden;
}
.node.match {
  border-color: var(--accent-color);
  box-shadow: 0 0 0 2px var(--primary-glow);
}
.node.prim {
  border-style: dashed;
}

.row {
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 4px;
  height: 22px;
  padding: 0 8px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 22px;
  white-space: nowrap;
}
.row + .row {
  border-top: 1px solid var(--border-color);
}
.row.hit {
  background: var(--sev-warn-bg);
}

.row-lead {
  width: 14px;
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.row-toggle {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 14px;
  height: 14px;
  padding: 0;
  border: 1px solid var(--border-color);
  border-radius: 3px;
  background: var(--surface-tertiary);
  color: var(--text-secondary);
  cursor: pointer;
}
.row-toggle:hover {
  color: var(--text-primary);
  border-color: var(--accent-color);
}

.r-key {
  color: var(--accent-color);
  flex: none;
  max-width: 55%;
  overflow: hidden;
  text-overflow: ellipsis;
}
.r-colon {
  color: var(--text-secondary);
  flex: none;
}
.r-val {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  color: var(--text-primary);
}
.r-val.t-string {
  color: var(--sev-success-fg);
}
.r-val.t-number {
  color: var(--chart-3);
}
.r-val.t-boolean {
  color: var(--chart-4);
}
.r-val.t-null {
  color: var(--text-secondary);
  font-style: italic;
}
.r-val.t-object,
.r-val.t-array {
  color: var(--text-secondary);
}

.cap-banner {
  position: absolute;
  top: 8px;
  left: 8px;
  right: 8px;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  font-size: 11px;
  border: 1px solid var(--sev-warn-border);
  border-radius: var(--radius-sm);
  background: var(--sev-warn-bg);
  color: var(--sev-warn-fg);
}
/*
 * Draw the floating bottom-right controls as one outlined surface. The icon buttons inside it have
 * no individual outlines.
 */
.canvas-controls {
  position: absolute;
  right: 12px;
  bottom: 12px;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 4px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  background: var(--surface-secondary);
  box-shadow: var(--card-shadow);
  cursor: default;
}

.canvas-controls .ui-divider-v {
  height: 16px;
  margin: 0 4px;
}

.zoom-reset {
  min-width: 44px;
  height: 24px;
  padding: 0 4px;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
}

.zoom-reset:hover {
  background: var(--hover-bg);
  color: var(--text-primary);
}

.zoom-reset:focus-visible {
  outline: 2px solid var(--primary-color);
  outline-offset: -2px;
}

/* ── Tree view ── */
.tree-wrap {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 8px 6px;
}
</style>
