// IPC for parsing Vim swap files (.swp, .swo, and so on). The native-format view shows unsaved
// buffer text and block 0 metadata. Types mirror the snake_case serialized output of
// `src-tauri/src/core/preview/vim_swap.rs`.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/** Editing session recorded in block 0. */
export interface VimSwapMeta {
  /** Version of Vim that wrote the swap file, such as `VIM 9.0`. */
  version: string;
  page_size: number;
  /** Original file's modification time in Unix seconds. Zero if unrecorded. */
  mtime: number;
  /** `mtime` in RFC 3339 UTC, or null if unrecorded. */
  mtime_iso: string | null;
  inode: number;
  pid: number;
  user: string;
  host: string;
  /** Path to the original file being edited. */
  fname: string;
}

export interface VimSwapDigest {
  meta: VimSwapMeta;
  /** Lines extracted from the data blocks in the order stored within each block. */
  lines: string[];
  bytes_read: number;
  /** The file exceeded the read limit. Only its initial bytes were parsed. */
  truncated: boolean;
  data_block_count: number;
  pointer_block_count: number;
  unknown_block_count: number;
  /** Block 0 is readable, but no data blocks were found. The swap file may be encrypted. */
  encrypted: boolean;
  notes: string[];
}

export function fsVimSwapPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<VimSwapDigest> {
  return invokeCmd<VimSwapDigest>('fs_vim_swap_preview', args);
}
