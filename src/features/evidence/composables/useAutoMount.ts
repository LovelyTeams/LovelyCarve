
import { tr } from '../../../composables/useLocale';
// Coordinate automatic mounting of every partition in a case.
//
// When opening a case with automatic mounts enabled in folder mode, load each evidence disk into
// the backend and mount its available partitions read-only under `<root>/<image ID>/<partition>`.
// Use `fs_create_mount_dir` for the directory layout so the examiner can open a case without
// mounting each partition separately.
//
// Limit this to folder mode because available H–Y drive letters run out with several disks. Skip
// encrypted partitions that need a key. Deduplicate existing mounts by image ID and partition node
// so reopening a case avoids duplicate mounts or suffixed folders.
import { ref } from 'vue';

import type { CaseInfo } from '../../../lib/ipc/cases';
import { fsCreateMountDir, fsMountReadonly, fsMounts } from '../../../lib/ipc/mount';
import { imageLoadDetail } from '../../../lib/ipc/image';
import { useUiPreferences } from '../../../composables/useUiPreferences';
import { notifyError, notifyInfo, notifySuccess } from '../../../composables/useToast';

// Automatically mount filesystems that need no unlock, using the same MOUNTABLE_KINDS as
// useEvidenceMounts. Locked encrypted partitions are excluded.
const AUTO_MOUNTABLE_KINDS = new Set([
  'ext4', 'btrfs', 'fat32', 'fat12', 'fat16', 'exfat', 'cdfs', 'squashfs', 'cramfs', 'romfs', 'minifs', 'erofs', 'f2fs', 'qnx4', 'qnx6', 'qnxetfs', 'qnxefs', 'udf', 'minix', 'jfs', 'reiserfs', 'reiser4', 'amiga', 'befs', 'gfs1', 'gfs2', 'ocfs1', 'ocfs2', 'nilfs2', 'bcachefs', 'vmfs', 'hpfs', 'vxfs', 'aixjfs', 'unixwarebfs', 'xdvdfs', 'fatx', 'hfs', 'mfs', 'littlefs', 'spiffs', 'hammer', 'hammer2', 'ubifs', 'jffs2', 'yaffs1', 'yaffs2', 'ubi',
  'apfscontainer', 'hfsplus', 'hfsx', 'lvm', 'ntfs', 'refs',
  'ufs', 'xfs', 'zfs',
]);

const autoMounting = ref(false);

export function useAutoMount(supported: boolean) {
  const { mountTarget, mountFolderRoot, autoMountCaseEvidence } = useUiPreferences();

  // After a case opens, mount all eligible partitions if enabled. Dispatch in the background with
  // start and finish feedback, and prevent reentry with autoMounting.
  async function maybeAutoMountCase(caseInfo: CaseInfo | null): Promise<void> {
    if (!supported) return;
    if (!autoMountCaseEvidence.value) return; // Automatic mounting is disabled.
    if (mountTarget.value !== 'folder') return; // Automatic mounting requires folder mode.
    if (autoMounting.value) return; // A previous automatic mount is still running.
    if (!caseInfo || caseInfo.evidence.length === 0) return;
    const root = mountFolderRoot.value.trim() || caseInfo.dir?.trim() || '';
    if (!root) return; // Creating mount directories automatically requires a root directory.

    autoMounting.value = true;
    let mounted = 0;
    let failed = 0;
    let skipped = 0;
    try {
      // Skip image and partition pairs already mounted so repeated runs avoid duplicate mounts and
      // directories.
      let alreadyMounted = new Set<string>();
      try {
        const views = await fsMounts();
        alreadyMounted = new Set(views.map(v => `${v.image_id}::${v.root_node_id}`));
      } catch {
        // If listing current mounts fails, continue. A duplicate attempt will be counted as a mount
        // failure.
      }

      notifyInfo(tr("自动挂载案件分区"), tr("正在加载 {0} 个检材并挂载其分区…", { 0: caseInfo.evidence.length }));

      for (const ev of caseInfo.evidence) {
        let detail;
        try {
          detail = await imageLoadDetail({ path: ev.path });
        } catch {
          failed += 1; // The disk failed to load, for example because the source is missing or unsupported.
          continue;
        }
        for (const p of detail.partitions) {
          // Mount a multi-device filesystem once, through the first member partition.
          if (p.member_of !== undefined || !AUTO_MOUNTABLE_KINDS.has(p.kind)) continue;
          const nodeId = `part:${p.id}`;
          if (alreadyMounted.has(`${detail.id}::${nodeId}`)) {
            skipped += 1;
            continue;
          }
          try {
            const name = p.label ?? tr("分区 {0}", { 0: p.id });
            const dir = await fsCreateMountDir({ root, imageId: detail.id, name });
            await fsMountReadonly({ imageId: detail.id, nodeId, mountPoint: dir });
            mounted += 1;
          } catch {
            failed += 1;
          }
        }
      }
    } finally {
      autoMounting.value = false;
    }

    if (mounted === 0 && failed === 0) return; // Finish quietly if there is nothing to mount.
    const parts = [tr("已挂载 {0} 个分区", { 0: mounted })];
    if (skipped > 0) parts.push(tr("跳过 {0} 个已挂载", { 0: skipped }));
    if (failed > 0) parts.push(tr("失败 {0}", { 0: failed }));
    const detail = parts.join(' · ');
    if (failed === 0) notifySuccess(tr("自动挂载完成"), detail);
    else notifyError(tr("自动挂载部分失败"), detail);
  }

  return { maybeAutoMountCase, autoMounting };
}
