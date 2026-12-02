<template>
<Teleport to="body">
  <UiTransition kind="pop"><div
    v-if="open"
    ref="root"
    class="ui-menu column-picker"
    :style="{ left: `${position.left}px`, top: `${position.top}px`, maxHeight: `${position.maxHeight}px` }"
    role="dialog"
    tabindex="-1"
    :aria-label="tr('显示列')"
    @keydown="onKeydown"
  >
    <div class="column-picker-head">
      <span class="column-picker-title">{{ tr("显示列") }}</span>
      <span class="column-picker-count mono">{{ shownCount.toLocaleString() }} / {{ columns.length.toLocaleString() }}</span>
    </div>
    <label v-if="columns.length > SEARCH_THRESHOLD" class="ui-search column-picker-search">
      <Search :size="13" aria-hidden="true" />
      <input v-model="search" type="text" :placeholder="tr('过滤列名…')" :aria-label="tr('过滤显示列')" spellcheck="false" />
    </label>
    <div class="column-picker-list">
      <label v-for="column in listed" :key="column.id" class="ui-check column-picker-item" :title="isLastShown(column) ? tr('至少保留一列') : `${label(column)} · ${column.id}`">
        <input type="checkbox" :checked="isShown(column)" :disabled="isLastShown(column)" :aria-label="label(column)" @change="emit('toggle', column, ($event.target as HTMLInputElement).checked)" />
        <span class="column-picker-label">{{ label(column) }}</span>
      </label>
      <p v-if="!listed.length" class="column-picker-state">{{ tr("没有匹配的列") }}</p>
    </div>
    <div class="column-picker-foot">
      <button class="ui-btn sm" type="button" :disabled="!customized" @click="emit('reset')"><RotateCcw :size="13" aria-hidden="true" />{{ tr("恢复默认列") }}</button>
    </div>
  </div></UiTransition>
</Teleport>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { computed, nextTick, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { RotateCcw, Search } from 'lucide-vue-next';
import UiTransition from '../../../components/ui/UiTransition.vue';
import type { RecordColumn } from '../../../lib/ipc/analysisResults';

/**
 * The record table's column chooser, opened below its toolbar button: one checkbox per declared
 * field in declaration order, with the plugin's defaults restorable. The last shown column stays.
 */
const props = defineProps<{
  open: boolean;
  /** The button that opens the chooser; it is placed below it and gets the focus back. */
  anchor: HTMLElement | null;
  columns: readonly RecordColumn[];
  isShown: (column: RecordColumn) => boolean;
  label: (column: RecordColumn) => string;
  /** Some column differs from the plugin's declaration. */
  customized: boolean;
}>();
const emit = defineEmits<{ close: []; toggle: [column: RecordColumn, shown: boolean]; reset: [] }>();

const SEARCH_THRESHOLD = 8;
const WIDTH = 240;
const GAP = 6;
const MARGIN = 8;
const root = ref<HTMLElement | null>(null);
const search = ref('');
const position = reactive({ left: 0, top: 0, maxHeight: 360 });

const shownCount = computed(() => props.columns.filter(column => props.isShown(column)).length);
const listed = computed(() => {
  const needle = search.value.trim().toLowerCase();
  if (!needle) return props.columns;
  return props.columns.filter(column => props.label(column).toLowerCase().includes(needle) || column.id.toLowerCase().includes(needle));
});
function isLastShown(column: RecordColumn): boolean {
  return shownCount.value <= 1 && props.isShown(column);
}

function place() {
  const rect = props.anchor?.getBoundingClientRect();
  if (!rect) return;
  position.left = Math.max(MARGIN, Math.min(rect.right - WIDTH, window.innerWidth - WIDTH - MARGIN));
  position.top = rect.bottom + GAP;
  position.maxHeight = Math.max(160, window.innerHeight - position.top - MARGIN);
}

watch(() => props.open, open => {
  if (open) {
    search.value = '';
    place();
    document.addEventListener('pointerdown', onOutsidePointerDown, true);
    window.addEventListener('resize', close);
    void nextTick(() => root.value?.focus({ preventScroll: true }));
    return;
  }
  stopListeners();
  // Runs before the chooser unmounts, while it can still tell whether the focus is inside it.
  const focused = document.activeElement;
  if ((root.value?.contains(focused) || focused === document.body || focused === null) && props.anchor?.isConnected) {
    props.anchor.focus({ preventScroll: true });
  }
}, { flush: 'sync' });
function stopListeners() {
  document.removeEventListener('pointerdown', onOutsidePointerDown, true);
  window.removeEventListener('resize', close);
}
onBeforeUnmount(stopListeners);

function close() {
  emit('close');
}
/** A press outside closes the chooser; its own button toggles it instead. */
function onOutsidePointerDown(event: PointerEvent) {
  const target = event.target;
  if (target instanceof Node && (root.value?.contains(target) || props.anchor?.contains(target))) return;
  close();
}
function onKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape' || event.isComposing) return;
  event.preventDefault();
  event.stopPropagation();
  close();
}
</script>

<style scoped>
/* Teleported to body with ui-menu chrome, like the column filter. */
.column-picker {
  position: fixed;
  z-index: 9000;
  width: 240px;
  transform-origin: top right;
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
  font-family: var(--font-ui);
  border-radius: var(--radius-lg);
  outline: none;
}
.column-picker-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 4px; }
.column-picker-title { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-primary); font-size: 12px; font-weight: 600; }
.column-picker-count { flex-shrink: 0; color: var(--text-secondary); font-size: 11px; font-variant-numeric: tabular-nums; }
.column-picker-list { flex: 1 1 auto; min-height: 0; overflow-y: auto; display: flex; flex-direction: column; gap: 1px; }
.column-picker-item { display: flex; min-height: 28px; padding: 0 8px; border-radius: var(--radius-sm); }
.column-picker-item:hover { background: var(--hover-bg); }
.column-picker-label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.column-picker-state { margin: 0; padding: 12px 0; color: var(--text-secondary); font-size: 12px; text-align: center; }
.column-picker-foot { display: flex; justify-content: flex-end; }
</style>
