
import { tr } from '../../../composables/useLocale';
import { ref, shallowRef, onScopeDispose, getCurrentScope } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';

import { pushPersistentToast, type PersistentToastHandle } from '../../../composables/useToast';
import { onEvent } from '../../../lib/ipc/events';
import { imageLoadFull } from '../../../lib/ipc/image';
import type { ImageInfo } from '../../../lib/ipc/image';
import { forgetUnlockedImageInfo, latestUnlockedImageInfo } from './unlockedImageInfo';
import { isLockedEncrypted } from '../model/encryptedUnlock';
import { KIND_LABELS } from '../../../lib/models/filesystemLabels';
import { joinList } from '../../../i18n/translate';
import type { ImageId } from '../../../lib/ipc/ids';


export type OpenFileOutcome =
  /** `error` is a user-facing reason; absent when nothing was attempted
   *  (empty path). Callers decide how to surface it. */
  | { opened: false; error?: string }
  | { opened: true; mode: 'image'; nextPanel: 'files' | 'dashboard'; imageId: ImageId };

type OpenFileOptions = {
  onBeforeLoad?: () => void;
  /** Force the disk-image load path (`image_load`) regardless of extension.
   *  Set for folder sources, which have no disk-image extension and would
   *  otherwise be rejected by extension sniffing. */
  forceImage?: boolean;
  caseDir?: string;
  /** Transient legacy QCOW credentials, forwarded only to this load call. */
  qcowPassword?: string;
  qcowKeyHex?: string;
};

/** Payload of the backend `image-load-progress` event (commands::image). */
type ImageLoadProgressEvent = {
  path: string;
  stage: string;
  current: number;
  total: number;
};

type LoadProgressEvent = {
  stage: string;
  current: number;
  total: number;
  entries: number;
};

export const DISK_IMAGE_EXTENSIONS = [
  'dd',
  'hc',
  'tc',
  'luks',
  'dsk',
  'img',
  'raw',
  '001',
  'bin',
  'enc',
  'trx',
  'chk',
  'uimage',
  'uimg',
  'squashfs',
  'cramfs',
  'romfs',
  'minifs',
  'erofs',
  'f2fs',
  'qnx4',
  'qnx6', 'qnxetfs', 'qnxefs',
  'udf',
  'minix',
  'jfs', 'reiserfs', 'reiser4', 'amiga', 'befs', 'gfs1', 'gfs2', 'ocfs1', 'ocfs2', 'nilfs2', 'bcachefs', 'vmfs', 'hpfs', 'vxfs', 'aixjfs', 'unixwarebfs', 'xdvdfs', 'fatx',
  'hfs', 'mfs', 'littlefs', 'spiffs', 'hammer', 'hammer2',
  'ubifs',
  'jffs2',
  'yaffs2',
  'yaffs1',
  'yaffs',
  'yffs',
  'ubi',
  'iso',
  'cue',
  'e01',
  'ewf',
  'ad1',
  'vhd',
  'vhdx',
  'vmdk',
  'qcow',
  'qcow2',
  'hdd',
  'hds',
  'vdi',
  'pmfx',
  'ldbk',
  'ab',
  'bak',
  'tar',
  'tgz',
  'zip',
  '7z',
];

const PICKER_IMAGE_EXTENSIONS = [...DISK_IMAGE_EXTENSIONS, 'gz', 'xml'];

export function isDiskImageExtension(extension: string | undefined | null): boolean {
  return DISK_IMAGE_EXTENSIONS.includes((extension || '').toLowerCase());
}

function isDiskImagePath(fileName: string): boolean {
  const lower = fileName.toLowerCase();
  const extension = lower.split('.').pop();
  return lower.endsWith('.tar.gz') || lower.split(/[\\/]/).pop() === 'diskdescriptor.xml' || isDiskImageExtension(extension);
}

// Image ids we've already raised the locked-volume alert for. Module-scoped
// so re-activating a tab (which restores a snapshot, not re-runs `loadFile`) or
// any re-render can't re-pop. Keyed on the stable backend image id.
const alertedLockedImageIds = new Set<string>();

// The Unlock action opens the image information panel. AppShell injects the callback so the
// composable can stay independent of panel state, as with useRaidStack's registerRaidImageOpener.
let unlockNavigator: (() => void) | null = null;

/**
 * AppShell registers the handler once to navigate to image information, where encrypted volumes
 * can be unlocked.
 */
export function registerEncryptedUnlockNavigator(navigate: () => void) {
  unlockNavigator = navigate;
  return () => { if (unlockNavigator === navigate) unlockNavigator = null; };
}

// Open encrypted-partition reminder for each image, indexed by the same key as the claim set.
const unlockReminders = new Map<string, PersistentToastHandle>();

