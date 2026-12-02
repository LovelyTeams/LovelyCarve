
import { tr } from '../../../composables/useLocale';
import { computed, onActivated, onDeactivated, onMounted, onScopeDispose, ref, watch } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import { fsAvailableMountPoints, fsCreateMountDir, fsMountReadonly, fsMounts, fsShareMount, fsUnmountReadonly, fsUnshareMount, type DokanMountView } from '../../../lib/ipc/mount';
import type { ImageInfo, DiskPartition } from '../../../lib/ipc/image';
import type { MountTarget } from '../../../composables/useUiPreferences';
import { notifySuccess, notifyError } from '../../../composables/useToast';
import { partitionTitle } from '../model/evidenceOverview';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

interface EvidenceMountOptions {
  supported: boolean;
  info: () => ImageInfo | null;
  mountTarget: () => MountTarget;
  mountFolderRoot: () => string;
  caseDirectory: () => string | null | undefined;
}

/** Owns overview mount UI; native mounts outlive this view and remain backend-owned. */
export function useEvidenceMounts(options: EvidenceMountOptions) {
  let generation = 0;
  let disposed = false;
  function current(captured: number) { return !disposed && captured === generation; }
  // ── Dokan read-only mount ─────────────────────────────────────────────────
  // Mirror the supported partition set in fs_tree.rs::partition_node; only
  // these surface a `part:{id}` directory node that dokan_mount can project.
  // A locked encrypted partition is not one; unlocked, it carries its
  // plaintext filesystem's kind. Neither is a member device of a multi-device
  // filesystem: its first member partition mounts the whole filesystem.
  const MOUNTABLE_KINDS = new Set([
    'ext4', 'btrfs', 'fat32', 'fat12', 'fat16', 'exfat', 'cdfs', 'squashfs', 'cramfs', 'romfs', 'minifs', 'erofs', 'f2fs', 'qnx4', 'qnx6', 'qnxetfs', 'qnxefs', 'udf', 'minix', 'jfs', 'reiserfs', 'reiser4', 'amiga', 'befs', 'gfs1', 'gfs2', 'ocfs1', 'ocfs2', 'nilfs2', 'bcachefs', 'vmfs', 'hpfs', 'vxfs', 'aixjfs', 'unixwarebfs', 'xdvdfs', 'fatx', 'hfs', 'mfs', 'littlefs', 'spiffs', 'hammer', 'hammer2', 'ubifs', 'jffs2', 'yaffs1', 'yaffs2', 'ubi',
    'apfscontainer', 'hfsplus', 'hfsx', 'lvm', 'ntfs', 'refs',
    'ufs', 'xfs', 'zfs',
  ]);

  const mounts = ref<DokanMountView[]>([]);
  const busyPartitions = ref<Set<number>>(new Set());
  const busyShares = ref<Set<string>>(new Set());
  const pickerOpenFor = ref<number | null>(null);
  const availableDrives = ref<string[]>([]);
  const pickerLoading = ref(false);

  // Synthetic-root evidence (docker / tar / zip / 7z / AD1) has no partition table —
  // `partitions` is empty and the file tree descends from a single merged root.
  // Surface a mount affordance for that root using its node id
  // ('docker:' / 'tar:' / 'zip:' / 'sevenz:' / 'ad1:'), reusing the per-partition mount machinery via
  // a sentinel busy/picker key. (Folder evidence is already an on-disk directory,
  // so mounting it adds nothing and is intentionally excluded.)
  const SYNTHETIC_MOUNT_KEY = -1;
  const syntheticRoot = computed<{ id: string; label: string } | null>(() => {
    if (!options.supported) return null;
    switch (options.info()?.source_format) {
      case 'tar':
      case 'android_backup':
        return { id: 'tar:', get label() { return tr("归档根"); } };
      case 'zip':
        return { id: 'zip:', get label() { return tr("归档根"); } };
      case 'sevenz':
        return { id: 'sevenz:', get label() { return tr("归档根"); } };
      case 'ad1':
        return { id: 'ad1:', get label() { return tr("逻辑镜像根"); } };
      case 'docker':
        return { id: 'docker:', get label() { return tr("容器根"); } };
      default:
        return null;
    }
  });

  function isMountable(p: DiskPartition): boolean {
    return options.supported && p.member_of === undefined && MOUNTABLE_KINDS.has(p.kind);
  }


  function mountViewFor(nodeId: NodeId): DokanMountView | null {
    const imageId = options.info()?.id;
    return mounts.value.find(m => m.image_id === imageId && m.root_node_id === nodeId) || null;
  }

  function mountFor(p: DiskPartition): DokanMountView | null {
    return mountViewFor(`part:${p.id}`);
  }

  async function refreshMounts() {
    if (!options.supported) return;
    const captured = generation;
    try {
      const result = await fsMounts();
      if (current(captured)) mounts.value = result;
    } catch {
      // Ignore a transient read failure.
      if (current(captured)) mounts.value = [];
    }
  }

  function setBusy(id: number, busy: boolean) {
    const next = new Set(busyPartitions.value);
    if (busy) next.add(id);
    else next.delete(id);
    busyPartitions.value = next;
  }

  function setShareBusy(id: string, busy: boolean) {
    const next = new Set(busyShares.value);
    if (busy) next.add(id);
    else next.delete(id);
    busyShares.value = next;
  }

  function shareNameFor(title: string, view: DokanMountView): string {
    const cleaned = title
      .replace(/["/\\[\]:|<>+=;,?*\u0000-\u001f]/g, '_')
      .replace(/\s+/g, '_')
      .replace(/_+/g, '_')
      .replace(/^_+|_+$/g, '')
      .slice(0, 48);
    const prefix = cleaned || 'mount';
    return `LC_${prefix}_${view.id.slice(0, 8)}`;
  }

  async function toggleShare(view: DokanMountView, title: string) {
    if (!options.supported) return;
    const captured = generation;
    if (busyShares.value.has(view.id)) return;
    setShareBusy(view.id, true);
    try {
      if (view.share) {
        await fsUnshareMount({ mountId: view.id });
        notifySuccess(tr("共享已关闭"), view.share.unc_path);
      } else {
        const share = await fsShareMount({
          mountId: view.id,
          shareName: shareNameFor(title, view),
        });
        try {
          await navigator.clipboard.writeText(share.unc_path);
          notifySuccess(tr("共享成功"), tr("{0} 已复制", { 0: share.unc_path }));
        } catch {
          notifySuccess(tr("共享成功"), share.unc_path);
        }
      }
      if (current(captured)) await refreshMounts();
    } catch (e) {
      notifyError(view.share ? tr("取消共享失败") : tr("共享失败"), String(e));
    } finally {
      if (current(captured)) setShareBusy(view.id, false);
    }
  }

  // Mount toggle keyed by node id + a numeric busy/picker key, so both
  // per-partition (`part:N`, key = partition id) and synthetic-root (`tar:` /
  // `docker:`, key = SYNTHETIC_MOUNT_KEY) mounts share one code path.
  async function beginMount(nodeId: NodeId, key: number, title: string) {
    const info = options.info();
    if (!options.supported || !info || disposed) return;
    const context = { imageId: info.id, generation };
    if (busyPartitions.value.has(key)) return;
    const existing = mountViewFor(nodeId);
    if (existing) {
      setBusy(key, true);
      try {
        await fsUnmountReadonly({ mountId: existing.id });
        notifySuccess(tr("卸载成功"), tr("{0} 已释放", { 0: existing.mount_point }));
        if (current(context.generation)) await refreshMounts();
      } catch (e) {
        notifyError(tr("卸载失败"), String(e));
      } finally {
        if (current(context.generation)) setBusy(key, false);
      }
      return;
    }
    // Choose the mount path from Settings, Appearance, Partition Mount Mode.
    if (options.mountTarget() === 'folder') {
      // Use the configured mount root first, then the case directory. Create or reuse an empty
      // folder under the root and mount there directly. Ask the user to choose a directory only if
      // neither root is available.
      const root = options.mountFolderRoot().trim() || options.caseDirectory()?.trim() || '';
      if (root) {
        setBusy(key, true);
        let dir: string;
        try {
          dir = await fsCreateMountDir({ root, imageId: context.imageId, name: title });
        } catch (e) {
          notifyError(tr("挂载失败"), tr("无法在默认挂载根目录下新建文件夹：{0}", { 0: String(e) }));
          if (current(context.generation)) setBusy(key, false);
          return;
        }
        if (!current(context.generation)) return;
        setBusy(key, false);
        await performMount(context, nodeId, key, title, dir);
        return;
      }
      let folder: string | null = null;
      try {
        const picked = await open({
          directory: true,
          multiple: false,
          title: tr("选择挂载目录（须为空且位于 NTFS 卷）"),
        });
        folder = typeof picked === 'string' ? picked : null;
      } catch (e) {
        notifyError(tr("挂载失败"), String(e));
        return;
      }
      if (!folder || !current(context.generation)) return; // The user cancelled or switched evidence.
      await performMount(context, nodeId, key, title, folder);
      return;
    }
    // For drive mode, refresh free letters and open the picker below the button.
    pickerLoading.value = true;
    pickerOpenFor.value = key;
    try {
      const drives = await fsAvailableMountPoints();
      if (!current(context.generation)) return;
      availableDrives.value = drives;
      if (availableDrives.value.length === 0) {
        notifyError(tr("挂载失败"), tr("没有可用盘符（H–Y 全部占用）"));
        pickerOpenFor.value = null;
      }
    } catch (e) {
      if (!current(context.generation)) return;
      notifyError(tr("挂载失败"), String(e));
      pickerOpenFor.value = null;
    } finally {
      if (current(context.generation)) pickerLoading.value = false;
    }
  }

  async function finishMountAt(nodeId: NodeId, key: number, title: string, mountPoint: string) {
    const imageId = options.info()?.id;
    if (!imageId || disposed) return;
    return performMount({ imageId, generation }, nodeId, key, title, mountPoint);
  }

  async function performMount(context: { imageId: ImageId; generation: number }, nodeId: NodeId, key: number, title: string, mountPoint: string) {
    if (!options.supported || !current(context.generation) || busyPartitions.value.has(key)) return;
    pickerOpenFor.value = null;
    setBusy(key, true);
    try {
      const view = await fsMountReadonly({
        imageId: context.imageId,
        nodeId,
        mountPoint,
      });
      notifySuccess(tr("挂载成功"), `${title} → ${view.mount_point}`);
      if (current(context.generation)) await refreshMounts();
    } catch (e) {
      notifyError(tr("挂载失败"), String(e));
    } finally {
      if (current(context.generation)) setBusy(key, false);
    }
  }

  function toggleMount(p: DiskPartition) {
    return beginMount(`part:${p.id}`, p.id, partitionTitle(p, tr));
  }

  function mountAt(p: DiskPartition, mountPoint: string) {
    return finishMountAt(`part:${p.id}`, p.id, partitionTitle(p, tr), mountPoint);
  }

  watch([() => options.info()?.id, options.caseDirectory], () => {
    generation += 1;
    mounts.value = [];
    busyPartitions.value = new Set();
    busyShares.value = new Set();
    pickerLoading.value = false;
    availableDrives.value = [];
    pickerOpenFor.value = null;
    void refreshMounts();
  }, { immediate: true, flush: 'sync' });

  function onGlobalClick() { pickerOpenFor.value = null; }
  function onEsc(event: KeyboardEvent) {
    if (event.key === 'Escape' && !event.isComposing) pickerOpenFor.value = null;
  }
  let listening = false;
  function attach() {
    if (listening) return;
    listening = true;
    document.addEventListener('click', onGlobalClick);
    document.addEventListener('keydown', onEsc);
  }
  function detach() {
    listening = false;
    pickerOpenFor.value = null;
    document.removeEventListener('click', onGlobalClick);
    document.removeEventListener('keydown', onEsc);
  }
  onMounted(attach);
  onActivated(attach);
  onDeactivated(detach);
  onScopeDispose(() => { disposed = true; generation += 1; detach(); });

  return { SYNTHETIC_MOUNT_KEY, syntheticRoot, mounts, busyPartitions, busyShares, pickerOpenFor, availableDrives, pickerLoading, isMountable, mountViewFor, mountFor, toggleShare, beginMount, finishMountAt, toggleMount, mountAt };
}
