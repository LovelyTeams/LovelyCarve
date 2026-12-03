<template>
  <aside ref="panel" class="detail-dock" :class="placement" :style="sizeStyle" :aria-label="label" @keydown.esc.stop="$emit('close')">
    <div class="dock-resize" role="separator" :aria-label="bottom ? tr('调整详情高度') : tr('调整详情宽度')"
      :title="bottom ? tr('拖动调整高度，双击恢复默认高度') : tr('拖动调整宽度，双击恢复默认宽度')"
      :aria-orientation="bottom ? 'horizontal' : 'vertical'" tabindex="0" :aria-valuenow="sizes[placement]"
      :aria-valuemin="AXES[placement].min" :aria-valuemax="AXES[placement].max"
      @pointerdown="startResize" @dblclick="resetSize" @keydown="onResizeKey" />
    <header class="dock-header">
      <slot name="leading" />
      <div class="dock-title">
        <strong :title="titleHint || title">{{ label }}</strong>
        <span v-if="subtitle" :title="subtitle">{{ subtitle }}</span>
      </div>
      <slot name="actions" />
      <button class="ui-icon-btn" type="button" :title="closeLabel" :aria-label="closeLabel" @click="$emit('close')"><X :size="16" /></button>
    </header>
    <div ref="body" v-content-motion="contentKey" class="dock-body"><slot /></div>
  </aside>
</template>

<script lang="ts">
import { ref } from 'vue';

/** Beside the table it details (width) or below it (height). */
export type DetailDockPlacement = 'right' | 'bottom';

const AXES = {
  right: { key: 'lovelycarve-detail-width', fallback: 380, min: 300, max: 720, cssProperty: 'width' },
  bottom: { key: 'lovelycarve-detail-height', fallback: 320, min: 160, max: 900, cssProperty: 'height' },
} as const;

function clampSize(placement: DetailDockPlacement, value: number): number {
  const { min, max } = AXES[placement];
  return Math.round(Math.max(min, Math.min(max, value)));
}

function storedSize(placement: DetailDockPlacement): number {
  const { key, fallback, min, max } = AXES[placement];
  try {
    const saved = Number(localStorage.getItem(key));
    return saved >= min && saved <= max ? saved : fallback;
  } catch {
    return fallback;
  }
}

/**
 * Shared by every dock of a placement, so search, carving, timeline and record pages open at the
 * same width, and the docks below a table at the same height.
 */
const sizes = ref<Record<DetailDockPlacement, number>>({ right: storedSize('right'), bottom: storedSize('bottom') });

function saveSize(placement: DetailDockPlacement) {
  try { localStorage.setItem(AXES[placement].key, String(sizes.value[placement])); }
  catch { /* Keep the size for this session. */ }
}
</script>

<script setup lang="ts">
import { tr } from '../../composables/useLocale';

import { computed, nextTick, onBeforeUnmount, watch } from 'vue';
import { X } from 'lucide-vue-next';
import { vContentMotion } from '../../composables/uiMotionDirectives';
import { animateUi } from '../../composables/useUiMotion';

const props = withDefaults(defineProps<{
  label: string;
  title: string;
  closeLabel: string;
  /** Full value for the title tooltip when the title is a short name. */
  titleHint?: string;
  subtitle?: string;
  /** Identity of the shown record: a change fades the body and scrolls it back to the top. */
  contentKey?: string | number;
  /** Beside the table (the default) or below it. */
  placement?: DetailDockPlacement;
}>(), { placement: 'right' });
defineEmits<{ close: [] }>();

const panel = ref<HTMLElement | null>(null);
const body = ref<HTMLElement | null>(null);
const bottom = computed(() => props.placement === 'bottom');
const sizeStyle = computed(() => ({ [AXES[props.placement].cssProperty]: `${sizes.value[props.placement]}px` }));
watch(() => props.contentKey, () => {
  if (body.value) body.value.scrollTop = 0;
});

function setSize(value: number) {
  sizes.value = { ...sizes.value, [props.placement]: clampSize(props.placement, value) };
  saveSize(props.placement);
}

/** The divider sits on the table side: towards the table grows the dock. */
function onResizeKey(event: KeyboardEvent) {
  const grow = bottom.value ? 'ArrowUp' : 'ArrowLeft';
  const shrink = bottom.value ? 'ArrowDown' : 'ArrowRight';
  if (event.key !== grow && event.key !== shrink) return;
  event.preventDefault();
  setSize(sizes.value[props.placement] + (event.key === grow ? 24 : -24));
}

