import { invokeCmd } from '../client';
import { type DockerIndexStatus, type FsNode, type FlatFileFilter, type FlatSortColumn, type Page, type FsLocateResult, type FsFlatPage } from './types';
import type { ImageId, NodeId } from '../ids';


/** Prepare only this container; success includes its persisted directory index. */
export function fsDockerPrepare(args: { imageId: ImageId; rootId: string; caseDir: string | null; mode: 'status' | 'build' }): Promise<DockerIndexStatus> {
  return invokeCmd('fs_docker_prepare', args);
}

export function fsChildren(args: { imageId: ImageId; parentId: NodeId | null }): Promise<FsNode[]> {
  return invokeCmd<FsNode[]>('fs_children', args);
}

/** Cursor-paged directory listing. The first page uses `cursor: null`;
 *  subsequent pages pass the returned `nextCursor`. Results are sorted by
 *  stable `(name, id)` keys, so huge single directories can be consumed
 *  without one large IPC response. The legacy `fsChildren` remains available
 *  for existing full-directory callers. */
export function fsChildrenPage(args: {
  imageId: ImageId;
  parentId: NodeId | null;
  cursor?: string | null;
  pageSize?: number | null;
  /** Backend filter / sort (`core::catalog::directory_query::DirectoryQuery`);
   *  `hideEmptyDirs` leaves out directories whose whole subtree holds no file
   *  (ignored at the image root; directories no snapshot can judge stay). */
  query?: { filter?: FlatFileFilter; sort?: FlatSortColumn | null; descending?: boolean; hideEmptyDirs?: boolean };
}): Promise<Page<FsNode>> {
  return invokeCmd<Page<FsNode>>('fs_children_page', args);
}

/**
 * Resolve a node to a navigable chain of ancestor frames for opening global search matches. Files
 * follow the case filedb's parent-ID chain. Virtual partition, unallocated, and disk-gap nodes are
 * synthesized from their ID prefixes.
 */
export function fsNodeLocate(args: {
  imageId: ImageId;
  nodeId: NodeId;
}): Promise<FsLocateResult> {
  return invokeCmd<FsLocateResult>('fs_node_locate', args);
}

/** Resolve plugin provenance directly in its evidence volume, without filedb. */
export function fsSourceLocate(args: { imageId: ImageId; rootId: string; path: string }): Promise<FsLocateResult> {
  return invokeCmd<FsLocateResult>('fs_source_locate', args);
}

/**
 * One page of the all-files view. A boolean switches between this and tree browsing
 * (`fsChildren`): the frontend calls it `deepsearch` and the backend calls it `allowAllFiles`.
 * `parentId` still names the current node. With the flag set, flatten files recursively from that
 * node instead of listing one level. `skip` and `limit` paginate, `keyword` matches name or path,
 * `sort` and `sortdesc` order results on the server, and `filter` is the column filter expression.
 * `refresh` discards the live traversal cache for this starting point and walks it again.
 */
export function fsFlatPage(args: {
  imageId: ImageId;
  parentId: NodeId;
  deepsearch: boolean;
  keyword?: string | null;
  sort?: FlatSortColumn | null;
  sortdesc?: boolean;
  skip: number;
  limit: number;
  filter?: FlatFileFilter;
  refresh?: boolean;
}): Promise<FsFlatPage> {
  const { deepsearch, ...rest } = args;
  return invokeCmd<FsFlatPage>('fs_flat_page', { ...rest, allowAllFiles: deepsearch });
}

/** Batch directory child-counts served from the active case's volume snapshot.
 *  Returns a map of `parentId → count` containing ONLY the ids a snapshot
 *  covers; uncovered ids (no case, still building, truncated) are omitted, so
 *  the caller falls back to a bounded live probe just for those. Replaces the
 *  per-subdir `fsChildren` count fan-out whenever a snapshot exists. */
export function fsChildCounts(
  args: { imageId: ImageId; parentIds: string[] },
): Promise<Record<string, number>> {
  return invokeCmd<Record<string, number>>('fs_child_counts', args);
}

/** Batch "is this directory's subtree empty of files?" served from the volume
 *  snapshot. Returns a map of `parentId → isEmpty` for ONLY the ids a snapshot
 *  can decide: `true` = the subtree holds nothing but (recursively) empty
 *  directories, `false` = a real file exists somewhere beneath it. Uncovered
 *  ids (no case, still building, truncated) are omitted, so the caller falls
 *  back to its direct child-count signal for those. Drives the directory tree's
 *  "hide empty directories" filter, which hides a dir when its whole subtree is
 *  file-less (not just when it is directly empty). */
export function fsSubtreeEmptyDirs(
  args: { imageId: ImageId; parentIds: string[] },
): Promise<Record<string, boolean>> {
  return invokeCmd<Record<string, boolean>>('fs_subtree_empty_dirs', args);
}
