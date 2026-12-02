
import { tr } from '../../../composables/useLocale';
import { computed, reactive } from 'vue';
import { copyPending, copyText } from '../../../composables/clipboard';
import { caseLink } from '../../../lib/ipc/cases';
import { notifySuccess } from '../../../composables/useToast';
import { tsvEscape } from '../../../utils/exportFormat';
import { formatTimestamp } from '../../../utils/time';
import { kindLabel, type DiskFsNode as FsNode } from '../model/model';
import type { HashAlgo } from '../../../lib/ipc/fs/derived';
import type { FileTag } from '../model/tags';
import type { useFileSelection } from './useFileSelection';
import type { ImageId } from '../../../lib/ipc/ids';

/** What the row menu's batch actions act on: every visible checked row when it
 *  was opened on a checked row, otherwise only the row it was opened on. */
export type FileMenuScope = 'checked' | 'row';

/** The row menu's targets drive its clipboard, export, analysis and tag actions alike. */
export function useFileActions(options: {
  imageId: () => ImageId; rows: () => FsNode[]; node: () => FsNode | null; scope: () => FileMenuScope;
  currentPath: () => string; fullPathOf: (node: FsNode) => string;
  selection: ReturnType<typeof useFileSelection>;
  closeMenu: () => void;
  exportFile: (node: FsNode | null, files: FsNode[]) => Promise<void>;
  exportDirectory: (node: FsNode | null, directories: FsNode[]) => Promise<void>;
  digest: (files: FsNode[], algorithms: HashAlgo[]) => Promise<void>;
  identify: (files: FsNode[]) => Promise<void>;
  setTag: (imageId: ImageId, ids: string[], tag: FileTag | null) => void;
  revealTagColumn: () => void;
}) {
  const { checkedIds, checkedFiles, checkedDirs } = options.selection;
  const { fullPathOf } = options;

  const targets = computed<FsNode[]>(() => {
    const node = options.node();
    if (options.scope() === 'row') return node ? [node] : [];
    const out: FsNode[] = [];
    const seen = new Set<string>();
    for (const n of options.rows()) {
      if (!checkedIds.value.has(n.id) || seen.has(n.id)) continue;
      seen.add(n.id);
      out.push(n);
    }
    return out;
  });
  const targetFiles = computed(() => options.scope() === 'row' ? targets.value.filter(n => n.kind === 'file') : checkedFiles.value);
  const targetDirs = computed(() => options.scope() === 'row' ? targets.value.filter(n => n.kind === 'dir') : checkedDirs.value);
  /** Counts for the menu heading and labels. */
  const targetSummary = computed(() => ({
    count: targets.value.length,
    files: targetFiles.value.length,
    dirs: targetDirs.value.length,
    bytes: targetFiles.value.reduce((sum, n) => sum + n.size, 0),
  }));

  function copyCurrentPath() {
    void copyText(options.currentPath(), tr("当前目录完整路径"));
  }

  function onCopyNames() {
    const nodes = targets.value;
    options.closeMenu();
    if (nodes.length === 0) return;
    void copyText(nodes.map(n => n.name).join('\n'), tr("{0} 个名称", { 0: nodes.length }));
  }

  function onCopyPaths() {
    const nodes = targets.value;
    options.closeMenu();
    if (nodes.length === 0) return;
    void copyText(nodes.map(n => fullPathOf(n)).join('\n'), tr("{0} 条完整路径", { 0: nodes.length }));
  }

  /** The `lovelycarve://` link of the one target, which opens and selects it. */
  function onCopyLink() {
    const [node, ...others] = targets.value;
    options.closeMenu();
    if (!node || others.length > 0) return;
    void copyPending(caseLink({ imageId: options.imageId(), nodeId: node.id }), tr("链接"));
  }

  // Format evidence-level information as tab-separated data, with a header for multiple rows, for
  // spreadsheets or notes. File names are untrusted. Neutralize formula prefixes with tsvEscape and
  // show tabs and newlines as ␉ and ␊ to keep them inside their cells.
  function onCopyForensic() {
    const nodes = targets.value;
    options.closeMenu();
    if (nodes.length === 0) return;
    const header = tr("全路径\t类型\t大小（字节）\t创建时间\t修改时间\t访问时间\t元数据地址\t已删除");
    const lines = nodes.map(n =>
      [
        fullPathOf(n),
        kindLabel(n, tr),
        n.kind === 'dir' ? '' : String(n.size),
        formatTimestamp(n.timestamps?.created || n.timestamps?.birth),
        formatTimestamp(n.timestamps?.modified),
        formatTimestamp(n.timestamps?.accessed),
        String(n.inode ?? ''),
        n.deleted ? tr("是") : tr("否"),
      ].map(tsvEscape).join('\t'),
    );
    void copyText([header, ...lines].join('\n'), tr("{0} 行取证信息", { 0: nodes.length }));
  }

  const canExportFile = computed(() => targetFiles.value.length > 0);
  const canExportDir = computed(() => targetDirs.value.length > 0);
  const canHash = computed(() => targetFiles.value.length > 0);
  const canIdentify = computed(() => targetFiles.value.length > 0);
  /**
   * Submit one file per plugin analysis task. The task store applies the singleton rule by
   * function and evidence here. The clicked file is the only target.
   */
  const canPluginTask = computed(() => options.node()?.kind === 'file' && targets.value.length === 1);

  const pluginTaskDialog = reactive<{ visible: boolean; node: FsNode | null }>({ visible: false, node: null });

  function onPluginTask() {
    const node = options.node();
    options.closeMenu();
    if (!node || node.kind !== 'file' || !canPluginTask.value) return;
    pluginTaskDialog.node = node;
    pluginTaskDialog.visible = true;
  }

  // Use single-item export for one target and batch export for multiple targets.
  async function onExportFile() {
    const files = targetFiles.value;
    options.closeMenu();
    await options.exportFile(null, files);
  }

  async function onExportDir() {
    const directories = targetDirs.value;
    options.closeMenu();
    await options.exportDirectory(null, directories);
  }

  // Single and batch hashing use the same background path. The progress toast supports
  // cancellation. On completion, show a notice and refresh hash columns and the detail panel. Reuse
  // cached algorithms and read only to fill in missing digests.
  async function onComputeHash(algos: HashAlgo[]) {
    const files = targetFiles.value;
    options.closeMenu();
    if (files.length > 0) await options.digest(files, algos);
  }

  // Identification uses the same flow. Write results to the Identified Type column and reuse cached
  // findings for known nodes.
  async function onIdentifyType() {
    const files = targetFiles.value;
    options.closeMenu();
    if (files.length > 0) await options.identify(files);
  }

  function onTagPick(tag: FileTag | null) {
    const nodes = targets.value;
    options.closeMenu();
    if (nodes.length === 0) return;
    options.setTag(
      options.imageId(),
      nodes.map(n => n.id),
      tag,
    );
    if (tag) {
      options.revealTagColumn();
      notifySuccess(tr("已添加标签"), tr("{0} 项 → {1}", { 0: nodes.length, 1: tag }));
    } else {
      notifySuccess(tr("已清除标签"), tr("{0} 项", { 0: nodes.length }));
    }
  }

  return { targetSummary, copyCurrentPath, onCopyNames, onCopyPaths, onCopyLink, onCopyForensic,
    canExportFile, canExportDir, canHash, canIdentify, canPluginTask, pluginTaskDialog, onPluginTask,
    onExportFile, onExportDir, onComputeHash, onIdentifyType, onTagPick };
}
