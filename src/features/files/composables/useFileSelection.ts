import { computed, ref } from 'vue';
import type { DiskFsNode as FsNode } from '../model/model';

/** Stable cursor rows and node-deduplicated visible selection are distinct identities. */
export function useFileSelection(options: {
  rows: () => FsNode[];
  marqueeJustEnded: () => boolean;
}) {
  const selectedKey = ref<string | null>(null);
  const checkedIds = ref<Set<string>>(new Set());

  const allSelected = computed(() => {
    // Skip the O(n) every check when the checked set is smaller than the unique visible rows. Large
    // flat views would otherwise scan the table on every selection change or drag frame.
    const distinct = filteredById.value.size;
    if (distinct === 0 || checkedIds.value.size < distinct) return false;
    return options.rows().every(n => checkedIds.value.has(n.id));
  });

  // The header checkbox describes the visible selection regardless of how checks were made: checked
  // for all, indeterminate for some, empty for none. Clicking toggles all visible rows.
  const headerChecked = computed(() => allSelected.value);
  const headerIndeterminate = computed(
    () => !allSelected.value && checkedStats.value.count > 0,
  );

  function toggleAll() {
    const next = new Set(checkedIds.value);
    if (allSelected.value) {
      options.rows().forEach(n => next.delete(n.id));
    } else {
      options.rows().forEach(n => next.add(n.id));
    }
    checkedIds.value = next;
  }

  // Store the row ID of the last individually clicked checkbox as the Shift+click anchor. Indexes
  // move after filtering or sorting, while the ID still identifies the row.
  let lastCheckAnchorId: string | null = null;

  function onCheckClick(e: MouseEvent, id: string) {
    const box = e.target as HTMLInputElement;
    // If a drag begins and ends on the same checkbox, the browser dispatches a click that toggles
    // it natively after mouseup. Restore the DOM checkbox to the actual drag-selection state.
    if (options.marqueeJustEnded()) {
      box.checked = checkedIds.value.has(id);
      return;
    }
    // Let native checkbox activation run. It updates checked before click dispatch, so the handler
    // reads the intended state. Cancelling the default depends on activation rollback racing Vue's
    // patch, which is unreliable in WebView2.
    const willCheck = box.checked;
    const next = new Set(checkedIds.value);
    if (e.shiftKey && lastCheckAnchorId && lastCheckAnchorId !== id) {
      const list = options.rows();
      let ai = -1;
      let ci = -1;
      for (let i = 0; i < list.length && (ai < 0 || ci < 0); i++) {
        if (ai < 0 && list[i].id === lastCheckAnchorId) ai = i;
        if (ci < 0 && list[i].id === id) ci = i;
      }
      if (ai >= 0 && ci >= 0) {
        const [from, to] = ai <= ci ? [ai, ci] : [ci, ai];
        for (let i = from; i <= to; i++) {
          if (willCheck) next.add(list[i].id);
          else next.delete(list[i].id);
        }
        checkedIds.value = next;
        lastCheckAnchorId = id;
        return;
      }
    }
    if (willCheck) next.add(id);
    else next.delete(id);
    checkedIds.value = next;
    lastCheckAnchorId = id;
  }
  /** Ctrl+click on a row: flips its check and makes it the range anchor. */
  function toggleChecked(id: string) {
    const next = new Set(checkedIds.value);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    checkedIds.value = next;
    lastCheckAnchorId = id;
  }

  /** Shift+click on a row: checks every visible row from the anchor (the row
   *  last checked by hand, else `fallbackAnchorId`) through `id`, keeping the
   *  other checks. Without an anchor in the list only `id` is checked. */
  function checkRange(id: string, fallbackAnchorId: string | null) {
    const anchorId = lastCheckAnchorId ?? fallbackAnchorId;
    const list = options.rows();
    let anchorIndex = -1;
    let targetIndex = -1;
    for (let i = 0; i < list.length && (anchorIndex < 0 || targetIndex < 0); i++) {
      if (anchorIndex < 0 && list[i].id === anchorId) anchorIndex = i;
      if (targetIndex < 0 && list[i].id === id) targetIndex = i;
    }
    const next = new Set(checkedIds.value);
    if (anchorIndex < 0 || targetIndex < 0) {
      next.add(id);
    } else {
      const [from, to] = anchorIndex <= targetIndex ? [anchorIndex, targetIndex] : [targetIndex, anchorIndex];
      for (let i = from; i <= to; i++) next.add(list[i].id);
    }
    checkedIds.value = next;
    lastCheckAnchorId = id;
  }

  function checkedOfKind(kind: 'file' | 'dir'): FsNode[] {
    const out: FsNode[] = [];
    const seen = new Set<string>();
    for (const n of options.rows()) {
      if (n.kind !== kind || !checkedIds.value.has(n.id) || seen.has(n.id)) continue;
      seen.add(n.id);
      out.push(n);
    }
    return out;
  }
  const checkedFiles = computed(() => checkedOfKind('file'));
  const checkedDirs = computed(() => checkedOfKind('dir'));

  // ── Bottom status bar ──
  // Index filtered nodes by ID once in O(n), then compute checked statistics by walking only O(k)
  // checked IDs. Drag selection updates checks every frame and cannot afford a full-list scan.
  const filteredById = computed(() => {
    const m = new Map<string, FsNode>();
    for (const n of options.rows()) if (!m.has(n.id)) m.set(n.id, n);
    return m;
  });

  const checkedStats = computed(() => {
    let count = 0;
    let bytes = 0;
    const m = filteredById.value;
    for (const id of checkedIds.value) {
      const n = m.get(id);
      if (!n) continue; // Exclude checked rows hidden by a filter, as export does.
      count += 1;
      if (n.kind !== 'dir') bytes += n.size;
    }
    return { count, bytes };
  });

  function clearChecked() {
    checkedIds.value = new Set();
    lastCheckAnchorId = null;
  }

  function reset() {
    selectedKey.value = null;
    clearChecked();
  }
  return { selectedKey, checkedIds, headerChecked, headerIndeterminate, toggleAll, onCheckClick, toggleChecked, checkRange,
    checkedFiles, checkedDirs, checkedStats, clearChecked, reset, setAnchor: (id: string) => { lastCheckAnchorId = id; } };
}
