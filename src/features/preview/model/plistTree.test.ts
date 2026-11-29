import { describe, expect, it } from 'vitest';
import type { PlistNode } from '../../../lib/ipc/plist';
import { PLIST_ROOT_ROW, plistContainerIds, plistKindLabel, plistRows, plistValueText } from './plistTree';

function node(key: string, kind: PlistNode['kind'], value = '', children: PlistNode[] = []): PlistNode {
  return { key, kind, value, size: children.length, children };
}

const root = node('', 'dictionary', '', [
  node('Name', 'string', 'Alice'),
  node('Devices', 'array', '', [node('0', 'string', 'iPhone'), node('1', 'string', 'iPad')]),
  node('Count', 'integer', '2'),
]);

describe('plist tree model', () => {
  it('opens what is expanded', () => {
    expect(plistRows(root, new Set(), '').map(row => row.id)).toEqual([PLIST_ROOT_ROW]);
    const rows = plistRows(root, new Set([PLIST_ROOT_ROW]), '');
    expect(rows.map(row => [row.depth, row.node.key, row.expandable])).toEqual([
      [0, '', true], [1, 'Name', false], [1, 'Devices', true], [1, 'Count', false],
    ]);
    expect(plistRows(root, plistContainerIds(root), '')).toHaveLength(6);
  });

  it('filters to matching nodes and the branches above them', () => {
    const rows = plistRows(root, new Set(), 'IPAD');
    expect(rows.map(row => [row.id, row.match, row.expanded])).toEqual([
      [PLIST_ROOT_ROW, false, true], ['1', false, true], ['1/1', true, false],
    ]);
    expect(plistRows(root, new Set(), 'nothing')).toEqual([]);
  });

  it('labels kinds and values', () => {
    expect(plistKindLabel('dictionary')).toBe('字典');
    expect(plistValueText(root)).toBe('3 项');
    expect(plistValueText({ key: 'Blob', kind: 'data', value: 'de ad', size: 2, children: [] })).toBe('de ad  2 字节');
    expect(plistValueText(node('', 'object', 'NSURL'))).toBe('NSURL');
  });
});
