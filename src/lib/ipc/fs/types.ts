import type { NodeId, VolumeKey } from '../ids';



export interface DockerIndexStatus {
  ready: boolean;
  persisted: boolean;
  entryCount: number;
}

export interface FsNode {
  id: NodeId;
  name: string;
  parent_id: NodeId | null;
  kind: 'dir' | 'file' | 'symlink' | 'unallocated';
  size: number;
  deleted: boolean;
  inode: number | null;
  timestamps: {
    modified: string | null;
    accessed: string | null;
    created: string | null;
    mft_changed: string | null;
    birth: string | null;
  };
  /**
   * Target path stored in a symbolic link, returned verbatim without resolution. Null for other
   * node types.
   */
  link_target?: string | null;
  /**
   * Whether the file has separately displayed named streams, such as ReFS file snapshots
   * (`refsutil streamsnapshot`) or NTFS alternate data streams (ADS). False for the virtual file
   * rows representing those streams.
   */
  has_snapshot?: boolean;
}

/**
 * Ancestor frame with the same shape as the file list's `dirStack` frames, used by `jump2Page` to
 * navigate to a node.
 */
export interface FsLocateNode {
  id: NodeId;
  name: string;
  kind: string;
}

/**
 * Result of `fs_node_locate`. `frames` is the chain from the root to the directory containing the
 * target and excludes the target itself. `fileId` is the target file node, or null when locating a
 * directory.
 */
export interface FsLocateResult {
  node_id: NodeId;
  volume_key: VolumeKey;
  frames: FsLocateNode[];
  file_id: NodeId | null;
}

export interface FsWalkEntry {
  node: FsNode;
  /** Path relative to the listing's start node, with a leading `/`. */
  path: string;
}

/** A live directory whose entries could not be read. */
export interface UnreadableDirectory {
  /** The volume `path` starts at. Empty when it starts where the operation did. */
  volume_key: VolumeKey;
  /** `/…`, or empty for the place it starts at. */
  path: string;
  /** No listing shows it when its own record is what could not be read. */
  node_id: NodeId;
  error: string;
}

/**
 * The live directories a result lacks: how many, and the first 20. A result that lacks none has no
 * such field.
 */
export interface UnreadableDirectories {
  count: number;
  directories: UnreadableDirectory[];
}

export interface Page<T> {
  items: T[];
  nextCursor: string | null;
  total?: number;
  truncated: boolean;
}

// All-files view (frontend `deepsearch`, backend `allowAllFiles`). Types mirror the camelCase
// representation of `FlatFileFilter` and `FsFlatPage` in `core/flat_query.rs`.

/**
 * Inclusive range for one time column, using the table's `YYYY-MM-DD HH:MM:SS` display format.
 */
export interface FlatTimeRange {
  from: string | null;
  to: string | null;
}

/** Byte count satisfies `mod divisor = remainder`. */
export interface FlatSizeMod {
  divisor: number;
  remainder: number;
}

/**
 * Server-side expression filters for the all-files view, representing the structured state of the
 * column filters. The backend applies the same semantics to indexes, snapshots, and live
 * traversal. Names support `*` and `?` wildcards. A path starting with `/` is an anchored prefix
 * relative to the current directory. Other paths match substrings. `extensions` includes the
 * listed extensions. `otherCategoryExts` includes extensionless files and extensions outside its
 * list. Combine matches from both sets. The file list no longer sends these fields, but the CLI
 * still accepts them through `--filter`.
 */
export interface FlatFileFilter {
  keyword?: string | null;
  nameQuery?: string | null;
  pathQuery?: string | null;
  extQuery?: string | null;
  kindQuery?: string | null;
  linkQuery?: string | null;
  inodeQuery?: string | null;
  deleted?: boolean | null;
  sizeGe?: number | null;
  sizeLe?: number | null;
  sizeMod?: FlatSizeMod | null;
  timeCreated?: FlatTimeRange | null;
  timeAccessed?: FlatTimeRange | null;
  timeModified?: FlatTimeRange | null;
  extensions?: string[];
  otherCategoryExts?: string[];
}

/**
 * Columns that support server-side sorting in the all-files view. Matches the backend's
 * `FlatSortKey`.
 */
export type FlatSortColumn =
  | 'kind'
  | 'name'
  | 'ext'
  | 'size'
  | 'created'
  | 'accessed'
  | 'modified'
  | 'link'
  | 'inode'
  | 'path'
  | 'deleted';

/**
 * One page in the all-files view. `items` use paths relative to the starting node. `total` is the
 * filtered match count, returned with the rows by a count window function. `truncated` is true
 * only when live traversal reaches its safety cap. The files of the `unreadable` directories are
 * missing.
 */
export interface FsFlatPage {
  items: FsWalkEntry[];
  total: number;
  truncated: boolean;
  unreadable?: UnreadableDirectories;
}
