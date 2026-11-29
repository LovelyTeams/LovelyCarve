// @vitest-environment happy-dom
import { createApp, h, nextTick, ref, type App } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AnalysisResultsNav from './AnalysisResultsNav.vue';
import type { AnalysisResultNode } from '../../../lib/ipc/analysisResults';
import { svgImageSource } from '../../../utils/svgImage';

const state = vi.hoisted(() => ({ selectNode: vi.fn(), reload: vi.fn(), setImageId: vi.fn(), ensureFresh: vi.fn(), openPage: vi.fn() }));
const tree = ref<AnalysisResultNode[]>([]);
const selectedNode = ref<AnalysisResultNode | null>(null);
const treeLoading = ref(false);
const treeError = ref<string | null>(null);
vi.mock('../composables/useAnalysisResults', () => ({
  useAnalysisResults: () => ({ tree, selectedNode, treeLoading, treeError, ...state }),
}));
const PLUGIN_ICON = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#facc15"/></svg>';
const RECORD_ICON = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#334155"/></svg>';
vi.mock('../composables/useAnalysisLabels', () => ({
  useAnalysisLabels: () => {
    const nodeLabel = (node: AnalysisResultNode) => node.label;
    const groupLabel = (node: AnalysisResultNode) => (node.group?.value === null || node.group?.value === undefined ? '(空)' : String(node.group.value));
    return {
      nodeLabel,
      groupLabel,
      scopeLabel: (node: AnalysisResultNode) => node.group ? `${node.label} › ${groupLabel(node)}` : node.label,
      recordIcon: (node: AnalysisResultNode) => node.icon ?? null,
      pluginIcon: (pluginId: string) => pluginId === 'p' ? PLUGIN_ICON : null,
      nodeLabels: { node: nodeLabel, category: (node: AnalysisResultNode) => node.typeName, group: groupLabel },
    };
  },
}));
let app: App | null = null;
let host: HTMLElement;
const imageId = ref('one');
function result(nodeId: string, imageId: string, label: string): AnalysisResultNode {
  return {
    nodeId, imageId, label, kind: 'result', pluginId: 'p', analyzer: 'linuxinfo', analyzerName: 'Linux 系统信息', function: 'p/linuxinfo', artifactType: nodeId, typeName: 'baseinfo',
    sourceNodeId: null, targetLabel: 'Kali · part:2', runId: 'run', completedAt: '', childCount: 3, warningCount: 2, legacy: false, children: [],
  };
}
/** The tree around `results`: evidence → target → category. */
function place(results: AnalysisResultNode[], image = 'one', target = 'Kali · part:2', evidence = 'kali.vmdk'): AnalysisResultNode {
  const base = { ...result(`${image}::node`, image, ''), artifactType: '', analyzerName: '', runId: '', childCount: 0, warningCount: 0 };
  return {
    ...base, nodeId: image, kind: 'evidence', label: evidence,
    children: [{
      ...base, nodeId: `${image}::target::${target}`, kind: 'target', label: target, targetLabel: target,
      children: [{ ...base, nodeId: `${image}::target::${target}::baseinfo`, kind: 'class', label: 'baseinfo', children: results }],
    }],
  };
}
const users = result('users', 'one', '用户列表');
const logins = result('logins', 'one', '登录记录');
beforeEach(() => {
  tree.value = [place([users, logins]), place([result('other', 'two', '其他检材结果')], 'two')];
  selectedNode.value = users;
  treeLoading.value = false;
  treeError.value = null;
  vi.clearAllMocks();
  imageId.value = 'one';
  host = document.createElement('div');
  document.body.append(host);
  app = createApp({ render: () => h(AnalysisResultsNav, { imageId: imageId.value, onSelect: state.openPage }) });
  app.mount(host);
});
afterEach(() => { app?.unmount(); app = null; document.body.replaceChildren(); });

