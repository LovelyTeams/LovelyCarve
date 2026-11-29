import { describe, expect, it } from 'vitest';
import type { AnalysisResultNode } from '../../../lib/ipc/analysisResults';
import {
  allGroupNodes, analysisGroupNodes, analysisRunNodes, buildAnalysisGroups, groupNodeId, groupOfNode, runNodeId,
  sectionAnalysisGroups,
} from './analysisResultView';

function node(nodeId: string, kind: AnalysisResultNode['kind'], label: string, children: AnalysisResultNode[] = [], extra: Partial<AnalysisResultNode> = {}): AnalysisResultNode {
  return {
    nodeId, kind, label, children, imageId: 'one', typeName: 'baseinfo', pluginId: 'plugin', analyzer: 'users', function: 'plugin/users',
    sourceNodeId: null, targetLabel: '', artifactType: '', runId: '', completedAt: '', childCount: children.length, warningCount: 0, stale: false, legacy: false,
    ...extra,
  };
}
// Two analyzers on the Kali system, one on Debian that only kept warnings.
const users = node('users', 'result', '用户列表', [], { runId: 'run-1', analyzerName: '用户', warningCount: 2, artifactType: 'linux.user', targetLabel: 'Kali · part:2' });
const logins = node('logins', 'result', '登录记录', [], { runId: 'run-2', analyzer: 'logins', analyzerName: '登录', artifactType: 'linux.login', targetLabel: 'Kali · part:2' });
const quiet = node('quiet', 'result', '历史命令', [], { runId: 'run-3', analyzer: 'history', analyzerName: '历史命令', warningCount: 1, childCount: 0, targetLabel: 'Debian · part:3' });
const kali = node('kali', 'target', 'Kali · part:2', [node('kali::baseinfo', 'class', 'baseinfo', [users, logins])]);
const debian = node('debian', 'target', 'Debian · part:3', [node('debian::baseinfo', 'class', 'baseinfo', [quiet])]);
const fixture = [
  node('disk', 'evidence', 'disk.vmdk', [kali, debian]),
  node('elsewhere', 'evidence', 'other.vmdk', [node('t', 'target', 'other.vmdk', [node('c', 'class', 'baseinfo', [node('other', 'result', '其他检材数据', [], { imageId: 'two', runId: 'run-9' })], { imageId: 'two' })], { imageId: 'two' })], { imageId: 'two' }),
];

