import { computed, ref, type Ref } from 'vue';
import type { AnalysisResultNode, RecordColumn, RecordMessageLayout, RecordPropertyLayout } from '../../../lib/ipc/analysisResults';
import { usePluginCatalog } from '../../tasks/api';
import {
  ANALYSIS_PRESENTATIONS,
  compatiblePropertyLayout,
  resolveMessageLayout,
  resolvePropertyLayout,
  type AnalysisPresentation,
} from '../model/analysisPresentation';

const STORAGE_KEY = 'lovelycarve-analysis-presentation';

/** Per-plugin record-type preferences; defaults come from the saved schema, then a compatible installed schema.
 *  A declared conversation opens as one, a declared property list as properties, everything else as a table. */
export function useAnalysisPresentation(
  node: Ref<AnalysisResultNode | null>,
  columns: Ref<RecordColumn[]>,
  saved: Ref<RecordPropertyLayout | null>,
  savedMessages: Ref<RecordMessageLayout | null>,
  hasMedia: Ref<boolean> = ref(false),
) {
  const catalog = usePluginCatalog();
  const preferences = ref<Record<string, AnalysisPresentation>>({});
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '{}');
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      preferences.value = Object.fromEntries(Object.entries(parsed)
        .filter((entry): entry is [string, AnalysisPresentation] => ANALYSIS_PRESENTATIONS.includes(entry[1])));
    }
  } catch { /* An unavailable or invalid preference must not prevent reading evidence. */ }
  const preferenceKey = computed(() => node.value ? `${node.value.pluginId}::${node.value.artifactType}` : '');
  const propertyLayout = computed(() => {
    if (resolvePropertyLayout(saved.value, columns.value)) return saved.value;
    if (!node.value || node.value.legacy) return null;
    const declared = catalog.packages.value.find(item => item.id === node.value?.pluginId)?.records.find(item => item.recordType === node.value?.artifactType);
    return declared ? compatiblePropertyLayout(columns.value, declared.fields, declared.properties) : null;
  });
  const messageLayout = computed(() => resolveMessageLayout(savedMessages.value, columns.value));
  const presentation = computed<AnalysisPresentation>(() => {
    const preferred = preferences.value[preferenceKey.value];
    if (preferred && (preferred !== 'messages' || messageLayout.value) && (preferred !== 'gallery' || hasMedia.value)) {
      return preferred;
    }
    if (messageLayout.value) return 'messages';
    return propertyLayout.value ? 'properties' : 'table';
  });
  function setPresentation(value: AnalysisPresentation) {
    if (!preferenceKey.value) return;
    preferences.value = { ...preferences.value, [preferenceKey.value]: value };
    try { localStorage.setItem(STORAGE_KEY, JSON.stringify(preferences.value)); }
    catch { /* Keep the current choice for this panel when storage is unavailable. */ }
  }
  return { propertyLayout, messageLayout, presentation, setPresentation };
}
