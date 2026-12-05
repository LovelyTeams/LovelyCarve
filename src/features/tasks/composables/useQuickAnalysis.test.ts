import { beforeEach, describe, expect, it } from 'vitest';

import type { SchedFunction } from '../../../lib/ipc/tasks';
import {
  buildPluginGroups,
  favouriteNames,
  groupByPlugin,
  isFavouritePlugin,
  preprocessFunctions,
  targetsOf,
  toggleFavouritePlugin,
  useQuickAnalysisSelection,
} from './useQuickAnalysis';

function fn(overrides: Partial<SchedFunction> = {}): SchedFunction {
  return {
    function: 'org.test/demo',
    pluginId: 'org.test',
    pluginName: 'Demo',
    pluginVersion: '1',
    analyzer: 'demo',
    displayName: '演示功能',
    typeName: 'baseinfo',
    target: 'os.linux',
    scope: 'target',
    trigger: 'manually',
    internal: false,
    singleInstance: false,
    emits: [],
    provides: [],
    requires: [],
    extensions: [],
    mimeTypes: [],
    inputs: [],
    options: [],
    ...overrides,
  };
}

const names = (functions: SchedFunction[]) => functions.map((item) => item.function);

describe('preprocessFunctions', () => {
  const functions = [
    fn({ function: 'internal/one', internal: true }),
    fn({ function: 'linux/only' }),
    fn({ function: 'any/system', target: 'os.*' }),
    fn({ function: 'linux/file', scope: 'files', target: 'file' }),
    fn({ function: 'whole/evidence', scope: 'evidence', target: 'evidence' }),
    fn({ function: 'win/only', target: 'os.windows' }),
    fn({ function: 'chrome/history', target: 'app.chrome' }),
  ];

  it('lists the analyzers of the targets in reach and every evidence analyzer, never internal or file ones', () => {
    expect(names(preprocessFunctions(functions, [{ kind: 'os.linux' }])))
      .toEqual(['linux/only', 'any/system', 'whole/evidence']);
    expect(names(preprocessFunctions(functions, [{ kind: 'os.windows' }, { kind: 'app.chrome' }])))
      .toEqual(['any/system', 'whole/evidence', 'win/only', 'chrome/history']);
  });

  it('keeps only evidence analyzers when there is no target', () => {
    expect(names(preprocessFunctions(functions, []))).toEqual(['whole/evidence']);
  });

  it('runs a target analyzer on every target it applies to', () => {
    const targets = [
      { kind: 'os.windows', id: 'windows@part:2' },
      { kind: 'app.chrome', id: 'app.chrome@part:2/Users/alice/Default' },
      { kind: 'app.chrome', id: 'app.chrome@part:2/Users/bob/Default' },
    ];
    expect(targetsOf(fn({ target: 'app.chrome' }), targets).map((target) => target.id))
      .toEqual(['app.chrome@part:2/Users/alice/Default', 'app.chrome@part:2/Users/bob/Default']);
    expect(targetsOf(fn({ target: 'os.*' }), targets).map((target) => target.id)).toEqual(['windows@part:2']);
    expect(targetsOf(fn({ scope: 'evidence', target: 'evidence' }), targets)).toEqual([]);
  });
});

