// 注册表配置单元原类型视图 IPC。类型镜像 src-tauri/src/core/preview/registry.rs 的
// Serialize 输出（snake_case）。`parentId` 是配置单元所在目录，用来找同目录的 .LOG1 / .LOG2。
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/** 一个键：树中的键按根下路径（根为 ""）；从空闲单元恢复的已删除键按单元偏移；
 *  `deletedValues` 是不再属于任何键的已删除值。 */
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
  /** 已删除键原来所在键的路径。 */
  location: string | null;
}

export interface RegistryValueRow {
  index: number;
  /** 默认值为空串。 */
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
  /** 被更新的搜索打断。 */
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

/** 键名、值名与值数据中含 `query` 的项（不区分大小写）。同一配置单元的新搜索会打断旧的。 */
export function fsRegistrySearch(args: HiveArgs & { query: string }): Promise<RegistrySearchResult> {
  return invokeCmd<RegistrySearchResult>('fs_registry_search', { ...args });
}