/** Double-clicking the divider eases the dock back to the default size. */
async function resetSize() {
  const element = panel.value;
  const property = AXES[props.placement].cssProperty;
  const from = element?.getBoundingClientRect()[property] ?? 0;
  setSize(AXES[props.placement].fallback);
  await nextTick();
  const to = element?.getBoundingClientRect()[property] ?? 0;
  if (element && from && Math.abs(to - from) >= 1) {
    animateUi(element, [{ [property]: `${from}px` }, { [property]: `${to}px` }], undefined, { speed: 'normal', easing: 'expand' });
  }
}

let stopResize: (() => void) | undefined;
function startResize(event: PointerEvent) {
  if (event.button !== 0) return;
  event.preventDefault();
  stopResize?.();
  const handle = event.currentTarget as HTMLElement;
  const vertical = bottom.value;
  const start = vertical ? event.clientY : event.clientX;
  // Start from the rendered size: the host's room may hold the dock below the stored value.
  const startSize = panel.value?.getBoundingClientRect()[AXES[props.placement].cssProperty] ?? sizes.value[props.placement];
  const move = (next: PointerEvent) => {
    const value = startSize + start - (vertical ? next.clientY : next.clientX);
    sizes.value = { ...sizes.value, [props.placement]: clampSize(props.placement, value) };
  };
  const stop = () => {
    handle.removeEventListener('pointermove', move);
    handle.removeEventListener('pointerup', stop);
    handle.removeEventListener('pointercancel', stop);
    handle.removeEventListener('lostpointercapture', stop);
    if (handle.hasPointerCapture(event.pointerId)) handle.releasePointerCapture(event.pointerId);
    stopResize = undefined;
    saveSize(props.placement);
  };
  handle.setPointerCapture(event.pointerId);
  handle.addEventListener('pointermove', move);
  handle.addEventListener('pointerup', stop);
  handle.addEventListener('pointercancel', stop);
  handle.addEventListener('lostpointercapture', stop);
  stopResize = stop;
}
onBeforeUnmount(() => stopResize?.());
</script>

<style scoped>
/* Detail dock of the search, carving, timeline and record pages, drawn like the file list's
   preview dock (FilePreviewDock): a resizable pane with a 48px header strip.
   - right: a column beside the table. Hosts wrap it in <UiTransition kind="dock"> and give the
     row holding it `position: relative; container: detail-host / inline-size`; in narrow rows it
     floats over the table.
   - bottom: a band below the table across the full width. Hosts wrap it in
     <UiTransition kind="collapse"> inside a column that gives the table a minimum height; the
     dock shrinks before the table does.
   Neither opening it nor switching pages changes the native window bounds. */
.detail-dock {
  position: relative; display: flex; flex-direction: column; flex: none;
  min-width: 300px; max-width: 48%; min-height: 0;
  background: var(--surface-secondary);
}
.detail-dock.bottom { flex: 0 1 auto; min-width: 0; max-width: none; min-height: 160px; }
/* The table-side rule is an overlay rather than a border so the content box keeps the full
   minimum size below. */
.detail-dock::before { content: ''; position: absolute; z-index: 4; background: var(--border-color); pointer-events: none; }
.detail-dock.right::before { top: 0; bottom: 0; left: 0; width: 1px; }
.detail-dock.bottom::before { top: 0; left: 0; right: 0; height: 1px; }
.dock-resize { position: absolute; z-index: 5; touch-action: none; transition: background var(--transition-fast); }
.right > .dock-resize { left: -4px; top: 0; bottom: 0; width: 8px; cursor: col-resize; }
.bottom > .dock-resize { top: -4px; left: 0; right: 0; height: 8px; cursor: row-resize; }
.dock-resize:hover, .dock-resize:focus-visible { background: var(--primary-glow); outline: none; }
/* Content never narrows below the dock minimum: the horizontal entrance then
   uncovers it from the right instead of re-wrapping it every frame. */
.right .dock-header, .right .dock-body { min-width: 300px; }
.dock-header { display: flex; align-items: center; gap: 8px; flex-shrink: 0; min-height: 48px; padding: 6px 8px 6px 14px; border-bottom: 1px solid var(--border-color); background: var(--surface-primary); }
.dock-title { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.dock-title strong { overflow: hidden; font-size: 13px; font-weight: 600; text-overflow: ellipsis; white-space: nowrap; }
.dock-title span { overflow: hidden; color: var(--text-secondary); font-size: 11px; text-overflow: ellipsis; white-space: nowrap; }
.dock-body { flex: 1; min-height: 0; overflow: auto; }
@container detail-host (max-width: 800px) {
  .detail-dock.right { position: absolute; top: 0; right: 0; bottom: 0; z-index: 6; max-width: 85%; box-shadow: var(--modal-shadow); }
}
</style>
