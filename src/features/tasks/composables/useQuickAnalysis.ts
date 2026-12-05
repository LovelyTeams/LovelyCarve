
import { tr } from '../../../composables/useLocale';
// Build Quick Analysis data from evidence-scoped functions and targets applicable to the chosen
// system or found within it. Group by plugin and category and persist favorites.
//
// - preprocessFunctions excludes internal and file-scoped analyzers. Show a target-scoped analyzer
//   only if it applies to the selected system or a target within it or the evidence item. Always
//   include evidence-scoped functions.
// - Group each plugin's applicable functions so one selection runs all of them, with editable
//   declared options before submission.
// - Place Favorites first and long-running functions last.
// - Remember the selected system per evidence in localStorage. Default to the first detected
//   system.
import { computed, ref } from 'vue';

import { usePersistedRef } from '../../../composables/usePersistedRef';
import type { AnalysisTarget, SchedFunction } from '../../../lib/ipc/tasks';
import { targetMatches } from '../model/analysisTargets';
import { categoryLabel, declaredPluginText, isSharedCategory, pluginTextKey, type PluginTextLookup } from '../../../lib/models/pluginText';
import type { ImageId } from '../../../lib/ipc/ids';

/** Keep the long-running category at the end of the sidebar. */
export const LONGTIME_TYPE = 'longtime';

/** The category of plugins without a more telling one. */
const GENERAL_TYPE = 'analysis';

/**
 * Select a plugin as one unit for all its applicable functions on the selected system and the
 * evidence item.
 */
export interface QuickPlugin {
  id: string;
  name: string;
  typeName: string;
  functions: SchedFunction[];
}

export interface PluginGroup {
  key: string;
  label: string;
  plugins: QuickPlugin[];
}

const FAVOURITE_KEY = 'lovelycarve-quick-analysis-favourites';
const SYSTEM_MEMORY_PREFIX = 'lovelycarve-quick-analysis-system:';

/**
 * Module-level Favorites shared by all Quick Analysis dialogs and persisted in localStorage. Store
 * plugin IDs. Legacy entries stored as `plugin id/analyzer` still select that plugin.
 */
export const favouriteNames = usePersistedRef<string[]>(FAVOURITE_KEY, []);

function namesPlugin(name: string, pluginId: string): boolean {
  return name === pluginId || name.startsWith(`${pluginId}/`);
}

export function isFavouritePlugin(pluginId: string, favourites: string[] = favouriteNames.value): boolean {
  return favourites.some((name) => namesPlugin(name, pluginId));
}

export function toggleFavouritePlugin(pluginId: string): void {
  favouriteNames.value = isFavouritePlugin(pluginId)
    ? favouriteNames.value.filter((name) => !namesPlugin(name, pluginId))
    : [...favouriteNames.value, pluginId];
}

/** The targets of `targets` a target-scope function runs on. */
export function targetsOf<T extends Pick<AnalysisTarget, 'kind'>>(fn: SchedFunction, targets: readonly T[]): T[] {
  return fn.scope === 'target' ? targets.filter((target) => targetMatches(fn.target, target.kind)) : [];
}

/**
 * Exclude internal functions and file-scoped functions, which require a file selected through the
 * file-list context menu. Include target-scoped functions only when at least one candidate target
 * matches.
 */
export function preprocessFunctions(
  functions: SchedFunction[],
  targets: readonly Pick<AnalysisTarget, 'kind'>[],
): SchedFunction[] {
  return functions.filter((fn) => !fn.internal && (
    fn.scope === 'evidence' || targetsOf(fn, targets).length > 0
  ));
}

/**
 * Group functions by plugin in catalog order and keep function order within each group. Localize
 * names from the package.
 */
export function groupByPlugin(functions: SchedFunction[], text: PluginTextLookup = declaredPluginText): QuickPlugin[] {
  const plugins = new Map<string, QuickPlugin>();
  for (const fn of functions) {
    const named = { ...fn, displayName: text(fn.pluginId, pluginTextKey.analyzer(fn.analyzer), fn.displayName) };
    const plugin = plugins.get(fn.pluginId);
    if (plugin) {
      plugin.functions.push(named);
    } else {
      plugins.set(fn.pluginId, {
        id: fn.pluginId,
        name: text(fn.pluginId, pluginTextKey.plugin(), fn.pluginName),
        typeName: fn.typeName,
        functions: [named],
      });
    }
  }
  return [...plugins.values()];
}

