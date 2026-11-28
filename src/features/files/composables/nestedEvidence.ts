// 检材内的镜像文件（E01、VMDK、VHD 等）不导出直接作为检材打开：后端给出
// `nested://` 路径，像其他检材一样在新标签页加载并登记进案件。打开标签页的
// 入口由主窗口登记，文件列表只认这一个函数。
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
