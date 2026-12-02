import { sourceText, translate, type Translator } from '../../../i18n/translate';
import type { FsTypeIdent, StoredDigest } from '../../../lib/ipc/fs/derived';
import { shouldShowDirectoryWithEmptyFilter } from './emptyDirectoryFilter';
import { extOf, kindLabel, nameQueryMatcher, isHostDockerContainerRootId, sortValueOf, type DiskFsNode as FsNode, type DiskFileSortContext } from './model';
import type { TimeColumnKey } from './filters';

export interface ClientFileRows {
  entries: FsNode[];
  deepsearch: boolean;
  directoryClientFilter: boolean;
  effectiveFilters: Readonly<Record<string, string>>;
  digestCache: ReadonlyMap<string, StoredDigest>;
  ftypeCache: ReadonlyMap<string, FsTypeIdent>;
  tagOfNode: (node: FsNode) => string | undefined;
  fullPathOf: (node: FsNode) => string;
  sizeFilter: { active: boolean };
  appliedSizePredicate: () => ((bytes: number) => boolean) | null;
  activeTimeFilterKeys: readonly TimeColumnKey[];
  matchesTimeFilter: (node: FsNode, key: TimeColumnKey) => boolean;
  hideEmptyDirs: boolean;
  stackDepth: number;
  emptySubtree: Readonly<Record<string, boolean>>;
  dirCounts: Readonly<Record<string, number>>;
  sortKey: string | null;
  sortDir: 'asc' | 'desc';
  sortContext: DiskFileSortContext;
}