/** Dismiss the reminder when this image's unlock dialog opens. */
export function dismissUnlockReminder(imageId: ImageId) {
  unlockReminders.get(imageId)?.dismiss();
  unlockReminders.delete(imageId);
}

/**
 * When an image opens with locked BitLocker, LUKS, or FileVault partitions, show a persistent
 * toast with an Unlock action. Unlocked volumes report their plaintext filesystem kinds, so
 * partition kinds identify which ones are locked. Show at most one notice per image ID.
 */
function maybeAlertLockedVolumes(info: ImageInfo): void {
  if (!info.id || alertedLockedImageIds.has(info.id)) return;
  const locked = info.partitions.filter(partition => isLockedEncrypted(info, partition));
  if (locked.length === 0) return;
  alertedLockedImageIds.add(info.id);
  const schemes = joinList([...new Set(locked.map(partition => partition.kind))].map(kind => KIND_LABELS[kind] ?? kind), tr);
  const handle = pushPersistentToast({
    kind: 'info',
    title: tr("检测到加密分区"),
    detail:
      locked.length > 1
        ? tr("{0} 个加密分区已锁定：{1}", { 0: locked.length, 1: schemes })
        : tr("{0} 分区已锁定", { 0: schemes }),
    action: {
      get label() { return tr("前往解锁"); },
      onClick: () => {
        unlockNavigator?.();
        dismissUnlockReminder(info.id);
      },
    },
  });
  unlockReminders.set(info.id, handle);
}
/** Frozen view of a file-session's reactive state, suitable for stashing
 *  in a Map and restoring later (e.g. multi-tab swap). The shape mirrors
 *  the refs returned by `useFileSession()` 1-to-1 — capture is just a
 *  read of `.value`, restore is just an assignment back. */
export interface FileSessionSnapshot {
  isEvidenceMode: boolean;
  loading: boolean;
  currentFileName: string;
  parserName: string;
  loadProgress: LoadProgressEvent | null;
  imageId: ImageId;
  imageInfo: ImageInfo | null;
}