describe('analysis result directory', () => {
  it('keeps one group per category of a target, with its runs and record types', () => {
    const groups = buildAnalysisGroups(fixture, 'one');
    expect(groups.map(group => [group.id, group.label, group.target, group.targetId, group.warningCount, group.run?.runId ?? null, group.results]))
      .toEqual([
        ['kali::baseinfo', 'baseinfo', 'Kali · part:2', 'kali', 2, null, [users, logins]],
        ['debian::baseinfo', 'baseinfo', 'Debian · part:3', 'debian', 1, 'run-3', [quiet]],
      ]);
    expect(buildAnalysisGroups(fixture, 'missing')).toEqual([]);
    expect(groups.map(group => group.stale)).toEqual([false, false]);
  });
  it('marks a group whose runs read upstream records that were analysed again', () => {
    const staleLogins = { ...logins, stale: true };
    const tree = [node('disk', 'evidence', 'disk.vmdk', [node('kali', 'target', 'Kali · part:2', [node('kali::baseinfo', 'class', 'baseinfo', [users, staleLogins])])])];
    expect(buildAnalysisGroups(tree, 'one').map(group => [group.id, group.stale])).toEqual([['kali::baseinfo', true]]);
  });
  it('makes a node of every run, named after its analyzer, holding its record types', () => {
    const runs = analysisRunNodes(fixture, 'one');
    expect(runs.map(run => [run.nodeId, run.kind, run.label, run.runId, run.children])).toEqual([
      [runNodeId('one', 'run-1'), 'run', '用户', 'run-1', [users]],
      [runNodeId('one', 'run-2'), 'run', '登录', 'run-2', [logins]],
      [runNodeId('one', 'run-3'), 'run', '历史命令', 'run-3', [quiet]],
    ]);
    expect(analysisRunNodes(fixture).map(run => run.runId)).toEqual(['run-1', 'run-2', 'run-3', 'run-9']);
  });
  it('matches result names, analyzers, categories and targets', () => {
    expect(buildAnalysisGroups(fixture, 'one', ' 用户 ').map(group => [group.id, group.results])).toEqual([['kali::baseinfo', [users]]]);
    expect(buildAnalysisGroups(fixture, 'one', 'KALI')[0]?.results).toEqual([users, logins]);
    expect(buildAnalysisGroups(fixture, 'one', 'debian').map(group => group.id)).toEqual(['debian::baseinfo']);
    expect(buildAnalysisGroups(fixture, 'one', '登录').map(group => group.results)).toEqual([[logins]]);
    expect(buildAnalysisGroups(fixture, 'one', '没有')).toEqual([]);
  });
  it('heads categories by target in first-seen order and finds the group holding a node', () => {
    const visits = node('visits', 'result', '访问记录', [], { typeName: 'browserinfo', runId: 'run-4', pluginId: 'chrome' });
    const tree = [node('disk', 'evidence', 'disk.vmdk', [
      node('kali', 'target', 'Kali · part:2', [
        node('kali::baseinfo', 'class', 'baseinfo', [users]),
        node('kali::browserinfo', 'class', 'browserinfo', [visits]),
      ]),
      debian,
    ])];
    const groups = buildAnalysisGroups(tree, 'one');
    expect(sectionAnalysisGroups(groups).map(section => [section.target, section.groups.map(group => group.id)]))
      .toEqual([['Kali · part:2', ['kali::baseinfo', 'kali::browserinfo']], ['Debian · part:3', ['debian::baseinfo']]]);
    const run = analysisRunNodes(tree, 'one').find(item => item.runId === 'run-4') ?? null;
    expect([users, visits, run, null].map(item => groupOfNode(groups, item)?.id ?? null))
      .toEqual(['kali::baseinfo', 'kali::browserinfo', 'kali::browserinfo', null]);
  });
  it('names nodes and categories through the given labels', () => {
    const [group] = buildAnalysisGroups(fixture, 'one', 'Users!', {
      node: item => item.kind === 'result' ? `${item.nodeId}!` : item.label.toUpperCase(),
      category: item => `${item.typeName}?`,
      group: () => '',
    });
    expect([group?.label, group?.category, group?.results]).toEqual(['baseinfo?', 'baseinfo?', [users]]);
  });
  it('splits a record type into its group values, finds them again and matches their values', () => {
    const column = { id: 'user', label: '用户', kind: 'text' as const, key: false, hidden: false, timeline: null, choices: [] };
    const history = node('history', 'result', '命令历史', [], {
      childCount: 5, deletedCount: 1, runId: 'run-1',
      groups: { column, truncated: false, values: [
        { value: 'root', filter: 'root', count: 3, deleted: 1 },
        { value: null, filter: '', count: 2, deleted: 0 },
      ] },
    });
    const tree = [node('disk', 'evidence', 'disk.vmdk', [node('kali', 'target', 'Kali', [node('kali::baseinfo', 'class', 'baseinfo', [history])])])];
    const items = analysisGroupNodes(history);
    expect(items.map(item => [item.nodeId, item.childCount, item.deletedCount, item.group, item.groups, item.runId])).toEqual([
      [groupNodeId(history, 'root'), 3, 1, { resultNodeId: 'history', filter: 'root', value: 'root', column }, undefined, 'run-1'],
      [groupNodeId(history, ''), 2, 0, { resultNodeId: 'history', filter: '', value: null, column }, undefined, 'run-1'],
    ]);
    expect(analysisGroupNodes(users)).toEqual([]);
    expect(analysisGroupNodes({ ...history, deletedCount: undefined }).map(item => item.deletedCount)).toEqual([undefined, undefined]);
    expect(allGroupNodes(tree).map(item => item.nodeId)).toEqual(items.map(item => item.nodeId));
    const groups = buildAnalysisGroups(tree, 'one');
    expect(groupOfNode(groups, items[1] ?? null)?.id).toBe('kali::baseinfo');
    const labels = { node: (item: AnalysisResultNode) => item.label, category: (item: AnalysisResultNode) => item.typeName, group: (item: AnalysisResultNode) => String(item.group?.value ?? '') };
    expect(buildAnalysisGroups(tree, 'one', 'root', labels).map(group => group.results)).toEqual([[history]]);
    expect(buildAnalysisGroups(tree, 'one', 'alice', labels)).toEqual([]);
  });
});
