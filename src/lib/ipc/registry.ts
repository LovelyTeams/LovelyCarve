// IPC for the registry hive's native-format view. Types mirror the snake_case serialized output of
// `src-tauri/src/core/preview/registry.rs`. `parentId` identifies the hive's directory for locating
// adjacent .LOG1 and .LOG2 files.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/**
 * A registry key. Live keys are identified by a path below the root (the root is `""`). Deleted
 * keys recovered from free cells are identified by cell offset. `deletedValues` holds deleted
 * values that no longer belong to a key.
 */
export type RegistryKeyAddress =
  | { kind: 'key'; path: string }
  | { kind: 'deleted'; parent: string; offset: number }
  | { kind: 'deletedValues' };

export interface RegistrySubkey {
  name: string;
  address: RegistryKeyAddress;
  last_written: string | null;
  subkeys: number;
  values: number;
  deleted: boolean;
  /** Path of the deleted key's original parent. */
  location: string | null;
}

export interface RegistryValueRow {
  index: number;
  /** The default value has an empty name. */
  name: string;
  type_name: string;
  size: number;
  data: string;
  deleted: boolean;
}

export interface RegistryKeyView {
  address: RegistryKeyAddress;
  name: string;
  path: string;
  last_written: string | null;
  deleted: boolean;
  location: string | null;
  subkeys: RegistrySubkey[];
  subkeys_truncated: boolean;
  values: RegistryValueRow[];
}

export interface RegistryValueDetail {
  name: string;
  type_name: string;
  type_code: number;
  size: number;
  deleted: boolean;
  text: string | null;
  strings: string[] | null;
  hex: string;
  truncated: boolean;
}

export interface RegistryDigest {
  file_size: number;
  version: string;
  file_name: string;
  root_name: string;
  last_written: string | null;
  primary_sequence: number;
  secondary_sequence: number;
  dirty: boolean;
  checksum_ok: boolean;
  transaction_logs: string[];
  deleted_keys: RegistrySubkey[];
  deleted_keys_truncated: boolean;
  deleted_values: number;
  warnings: string[];
  root: RegistryKeyView;
}

export type RegistryMatch = 'key' | 'valueName' | 'valueData';

export interface RegistrySearchHit {
  address: RegistryKeyAddress;
  path: string;
  value_name: string | null;
  value_index: number | null;
  matched: RegistryMatch;
  text: string;
  deleted: boolean;
}

export interface RegistrySearchResult {
  hits: RegistrySearchHit[];
  truncated: boolean;
  /** Interrupted by a newer search. */
  incomplete: boolean;
  keys: number;
}

interface HiveArgs {
  imageId: ImageId;
  nodeId: NodeId;
  parentId: NodeId | null;
}

export function fsRegistryPreview(args: HiveArgs): Promise<RegistryDigest> {
  return invokeCmd<RegistryDigest>('fs_registry_preview', { ...args });
}

export function fsRegistryKey(args: HiveArgs & { address: RegistryKeyAddress }): Promise<RegistryKeyView> {
  return invokeCmd<RegistryKeyView>('fs_registry_key', { ...args });
}

export function fsRegistryValue(args: HiveArgs & { address: RegistryKeyAddress; index: number }): Promise<RegistryValueDetail> {
  return invokeCmd<RegistryValueDetail>('fs_registry_value', { ...args });
}

/**
 * Items whose key name, value name, or value data contains `query`, ignoring case. A new search on
 * the same hive interrupts the previous one.
 */
export function fsRegistrySearch(args: HiveArgs & { query: string }): Promise<RegistrySearchResult> {
  return invokeCmd<RegistrySearchResult>('fs_registry_search', { ...args });
}
