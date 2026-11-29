// Pure presentation model for the property list viewer: type labels, value
// text and the visible rows of the tree, with a filter that keeps the matching
// nodes and the branches leading to them.
import type { PlistKind, PlistNode } from '../../../lib/ipc/plist';
import { sourceText, type Translator } from '../../../i18n/translate';

export const PLIST_ROOT_ROW = '';

export interface PlistRow {
  id: string;
  depth: number;
  node: PlistNode;
  expandable: boolean;
  expanded: boolean;
  /** The node itself matches the filter. */
  match: boolean;
}

export function plistKindLabel(kind: PlistKind, tr: Translator = sourceText): string {
  switch (kind) {
    case 'dictionary': return tr('字典');
    case 'array': return tr('数组');
    case 'string': return tr('字符串');
    case 'integer': return tr('整数');
    case 'real': return tr('实数');
    case 'boolean': return tr('布尔值');
    case 'date': return tr('日期');
    case 'data': return tr('数据');
    case 'uid': return 'UID';
    case 'object': return tr('对象');
    case 'null': return tr('空');
  }
}

/** The value column: a leaf's value, a container's entry count, an object's class. */
export function plistValueText(node: PlistNode, tr: Translator = sourceText): string {
  switch (node.kind) {
    case 'dictionary':
    case 'array':
      return node.value ? `${node.value}  ${tr('{0} 项', { 0: node.size })}` : tr('{0} 项', { 0: node.size });
    case 'object':
      return node.value;
    case 'data':
      return node.value ? `${node.value}  ${tr('{0} 字节', { 0: node.size })}` : tr('{0} 字节', { 0: node.size });
    case 'string':
    case 'integer':
    case 'real':
    case 'boolean':
    case 'date':
    case 'uid':
    case 'null':
      return node.value;
  }
}

function childId(parent: string, index: number): string {
  return parent === PLIST_ROOT_ROW ? String(index) : `${parent}/${index}`;
}

/** Every id with children, for expanding the whole tree. */
export function plistContainerIds(root: PlistNode): Set<string> {
  const ids = new Set<string>();
  const visit = (node: PlistNode, id: string) => {
    if (!node.children.length) return;
    ids.add(id);
    node.children.forEach((child, index) => visit(child, childId(id, index)));
  };
  visit(root, PLIST_ROOT_ROW);
  return ids;
}

/** The rows to show. Without a filter, `expanded` decides what is open; with
 *  one, only matching nodes and their ancestors show, the ancestors open. */
export function plistRows(root: PlistNode, expanded: ReadonlySet<string>, filter: string): PlistRow[] {
  const needle = filter.trim().toLowerCase();
  if (!needle) {
    const rows: PlistRow[] = [];
    const visit = (node: PlistNode, id: string, depth: number) => {
      const open = node.children.length > 0 && expanded.has(id);
      rows.push({ id, depth, node, expandable: node.children.length > 0, expanded: open, match: false });
      if (open) node.children.forEach((child, index) => visit(child, childId(id, index), depth + 1));
    };
    visit(root, PLIST_ROOT_ROW, 0);
    return rows;
  }
  const matches = (node: PlistNode) => node.key.toLowerCase().includes(needle) || node.value.toLowerCase().includes(needle);
  const visit = (node: PlistNode, id: string, depth: number): PlistRow[] => {
    const below = node.children.flatMap((child, index) => visit(child, childId(id, index), depth + 1));
    const match = matches(node);
    if (!match && !below.length) return [];
    return [{ id, depth, node, expandable: node.children.length > 0, expanded: below.length > 0, match }, ...below];
  };
  return visit(root, PLIST_ROOT_ROW, 0);
}
