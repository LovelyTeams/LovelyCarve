// @vitest-environment happy-dom
import { ref } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { AnalysisResultNode, RecordColumn } from '../../../lib/ipc/analysisResults';
import { useAnalysisColumns } from './useAnalysisColumns';

const key = 'lovelycarve-analysis-columns';
const column = (id: string, hidden = false): RecordColumn => ({ id, label: id, kind: 'text', key: false, hidden, timeline: null, choices: [] });
const node = (artifactType: string) => ref({ pluginId: 'p', artifactType } as AnalysisResultNode);
const ids = (columns: RecordColumn[]) => columns.map(item => item.id);
beforeEach(() => localStorage.clear());

describe('analysis column choices', () => {
  it('keeps each record type\'s choices and saves over what other panels stored', () => {
    const users = useAnalysisColumns(node('users'), ref([column('name'), column('shell', true)]));
    const services = useAnalysisColumns(node('services'), ref([column('unit'), column('state')]));
    users.setColumnShown(column('shell', true), true);
    services.setColumnShown(column('state'), false);
    expect(ids(users.tableColumns.value)).toEqual(['name', 'shell']);
    expect(ids(services.tableColumns.value)).toEqual(['unit']);
    expect(JSON.parse(localStorage.getItem(key)!)).toEqual({ 'p::users': { shell: true }, 'p::services': { state: false } });
    users.resetColumns();
    expect(users.customized.value).toBe(false);
    expect(JSON.parse(localStorage.getItem(key)!)).toEqual({ 'p::services': { state: false } });
  });

  it('follows the selected record type and keeps working when saving is unavailable', () => {
    const selected = node('users');
    const view = useAnalysisColumns(selected, ref([column('name'), column('shell', true)]));
    const storage = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
    view.setColumnShown(column('name'), false);
    view.setColumnShown(column('shell', true), true);
    expect(ids(view.tableColumns.value)).toEqual(['shell']);
    storage.mockRestore();
    selected.value = { ...selected.value, artifactType: 'other' };
    expect(ids(view.tableColumns.value)).toEqual(['name']);
    expect(view.isShown(column('shell', true))).toBe(false);
  });
});
