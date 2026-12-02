import { invokeCmd } from '../client';
import type { ImageId, NodeId } from '../ids';



/**
 * Read this image's persisted file tags from the case directory, mapping node IDs to tag text. An
 * absent case, missing tags, or a corrupt store returns an empty map.
 */
export function fsTagsLoad(args: { imageId: ImageId }): Promise<Record<string, string>> {
  return invokeCmd<Record<string, string>>('fs_tags_load', args);
}

/**
 * Read tags for specific nodes. This hydrates directory pages and batches without sending the
 * whole image's tag map over IPC at once. The backend caps the nodes per request.
 */
export function fsTagsLoadNodes(args: {
  imageId: ImageId;
  nodeIds: NodeId[];
}): Promise<Record<string, string>> {
  return invokeCmd<Record<string, string>>('fs_tags_load_nodes', args);
}

/**
 * Apply incremental tag changes. `upserts` sets or replaces node tags and `deleteNodeIds` clears
 * them. Returns false without a case. Only a write failure rejects.
 */
export function fsTagsApplyChanges(args: {
  imageId: ImageId;
  upserts: Record<string, string>;
  deleteNodeIds: string[];
}): Promise<boolean> {
  return invokeCmd<boolean>('fs_tags_apply_changes', args);
}

/**
 * Replace this image's full tag map in the case directory. Omitted tags are cleared and an empty
 * map deletes the saved file. This is for full migrations and compatibility. Normal UI edits
 * should use `fsTagsApplyChanges` so a partial local map cannot overwrite the case's tags.
 */
export function fsTagsSave(args: {
  imageId: ImageId;
  entries: Record<string, string>;
}): Promise<boolean> {
  return invokeCmd<boolean>('fs_tags_save', args);
}
