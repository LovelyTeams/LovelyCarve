import { computed, nextTick, onScopeDispose, reactive, ref, watch, type Ref } from 'vue';
import { COLUMNS, type ColumnDef, type DiskFsNode } from '../model/model';
import type { FileNavigationFrame } from '../model/navigation';
import { SIZE_UNITS, LARGE_FILE_LIST } from '../model/filters';
import { useSizeFilter } from './useSizeFilter';
import { useTimeFilters } from './useTimeFilters';
import { usePathFilter } from './usePathFilter';
import type { ImageId } from '../../../lib/ipc/ids';

/** Query filter state and its floating editor share a single panel-scoped owner. */
export function useFileFilters(options: {
  imageId: () => ImageId;
  entries: Ref<DiskFsNode[]>;
  stack: Ref<FileNavigationFrame[]>;
  flatMode: Ref<boolean>;
  loading: Ref<boolean>;
  container: () => HTMLElement | null;
  fullPathOf: (node: DiskFsNode) => string;
  loadCurrent: () => Promise<void>;
  closeRowMenu: () => void;
}) {
  const { entries, stack, flatMode: deepsearch, loading, fullPathOf, loadCurrent } = options;
  const pathSuggestEl = ref<HTMLElement | null>(null);
  let disposed = false;
  let popoverGeneration = 0;
  const filters = reactive<Record<string, string>>(
    Object.fromEntries(
      COLUMNS.filter(c => c.filterMode === 'text' || c.filterMode === 'bool').map(c => [c.key, '']),
    ),
  );

  // Effective filters. Keep them in sync on small lists and debounce for 200 ms above
  // LARGE_FILE_LIST to avoid filtering a huge flat view on each keystroke. Inputs, funnel
  // highlights, and path-follow use immediate filters. filteredEntries uses this debounced value.
  const effectiveFilters = reactive<Record<string, string>>({ ...filters });
  let filterDebounceTimer: number | null = null;

  watch(filters, () => {
    const apply = () => {
      for (const k of Object.keys(filters)) effectiveFilters[k] = filters[k];
    };
    if (entries.value.length <= LARGE_FILE_LIST) {
      if (filterDebounceTimer !== null) {
        window.clearTimeout(filterDebounceTimer);
        filterDebounceTimer = null;
      }
      apply();
      return;
    }
    if (filterDebounceTimer !== null) window.clearTimeout(filterDebounceTimer);
    filterDebounceTimer = window.setTimeout(() => {
      filterDebounceTimer = null;
      apply();
    }, 200);
  });

  const {
    sizeFilter,
    sizeFilterErrors,
    resetSizeFilter,
    appliedSizePredicate,
    sizeFilterEffective,
    applySizeFilter: applySizeFilterState,
    disableSizeFilter: disableSizeFilterState,
    sizeFilterSummary,
  } = useSizeFilter();
  const SIZE_UNIT_OPTIONS = SIZE_UNITS.map(unit => ({ value: unit, label: unit }));

  function applySizeFilter() {
    if (applySizeFilterState()) hideFilterPopover();
    else nextTick(() => filterPopoverEl.value?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
  }

  function disableSizeFilter() {
    disableSizeFilterState();
    hideFilterPopover();
  }

  // Ignore Enter and Escape during IME composition. Let Enter activate a focused button normally,
  // so pressing it on a Disable button cannot enable the column filter instead.
  function onSizeFormEnter(e: KeyboardEvent) {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.target instanceof HTMLElement && e.target.tagName === 'BUTTON') return;
    e.preventDefault();
    applySizeFilter();
  }

  function onFilterCloseKey(e: KeyboardEvent) {
    if (e.isComposing || e.keyCode === 229) return;
    e.preventDefault();
    // Stop Escape from reaching the document's row-menu handler, which could also close the detail
    // panel or clear checked rows.
    e.stopPropagation();
    hideFilterPopover();
  }

  const {
    timeFilters,
    timeFilterErrors,
    activeTimeFilterKeys,
    popoverTimeFilter,
    timeCalOpen,
    timeCalCursor,
    timeCalTime,
    timeCalCells,
    isTimeColumn,
    timeFilterEffectiveOf,
    applyTimeFilterForKey,
    disableTimeFilterForKey,
    resetTimeFilter,
    resetAllTimeFilters,
    timeFilterSummary,
    matchesTimeFilter,
    toggleTimeCal,
    moveTimeCal,
    pickCalTime,
    pickTimeCalDay,
    pickTimeCalToday,
    clearTimeCalRow,
  } = useTimeFilters({
    filterKey: () => filterPopover.key,
    getPopoverElement: () => filterPopoverEl.value,
  });

  function applyPopoverTimeFilter() {
    if (applyTimeFilterForKey(filterPopover.key)) hideFilterPopover();
    else nextTick(() => filterPopoverEl.value?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
  }

  function disablePopoverTimeFilter() {
    disableTimeFilterForKey(filterPopover.key);
    hideFilterPopover();
  }

  function onTimeFormEnter(e: KeyboardEvent) {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.target instanceof HTMLElement && e.target.tagName === 'BUTTON') return;
    e.preventDefault();
    applyPopoverTimeFilter();
  }

  const activeFilterCount = computed(
    () =>
      Object.values(filters).filter(v => v.trim() !== '').length +
      (sizeFilterEffective.value ? 1 : 0) +
      activeTimeFilterKeys.value.length,
  );

  function isColumnFiltered(key: string): boolean {
    if (key === 'size') return sizeFilterEffective.value;
    if (isTimeColumn(key)) return timeFilterEffectiveOf(key);
    return !!filters[key]?.trim();
  }

  // The funnel tooltip summarizes the applied filter snapshot.
  function filterSummaryOf(key: string): string {
    if (key === 'size') {
      return sizeFilterSummary();
    }
    if (isTimeColumn(key)) {
      return timeFilterSummary(key);
    }
    return filters[key] ?? '';
  }

  function clearAllFilters() {
    for (const k of Object.keys(filters)) filters[k] = '';
    // Apply clears immediately, bypassing the large-list debounce.
    for (const k of Object.keys(effectiveFilters)) effectiveFilters[k] = '';
    resetSizeFilter();
    resetAllTimeFilters();
  }

  /**
   * Remove one column condition from its chip and apply the change immediately, as with clearing
   * all.
   */
  function clearColumnFilter(key: string) {
    if (key === 'size') resetSizeFilter();
    else if (isTimeColumn(key)) resetTimeFilter(key);
    else if (key in filters) {
      filters[key] = '';
      effectiveFilters[key] = '';
    }
    if (filterPopover.visible && filterPopover.key === key) hideFilterPopover();
  }

  // ── Column filter popover ──
  // Click the funnel to show the input below the header. Typing filters immediately. Escape, Enter,
  // outside presses, and relevant scroll close it. Teleport to body to avoid clipping and reuse the
  // context menu's fixed positioning and viewport clamping.
  const filterPopover = reactive({ visible: false, key: '', x: 0, y: 0, width: 232 });
  const filterPopoverEl = ref<HTMLElement | null>(null);
  const filterPopoverColumn = computed(
    () => COLUMNS.find(c => c.key === filterPopover.key) ?? null,
  );
  // Capture horizontal scroll when opening. A sticky header keeps its anchors during vertical
  // scrolling. Only horizontal scroll shifts the funnel relative to the popover.
  let popoverAnchorScrollLeft = 0;

  function focusPopoverInput() {
    const first = filterPopoverEl.value?.querySelector<HTMLInputElement>('input[type="text"]');
    first?.focus();
    first?.select();
  }

  function toggleFilterPopover(e: MouseEvent, c: ColumnDef) {
    options.closeRowMenu();
    if (filterPopover.visible && filterPopover.key === c.key) {
      hideFilterPopover();
      return;
    }
    // Give size and time forms more width than keyword filters. Size uses three form rows. Time
    // needs seven 34px calendar cells plus spacing, three 34px wheel columns, and panel padding,
    // borders, and gap. Use a wider path picker for full-path suggestions too.
    const request = ++popoverGeneration;
    const width =
      c.key === 'path' ? 384 : c.filterMode === 'size' ? 300 : c.filterMode === 'time' ? 404 : 232;
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    filterPopover.key = c.key;
    filterPopover.width = width;
    filterPopover.x = Math.max(8, Math.min(rect.left, window.innerWidth - width - 8));
    filterPopover.y = rect.bottom + 6;
    filterPopover.visible = true;
    timeCalOpen.value = null;
    closePathSuggest();
    if (c.key === 'path') ensureCurrentPathLevel(); // Prefetch the current level so entering "/" has immediate suggestions.
    popoverAnchorScrollLeft = options.container()?.scrollLeft ?? 0;
    nextTick(() => {
      if (disposed || request !== popoverGeneration || !filterPopover.visible) return;
      focusPopoverInput();
      document.addEventListener('pointerdown', onFilterOutsidePointerDown);
      document.addEventListener('scroll', onFilterScrollAway, { capture: true, passive: true });
    });
  }

  // Use outside pointerdown with a containment check so dragging text inside an input and releasing
  // outside does not misfire. A click synthesized at the common body ancestor would close it.
  function onFilterOutsidePointerDown(e: PointerEvent) {
    const t = e.target;
    if (!(t instanceof Element)) return;
    if (filterPopoverEl.value?.contains(t)) return;
    // The UiSelect unit menu is teleported under body but belongs to the popover interaction.
    if (t.closest('.ui-select-list')) return;
    // Handle filter changes on click for funnels and condition chips. Right and middle buttons do
    // not fire that click, so they still need to count as outside presses.
    if (e.button === 0 && t.closest('.head-funnel, [data-filter-anchor]')) return;
    hideFilterPopover();
  }

  // Document scroll capture receives events from the popover's inputs too. Long hashes or paths can
  // scroll an input as its caret moves. Ignore internal events.
  function onFilterScrollAway(e: Event) {
    const t = e.target;
    if (t instanceof Node && filterPopoverEl.value?.contains(t)) return;
    if (t instanceof Element && t.closest('.ui-select-list')) return;
    // Filtering can shorten the virtual list and clamp its vertical scroll. The sticky header keeps
    // the funnel in place, so close only on horizontal scroll.
    const wrap = options.container();
    if (wrap && t === wrap) {
      if (loading.value) {
        // Loading can collapse the table to one state row and clamp scrollLeft. Recalculate the
        // anchor instead of closing the active input because this is a layout change. Path-follow
        // can load on each keystroke.
        popoverAnchorScrollLeft = wrap.scrollLeft;
        return;
      }
      if (wrap.scrollLeft === popoverAnchorScrollLeft) return;
    }
    hideFilterPopover();
  }

  function hideFilterPopover() {
    popoverGeneration++;
    filterPopover.visible = false;
    timeCalOpen.value = null;
    closePathSuggest();
    document.removeEventListener('pointerdown', onFilterOutsidePointerDown);
    document.removeEventListener('scroll', onFilterScrollAway, { capture: true });
  }

  function clearPopoverFilter() {
    if (filterPopover.key) filters[filterPopover.key] = '';
    focusPopoverInput();
  }

  const {
    pathSuggestIndex,
    pathSuggestMatches,
    pathSuggestVisible,
    pathSuggestLoadingVisible,
    rebasePathFilterToStack,
    resolveAbsoluteDirStack,
    invalidatePathLevels,
    invalidatePathFollow,
    ensureCurrentPathLevel,
    closePathSuggest,
    onPathSuggestClick,
    onTextFilterInput,
    onTextFilterFocus,
    onTextFilterKeydown,
  } = usePathFilter({
    imageId: () => options.imageId(),
    stack,
    filters,
    entries,
    flatMode: deepsearch,
    filterPopover,
    filterPopoverEl,
    fullPathOf,
    loadCurrent,
    hideFilterPopover,
    suggestionElement: pathSuggestEl,
  });

  onScopeDispose(() => {
    disposed = true;
    if (filterDebounceTimer !== null) window.clearTimeout(filterDebounceTimer);
    hideFilterPopover();
  });
  return {
    filters, effectiveFilters, sizeFilter, sizeFilterErrors, timeFilters, timeFilterErrors, activeTimeFilterKeys, appliedSizePredicate, matchesTimeFilter,
    resetSizeFilter, resetTimeFilter, activeFilterCount, isColumnFiltered, filterSummaryOf, clearAllFilters, clearColumnFilter,
    filterPopover, filterPopoverEl, filterPopoverColumn, toggleFilterPopover, hideFilterPopover,
    rebasePathFilterToStack, resolveAbsoluteDirStack, invalidatePathLevels, invalidatePathFollow,
    onSizeFormEnter, onFilterCloseKey, applySizeFilter, disableSizeFilter, SIZE_UNIT_OPTIONS,
    popoverTimeFilter, onTimeFormEnter, timeCalOpen, timeCalCursor, timeCalTime, timeCalCells,
    toggleTimeCal, moveTimeCal, pickCalTime, pickTimeCalDay, pickTimeCalToday, clearTimeCalRow,
    applyPopoverTimeFilter, disablePopoverTimeFilter, onTextFilterInput, onTextFilterFocus, onTextFilterKeydown,
    pathSuggestVisible, pathSuggestMatches, pathSuggestLoadingVisible, pathSuggestIndex, pathSuggestEl,
    onPathSuggestClick, clearPopoverFilter,
  };
}
