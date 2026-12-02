import { invokeCmd } from '../client';
import type { ReadFaultReport } from './export';
import type { ImageId, NodeId } from '../ids';



/** Algorithm literals kept in sync with the backend's `core::hash::HashAlgo`. */
export type HashAlgo = 'md5' | 'sha1' | 'sha256' | 'sm3';

/** Hash result for one file. Only requested algorithms have non-null values. */
export interface FsDigest extends ReadFaultReport {
  md5: string | null;
  sha1: string | null;
  sha256: string | null;
  sm3: string | null;
  bytes_hashed: number;
  truncated: boolean;
}

/**
 * Hash the contents of one file on demand. `algos` selects the algorithms, and only their fields
 * are populated. Runs as task `taskId` and can be cancelled with `task_cancel`.
 */
export function fsDigest(args: { imageId: ImageId; nodeId: NodeId; algos: HashAlgo[]; taskId: string }): Promise<FsDigest> {
  return invokeCmd<FsDigest>('fs_digest', args);
}

/**
 * AI file type identification result, corresponding to the backend's
 * `core::magika_ident::TypeIdentReport`.
 */
export interface FsTypeIdent {
  /** Magika type label, such as `pdf`, `elf`, or `python`. */
  label: string;
  mime_type: string;
  /** Broad group such as document, executable, code, or archive. */
  group: string;
  description: string;
  extensions: string[];
  is_text: boolean;
  /**
   * Confidence from 0 to 1. Direct rule matches, such as empty files, always have confidence 1.
   */
  score: number;
  /** True for model inference and false for direct rule matching. */
  inferred: boolean;
  file_len: number;
}

/**
 * Use local Google Magika inference to identify the file type from its contents regardless of the
 * extension, including files disguised by renaming. Sampling only the first and last 4 KiB keeps
 * identification fast for large files. Runs as task `taskId` and can be cancelled with
 * `task_cancel`.
 */
export function fsIdentifyType(args: { imageId: ImageId; nodeId: NodeId; taskId: string }): Promise<FsTypeIdent> {
  return invokeCmd<FsTypeIdent>('fs_identify_type', args);
}

/**
 * Read the persisted type identifications for this image from the case directory, keyed by node
 * ID. An absent case, missing results, or a corrupt store returns an empty map so browsing can
 * continue.
 */
export function fsFtypeLoad(args: { imageId: ImageId }): Promise<Record<string, FsTypeIdent>> {
  return invokeCmd<Record<string, FsTypeIdent>>('fs_ftype_load', args);
}

/**
 * Read type identifications for specific nodes. This hydrates directory pages and streamed batches
 * without sending the full image's type map over IPC at once. The backend caps the nodes per
 * request.
 */
export function fsFtypeLoadNodes(args: {
  imageId: ImageId;
  nodeIds: NodeId[];
}): Promise<Record<string, FsTypeIdent>> {
  return invokeCmd<Record<string, FsTypeIdent>>('fs_ftype_load_nodes', args);
}

/**
 * Merge newly identified types into the case directory's store. Replace the entire entry for each
 * re-identified node and retain other nodes, so entries accumulate across batches and sessions.
 * Without a case, return false and keep the results in the session only. Only a write failure
 * rejects.
 */
export function fsFtypePersist(args: {
  imageId: ImageId;
  entries: Record<string, FsTypeIdent>;
}): Promise<boolean> {
  return invokeCmd<boolean>('fs_ftype_persist', args);
}

/**
 * Persisted hashes keyed by node ID. An omitted algorithm field means that algorithm has not been
 * computed. The backend merges fields so a later hash preserves earlier algorithms.
 */
export interface StoredDigest {
  md5?: string | null;
  sha1?: string | null;
  sha256?: string | null;
  sm3?: string | null;
}

/**
 * Read this image's persisted hashes from the case directory, keyed by node ID. An absent case,
 * missing persisted results, or a corrupt store returns an empty map so browsing can continue.
 */
export function fsDigestLoad(args: { imageId: ImageId }): Promise<Record<string, StoredDigest>> {
  return invokeCmd<Record<string, StoredDigest>>('fs_digest_load', args);
}

/**
 * Read hashes for specific nodes. This hydrates directory pages and streamed batches without
 * sending the full image's digest map over IPC at once. The backend caps the nodes per request.
 */
export function fsDigestLoadNodes(args: {
  imageId: ImageId;
  nodeIds: NodeId[];
}): Promise<Record<string, StoredDigest>> {
  return invokeCmd<Record<string, StoredDigest>>('fs_digest_load_nodes', args);
}

/**
 * Merge newly computed hashes into the case directory's store. Without a case, return false and
 * keep the results in the session only. Only a write failure rejects.
 */
export function fsDigestPersist(args: {
  imageId: ImageId;
  entries: Record<string, StoredDigest>;
}): Promise<boolean> {
  return invokeCmd<boolean>('fs_digest_persist', args);
}
