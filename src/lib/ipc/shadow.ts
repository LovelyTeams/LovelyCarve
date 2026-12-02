import { invokeCmd } from './client';
import type { ImageInfo } from './image';
import type { ImageId } from './ids';

export type { ShadowCopyOrigin } from './image';

/** One Volume Shadow Copy of an NTFS volume (creation order, oldest first). */
export interface ShadowCopyInfo {
  index: number;
  store_id: string;
  shadow_copy_id: string | null;
  shadow_copy_set_id: string | null;
  creation_filetime: number;
  created_unix_ms: number | null;
  volume_size: number;
  snapshot_context: number | null;
  attributes: number | null;
  persistent: boolean;
  client_accessible: boolean;
  operating_machine: string | null;
  service_machine: string | null;
  /** Why the store could not be opened when it lacks a copy-on-write data pointer. */
  unavailable_reason: string | null;
  /** ID of the session image already open for this shadow copy. */
  open_image_id: string | null;
}

/**
 * Shadow copies on one NTFS volume. An empty `shadow_copies` list means the volume has a VSS area
 * but contains no copies.
 */
export interface ShadowVolumeInfo {
  partition_id: number;
  volume_size: number;
  shadow_copies: ShadowCopyInfo[];
  /** Reason reading VSS metadata failed. */
  error: string | null;
}

export function shadowCopyList(args: { imageId: ImageId }): Promise<ShadowVolumeInfo[]> {
  return invokeCmd<ShadowVolumeInfo[]>('shadow_copy_list', args);
}

export function shadowCopyOpen(args: {
  imageId: ImageId;
  partitionId: number;
  index: number;
  taskId?: string;
}): Promise<ImageInfo> {
  return invokeCmd<ImageInfo>('shadow_copy_open', args);
}
