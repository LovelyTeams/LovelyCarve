import { describe, expect, it } from 'vitest';
import type { RegistrySubkey } from '../../../lib/ipc/registry';
import { DELETED_KEYS_ROW, ROOT_ROW, addressKey, hexDumpLines, registryTreeRows, registryValueName } from './registryTree';

function key(path: string, subkeys = 0): RegistrySubkey {
  const name = path.split('\\').pop() ?? path;
  return { name, address: { kind: 'key', path }, last_written: null, subkeys, values: 0, deleted: false, location: null };
}

const evil: RegistrySubkey = {
  name: 'Evil', address: { kind: 'deleted', parent: '', offset: 4664 }, last_written: null,
  subkeys: 0, values: 1, deleted: true, location: 'Software',
};

describe('registry tree model', () => {
  it('lists expanded keys depth first, then the recovered cells', () => {
    const software = key('Software', 1);
    const rows = registryTreeRows({
      rootName: 'ROOT',
      rootChildren: [software, key('System')],
      deletedKeys: [evil],
      deletedValues: 2,
      children: new Map([[addressKey(software.address), [key('Software\\Tools')]]]),
      expanded: new Set([ROOT_ROW, addressKey(software.address), DELETED_KEYS_ROW]),
    });
    expect(rows.map(row => [row.depth, row.name, row.expandable, row.deleted])).toEqual([
      [0, 'ROOT', true, false],
      [1, 'Software', true, false],
      [2, 'Tools', false, false],
      [1, 'System', false, false],
      [0, '已删除的键', true, true],
      [1, 'Evil', false, true],
      [0, '已删除的值', false, true],
    ]);
    expect(rows[5].location).toBe('Software');
  });

  it('keeps collapsed keys closed and names the default value', () => {
    const rows = registryTreeRows({
      rootName: '', rootChildren: [key('A', 3)], deletedKeys: [], deletedValues: 0,
      children: new Map(), expanded: new Set(),
    });
    expect(rows.map(row => row.name)).toEqual(['根键']);
    expect(registryValueName('')).toBe('（默认）');
    expect(registryValueName('Path')).toBe('Path');
  });

  it('dumps data sixteen bytes a line', () => {
    const lines = hexDumpLines('414243' + '00'.repeat(15));
    expect(lines).toEqual([
      { offset: '00000000', bytes: '41 42 43 00 00 00 00 00 00 00 00 00 00 00 00 00', text: 'ABC.............' },
      { offset: '00000010', bytes: '00 00', text: '..' },
    ]);
    expect(hexDumpLines('00'.repeat(100), 20)).toHaveLength(2);
  });
});
