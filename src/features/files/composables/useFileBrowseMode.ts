import { onScopeDispose, ref } from 'vue';
import { FLAT_KEYWORD_DEBOUNCE_MS, FLAT_SERVER_FILTER_COLUMNS } from '../model/flatQuery';

/** Browse-mode and keyword intent; querying is delegated to the panel. */
export function useFileBrowseMode(options: {
  filters: () => Record<string, string>;
  effectiveFilters: () => Record<string, string>;
  rebasePath: () => void;
  loadCurrent: () => Promise<void>;
}) {
  const deepsearch = ref(false);
  // Store immediate search input separately from the debounced keyword sent to the backend.
  const searchKeyword = ref('');
  const appliedKeyword = ref('');
  let keywordDebounceTimer: number | null = null;
  // Exit flat view on deactivation and reload the directory view on reactivation.
  let reloadOnActivate = false;

  /** This is the single flat-view switch. Switching clears checked rows and reloads. */
  function showAllFiles(status: 0 | 1) {
    const next = status === 1;
    if (deepsearch.value === next) return;
    deepsearch.value = next;
    if (next) {
      // Only server-supported columns can be filtered in flat view. Clear unsupported filters on
      // entry because they would be invisible there.
      for (const key of Object.keys(options.filters())) {
        if (!FLAT_SERVER_FILTER_COLUMNS.has(key) && options.filters()[key]) {
          options.filters()[key] = '';
          options.effectiveFilters()[key] = '';
        }
      }
    } else {
      // On return to directory browsing, rewrite an anchored path filter for the current location.
      // Its old path may otherwise hide every row here.
      options.rebasePath();
    }
    options.loadCurrent();
  }

  function toggleDeepsearch() {
    showAllFiles(deepsearch.value ? 0 : 1);
  }

  // A keyword activates flat view. Clearing it exits flat view. Debounce updates to appliedKeyword
  // to avoid one backend call per keystroke.
  function onSearchKeywordInput() {
    if (keywordDebounceTimer !== null) window.clearTimeout(keywordDebounceTimer);
    keywordDebounceTimer = window.setTimeout(applySearchKeyword, FLAT_KEYWORD_DEBOUNCE_MS);
  }

  function applySearchKeyword() {
    keywordDebounceTimer = null;
    const keyword = searchKeyword.value.trim();
    if (keyword === appliedKeyword.value) return;
    appliedKeyword.value = keyword;
    // The request-signature watcher reloads keyword changes in an already active flat view. This
    // code only manages the mode.
    showAllFiles(keyword ? 1 : 0);
  }

  function clearSearchKeyword() {
    if (keywordDebounceTimer !== null) {
      window.clearTimeout(keywordDebounceTimer);
      keywordDebounceTimer = null;
    }
    searchKeyword.value = '';
    applySearchKeyword();
  }

  /** Reset the mode on navigation away and defer reload until the next visible activation. */
  function closeDeepSearch() {
    if (keywordDebounceTimer !== null) {
      window.clearTimeout(keywordDebounceTimer);
      keywordDebounceTimer = null;
    }
    searchKeyword.value = '';
    appliedKeyword.value = '';
    if (!deepsearch.value) return;
    deepsearch.value = false;
    options.rebasePath();
    reloadOnActivate = true;
  }

  onScopeDispose(() => {
    if (keywordDebounceTimer !== null) window.clearTimeout(keywordDebounceTimer);
  });

  function reset() {
    if (keywordDebounceTimer !== null) window.clearTimeout(keywordDebounceTimer);
    keywordDebounceTimer = null;
    deepsearch.value = false;
    searchKeyword.value = '';
    appliedKeyword.value = '';
    reloadOnActivate = false;
  }
  function consumeReload() {
    const reload = reloadOnActivate;
    reloadOnActivate = false;
    return reload;
  }
  return { deepsearch, searchKeyword, appliedKeyword, toggleDeepsearch, onSearchKeywordInput,
    clearSearchKeyword, closeDeepSearch, reset, consumeReload };
}