describe('plugin groups', () => {
  const plugin = (id: string, name: string, typeName: string, analyzers: Array<[string, string]>) =>
    analyzers.map(([analyzer, displayName]) =>
      fn({ function: `${id}/${analyzer}`, pluginId: id, pluginName: name, analyzer, displayName, typeName }));
  const functions = [
    ...plugin('org.user', 'Windows用户痕迹', 'baseinfo', [['wps', '最近访问的WPS文件'], ['desktop', '用户桌面']]),
    ...plugin('org.mail', '邮件分析', 'fileanalyzer', [['mail', '邮件']]),
    ...plugin('org.hash', '全盘哈希', 'longtime', [['hash', '哈希比对']]),
    ...plugin('org.todesk', 'ToDesk配置登记', 'baseinfo', [['config', 'ToDesk配置与clientId声明']]),
    ...plugin('org.evtx', 'Windows完整事件日志', 'system', [['evtx', '事件日志']]),
  ];

  it('merges the functions of one plugin into a single entry in list order', () => {
    const plugins = groupByPlugin(functions);
    expect(plugins.map((item) => item.id)).toEqual(['org.user', 'org.mail', 'org.hash', 'org.todesk', 'org.evtx']);
    expect(plugins[0]).toMatchObject({ name: 'Windows用户痕迹', typeName: 'baseinfo' });
    expect(plugins[0].functions.map((item) => item.displayName)).toEqual(['最近访问的WPS文件', '用户桌面']);
  });

  it('groups favourites first, then types with Chinese labels, longtime last', () => {
    const groups = buildPluginGroups(groupByPlugin(functions), { favourites: ['org.todesk'], search: '' });
    expect(groups.map((group) => [group.key, group.label])).toEqual([
      ['favour', '收藏'], ['baseinfo', '基本信息'], ['system', '系统记录'], ['fileanalyzer', '文件分析'], ['longtime', '耗时任务'],
    ]);
    expect(groups[0].plugins.map((item) => item.id)).toEqual(['org.todesk']);
    expect(groups[1].plugins.map((item) => item.id)).toEqual(['org.user', 'org.todesk']);
  });

  it('names plugins, analyzers and plugin-defined categories from the package translations', () => {
    const text = (pluginId: string, key: string, fallback: string) =>
      ({ 'org.mail:plugin.name': 'Mail', 'org.mail:analyzer.mail': 'Messages', 'org.car:category.vehicle': '汽车取证' })[`${pluginId}:${key}`] ?? fallback;
    const car = (id: string) => fn({ function: `org.${id}/can`, pluginId: `org.${id}`, pluginName: 'Car', analyzer: 'can', typeName: 'vehicle' });
    const plugins = groupByPlugin([...functions, car('car'), car('truck')], text);
    expect(plugins.find((item) => item.id === 'org.mail')).toMatchObject({ name: 'Mail', functions: [{ displayName: 'Messages' }] });
    const groups = buildPluginGroups(plugins, { favourites: [], search: 'messages', text });
    expect(groups.map((group) => group.label)).toEqual(['文件分析']);
    expect(buildPluginGroups(plugins, { favourites: [], search: 'car', text }).map((group) => group.label)).toEqual(['汽车取证']);
  });

  it('puts plugins with a category of their own together', () => {
    const own = [...plugin('org.chat', '聊天应用', 'wechat', [['wechat', '微信']]), ...plugin('org.cloud', '云盘', 'icloud', [['icloud', 'iCloud']])];
    const groups = buildPluginGroups(groupByPlugin([...functions, ...own]), { favourites: [], search: '' });
    const general = groups.find((group) => group.key === 'analysis');
    expect([general?.label, general?.plugins.map((item) => item.id)]).toEqual(['数据分析', ['org.chat', 'org.cloud']]);
    expect(groups.some((group) => group.key === 'wechat')).toBe(false);
  });

  it('finds a plugin by its name, id or any of its functions', () => {
    const plugins = groupByPlugin(functions);
    const ids = (search: string) =>
      buildPluginGroups(plugins, { favourites: [], search }).flatMap((group) => group.plugins.map((item) => item.id));
    expect(ids('todesk')).toEqual(['org.todesk']);
    expect(ids('用户桌面')).toEqual(['org.user']);
    expect(ids('org.mail/mail')).toEqual(['org.mail']);
    expect(ids('不存在')).toEqual([]);
  });
});

describe('favourites', () => {
  beforeEach(() => {
    favouriteNames.value = [];
  });

  it('toggles a plugin and still honours entries saved per function', () => {
    expect(isFavouritePlugin('org.user')).toBe(false);
    toggleFavouritePlugin('org.user');
    expect(isFavouritePlugin('org.user')).toBe(true);
    expect(isFavouritePlugin('org.use')).toBe(false);
    toggleFavouritePlugin('org.user');
    expect(isFavouritePlugin('org.user')).toBe(false);

    favouriteNames.value = ['org.user/wps', 'org.mail'];
    expect(isFavouritePlugin('org.user')).toBe(true);
    toggleFavouritePlugin('org.user');
    expect(favouriteNames.value).toEqual(['org.mail']);
  });
});

describe('useQuickAnalysisSelection', () => {
  it('tracks whole plugins by id', () => {
    const selection = useQuickAnalysisSelection();
    selection.toggle('org.user');
    expect(selection.isSelected('org.user')).toBe(true);
    expect(selection.selectionList.value).toEqual(['org.user']);
    selection.toggle('org.user');
    expect(selection.isSelected('org.user')).toBe(false);
    selection.toggle('org.user');
    selection.clear();
    expect(selection.selectionList.value).toEqual([]);
  });

  it('selects and clears a category in the order plugins were ticked', () => {
    const selection = useQuickAnalysisSelection();
    selection.toggle('org.hash');
    selection.selectMany(['org.user', 'org.hash']);
    expect(selection.selectionList.value).toEqual(['org.hash', 'org.user']);
    selection.deselectMany(['org.user', 'org.hash']);
    expect(selection.selectionList.value).toEqual([]);
  });
});
