
import { tr } from '../../composables/useLocale';
import { ref } from 'vue';
import type { AddImageKind } from '../../features/evidence/model/types';
import type { LoadFileOptions, OpenTabResult } from '../workspace/useTabManager';
import { notifyError } from '../../composables/useToast';

/** Source selection and native pickers share the workspace's existing tab load path. */
export function useEvidenceOpen(options: {
  pickFiles: (title: string) => Promise<string[]>;
  pickFolder: () => Promise<string | null>;
  pickBcpFiles: () => Promise<string[]>;
  openImagePath: (path: string, options?: LoadFileOptions) => Promise<OpenTabResult>;
  openSelectedEvidence: (path: string) => Promise<OpenTabResult>;
  openRaidMemberDialog: () => Promise<void>;
  importBcp: (path: string) => void;
}) {
  const { pickFiles, pickFolder, pickBcpFiles, openImagePath, openRaidMemberDialog, importBcp } = options;
  const showAddImageDialog = ref(false);
  const showPhysicalDiskPicker = ref(false);
  /** Resolver for the in-flight `pickPhysicalDisk()` promise — settled by the
   *  picker's `select` (device path) / `close` (null) callbacks. */
  let physicalDiskResolve: ((path: string | null) => void) | null = null;

  /**
   * Open the physical disk picker and return the selected device path, or null on cancellation.
   * Match the useFileSession pickFile contract so `onAddImageSelect` handles this choice
   * consistently with image files and folders.
   */
  function pickPhysicalDisk(): Promise<string | null> {
    showPhysicalDiskPicker.value = true;
    return new Promise(resolve => {
      physicalDiskResolve = resolve;
    });
  }

  function onPhysicalDiskSelect(path: string) {
    showPhysicalDiskPicker.value = false;
    physicalDiskResolve?.(path);
    physicalDiskResolve = null;
  }

  function onPhysicalDiskPickerClose() {
    showPhysicalDiskPicker.value = false;
    physicalDiskResolve?.(null);
    physicalDiskResolve = null;
  }

  /**
   * Route the selected Add Evidence option to its loading flow. Close the chooser before opening
   * the native picker. `handleOpenFile` already checked for an active case before opening the
   * chooser.
   */
  async function onAddImageSelect(kind: AddImageKind) {
    showAddImageDialog.value = false;
    if (kind === 'image') {
      // Open one or more disk images, each as its own tab (last one active).
      const paths = await pickFiles(tr("选择磁盘镜像（可多选）"));
      for (const path of paths) {
        if (/\.bcp$/i.test(path)) await openBcpFilePaths([path]);
        else await options.openSelectedEvidence(path);
      }
    } else if (kind === 'folder') {
      const path = await pickFolder();
      if (path) await openImagePath(path, { forceImage: true });
    } else if (kind === 'bcp') {
      await openBcpFilePaths(await pickBcpFiles());
    } else if (kind === 'physical_disk') {
      // Physical paths such as \\.\PhysicalDriveN have no recognizable extension. Set forceImage so
      // loadFile calls image_load directly. Failures frequently come from lack of elevation. Load
      // silently, then add the elevation hint to the backend error if needed.
      const path = await pickPhysicalDisk();
      if (path) {
        const result = await openImagePath(path, { forceImage: true, quiet: true });
        if (!result.ok) {
          notifyError(tr("打开物理磁盘失败"), tr("{0}：{1}（读取物理磁盘需要以管理员身份运行本程序）", { 0: path, 1: result.error }));
        }
      }
    } else {
      await openRaidMemberDialog();
    }
  }

  async function openBcpFilePaths(files: string[]) {
    const evidencePaths = new Set(files.map(path => /\.zip$/i.test(path) ? path : path.replace(/[\\/][^\\/]+$/, '')));
    for (const path of evidencePaths) {
      const result = await openImagePath(path, { forceImage: true, waitUntilReady: true });
      if (result.ok) importBcp(path);
    }
  }

  /**
   * Open an image requested by the image information panel, such as a reconstructed RAID image or
   * a decrypted volume. Synthetic images live for the session, so include a recovery action
   * alongside the backend error.
   */
  async function onOpenImageFromInfo(path: string) {
    const result = await openImagePath(path, { quiet: true });
    if (result.ok) return true;
    const hint = path.startsWith('decrypted://')
      ? tr("解密会话已关闭，请重新解锁源镜像")
      : path.startsWith('vss://') ? tr("卷影副本会话已关闭，请在源镜像的「卷影副本」中重新打开")
      : path.startsWith('assembled://') ? tr("请重新运行 RAID 检测后重试") : '';
    notifyError(tr("打开镜像失败"), hint ? `${result.error}；${hint}` : result.error);
    return false;
  }

  return {
    showAddImageDialog, showPhysicalDiskPicker, onPhysicalDiskSelect,
    onPhysicalDiskPickerClose, onAddImageSelect, onOpenImageFromInfo, openBcpFilePaths,
  };
}
