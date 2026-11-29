import type { AnalysisResultNode } from '../../../lib/ipc/analysisResults';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

/** The record types of one category on one target. */
export interface AnalysisResultGroup {
  /** The category node's id. */
  id: string;
  /** The category's name. */
  label: string;
  /** The category's name (searched with the record types). */
  category: string;
  /** What the runs looked at (a system or a file; the evidence itself for the whole evidence). */
  target: string;
  /** The target node's id: the section the group belongs to. */
  targetId: string;
  /** The run, when every record type of the group comes from one. */
  run: AnalysisResultNode | null;
  /** Warnings of the group's runs. */
  warningCount: number;
  legacy: boolean;
  /** A run of the group read upstream records that were analysed again since. */
  stale: boolean;
  results: AnalysisResultNode[];
}

/** The categories of one target, as the directory heads them. */
export interface AnalysisResultSection {
  id: string;
  /** The target's name. */
  target: string;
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

/** The id of a run node ({@link analysisRunNodes}). */
export function runNodeId(imageId: ImageId, runId: string): NodeId {
  return JSON.stringify([imageId, 'run', runId]);
}

/** The published runs of the tree (of one evidence item when `imageId` is
 *  given) as nodes for their audit: each named after its analyzer, its
 *  record types as children, in tree order. */
export function analysisRunNodes(tree: AnalysisResultNode[], imageId?: ImageId): AnalysisResultNode[] {
  const runs = new Map<string, AnalysisResultNode>();
  const visit = (nodes: AnalysisResultNode[]) => {
    for (const node of nodes) {
      if (node.kind !== 'result') {
        visit(node.children);
        continue;
      }
      if (imageId !== undefined && node.imageId !== imageId) continue;
      const id = runNodeId(node.imageId, node.runId);
      let run = runs.get(id);
      if (!run) {
        run = {
          ...node,
          nodeId: id,
          kind: 'run',
          label: node.analyzerName || node.analyzer,
          artifactType: '',
          childCount: 0,
          icon: undefined,
          deletedCount: undefined,
          groups: undefined,
          bcpGroups: undefined,
          bcpScope: undefined,
          bcpPath: undefined,
          group: undefined,
          children: [],
        };
        runs.set(id, run);
      }
      run.children.push(node);
      run.childCount = run.children.length;
    }
  };
  visit(tree);
  return [...runs.values()];
}

/** The record types of the evidence by target and category: one group per
 *  category of a target, keeping the record types (or their sub-items)
 *  that match `query`. */
export function buildAnalysisGroups(
  tree: AnalysisResultNode[],
  imageId: ImageId,
  query = '',
  labels: AnalysisNodeLabels = declaredNodeLabels,
): AnalysisResultGroup[] {
  const search = query.trim().toLocaleLowerCase();
  const matches = (text: string) => !search || text.toLocaleLowerCase().includes(search);
  const runs = analysisRunNodes(tree, imageId);
  const groups: AnalysisResultGroup[] = [];
  for (const evidence of tree) {
    if (evidence.kind !== 'evidence' || evidence.imageId !== imageId) continue;
    for (const target of evidence.children) {
      for (const category of target.children) {
        const results = category.children.filter(node => node.kind === 'result');
        const sample = results[0];
        if (!sample) continue;
        const label = labels.category({ ...category, pluginId: sample.pluginId });
        const headerMatches = matches(`${label} ${target.label}`);
        const shown = results.filter(result => headerMatches
          || matches(labels.node(result))
          || matches(result.analyzerName ?? '')
          || analysisGroupNodes(result).some(group => matches(labels.group(group))));
        if (!shown.length) continue;
        const groupRuns = runs.filter(run => results.some(result => result.runId === run.runId));
        groups.push({
          id: category.nodeId,
          label,
          category: label,
          target: target.label,
          targetId: target.nodeId,
          run: groupRuns.length === 1 ? groupRuns[0]! : null,
          warningCount: groupRuns.reduce((sum, run) => sum + run.warningCount, 0),
          legacy: results.some(result => result.legacy),
          stale: results.some(result => result.stale),
          results: shown,
        });
      }
    }
  }
  return groups;
}

/** Head the categories by target, in the order the targets first appear. */
export function sectionAnalysisGroups(groups: AnalysisResultGroup[]): AnalysisResultSection[] {
  const sections = new Map<string, AnalysisResultSection>();
  for (const group of groups) {
    const section = sections.get(group.targetId);
    if (section) section.groups.push(group);
    else sections.set(group.targetId, { id: group.targetId, target: group.target, groups: [group] });
  }
  return [...sections.values()];
}

/** The group that holds `node`: a record type, a sub-item of one, or a run
 *  of one of its record types. */
export function groupOfNode(groups: AnalysisResultGroup[], node: AnalysisResultNode | null): AnalysisResultGroup | null {
  if (!node) return null;
  if (node.kind === 'run') {
    return groups.find(group => group.results.some(result => result.runId === node.runId)) ?? null;
  }
  const owner = node.group?.resultNodeId ?? node.nodeId;
  return groups.find(group => group.results.some(result => result.nodeId === owner)) ?? null;
}
