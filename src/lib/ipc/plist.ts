// 属性列表（plist）原类型视图 IPC。类型镜像 src-tauri/src/core/preview/plist_preview.rs
// 的 Serialize 输出（snake_case）。
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

export type PlistKind =
  | 'dictionary'
  | 'array'
  | 'string'
  | 'integer'
  | 'real'
  | 'boolean'
  | 'date'
  | 'data'
  | 'uid'
  | 'object'
  | 'null';

export interface PlistNode {
  /** 字典键或数组下标；根为空串。 */
  key: string;
  kind: PlistKind;
  /** 叶子的值；归档对象为其类名。 */
  value: string;
  /** 数据的字节数，或容器的项数。 */
  size: number;
  children: PlistNode[];
}

export interface PlistReport {
  /** 写法；`ascii` 是 OpenStep 文本格式。 */
  encoding: 'binary' | 'xml' | 'ascii';
  file_size: number;
  root: PlistNode;
  /** NSKeyedArchiver 归档解档后的对象图。 */
  archive: PlistNode | null;
  nodes: number;
  truncated: boolean;
}

export function fsPlistPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<PlistReport> {
  return invokeCmd<PlistReport>('fs_plist_preview', args);
}