function pluginMatches(plugin: QuickPlugin, keyword: string): boolean {
  return (
    plugin.name.toLowerCase().includes(keyword) ||
    plugin.id.toLowerCase().includes(keyword) ||
    plugin.functions.some(
      (fn) => fn.displayName.toLowerCase().includes(keyword) || fn.function.toLowerCase().includes(keyword),
    )
  );
}

/**
 * Build the groups in this order: favorites, individual categories, then longtime. Favorite
 * plugins also appear in their own categories. A category only one plugin has makes no group: the
 * plugin joins the general ones.
 * Search matches case-insensitive substrings in the plugin name or ID, or in any of its functions'
 * display names or function names.
 */
export function buildPluginGroups(
  plugins: QuickPlugin[],
  args: {
    favourites: string[];
    search: string;
    text?: PluginTextLookup;
  },
): PluginGroup[] {
  const keyword = args.search.trim().toLowerCase();
  const matched = keyword ? plugins.filter((plugin) => pluginMatches(plugin, keyword)) : plugins;
  const favour = matched.filter((plugin) => isFavouritePlugin(plugin.id, args.favourites));
  const users = new Map<string, number>();
  for (const { typeName } of plugins) users.set(typeName, (users.get(typeName) ?? 0) + 1);
  const byType = new Map<string, QuickPlugin[]>();
  for (const plugin of matched) {
    const own = !isSharedCategory(plugin.typeName) && users.get(plugin.typeName) === 1;
    const group = own ? GENERAL_TYPE : plugin.typeName;
    const list = byType.get(group) ?? [];
    list.push(plugin);
    byType.set(group, list);
  }
  const groups: PluginGroup[] = [];
  if (favour.length > 0) {
    groups.push({ key: 'favour', get label() { return tr("收藏"); }, plugins: favour });
  }
  // Known types in a fixed reading order, then any other type as first listed.
  const rank = (typeName: string) => {
    const index = TYPE_ORDER.indexOf(typeName);
    return index < 0 ? TYPE_ORDER.length : index;
  };
  const types = [...byType.keys()].filter((typeName) => typeName !== LONGTIME_TYPE);
  types.sort((left, right) => rank(left) - rank(right));
  for (const typeName of types) {
    const members = byType.get(typeName) ?? [];
    groups.push({ key: typeName, label: categoryLabel(typeName, members[0]?.id ?? '', args.text, tr), plugins: members });
  }
  const longtime = byType.get(LONGTIME_TYPE) ?? [];
  if (longtime.length > 0) {
    groups.push({ key: LONGTIME_TYPE, get label() { return tr("耗时任务"); }, plugins: longtime });
  }
  return groups;
}

/**
 * Show system and user information first, followed by applications and then file-level analysis.
 */
const TYPE_ORDER = [
  'baseinfo', 'system', 'browserinfo', 'application', 'loginfo', 'databaseinfo', 'fileanalyzer', 'filesystem', 'analysis',
];

/** Remember the last operating system selected for this evidence source. */
export function useSystemMemory(imageId: ImageId) {
  return usePersistedRef<string | null>(`${SYSTEM_MEMORY_PREFIX}${imageId}`, null);
}

/**
 * Submit plugin IDs in selection order. Running a plugin creates a task for each of its functions,
 * using default options. Multi-select options default to all items.
 */
export function useQuickAnalysisSelection() {
  const selected = ref<Set<string>>(new Set());
  const selectionList = computed(() => [...selected.value]);

  function isSelected(id: string): boolean {
    return selected.value.has(id);
  }

  function toggle(id: string): void {
    const next = new Set(selected.value);
    if (!next.delete(id)) next.add(id);
    selected.value = next;
  }

  /** Select a whole category or list; entries already chosen keep their place. */
  function selectMany(ids: string[]): void {
    const next = new Set(selected.value);
    for (const id of ids) next.add(id);
    selected.value = next;
  }

  function deselectMany(ids: string[]): void {
    const next = new Set(selected.value);
    for (const id of ids) next.delete(id);
    selected.value = next;
  }

  function clear(): void {
    selected.value = new Set();
  }

  return { selectionList, isSelected, toggle, selectMany, deselectMany, clear };
}