export function useFileSession() {
  const isEvidenceMode = ref(false);
  const loading = ref(false);
  const currentFileName = ref('');
  const parserName = ref('');
  const loadProgress = ref<LoadProgressEvent | null>(null);
  const imageId = ref('');
  const imageInfo = shallowRef<ImageInfo | null>(null);

  let loadGeneration = 0;
  if (getCurrentScope()) onScopeDispose(resetSession);
  let unlistenImageLoadProgress: (() => void) | null = null;

  function cleanupLoadProgressListener() {
    if (unlistenImageLoadProgress) {
      unlistenImageLoadProgress();
      unlistenImageLoadProgress = null;
    }
  }

  function resetSession() {
    loadGeneration++;
    cleanupLoadProgressListener();
    isEvidenceMode.value = false;
    loading.value = false;
    currentFileName.value = '';
    parserName.value = '';
    loadProgress.value = null;
    imageId.value = '';
    imageInfo.value = null;
  }

  async function loadFile(filePath: string, options: OpenFileOptions = {}): Promise<OpenFileOutcome> {
    options.onBeforeLoad?.();
    const generation = ++loadGeneration;
    try {
      loading.value = true;
      loadProgress.value = null;
      imageId.value = '';
      imageInfo.value = null;
      cleanupLoadProgressListener();

      const parts = filePath.replace(/\\/g, '/').split('/');
      currentFileName.value = parts[parts.length - 1];

      // `assembled://` paths name synthetic RAID images already registered in
      // the backend by raid_auto_detect — image_load resolves them by path
      // reuse. Checked before any extension dispatch: the label embeds the
      // evidence-controlled mdadm set_name, which may end in `.pcap` etc.
      const isAssembled = filePath.startsWith('assembled://')
        || filePath.startsWith('decrypted://')
        || filePath.startsWith('vss://')
        || filePath.startsWith('nested://');

      isEvidenceMode.value = false;

      if (isAssembled || options.forceImage || isDiskImagePath(currentFileName.value)) {
        // Surface backend open phases such as decompression, partition detection, and filesystem
        // detection in
        // the loading overlay instead of a featureless spinner. Filter by path
        // so a concurrent load in another tab can't bleed in.
        loadProgress.value = null;
        const stop = await onEvent<ImageLoadProgressEvent>(
          'image-load-progress',
          event => {
            if (generation !== loadGeneration || event.payload.path !== filePath) return;
            loadProgress.value = {
              stage: event.payload.stage,
              current: event.payload.current,
              total: event.payload.total,
              entries: 0,
            };
          },
        );
        if (generation !== loadGeneration) { stop(); return { opened: false }; }
        unlistenImageLoadProgress = stop;
        const info = await imageLoadFull<ImageInfo>({
          path: filePath,
          qcowPassword: options.qcowPassword,
          qcowKeyHex: options.qcowKeyHex,
          ...(options.caseDir ? { caseDir: options.caseDir } : {}),
        });
        if (generation !== loadGeneration) return { opened: false };
        imageId.value = info.id;
        forgetUnlockedImageInfo(info.id);
        imageInfo.value = info;
        isEvidenceMode.value = true;
        // Alert (bottom-right) when the image has locked encrypted partitions.
        if (!info.index_only) maybeAlertLockedVolumes(info);
        parserName.value = info.index_only ? tr("离线索引（{0}）", { 0: info.source_format }) : `Disk Image (${info.source_format})`;
        return { opened: true, mode: 'image', nextPanel: info.index_only ? 'files' : 'dashboard', imageId: info.id };
      }

      return {
        opened: false,
        error: tr("暂不支持该文件类型"),
      };
    } finally {
      if (generation === loadGeneration) { cleanupLoadProgressListener(); loading.value = false; }
    }
  }

  /** Open the platform folder picker for a directory-as-evidence source.
   *  Returns null on cancel. The chosen path loads through `image_load`,
   *  which treats a directory as a logical-evidence `FolderImage`. */
  async function pickFolder(): Promise<string | null> {
    const selected = await open({
      directory: true,
      multiple: false,
      title: tr("选择文件夹作为逻辑检材"),
    });
    if (!selected || typeof selected !== 'string') return null;
    return selected;
  }

  async function pickBcpFiles(): Promise<string[]> {
    const selected = await open({
      multiple: true,
      title: tr("选择 BCP 文件或 ZIP 包（可多选）"),
      filters: [{ name: tr("BCP 文件与 ZIP 包"), extensions: ['bcp', 'zip'] }],
    });
    if (!selected) return [];
    return Array.isArray(selected) ? selected as string[] : [selected as string];
  }

  /** Open the platform picker in multi-select mode. Returns the selected
   *  paths, or an empty array on cancel. Used for opening several disk images
   *  at once and for picking RAID member disks (caller sets the title). */
  async function pickFiles(title = tr("选择磁盘镜像（可多选）")): Promise<string[]> {
    const selected = await open({
      multiple: true,
      title,
      filters: [
        {
          name: 'Disk Images',
          extensions: PICKER_IMAGE_EXTENSIONS,
        },
        {
          name: 'All Files',
          extensions: ['*'],
        },
      ],
    });
    if (!selected) return [];
    return Array.isArray(selected) ? (selected as string[]) : [selected as string];
  }

  async function openByPath(filePath: string, options: OpenFileOptions = {}): Promise<OpenFileOutcome> {
    if (!filePath) return { opened: false };
    return loadFile(filePath, options);
  }

  /** Snapshot every reactive ref into a plain object the multi-tab
   *  manager can store for inactive tabs. We tear down the streaming
   *  progress listeners as part of the snapshot — leaving them alive
   *  for an inactive tab would let backend events from another tab's load
   *  bleed into this tab's progress state. */
  function captureSnapshot(): FileSessionSnapshot {
    loadGeneration++;
    cleanupLoadProgressListener();
    return {
      isEvidenceMode: isEvidenceMode.value,
      loading: loading.value,
      currentFileName: currentFileName.value,
      parserName: parserName.value,
      loadProgress: loadProgress.value,
      imageId: imageId.value,
      imageInfo: imageInfo.value,
    };
  }

  /** Restore a previously captured session into the live refs.
   *  Listeners are NOT re-subscribed — restored tabs are post-load
   *  state, no events will be emitted unless the user kicks off a
   *  fresh analysis (which sets up its own listeners on demand). */
  function restoreSnapshot(snap: FileSessionSnapshot): void {
    loadGeneration++;
    cleanupLoadProgressListener();
    isEvidenceMode.value = snap.isEvidenceMode;
    loading.value = snap.loading;
    currentFileName.value = snap.currentFileName;
    parserName.value = snap.parserName;
    loadProgress.value = snap.loadProgress;
    imageId.value = snap.imageId;
    imageInfo.value = latestUnlockedImageInfo(snap.imageInfo);
  }

  return {
    updateImageInfo: (info: ImageInfo) => { if (imageId.value === info.id) imageInfo.value = info; },
    isEvidenceMode,
    loading,
    currentFileName,
    parserName,
    loadProgress,
    imageId,
    imageInfo,
    pickFolder,
    pickBcpFiles,
    pickFiles,
    openByPath,
    resetSession,
    captureSnapshot,
    restoreSnapshot,
  };
}
