// Pure flat-view request helpers for mapping column, size, and time filter state to
// `FlatFileFilter`, selecting server-supported columns, and defining pagination. DiskFileList
// combines this with `fsFlatPage` and owns the reactive state.
import type { FlatFileFilter, FlatSortColumn } from '../../../lib/ipc/fs/types';
import type { SizeFilterState, TimeColumnKey, TimeFilterState } from './filters';
import type { NodeId } from '../../../lib/ipc/ids';

/** Page size for scroll pagination. */
export const FLAT_PAGE_SIZE = 100;
/**
 * Page size for jumps across large unloaded ranges, such as scrollbar drag or End. The backend
 * still caps the request at 5000.
 */
export const FLAT_CATCHUP_PAGE_SIZE = 2000;
/**
 * Prefetch the next page when the viewport end is within this many rows of the loaded end.
 */
export const FLAT_PREFETCH_ROWS = 60;
/**
 * Debounce before a search input starts or stops flat view, on the same scale as column filters on
 * large lists.
 */
export const FLAT_KEYWORD_DEBOUNCE_MS = 300;

/**
 * Columns that support server filtering in flat view. Hashes, tags, and identified types come from
 * separate stores and cannot be filtered consistently across index, snapshot, and live-walk
 * sources. Disable their funnels so filters always apply to the entire subtree.
 */
export const FLAT_SERVER_FILTER_COLUMNS: ReadonlySet<string> = new Set([
  'name',
  'ext',
  'kind',
  'size',
  'created',
  'accessed',
  'modified',
  'link',
  'inode',
  'path',
  'deleted',
]);

const FLAT_SORT_COLUMNS: ReadonlySet<string> = new Set<FlatSortColumn>([
  'kind',
  'name',
  'ext',
  'size',
  'created',
  'accessed',
  'modified',
  'link',
  'inode',
  'path',
  'deleted',
]);

/**
 * Map table sort keys to server columns. Derived columns lack server sorting. A null mapping falls
 * back to flat view's default type and name order.
 */
export function flatSortColumn(key: string | null): FlatSortColumn | null {
  if (key && FLAT_SORT_COLUMNS.has(key)) return key as FlatSortColumn;
  return null;
}

/**
 * Parse the Deleted filter as the directory view does. Empty disables filtering. The localized Yes
 * value, true, or 1 selects deleted rows. Other nonempty values select undeleted rows.
 */
export function parseDeletedFilter(raw: string): boolean | null {
  const value = raw.trim();
  if (!value) return null;
  return value === '是' || value.toLowerCase() === 'true' || value === '1';
}

export interface FlatFilterSources {
  /** Search keyword matches the file name or path. */
  keyword: string;
  /** Applied text and Boolean column filter values from `effectiveFilters`. */
  columnFilters: Readonly<Record<string, string>>;
  sizeFilter: Pick<SizeFilterState, 'active' | 'appliedLe' | 'appliedGe' | 'appliedMod'>;
  timeFilters: Readonly<
    Record<TimeColumnKey, Pick<TimeFilterState, 'active' | 'appliedFrom' | 'appliedTo'>>
  >;
}

function textQuery(filters: Readonly<Record<string, string>>, key: string): string | null {
  const raw = filters[key] ?? '';
  // Preserve a wildcard name pattern as typed because whitespace can be significant. Trim other
  // values and let the backend lowercase them.
  const value = key === 'name' && /[*?]/.test(raw) ? raw : raw.trim();
  return value ? value : null;
}

function timeRange(
  state: Pick<TimeFilterState, 'active' | 'appliedFrom' | 'appliedTo'>,
): FlatFileFilter['timeCreated'] {
  if (!state.active) return null;
  if (state.appliedFrom == null && state.appliedTo == null) return null;
  return { from: state.appliedFrom, to: state.appliedTo };
}

/**
 * Compile the applied filters into backend expressions. Omit inactive conditions so an empty
 * object represents an unrestricted query.
 */
export function buildFlatFilter(sources: FlatFilterSources): FlatFileFilter {
  const filter: FlatFileFilter = {};
  const keyword = sources.keyword.trim();
  if (keyword) filter.keyword = keyword;
  const name = textQuery(sources.columnFilters, 'name');
  if (name) filter.nameQuery = name;
  const path = textQuery(sources.columnFilters, 'path');
  if (path) filter.pathQuery = path;
  const ext = textQuery(sources.columnFilters, 'ext');
  if (ext) filter.extQuery = ext;
  const kind = textQuery(sources.columnFilters, 'kind');
  if (kind) filter.kindQuery = kind;
  const link = textQuery(sources.columnFilters, 'link');
  if (link) filter.linkQuery = link;
  const inode = textQuery(sources.columnFilters, 'inode');
  if (inode) filter.inodeQuery = inode;
  const deleted = parseDeletedFilter(sources.columnFilters.deleted ?? '');
  if (deleted !== null) filter.deleted = deleted;
  if (sources.sizeFilter.active) {
    if (sources.sizeFilter.appliedGe != null) filter.sizeGe = sources.sizeFilter.appliedGe;
    if (sources.sizeFilter.appliedLe != null) filter.sizeLe = sources.sizeFilter.appliedLe;
    if (sources.sizeFilter.appliedMod) {
      filter.sizeMod = {
        divisor: sources.sizeFilter.appliedMod.n,
        remainder: sources.sizeFilter.appliedMod.r,
      };
    }
  }
  const created = timeRange(sources.timeFilters.created);
  if (created) filter.timeCreated = created;
  const accessed = timeRange(sources.timeFilters.accessed);
  if (accessed) filter.timeAccessed = accessed;
  const modified = timeRange(sources.timeFilters.modified);
  if (modified) filter.timeModified = modified;
  return filter;
}

/**
 * Stable flat-view row key. Use the global row index to distinguish hard-link rows with the same
 * node ID.
 */
export function flatRowKey(index: number, nodeId: NodeId): string {
  return `flat:${index}:${nodeId}`;
}
