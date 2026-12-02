import { describe, expect, it } from 'vitest';
import type { RecordColumn } from '../../../lib/ipc/analysisResults';
import { chooseColumn, columnsCustomized, parseColumnPreferences, recordTypeKey, shownColumns } from './analysisColumns';

const column = (id: string, hidden = false): RecordColumn => ({ id, label: id, kind: 'text', key: false, hidden, timeline: null, choices: [] });
const name = column('name');
const origin = column('origin');
const extra = column('extra', true);
const columns = [name, origin, extra];

describe('analysis table columns', () => {
  it('starts from the plugin declaration and keeps only choices that differ from it', () => {
    expect(shownColumns(columns, {}).map(item => item.id)).toEqual(['name', 'origin']);
    let choices = chooseColumn({}, extra, true);
    choices = chooseColumn(choices, name, false);
    expect(choices).toEqual({ extra: true, name: false });
    expect(shownColumns(columns, choices).map(item => item.id)).toEqual(['origin', 'extra']);
    expect(columnsCustomized(columns, choices)).toBe(true);
    choices = chooseColumn(chooseColumn(choices, extra, false), name, true);
    expect(choices).toEqual({});
    expect(columnsCustomized(columns, choices)).toBe(false);
  });

  it('follows a changed declaration until the user chooses otherwise', () => {
    // Hidden by the user while the plugin showed it, then hidden by a newer plugin version.
    expect(columnsCustomized([column('origin', true)], { origin: false })).toBe(false);
    // A field a newer version adds, and choices for fields the shown run does not have.
    expect(shownColumns([name, column('added')], { gone: true }).map(item => item.id)).toEqual(['name', 'added']);
    expect(columnsCustomized([name], { gone: true })).toBe(false);
  });

  it('keys choices by plugin and record type', () => {
    expect(recordTypeKey({ pluginId: 'linuxinfo', artifactType: 'linux.autostart' })).toBe('linuxinfo::linux.autostart');
  });

  it('reads only well-formed stored choices', () => {
    expect(parseColumnPreferences(null)).toEqual({});
    expect(parseColumnPreferences('not json')).toEqual({});
    expect(parseColumnPreferences('[1]')).toEqual({});
    expect(parseColumnPreferences(JSON.stringify({
      'p::a': { name: false, origin: 'yes', extra: true },
      'p::b': ['name'],
      'p::c': { name: 1 },
    }))).toEqual({ 'p::a': { name: false, extra: true } });
  });
});
