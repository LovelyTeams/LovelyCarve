import { ref, computed, onActivated, onBeforeUnmount, watch, type Ref, type ComputedRef } from 'vue';

export interface UseVirtualListOptions<T> {
  items: Ref<T[]> | ComputedRef<T[]>;
  itemHeight: number;
  containerRef: Ref<HTMLElement | null>;
  overscan?: number;
  /**
   * Server-side total row count for infinite scrolling. Compute scroll height and the visible
   * range against this total so the initial scrollbar represents the whole result. Omit unloaded
   * indexes until the host loads their pages in response to `range`. If this value is omitted or
   * below `items.length`, virtualize the loaded rows.
   */
  virtualCount?: Ref<number> | ComputedRef<number>;
}

export interface VirtualItem<T> {
  item: T;
  index: number;
}

export function useVirtualList<T>(opts: UseVirtualListOptions<T>) {
  const overscan = opts.overscan ?? 8;
  const scrollTop = ref(0);
  const viewportHeight = ref(0);

  let rafId: number | null = null;
  let attachedEl: HTMLElement | null = null;
  let ro: ResizeObserver | null = null;

  const flushScroll = () => {
    rafId = null;
    if (attachedEl) scrollTop.value = attachedEl.scrollTop;
  };

  const onScroll = () => {
    if (rafId !== null) return;
    rafId = requestAnimationFrame(flushScroll);
  };

  const measure = () => {
    if (attachedEl) viewportHeight.value = attachedEl.clientHeight;
  };

  const detach = () => {
    if (attachedEl) {
      attachedEl.removeEventListener('scroll', onScroll);
      attachedEl = null;
    }
    if (ro) {
      ro.disconnect();
      ro = null;
    }
  };

  const attach = (el: HTMLElement) => {
    detach();
    attachedEl = el;
    el.addEventListener('scroll', onScroll, { passive: true });
    scrollTop.value = el.scrollTop;
    measure();
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(measure);
      ro.observe(el);
    }
  };

  watch(
    opts.containerRef,
    (el) => {
      if (el) attach(el);
      else detach();
    },
    { immediate: true, flush: 'post' },
  );

  // Vue can move cached DOM back into the document when a KeepAlive component is reactivated. The
  // browser may reset scrollTop to zero without a scroll event, and ResizeObserver does not replay
  // viewport changes that occurred while inactive. Stale scrollTop or viewportHeight would leave a
  // blank top spacer and hide initial rows. Sync from the real DOM on activation even when
  // containerRef did not change, which means the attach watcher will not rerun. onActivated only
  // fires for cached components.
  onActivated(() => {
    if (!attachedEl) return;
    scrollTop.value = attachedEl.scrollTop;
    measure();
  });

  onBeforeUnmount(() => {
    detach();
    if (rafId !== null) cancelAnimationFrame(rafId);
  });

  const loadedCount = computed(() => opts.items.value.length);
  const itemCount = computed(() =>
    Math.max(loadedCount.value, opts.virtualCount?.value ?? 0),
  );
  const totalHeight = computed(() => itemCount.value * opts.itemHeight);

  const boundedScrollTop = computed(() => Math.min(
    scrollTop.value,
    Math.max(0, totalHeight.value - (viewportHeight.value || opts.itemHeight * 40)),
  ));
  watch([itemCount, viewportHeight], () => {
    const top = boundedScrollTop.value;
    if (scrollTop.value !== top) {
      scrollTop.value = top;
      if (attachedEl) attachedEl.scrollTop = top;
    }
  }, { flush: 'sync' });

  const range = computed(() => {
    const count = itemCount.value;
    if (count === 0) return { start: 0, end: 0 };
    // If viewport not measured yet, render a small head so SSR/first paint still shows content.
    const vh = viewportHeight.value > 0 ? viewportHeight.value : opts.itemHeight * 40;
    const start = Math.max(0, Math.floor(boundedScrollTop.value / opts.itemHeight) - overscan);
    const visibleCount = Math.ceil(vh / opts.itemHeight);
    const end = Math.min(count, start + visibleCount + overscan * 2);
    return { start, end };
  });

  const visibleItems = computed<VirtualItem<T>[]>(() => {
    const { start, end } = range.value;
    const items = opts.items.value;
    // An unloaded paging range can extend beyond loaded rows. Emit only rows that exist.
    const loadedEnd = Math.min(end, items.length);
    const result: VirtualItem<T>[] = new Array(Math.max(0, loadedEnd - start));
    for (let i = start; i < loadedEnd; i++) {
      result[i - start] = { item: items[i], index: i };
    }
    return result;
  });

  const paddingTop = computed(() => range.value.start * opts.itemHeight);
  // Calculate the bottom spacer from the last emitted row so it includes any unloaded part of the
  // range. Total height remains itemCount times row height before and after a page loads.
  const paddingBottom = computed(() => {
    const renderedEnd = Math.max(range.value.start, Math.min(range.value.end, loadedCount.value));
    return Math.max(0, (itemCount.value - renderedEnd) * opts.itemHeight);
  });

  function scrollToIndex(index: number, align: 'start' | 'center' | 'end' = 'center') {
    const el = attachedEl;
    if (!el) return;
    const clamped = Math.max(0, Math.min(index, itemCount.value - 1));
    const target = clamped * opts.itemHeight;
    let top = target;
    if (align === 'center') top = target - el.clientHeight / 2 + opts.itemHeight / 2;
    else if (align === 'end') top = target - el.clientHeight + opts.itemHeight;
    el.scrollTop = Math.max(0, Math.min(top, totalHeight.value - el.clientHeight));
    scrollTop.value = el.scrollTop;
  }

  function scrollToTop() {
    scrollTop.value = 0;
    if (attachedEl) attachedEl.scrollTop = 0;
  }

  return {
    visibleItems,
    paddingTop,
    paddingBottom,
    totalHeight,
    range,
    scrollToIndex,
    scrollToTop,
  };
}
