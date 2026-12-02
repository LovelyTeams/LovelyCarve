import { computed, getCurrentInstance, onActivated, ref, type Ref } from 'vue';
import type { AnalysisResultNode, RecordColumn } from '../../../lib/ipc/analysisResults';
import {
  chooseColumn,
  columnsCustomized,
  isColumnShown,
  parseColumnPreferences,
  recordTypeKey,
  shownColumns,
  type ColumnChoices,
  type ColumnPreferences,
} from '../model/analysisColumns';

const STORAGE_KEY = 'lovelycarve-analysis-columns';

function readStored(): ColumnPreferences {
  try {
    return parseColumnPreferences(localStorage.getItem(STORAGE_KEY));
  } catch {
    return {};
  }
}

/**
 * The table columns of the selected record type: the fields its plugin shows, changed by the
 * user's column choices, which are kept per plugin and record type for every evidence and case.
 * Hiding a column changes only what the table shows; filters, sorting and CSV export stay as they
 * are.
 */
export function useAnalysisColumns(node: Ref<AnalysisResultNode | null>, columns: Ref<RecordColumn[]>) {
  const preferences = ref<ColumnPreferences>(readStored());
  // A panel of another evidence tab may have changed a choice while this one was kept alive.
  if (getCurrentInstance()) onActivated(() => { preferences.value = readStored(); });
  const key = computed(() => (node.value ? recordTypeKey(node.value) : ''));
  const choices = computed<ColumnChoices>(() => preferences.value[key.value] ?? {});
  const tableColumns = computed(() => shownColumns(columns.value, choices.value));
  const customized = computed(() => columnsCustomized(columns.value, choices.value));

  /** Saves over the latest stored choices, so other panels' record types keep theirs. */
  function save(next: ColumnChoices) {
    const recordType = key.value;
    if (!recordType) return;
    const apply = (all: ColumnPreferences): ColumnPreferences => {
      const updated: Record<string, ColumnChoices> = { ...all };
      if (Object.keys(next).length) updated[recordType] = next;
      else delete updated[recordType];
      return updated;
    };
    preferences.value = apply(preferences.value);
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(apply(readStored())));
    } catch {
      // Keep the choice for this panel when storage is unavailable.
    }
  }

  function isShown(column: RecordColumn): boolean {
    return isColumnShown(column, choices.value);
  }

  function setColumnShown(column: RecordColumn, shown: boolean) {
    save(chooseColumn(choices.value, column, shown));
  }

  /** Back to the plugin's declaration for this record type. */
  function resetColumns() {
    save({});
  }

  return { tableColumns, customized, isShown, setColumnShown, resetColumns };
}
