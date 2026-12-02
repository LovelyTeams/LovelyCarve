import { onUnmounted, ref, type Ref } from 'vue';

export interface MarqueeRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

const MARQUEE_THRESHOLD = 5; // Drag must exceed this pixel threshold so a normal click stays a click.
const MARQUEE_EDGE = 28; // Start autoscroll when the pointer is within this distance of the top or bottom edge.
const MARQUEE_MAX_STEP = 18; // Maximum autoscroll pixels per animation frame.
const MARQUEE_ROW_SLOP = 6; // Hit tolerance. Grazing a row's edge by just a few pixels does not include it.
// Treat click and dblclick events in this window after drag completion as leftover drag events.
const MARQUEE_CLICK_GUARD_MS = 200;

/**
 * Drag with the left button from the table body or a row checkbox. Toggle each covered row
 * relative to its initial checked state. A stationary checkbox click works normally. Alt+drag uses
 * browser text selection for copying cell text.
 *
 * Rows and virtualization spacers use a fixed `rowHeight`, so divide the vertical interval by it
 * to find covered rows independently of the rendered DOM.
 */
export function useMarqueeSelection(options: {
  /** Scrolling table container, including the sticky header. */
  container: Ref<HTMLElement | null>;
  /** Filtered and sorted rows in display order. */
  rows: Readonly<Ref<readonly { id: string }[]>>;
  rowHeight: number;
  checkedIds: Ref<Set<string>>;
  /**
   * Return true to block starting a drag, such as while loading with a state row above stale data.
   */
  isBlocked: () => boolean;
}) {
  const { container, rows, rowHeight, checkedIds } = options;

  const marqueeRect = ref<MarqueeRect | null>(null);
  let anchor = { x: 0, y: 0 }; // Anchor in scrolling content coordinates.
  let pointer = { x: 0, y: 0 }; // Current pointer in viewport coordinates.
  let base = new Set<string>();
  let tracking = false;
  let headerHeight = 0;
  let rafId: number | null = null;
  let endedAt = -Infinity;
  // Last applied hit interval. If the rows and interval are unchanged, avoid rebuilding the checked
  // set for every pixel over a large flat list.
  let applied = { first: 0, last: -1, listLen: -1 };

  function onMarqueeMouseDown(e: MouseEvent) {
    if (e.button !== 0 || e.altKey) return;
    if (options.isBlocked()) return;
    const wrap = container.value;
    if (!wrap) return;
    // Exclude header select-all, funnel, and sort controls. Row checkboxes can start a drag, and
    // the movement threshold preserves stationary clicks.
    if ((e.target as HTMLElement).closest('button, a, thead')) return;
    const rect = wrap.getBoundingClientRect();
    const px = e.clientX - rect.left;
    const py = e.clientY - rect.top;
    // Ignore drags starting on the scrollbar.
    if (px >= wrap.clientWidth || py >= wrap.clientHeight) return;
    // Prevent default text selection and drag behavior on mousedown without suppressing click.
    // Explicitly focus the container because shortcuts such as Ctrl+A depend on its focus.
    e.preventDefault();
    wrap.focus({ preventScroll: true });
    anchor = { x: px + wrap.scrollLeft, y: py + wrap.scrollTop };
    pointer = { x: e.clientX, y: e.clientY };
    // Toggle rows against the fixed selection from initial press. A row leaving the rectangle
    // restores its original state, and rows never covered stay unchanged. Escape, Clear Checked, or
    // the header checkbox clears the selection.
    base = new Set(checkedIds.value);
    headerHeight = wrap.querySelector('thead')?.offsetHeight ?? 0;
    applied = { first: 0, last: -1, listLen: -1 };
    tracking = true;
    window.addEventListener('mousemove', onMouseMove);
    window.addEventListener('mouseup', onMouseUp);
    // Recompute the rectangle and covered rows if the user scrolls while holding the button.
    wrap.addEventListener('scroll', update);
  }

  function onMouseMove(e: MouseEvent) {
    // If focus loss prevented mouseup, finish when the left button is no longer held.
    if ((e.buttons & 1) === 0) {
      onMouseUp();
      return;
    }
    pointer = { x: e.clientX, y: e.clientY };
    update();
  }

  function update() {
    const wrap = container.value;
    if (!wrap || !tracking) return;
    const rect = wrap.getBoundingClientRect();
    const cx = Math.min(Math.max(pointer.x - rect.left, 0), wrap.clientWidth) + wrap.scrollLeft;
    const cy = Math.min(Math.max(pointer.y - rect.top, 0), wrap.clientHeight) + wrap.scrollTop;
    if (
      !marqueeRect.value &&
      Math.abs(cx - anchor.x) < MARQUEE_THRESHOLD &&
      Math.abs(cy - anchor.y) < MARQUEE_THRESHOLD
    ) {
      return; // Below the movement threshold, retain ordinary click behavior.
    }
    const top = Math.min(anchor.y, cy);
    const bottom = Math.max(anchor.y, cy);
    marqueeRect.value = {
      left: Math.min(anchor.x, cx),
      top,
      width: Math.abs(cx - anchor.x),
      height: bottom - top,
    };
    const list = rows.value;
    // A marquee grazing the bottom few pixels of the first row should start selecting on the second
    // row, not inadvertently check both.
    let first = Math.max(0, Math.floor((top - headerHeight + MARQUEE_ROW_SLOP) / rowHeight));
    let last = Math.min(list.length - 1, Math.floor((bottom - headerHeight - 1 - MARQUEE_ROW_SLOP) / rowHeight));
    if (first > last) {
      // For a rectangle smaller than the tolerance, use any intersection so a short within-row drag
      // can still select its row.
      first = Math.max(0, Math.floor((top - headerHeight) / rowHeight));
      last = Math.min(list.length - 1, Math.floor((bottom - headerHeight - 1) / rowHeight));
    }
    if (first !== applied.first || last !== applied.last || list.length !== applied.listLen) {
      applied = { first, last, listLen: list.length };
      const next = new Set(base);
      for (let i = first; i <= last; i++) {
        const id = list[i].id;
        if (base.has(id)) next.delete(id);
        else next.add(id);
      }
      checkedIds.value = next;
    }
    if (rafId === null) rafId = requestAnimationFrame(autoScroll);
  }

  // Autoscroll near the top or bottom table edge so drag selection extends beyond the viewport.
  function autoScroll() {
    const wrap = container.value;
    if (!wrap || !marqueeRect.value) {
      rafId = null;
      return;
    }
    // Request the next frame before calling update, so update sees an active rafId and does not
    // schedule a second loop.
    rafId = requestAnimationFrame(autoScroll);
    const rect = wrap.getBoundingClientRect();
    const py = pointer.y - rect.top;
    let dy = 0;
    if (py < MARQUEE_EDGE) {
      dy = -Math.ceil(Math.min(1, (MARQUEE_EDGE - py) / MARQUEE_EDGE) * MARQUEE_MAX_STEP);
    } else if (py > wrap.clientHeight - MARQUEE_EDGE) {
      dy = Math.ceil(Math.min(1, (py - (wrap.clientHeight - MARQUEE_EDGE)) / MARQUEE_EDGE) * MARQUEE_MAX_STEP);
    }
    if (dy !== 0) {
      const before = wrap.scrollTop;
      wrap.scrollTop = before + dy;
      if (wrap.scrollTop !== before) update();
    }
  }

  function onMouseUp(e?: MouseEvent) {
    // Releasing a right or middle button during a left-button drag does not end the selection.
    if (e && e.button !== 0) return;
    window.removeEventListener('mousemove', onMouseMove);
    window.removeEventListener('mouseup', onMouseUp);
    container.value?.removeEventListener('scroll', update);
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    // A release can synthesize a click at its endpoint. Callers ignore it through
    // marqueeJustEnded().
    if (marqueeRect.value) endedAt = performance.now();
    tracking = false;
    marqueeRect.value = null;
  }

  onUnmounted(() => onMouseUp());

  return {
    marqueeRect,
    onMarqueeMouseDown,
    /** Abort an active drag when a reload clears checks and replaces the rows. */
    cancelMarquee: () => onMouseUp(),
    /**
     * After dragging, ignore click and dblclick events on rows or checkboxes caused by the
     * release.
     */
    marqueeJustEnded: () => performance.now() - endedAt < MARQUEE_CLICK_GUARD_MS,
  };
}
