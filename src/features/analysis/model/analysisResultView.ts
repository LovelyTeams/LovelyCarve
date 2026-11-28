import type { AnalysisResultNode } from '../../../lib/ipc/analysisResults';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

/** One analyzer run of the evidence and its record types. */
export interface AnalysisResultGroup {
  id: string;
  label: string;
  /** The result category's name. */
  category: string;
  /** What the run looked at (system or file); empty for the whole evidence. */
  target: string;
  /** The run node (its audit); results without one are grouped by analyzer. */
  run: AnalysisResultNode | null;
  warningCount: number;
  legacy: boolean;
  results: AnalysisResultNode[];
}

/** The runs of one result category, as the directory heads them. */
export interface AnalysisResultSection {
  category: string;
  groups: AnalysisResultGroup[];
}

/** Names of tree nodes in the interface language (plugin translations). */
export interface AnalysisNodeLabels {
  node: (node: AnalysisResultNode) => string;
  category: (node: AnalysisResultNode) => string;
  /** The value a record type's sub-item stands for. */
  group: (node: AnalysisResultNode) => string;
}

export const declaredNodeLabels: AnalysisNodeLabels = {
  node: node => node.label,
  category: node => node.typeName,
  group: node => (node.group?.value === null || node.group?.value === undefined ? '' : String(node.group.value)),
};

/** The id of a record type's sub-item node. */
export function groupNodeId(result: AnalysisResultNode, filter: string): NodeId {
  return JSON.stringify([result.nodeId, 'group', filter]);
}

/** A record type's sub-items (the values of its group field) as selectable
 *  nodes: the record type's run and type, kept to one value. */
export function analysisGroupNodes(result: AnalysisResultNode): AnalysisResultNode[] {
  const groups = result.groups;
  if (result.kind !== 'result' || !groups) return [];
  return groups.values.map(group => ({
    ...result,
    nodeId: groupNodeId(result, group.filter),
    childCount: group.count,
    deletedCount: result.deletedCount === undefined ? undefined : group.deleted,
    groups: undefined,
    group: { resultNodeId: result.nodeId, filter: group.filter, value: group.value, column: groups.column },
    children: [],
  }));
}

/** Every sub-item node in the tree, to find a selection again after a reload. */
export function allGroupNodes(tree: AnalysisResultNode[]): AnalysisResultNode[] {
  const nodes: AnalysisResultNode[] = [];
  const visit = (items: AnalysisResultNode[]) => {
    for (const item of items) {
      nodes.push(...analysisGroupNodes(item));
      visit(item.children);
    }
  };
  visit(tree);
  return nodes;
}

/** Flatten the evidence and category levels; each run keeps its record
 *  types, and a run with only warnings still appears. */
export function buildAnalysisGroups(
  tree: AnalysisResultNode[],
  imageId: ImageId,
  query = '',
  labels: AnalysisNodeLabels = declaredNodeLabels,
): AnalysisResultGroup[] {
  const groups = new Map<string, AnalysisResultGroup>();
  const search = query.trim().toLocaleLowerCase();
  const matches = (text: string) => !search || text.toLocaleLowerCase().includes(search);
  function groupOf(owner: AnalysisResultNode | undefined, sample: AnalysisResultNode): AnalysisResultGroup {
    const id = owner?.nodeId ?? `${imageId}::${sample.function || sample.analyzer}`;
    let group = groups.get(id);
    if (!group) {
      const head = owner ?? sample;
      group = {
        id,
        label: owner ? labels.node(owner) : sample.analyzer,
        category: labels.category(head),
        target: head.targetLabel,
        run: owner ?? null,
        warningCount: owner?.warningCount ?? 0,
        legacy: head.legacy,
        results: [],
      };
      groups.set(id, group);
    }
    return group;
  }
  function visit(nodes: AnalysisResultNode[], owner?: AnalysisResultNode) {
    for (const node of nodes) {
      if (node.imageId !== imageId) continue;
      if (node.kind === 'function') {
        const header = groupOf(node, node);
        const headerMatches = matches(`${header.category} ${header.label} ${header.target}`);
        for (const result of node.children) {
          if (result.kind !== 'result') continue;
          const found = headerMatches || matches(labels.node(result))
            || analysisGroupNodes(result).some(group => matches(labels.group(group)));
          if (found) header.results.push(result);
        }
        if (!header.results.length && !(headerMatches && node.children.length === 0)) groups.delete(header.id);
      } else if (node.kind === 'result') {
        const group = groupOf(owner, node);
        if (matches(`${group.category} ${group.label} ${labels.node(node)}`)) group.results.push(node);
        if (!group.results.length) groups.delete(group.id);
      } else {
        visit(node.children, owner);
      }
    }
  }
  visit(tree);
  return [...groups.values()];
}

/** Head the runs by result category, in the order the categories first appear. */
export function sectionAnalysisGroups(groups: AnalysisResultGroup[]): AnalysisResultSection[] {
  const sections = new Map<string, AnalysisResultSection>();
  for (const group of groups) {
    const section = sections.get(group.category);
    if (section) section.groups.push(group);
    else sections.set(group.category, { category: group.category, groups: [group] });
  }
  return [...sections.values()];
}

/** The run group that holds `node`: the run itself, one of its record types
 *  or a sub-item of one. */
export function groupOfNode(groups: AnalysisResultGroup[], node: AnalysisResultNode | null): AnalysisResultGroup | null {
  if (!node) return null;
  const owner = node.group?.resultNodeId ?? node.nodeId;
  return groups.find(group => group.run?.nodeId === node.nodeId || group.results.some(result => result.nodeId === owner)) ?? null;
}
