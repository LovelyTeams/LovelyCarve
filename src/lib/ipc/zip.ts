// IPC for previewing the internal structure (central directory) and individual member contents of
// .zip files in an image. Types mirror the snake_case serialized output of
// `src-tauri/src/core/zip_preview.rs`. The Rust backend parses the structure and decompresses
// members. The frontend builds and renders the tree.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/** A member of the archive: file, directory, symbolic link, or unreadable entry. */
export interface ZipPreviewEntry {
  /**
   * Normalized path within the archive, separated by `/` with no leading or trailing slash.
   */
  path: string;
  /** Final path component, used as the display name. */
  name: string;
  /**
   * `"file"`, `"dir"`, `"symlink"`, or `"other"`. The last category includes encrypted members and
   * unsupported compression methods.
   */
  kind: 'file' | 'dir' | 'symlink' | 'other';
  /** Uncompressed logical size. Zero for directories. */
  size: number;
  /** Compressed stored size. Zero for directories. */
  compressed_size: number;
  /** Compression method label, such as `"Stored"`, `"Deflate"`, or `"Bzip2"`. */
  method: string;
  /** Whether the member is encrypted and cannot be decompressed for preview. */
  encrypted: boolean;
  /** Content CRC-32 as eight lowercase hexadecimal digits. Null for directories. */
  crc32: string | null;
  /**
   * Modification time in ISO 8601 UTC. Null if missing or outside the MS-DOS timestamp range.
   */
  modified: string | null;
  /** Target path for a symbolic link. Null for other member types. */
  link_target: string | null;
}

/** Whole-archive preview with member entries and summary statistics. */
export interface ZipPreview {
  entries: ZipPreviewEntry[];
  /**
   * Actual number of members scanned. It can exceed `entries.length`. See `entries_truncated`.
   */
  entry_count: number;
  /** Number of readable regular file members. */
  file_count: number;
  /**
   * Number of explicit directory members. The tree synthesizes any missing parent directories.
   */
  dir_count: number;
  /** Sum of the uncompressed sizes of all non-directory members. */
  total_uncompressed: number;
  /** Sum of the compressed sizes of all non-directory members. */
  total_compressed: number;
  /** Number of members marked as encrypted. */
  encrypted_count: number;
  /** Archive comment, decoded lossily. Null if empty. */
  comment: string | null;
  /** Whether the member list hit its cap. Summary statistics still cover every member. */
  entries_truncated: boolean;
  /**
   * Only the file prefix was read because it exceeded the read limit. Successful parsing means the
   * central directory near the end fell within the bytes read.
   */
  truncated_bytes: boolean;
  warnings: string[];
}

/**
 * Parse the structure of a ZIP file within the image. Non-ZIP input, corrupt archives, and files
 * whose central directory is beyond the read limit reject with an error message suitable for
 * display.
 */
export function fsZipPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<ZipPreview> {
  return invokeCmd<ZipPreview>('fs_zip_preview', args);
}

/**
 * Decompress and read a single archive member, up to the backend's 1 MiB cap. Returns a raw Tauri
 * IPC response as an `ArrayBuffer`. Wrap it with `new Uint8Array(buf)`. Directories, symbolic
 * links, encrypted members, and unsupported compression methods reject.
 */
export function fsZipMemberRead(args: {
  imageId: ImageId;
  nodeId: NodeId;
  memberPath: string;
  maxBytes: number;
}): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('fs_zip_member_read', args);
}
