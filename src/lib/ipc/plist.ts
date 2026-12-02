// IPC for the property list (plist) native-format view. Types mirror the snake_case serialized
// output of `src-tauri/src/core/preview/plist_preview.rs`.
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
  /** Dictionary key or array index. The root has an empty string. */
  key: string;
  kind: PlistKind;
  /** Leaf value, or the class name for an archived object. */
  value: string;
  /** Byte count for data, or item count for a container. */
  size: number;
  children: PlistNode[];
}

export interface PlistReport {
  /** Encoding format. `ascii` is the OpenStep text format. */
  encoding: 'binary' | 'xml' | 'ascii';
  file_size: number;
  root: PlistNode;
  /** Object graph decoded from an NSKeyedArchiver archive. */
  archive: PlistNode | null;
  nodes: number;
  truncated: boolean;
}

export function fsPlistPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<PlistReport> {
  return invokeCmd<PlistReport>('fs_plist_preview', args);
}
