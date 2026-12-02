import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';



// SQLite preview in the native-format view. Types mirror the serialized output of
// `core/sqlite_preview.rs`.

/**
 * Cell value. BLOB values include only the byte count, which the UI displays as a placeholder.
 */
export type SqliteCell =
  | { kind: 'null' }
  | { kind: 'integer'; value: number }
  | { kind: 'real'; value: number }
  | { kind: 'text'; value: string }
  | { kind: 'blob'; value: { size: number } };

export interface SqliteColumn {
  name: string;
  type_name: string;
  notnull: boolean;
  default_value: string | null;
  /**
   * Primary-key column ordinal from `pk` in `PRAGMA table_info`. Zero indicates a column outside
   * the primary key.
   */
  pk: number;
}

export interface SqliteTable {
  name: string;
  /** `"table"` or `"view"`, mirroring `sqlite_master.type`. */
  kind: string;
  columns: SqliteColumn[];
  /** Null for views, whose rows are not counted. */
  row_count: number | null;
  /** Sample of the first rows, capped by the backend at 50, in `columns` order. */
  sample_rows: SqliteCell[][];
  /**
   * Error parsing this table, such as a corrupt page or a virtual table failure. Other tables
   * remain available.
   */
  error: string | null;
  create_sql: string | null;
}

export interface SqliteIndex {
  name: string;
  table: string;
  unique: boolean;
}

export interface SqliteHeader {
  page_size: number;
  user_version: number;
  application_id: number;
  schema_version: number;
  encoding: string;
  journal_mode: string | null;
}

export interface SqliteDigest {
  header: SqliteHeader;
  tables: SqliteTable[];
  indexes: SqliteIndex[];
  /**
   * True if the SQLCipher database was successfully decrypted with the supplied key. The UI shows
   * a decrypted badge.
   */
  encrypted: boolean;
  /**
   * Name of the `-wal` file imported alongside the database into the preview VFS. A nonempty name
   * means that SQLite replayed the WAL, so the preview includes changes since the last checkpoint.
   */
  sidecars: string[];
  bytes_copied: number;
  truncated: boolean;
}

/**
 * Decryption options for SQLCipher databases. All fields are optional. Choose `passphrase` or
 * `rawHexKey`, with `rawHexKey` taking precedence. `compatibility`, `pageSize`, and `kdfIter`
 * support non-default and older databases, such as WeChat with a raw key, 1024-byte pages, and a
 * low KDF iteration count.
 */
export interface SqliteKey {
  /** Text passphrase used for PBKDF2 key derivation. */
  passphrase?: string | null;
  /**
   * 256-bit raw key in hex (64 characters), optionally followed by a 16-byte salt (96 characters
   * total).
   */
  rawHexKey?: string | null;
  /** SQLCipher compatibility version 1 through 4 (`cipher_compatibility`). */
  compatibility?: number | null;
  /** Page size in bytes (`cipher_page_size`). */
  pageSize?: number | null;
  /** KDF iteration count (`kdf_iter`). */
  kdfIter?: number | null;
}

/**
 * Error prefix the backend returns when a key is needed. The frontend uses it to open the key
 * entry form.
 */
export const SQLITE_LOCKED = 'SQLITE_LOCKED';

/**
 * Import the image's SQLite database and WAL sidecar into the backend's preview VFS and open it
 * read-only. Return a database summary with columns, row counts, and samples for tables and views.
 * `parentId` identifies the containing directory, where the backend looks for the `-wal` file.
 * Pass `key` for an encrypted database. Invalid keys or decryption parameters reject with a
 * message beginning `SQLITE_LOCKED`. Non-SQLite or corrupt databases also reject with messages
 * suitable for display.
 */
export function fsSqlitePreview(args: {
  imageId: ImageId;
  nodeId: NodeId;
  parentId?: NodeId | null;
  key?: SqliteKey;
}): Promise<SqliteDigest> {
  return invokeCmd<SqliteDigest>('fs_sqlite_preview', args);
}

/**
 * Table attribution for deleted records, mirroring `TableLink` in `core/sqlite_recovery.rs`.
 * `known` means the page still belongs to the table's B-tree. `inferred` means the record is on a
 * free page and its structure matches exactly one table. `ambiguous` means multiple tables match
 * and the result gives the best guess. `unattributed` means no table can be assigned.
 */
export type SqliteTableLink = 'known' | 'inferred' | 'ambiguous' | 'unattributed';