/** Full-directory projection only; server-paged queries retain their authoritative order. */
export function projectFileRows(input: ClientFileRows, tr: Translator = sourceText): FsNode[] {
  const { entries, deepsearch, directoryClientFilter, effectiveFilters, digestCache, ftypeCache,
    tagOfNode, fullPathOf, sizeFilter, appliedSizePredicate,
    activeTimeFilterKeys, matchesTimeFilter, hideEmptyDirs, stackDepth, emptySubtree, dirCounts,
    sortKey, sortDir, sortContext } = input;
  // Flat-view filters and sort already run on the server, where one query determines row order and
  // total. Show loaded pages as returned so unloaded rows are not mistaken for nonmatching rows.
  if (deepsearch || !directoryClientFilter) return entries;
  let out = entries.slice();

  // Use effectiveFilters, debounced by 200 ms for large lists. Preserve whitespace in a full-name
  // wildcard pattern such as "*.exe ", where a trailing space may be intentional. Continue trimming
  // plain keywords.
  const rawNameQ = effectiveFilters.name ?? '';
  const nameQ = (/[*?]/.test(rawNameQ) ? rawNameQ : rawNameQ.trim()).toLowerCase();
  if (nameQ) {
    const nameMatches = nameQueryMatcher(nameQ);
    out = out.filter(n => nameMatches(n.name.toLowerCase()));
  }
  const extQ = effectiveFilters.ext?.trim().toLowerCase();
  if (extQ) out = out.filter(n => extOf(n).toLowerCase().includes(extQ));
  const kindQ = effectiveFilters.kind?.trim().toLowerCase();
  if (kindQ) out = out.filter(node => {
    const source = kindLabel(node);
    return source.includes(kindQ) || translate(source, 'en').toLowerCase().includes(kindQ);
  });
  const inodeQ = effectiveFilters.inode?.trim();
  if (inodeQ) out = out.filter(n => String(n.inode ?? '').includes(inodeQ));
  const linkQ = effectiveFilters.link?.trim().toLowerCase();
  if (linkQ) out = out.filter(n => (n.link_target ?? '').toLowerCase().includes(linkQ));
  const md5Q = effectiveFilters.md5?.trim().toLowerCase();
  if (md5Q) out = out.filter(n => digestCache.get(n.id)?.md5?.toLowerCase().includes(md5Q) ?? false);
  const sha1Q = effectiveFilters.sha1?.trim().toLowerCase();
  if (sha1Q) out = out.filter(n => digestCache.get(n.id)?.sha1?.toLowerCase().includes(sha1Q) ?? false);
  const sha256Q = effectiveFilters.sha256?.trim().toLowerCase();
  if (sha256Q) {
    out = out.filter(n => digestCache.get(n.id)?.sha256?.toLowerCase().includes(sha256Q) ?? false);
  }
  const sm3Q = effectiveFilters.sm3?.trim().toLowerCase();
  if (sm3Q) out = out.filter(n => digestCache.get(n.id)?.sm3?.toLowerCase().includes(sm3Q) ?? false);
  const tagQ = effectiveFilters.tag?.trim();
  if (tagQ) out = out.filter(node => {
    const tag = tagOfNode(node);
    return !!tag && (tag.includes(tagQ) || tr(tag).includes(tagQ) || translate(tag, 'en').includes(tagQ));
  });
  const ftypeQ = effectiveFilters.ftype?.trim().toLowerCase();
  if (ftypeQ) {
    out = out.filter(n => {
      const t = ftypeCache.get(n.id);
      if (!t) return false;
      return t.label.toLowerCase().includes(ftypeQ) || t.mime_type.toLowerCase().includes(ftypeQ);
    });
  }
  const pathQ = effectiveFilters.path?.trim().toLowerCase();
  if (pathQ) {
    if (pathQ.startsWith('/')) {
      // For anchored paths, match the prefix so "/etc/" cannot match "/backup/etc/". Normalize both
      // sides with a trailing slash so a directory row itself can match the query.
      out = out.filter(n => `${fullPathOf(n).toLowerCase()}/`.startsWith(pathQ));
    } else {
      out = out.filter(n => fullPathOf(n).toLowerCase().includes(pathQ));
    }
  }
  const deletedQ = effectiveFilters.deleted?.trim();
  if (deletedQ) {
    const want = deletedQ === '是' || deletedQ.toLowerCase() === 'true' || deletedQ === '1';
    out = out.filter(n => n.deleted === want);
  }
  if (sizeFilter.active) {
    const pred = appliedSizePredicate();
    // Skip directories in size filters because the displayed size is the size of the directory
    // block.
    if (pred) out = out.filter(n => n.kind !== 'dir' && pred(n.size));
  }

  // Compare inclusive range bounds against display-formatted timestamps lexicographically. Exclude
  // missing or malformed times while the filter is active.
  for (const key of activeTimeFilterKeys) {
    out = out.filter(node => matchesTimeFilter(node, key));
  }

  // Hide empty folders here only under client filtering. DirectoryQuery.hideEmptyDirs handles
  // server pages. Keep partition roots, Docker roots, files, and symlinks visible. Prefer
  // emptySubtree snapshot results to hide directories without files anywhere below them. Keep
  // unknown directories navigable until child counts confirm which are empty.
  if (hideEmptyDirs && stackDepth > 1) {
    out = out.filter(n => {
      if (n.kind !== 'dir' || isHostDockerContainerRootId(n.id)) return true;
      return (emptySubtree[n.id] == null && dirCounts[n.id] == null)
        || shouldShowDirectoryWithEmptyFilter(emptySubtree[n.id], dirCounts[n.id]);
    });
  }

  // sort: dirs always first, then sort key
  const sk = sortKey;
  if (!sk) {
    out.sort((a, b) => {
      const ad = a.kind === 'dir' ? 0 : 1;
      const bd = b.kind === 'dir' ? 0 : 1;
      return ad - bd || a.name.localeCompare(b.name);
    });
    return out;
  }
  // Precompute row sort keys once, then compare the keys. Building fullPathOf inside every
  // comparison would be much slower on million-row lists.
  const dir = sortDir === 'asc' ? 1 : -1;
  const keyed: Array<{ d: number; k: string | number; n: FsNode }> = new Array(out.length);
  for (let i = 0; i < out.length; i++) {
    const n = out[i];
    keyed[i] = { d: n.kind === 'dir' ? 0 : 1, k: sortValueOf(n, sk, sortContext), n };
  }
  keyed.sort((a, b) => a.d - b.d || (a.k < b.k ? -1 : a.k > b.k ? 1 : 0) * dir);
  for (let i = 0; i < keyed.length; i++) out[i] = keyed[i].n;
  return out;
}