describe('AnalysisResultsNav', () => {
  it('groups BCP records by application and account with icons and deletion totals', async () => {
    const messages = {
      ...result('messages', 'one', '群聊消息'),
      artifactType: 'bcp.group_messages',
      pluginId: 'org.lovelycarve.bcp',
      analyzerName: 'BCP 取证结果',
      childCount: 18,
      bcpGroups: [
        { application: '1030036', account: 'owner', accountLabel: '测试账号', total: 3, deleted: 1 },
        { application: '1420070', account: 'owner', accountLabel: null, total: 4, deleted: 1 },
        { application: '1030063', account: 'owner', accountLabel: null, total: 5, deleted: 0 },
        { application: '1039999', identifiedApplication: '1070109', account: 'maimai', accountLabel: null, total: 4, deleted: 1 },
        { application: '1039999', account: 'unknown', accountLabel: null, total: 2, deleted: 0 },
      ],
    };
    tree.value = [place([messages], 'one', '采集结果.zip', '采集结果.zip')];
    selectedNode.value = null;
    await nextTick();
    const button = (label: string) =>
      [...host.querySelectorAll<HTMLButtonElement>('.bcp-row-button')]
        .find(item => item.querySelector('.bcp-name')?.textContent === label)!;
    const wechat = button('微信');
    expect(wechat.querySelector('img')?.getAttribute('src')).toContain('wechat.png');
    expect(wechat.querySelector('.bcp-count')?.textContent?.trim()).toBe('2/7');
    expect(button('Telegram').querySelector('.bcp-count')?.textContent?.trim()).toBe('5');
    expect(button('采集结果.zip')).toBeUndefined();
    expect(host.querySelector('.bcp-row-button[aria-current]')).toBeNull();
    expect(button('脉脉').querySelector('img')?.getAttribute('src')).toContain('maimai.jpg');
    expect(button('其他即时通讯').title).toContain('1039999');
    wechat.click();
    await nextTick();
    button('测试账号').click();
    await nextTick();
    button('群聊消息').click();
    expect(state.selectNode).toHaveBeenCalledWith(expect.objectContaining({
      childCount: 7,
      bcpPath: ['采集结果.zip', '微信', '测试账号'],
      bcpScope: { applications: ['1030036', '1420070'], account: 'owner' },
    }));
    const input = host.querySelector<HTMLInputElement>('input')!;
    input.value = 'Telegram';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    expect(button('Telegram')).toBeDefined();
    expect(button('微信')).toBeUndefined();
    input.value = '1039999';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    expect(button('脉脉')).toBeDefined();
    expect(button('其他即时通讯')).toBeDefined();
  });

  it('draws plugin and record icons, counts deleted records and opens the sub-items of a group field', async () => {
    const user = { id: 'user', label: '用户', kind: 'text' as const, key: false, hidden: false, timeline: null, choices: [] };
    const history: AnalysisResultNode = {
      ...result('history', 'one', '命令历史'), icon: RECORD_ICON, childCount: 5, deletedCount: 2,
      groups: { column: user, truncated: false, values: [
        { value: 'root', filter: 'root', count: 3, deleted: 2 },
        { value: null, filter: '', count: 2, deleted: 0 },
      ] },
    };
    tree.value = [place([history, logins])];
    selectedNode.value = null;
    await nextTick();
    expect(host.querySelector('.run-open img')?.getAttribute('src')).toBe(svgImageSource(PLUGIN_ICON));
    const [row, plain] = [...host.querySelectorAll<HTMLButtonElement>('.result-list > li > .result-row .result-item')];
    expect(row.querySelector('img')?.getAttribute('src')).toBe(svgImageSource(RECORD_ICON));
    expect(row.querySelector('.result-count')?.textContent).toBe('2/5');
    expect(row.querySelector('.count-deleted')?.textContent).toBe('2');
    expect(plain.querySelector('img')).toBeNull();
    expect(plain.querySelector('.result-count')?.textContent).toBe('3');
    const toggle = host.querySelector<HTMLButtonElement>('button.item-toggle')!;
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(host.querySelectorAll('.sub-item')).toHaveLength(0);
    toggle.click();
    await nextTick();
    await nextTick();
    const items = [...host.querySelectorAll<HTMLButtonElement>('.sub-item')];
    expect(items.map(item => item.querySelector('.result-name')?.textContent)).toEqual(['root', '(空)']);
    expect(items.map(item => item.querySelector('.result-count')?.textContent)).toEqual(['2/3', '2']);
    items[0].click();
    expect(state.selectNode).toHaveBeenCalledWith(expect.objectContaining({
      childCount: 3, deletedCount: 2, group: expect.objectContaining({ filter: 'root', resultNodeId: 'history' }),
    }));
    const input = host.querySelector<HTMLInputElement>('input')!;
    input.value = 'root';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    expect([...host.querySelectorAll('.result-list > li > .result-row .result-name')].map(item => item.textContent)).toEqual(['命令历史']);
    expect([...host.querySelectorAll('.sub-item .result-name')].map(item => item.textContent)).toEqual(['root']);
  });

  it('shows the current evidence plugin results directly and selects the clicked result', () => {
    const items = [...host.querySelectorAll<HTMLButtonElement>('.result-item')];
    expect(items.map(item => item.querySelector('span')?.textContent)).toEqual(['用户列表', '登录记录']);
    expect(items.map(item => item.querySelector('.result-count')?.textContent)).toEqual(['3', '3']);
    expect(host.querySelector('header')).toBeNull();
    expect(items[0].getAttribute('aria-current')).toBe('true');
    items[1].click();
    expect(state.selectNode).toHaveBeenCalledWith(logins);
    expect(state.openPage).toHaveBeenCalledOnce();
  });
  it('heads categories by their target and counts the warnings of their runs', async () => {
    expect([...host.querySelectorAll('.section-label')].map(label => label.textContent)).toEqual(['Kali · part:2']);
    const heading = host.querySelector<HTMLButtonElement>('.run-open')!;
    expect(heading.querySelector('.run-name')?.textContent).toBe('baseinfo');
    expect(heading.querySelector('.ui-badge.warn')?.textContent).toBe('2');
    expect(heading.getAttribute('aria-current')).toBeNull();
    heading.click();
    await nextTick();
    expect(heading.getAttribute('aria-expanded')).toBe('false');
    expect(state.selectNode).not.toHaveBeenCalled();
  });
  it('collapses a category from its chevron and reopens it when a selection lands inside', async () => {
    const toggle = host.querySelector<HTMLButtonElement>('.run-toggle')!;
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    toggle.click();
    await nextTick();
    await nextTick();
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(host.querySelectorAll('.result-item')).toHaveLength(0);
    expect(state.selectNode).not.toHaveBeenCalled();
    selectedNode.value = logins;
    await nextTick();
    await nextTick();
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(host.querySelector('.result-item[aria-current="true"] .result-name')?.textContent).toBe('登录记录');
  });
  it('marks record types without records and opens the category of a selected run', async () => {
    tree.value = [place([users, { ...logins, childCount: 0 }])];
    const toggle = host.querySelector<HTMLButtonElement>('.run-toggle')!;
    toggle.click();
    await nextTick();
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    selectedNode.value = { ...users, nodeId: 'run-node', kind: 'run', children: [users, logins] };
    await nextTick();
    await nextTick();
    expect([...host.querySelectorAll('.result-item')].map(item => item.classList.contains('empty'))).toEqual([false, true]);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
  });
  it('loads results independently of the right panel and refreshes the context when evidence changes', async () => {
    expect(state.setImageId).toHaveBeenCalledWith('one');
    expect(state.ensureFresh).toHaveBeenCalledOnce();
    expect(state.openPage).not.toHaveBeenCalled();
    imageId.value = 'two';
    await nextTick();
    expect(state.setImageId).toHaveBeenLastCalledWith('two');
    expect(state.ensureFresh).toHaveBeenCalledTimes(2);
    expect([...host.querySelectorAll('.result-item .result-name')].map(item => item.textContent)).toEqual(['其他检材结果']);
  });
  it('narrows plugin result entries with its own search field', async () => {
    const input = host.querySelector<HTMLInputElement>('input')!;
    input.focus();
    expect(document.activeElement).toBe(input);
    input.value = '登录';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    expect([...host.querySelectorAll('.result-item .result-name')].map(item => item.textContent)).toEqual(['登录记录']);
  });
  it('clears filtering with Escape and keeps keyboard focus in the directory', async () => {
    const input = host.querySelector<HTMLInputElement>('input')!;
    input.focus();
    input.value = '登录';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    const parentEscape = vi.fn();
    host.addEventListener('keydown', parentEscape);
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    await nextTick();
    expect(input.value).toBe('');
    expect(host.querySelectorAll('.result-item')).toHaveLength(2);
    expect(document.activeElement).toBe(input);
    expect(parentEscape).not.toHaveBeenCalled();
  });
  it('announces directory loading, errors and an empty filter result', async () => {
    tree.value = [];
    treeLoading.value = true;
    await nextTick();
    expect(host.querySelector('[role="status"]')?.textContent).toContain('正在读取');
    treeLoading.value = false;
    treeError.value = '读取失败';
    await nextTick();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('读取失败');
    treeError.value = null;
    await nextTick();
    expect(host.querySelector('[role="status"]')?.textContent).toContain('暂无分析结果');
  });
});
