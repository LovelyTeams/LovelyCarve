// Pure presentation model for the registry viewer: the visible rows of the key
// tree (with the recovered keys and values beside the root), value names and
// the hex dump of a value's data.
import type { RegistryKeyAddress, RegistrySubkey } from '../../../lib/ipc/registry';
import { sourceText, type Translator } from '../../../i18n/translate';

export const DELETED_KEYS_ROW = 'virtual:deletedKeys';

/** A stable string for an address, to key rows and caches by. */
export function addressKey(address: RegistryKeyAddress): string {
  switch (address.kind) {
    case 'key': return `key:${address.path}`;
    case 'deleted': return `deleted:${address.parent}#${address.offset}`;
    case 'deletedValues': return 'deletedValues';
  }
}

export const ROOT_ROW = addressKey({ kind: 'key', path: '' });

export interface RegistryTreeRow {
  id: string;
  depth: number;
  name: string;
  /** `null` for the folder of recovered keys, which has no values. */
  address: RegistryKeyAddress | null;
  expandable: boolean;
  expanded: boolean;
  deleted: boolean;
  /** Where a recovered key used to be. */
  location: string | null;
}

export interface RegistryTreeInput {
  rootName: string;
  rootChildren: readonly RegistrySubkey[];
  deletedKeys: readonly RegistrySubkey[];
  deletedValues: number;
  /** Loaded subkeys by `addressKey`. */
  children: ReadonlyMap<string, readonly RegistrySubkey[]>;
  expanded: ReadonlySet<string>;
}

/** The rows a tree shows with `expanded` open, depth first. */
export function registryTreeRows(input: RegistryTreeInput, tr: Translator = sourceText): RegistryTreeRow[] {
  const rows: RegistryTreeRow[] = [];
  const visit = (subkeys: readonly RegistrySubkey[], depth: number) => {
    for (const subkey of subkeys) {
      const id = addressKey(subkey.address);
      const expandable = !subkey.deleted && subkey.subkeys > 0;
      const expanded = expandable && input.expanded.has(id);
      rows.push({
        id, depth, name: subkey.name, address: subkey.address, expandable, expanded,
        deleted: subkey.deleted, location: subkey.location,
      });
      if (expanded) visit(input.children.get(id) ?? [], depth + 1);
    }
  };

  const rootExpanded = input.expanded.has(ROOT_ROW);
  rows.push({
    id: ROOT_ROW, depth: 0, name: input.rootName || tr('根键'), address: { kind: 'key', path: '' },
    expandable: input.rootChildren.length > 0, expanded: rootExpanded, deleted: false, location: null,
  });
  if (rootExpanded) visit(input.children.get(ROOT_ROW) ?? input.rootChildren, 1);

  if (input.deletedKeys.length) {
    const expanded = input.expanded.has(DELETED_KEYS_ROW);
    rows.push({
      id: DELETED_KEYS_ROW, depth: 0, name: tr('已删除的键'), address: null,
      expandable: true, expanded, deleted: true, location: null,
    });
    if (expanded) visit(input.deletedKeys, 1);
  }
  if (input.deletedValues > 0) {
    rows.push({
      id: addressKey({ kind: 'deletedValues' }), depth: 0, name: tr('已删除的值'), address: { kind: 'deletedValues' },
      expandable: false, expanded: false, deleted: true, location: null,
    });
  }
  return rows;
}

/** A value's name; the default value has none. */
export function registryValueName(name: string, tr: Translator = sourceText): string {
  return name === '' ? tr('（默认）') : name;
}

export interface HexLine {
  offset: string;
  bytes: string;
  text: string;
}

/** 16 bytes a line: offset, hexadecimal and printable ASCII. */
export function hexDumpLines(hex: string, limit = 4096): HexLine[] {
  const lines: HexLine[] = [];
  const total = Math.min(Math.floor(hex.length / 2), limit);
  for (let start = 0; start < total; start += 16) {
    const count = Math.min(16, total - start);
    const values: number[] = [];
    for (let index = 0; index < count; index += 1) {
      values.push(parseInt(hex.slice((start + index) * 2, (start + index) * 2 + 2), 16));
    }
    lines.push({
      offset: start.toString(16).padStart(8, '0'),
      bytes: values.map(value => value.toString(16).padStart(2, '0')).join(' '),
      text: values.map(value => (value >= 0x20 && value < 0x7f ? String.fromCharCode(value) : '.')).join(''),
    });
  }
  return lines;
}
