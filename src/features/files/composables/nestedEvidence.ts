// Open an image file inside evidence, such as E01, VMDK, or VHD, as evidence without exporting it.
// The backend supplies a `nested://` path and the main window opens it in a new tab and registers
// it with the case. The file list uses that one registered action.
import { tr } from '../../../composables/useLocale';
import { notifyError } from '../../../composables/useToast';
import type { ImageId } from '../../../lib/ipc/ids';
import { imageNestedPath } from '../../../lib/ipc/image';
import type { DiskFsNode } from '../model/model';

let openEvidencePath: ((path: string) => Promise<boolean>) | null = null;

export function registerNestedEvidenceOpener(opener: (path: string) => Promise<boolean>) {
  openEvidencePath = opener;
  return () => { if (openEvidencePath === opener) openEvidencePath = null; };
}

/** Open the image file `node` of the evidence `imageId` as evidence of its own,
 *  read in place. Resolves to whether its tab opened. */
export async function openNestedEvidence(imageId: ImageId, node: DiskFsNode): Promise<boolean> {
  const open = openEvidencePath;
  if (!open || node.kind !== 'file') return false;
  let path: string;
  try {
    path = await imageNestedPath({ imageId, nodeId: node.id, directoryId: node.parent_id, name: node.name });
  } catch (error) {
    notifyError(tr('作为检材打开失败'), `${node.name}：${String(error)}`);
    return false;
  }
  return open(path);
}
