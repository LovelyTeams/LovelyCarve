// @vitest-environment happy-dom
import { computed, ref } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { AnalysisResultNode, RecordColumn, RecordMessageLayout, RecordPropertyLayout } from '../../../lib/ipc/analysisResults';
import { useAnalysisPresentation } from './useAnalysisPresentation';

const catalog = vi.hoisted(() => ({ packages: [] as unknown[] }));
vi.mock('../../tasks/api', () => ({ usePluginCatalog: () => ({ packages: computed(() => catalog.packages) }) }));
const key = 'lovelycarve-analysis-presentation';
const column: RecordColumn = { id: 'timezone', label: '时区', kind: 'text', hidden: false, key: true, timeline: null, choices: [] };
const node = ref({ pluginId: 'p', artifactType: 'timezone', legacy: false } as AnalysisResultNode);
beforeEach(() => { localStorage.clear(); catalog.packages = []; node.value = { pluginId: 'p', artifactType: 'timezone', legacy: false } as AnalysisResultNode; });

describe('analysis reading preferences', () => {
  it('keeps the plugin default independent of row count, keyword, and page data', () => {
    const columns = ref([column]);
    const saved = ref<RecordPropertyLayout | null>({ value: 'timezone' });
    const view = useAnalysisPresentation(node, columns, saved, ref(null));
    expect(view.presentation.value).toBe('properties');
    view.setPresentation('table');
    expect(view.presentation.value).toBe('table');
    expect(useAnalysisPresentation(node, columns, saved, ref(null)).presentation.value).toBe('table');
    node.value = { ...node.value, artifactType: 'users' };
    expect(view.presentation.value).toBe('properties');
    saved.value = null;
    expect(view.presentation.value).toBe('table');
  });

  it('can use an installed plugin hint for existing results and keeps saved hints when the plugin is absent', () => {
    catalog.packages = [{ id: 'p', records: [{ recordType: 'timezone', fields: [column], properties: { value: 'timezone' } }] }];
    const view = useAnalysisPresentation(node, ref([column]), ref(null), ref(null));
    expect(view.propertyLayout.value).toEqual({ value: 'timezone' });
    const saved = useAnalysisPresentation(node, ref([column]), ref({ value: 'timezone' }), ref(null));
    catalog.packages = [];
    expect(saved.propertyLayout.value).toEqual({ value: 'timezone' });
  });

  it('opens a declared conversation as one and falls back when its roles no longer fit', () => {
    const body: RecordColumn = { ...column, id: 'body', key: false };
    const sent: RecordColumn = { ...column, id: 'sent', kind: 'bool', key: false, hidden: true };
    const columns = ref([body, sent]);
    const messages = ref<RecordMessageLayout | null>({ body: 'body', outgoing: 'sent' });
    const view = useAnalysisPresentation(node, columns, ref(null), messages);
    expect(view.presentation.value).toBe('messages');
    expect(view.messageLayout.value).toMatchObject({ body, outgoing: sent, time: null, sender: null, others: [] });
    view.setPresentation('table');
    expect(view.presentation.value).toBe('table');
    view.setPresentation('messages');
    messages.value = { body: 'sent' };
    expect(view.messageLayout.value).toBeNull();
    expect(view.presentation.value).toBe('table');
  });

  it('ignores malformed storage and keeps working when saving is unavailable', () => {
    localStorage.setItem(key, 'null');
    const view = useAnalysisPresentation(node, ref([column]), ref(null), ref(null));
    expect(view.presentation.value).toBe('table');
    const storage = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
    view.setPresentation('properties');
    expect(view.presentation.value).toBe('properties');
    storage.mockRestore();
  });
});