/** Source of a deleted record, mirroring `RecordOrigin`. */
export type SqliteRecordOrigin =
  | 'freelist_page'
  | 'in_page'
  | 'freeblock'
  | 'prior_version'
  | 'dropped_table'
  | 'wal_frame'
  | 'wal_commit'
  | 'journal_deleted'
  | 'journal_prior';

export interface SqliteRecoveredRecord {
  /** Owning or best-matching table. Null if the record could not be attributed. */
  table: string | null;
  link: SqliteTableLink;
  origin: SqliteRecordOrigin;
  /**
   * Page containing the record, numbered from 1. For rollback journal records, this is the page
   * reconstructed from the journal.
   */
  page: number | null;
  /** Byte offset within the page. */
  offset: number | null;
  /** Null when freeblock reconstruction overwrites the rowid. */
  rowid: number | null;
  /** Heuristic confidence for a carved record, in the interval (0, 1]. */
  confidence: number | null;
  /** Zero-based WAL frame number containing the record. */
  wal_frame: number | null;
  /** Overflow pages used to reconstruct the record. */
  overflow_pages: number[];
  values: SqliteCell[];
  /** For a before-image from the rollback journal, the current values of that row. */
  current_values: SqliteCell[] | null;
}

/** Deleted or replaced `sqlite_master` rows recovered from free space. */
export interface SqliteRecoveredSchema {
  object_type: string;
  name: string;
  table_name: string;
  root_page: number | null;
  sql: string;
}

/** Deleted record recovery result for one database, mirroring `SqliteRecovery`. */
export interface SqliteRecovery {
  page_size: number;
  page_count: number;
  freelist_pages: number;
  /**
   * SQLCipher settings used for per-page decryption, such as “SQLCipher 4 · page size 4096.”
   */
  cipher: string | null;
  /** Name of a sidecar used in recovery (`-wal` or `-journal`). */
  sidecars: string[];
  /** Notes to display alongside the results. */
  notes: string[];
  records: SqliteRecoveredRecord[];
  /** Number of records omitted beyond the 20,000-record cap. */
  omitted: number;
  schemas: SqliteRecoveredSchema[];
}

/**
 * Recover deleted rows from SQLite free pages, free space within pages, overflow chains,
 * uncheckpointed WAL, and the rollback journal. Live rows are excluded. For encrypted databases,
 * pass the same `key` used to open the preview. The backend decrypts each page again. A missing or
 * incorrect key rejects with a message starting with `SQLITE_LOCKED`.
 */
export function fsSqliteDeletedRecords(args: {
  imageId: ImageId;
  nodeId: NodeId;
  parentId?: NodeId | null;
  key?: SqliteKey;
}): Promise<SqliteRecovery> {
  return invokeCmd<SqliteRecovery>('fs_sqlite_deleted_records', args);
}

/**
 * Page of rows for one table. The backend reuses the preview VFS session populated by
 * `fsSqlitePreview`.
 */
export interface SqliteRows {
  columns: SqliteColumn[];
  rows: SqliteCell[][];
  /** Full-table `COUNT(*)` used by the frontend paginator. */
  total: number;
  /** The applied offset returned after clamping. */
  offset: number;
  returned: number;
}

/**
 * Fetch one page of rows from a table. `orderBy` must be a column in that table or the backend
 * ignores it. The backend caps `limit` at 1,000. Pass the same `key` for encrypted databases.
 * Paging and sorting reuse the `fsSqlitePreview` VFS session cache without rereading the whole
 * database.
 */
export function fsSqliteTableRows(args: {
  imageId: ImageId;
  nodeId: NodeId;
  parentId?: NodeId | null;
  table: string;
  offset: number;
  limit: number;
  orderBy?: string | null;
  descending: boolean;
  key?: SqliteKey;
}): Promise<SqliteRows> {
  return invokeCmd<SqliteRows>('fs_sqlite_table_rows', args);
}

export type SqliteQueryParameter = string | number | boolean | null;
export type SqliteQueryCell = Exclude<SqliteCell, { kind: 'integer' }> | { kind: 'integer'; value: string };

export interface SqliteQueryPage {
  columns: string[];
  rows: SqliteQueryCell[][];
  offset: number;
  nextOffset: number | null;
  shortenedCells: boolean;
  sidecars: string[];
}

export function fsSqliteQuery(args: {
  imageId: ImageId;
  nodeId: NodeId;
  parentId?: NodeId | null;
  sql: string;
  parameters?: SqliteQueryParameter[];
  offset: number;
  limit: number;
  key?: SqliteKey;
}): Promise<SqliteQueryPage> {
  return invokeCmd<SqliteQueryPage>('fs_sqlite_query', args);
}
