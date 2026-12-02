
import { tr } from '../../../composables/useLocale';
import { fsDigest, fsIdentifyType, type FsTypeIdent, type HashAlgo, type StoredDigest } from '../../../lib/ipc/fs/derived';
import { pushPersistentToast } from '../../../composables/useToast';
import { broadcastPreview } from '../../preview/api';
import type { DiskFsNode as FsNode } from '../model/model';
import { HASH_ALGO_LABEL } from '../model/derivedData';
import type { useFileDerivedData } from './useFileDerivedData';
import type { ImageId } from '../../../lib/ipc/ids';

/** Batch calculation actions use the panel's existing cache and captured evidence. */
export function useFileDerivedActions(options: {
  imageId: () => ImageId;
  data: ReturnType<typeof useFileDerivedData>;
  revealColumns: (keys: readonly string[]) => void;
}) {
  const { digestCache, ftypeCache, persistDigests, persistFtypes } = options.data;

  async function digestCheckedFiles(files: FsNode[], algos: HashAlgo[]) {
    let cancelled = false;
    const gen = options.data.generation();
    const imageId = options.imageId();
    const algoLabel = algos.map(a => HASH_ALGO_LABEL[a]).join('/');
    const toast = pushPersistentToast({
      kind: 'info',
      title: tr("计算 {0} 中…（{1} 个）", { 0: algoLabel, 1: files.length }),
      detail: tr("准备中"),
      action: {
        get label() { return tr("取消"); },
        onClick: () => {
          cancelled = true;
          toast.update({ action: { get label() { return tr("取消中…"); }, onClick: () => {}, disabled: true } });
        },
      },
    });
    let ok = 0;
    let failed = 0;
    let lastErr = '';
    // Persist all digests computed in this batch once at the end. Results finished before
    // cancellation or image switch still belong to the original evidence.
    const computed: Record<string, StoredDigest> = {};
    for (const f of files) {
      if (cancelled) break;
      // Stop work on an image switch because node IDs now refer to a different image. Do not
      // populate the new cache with old digests.
      if (gen !== options.data.generation()) {
        cancelled = true;
        break;
      }
      const cached = digestCache.get(f.id);
      const missing = algos.filter(a => !cached?.[a]);
      if (missing.length === 0) {
        ok++;
        continue;
      }
      try {
        const d = await fsDigest({ imageId, nodeId: f.id, algos: missing, taskId: crypto.randomUUID() });
        if (gen !== options.data.generation()) {
          cancelled = true;
          break;
        }
        // The cache/persisted format stores bare digests, so publishing a
        // synthetic-byte digest here would lose its forensic provenance.
        if (d.read_faults_detected) {
          throw new Error(tr("哈希包含 {0} 字节合成补零，未回填或保存结果", { 0: d.synthetic_bytes }));
        }
        const merged: StoredDigest = { ...digestCache.get(f.id) };
        for (const a of missing) {
          if (d[a]) merged[a] = d[a];
        }
        digestCache.set(f.id, merged);
        computed[f.id] = merged;
        broadcastPreview({ kind: 'digest', imageId, nodeId: f.id, digest: merged });
        ok++;
      } catch (err) {
        failed++;
        lastErr = String(err);
      }
      toast.update({ detail: `${ok + failed}/${files.length}${failed > 0 ? tr(" · 失败 {0}", { 0: failed }) : ''}` });
    }
    persistDigests(imageId, computed);
    const parts = [tr("{0} 个成功", { 0: ok })];
    if (failed > 0) parts.push(tr("失败 {0}（{1}）", { 0: failed, 1: lastErr }));
    if (cancelled) parts.push(tr("未计算 {0}", { 0: files.length - ok - failed }));
    toast.update({
      kind: failed > 0 ? 'error' : cancelled ? 'info' : 'success',
      title: cancelled ? tr("哈希计算已取消") : failed > 0 ? tr("哈希计算完成（部分失败）") : tr("哈希计算完成"),
      detail: tr("{0} · 结果已回填 {1} 列", { 0: parts.join(' · '), 1: algoLabel }),
      action: undefined,
    });
    toast.dismiss(failed > 0 ? 6000 : 3200);
    // Show the relevant hash columns automatically when hashing finishes.
    if (ok > 0) {
      options.revealColumns(algos);
    }
  }

  async function identifyCheckedFiles(files: FsNode[]) {
    let cancelled = false;
    const gen = options.data.generation();
    const imageId = options.imageId();
    const toast = pushPersistentToast({
      kind: 'info',
      title: tr("识别文件类型中…（{0} 个）", { 0: files.length }),
      detail: tr("准备中"),
      action: {
        get label() { return tr("取消"); },
        onClick: () => {
          cancelled = true;
          toast.update({ action: { get label() { return tr("取消中…"); }, onClick: () => {}, disabled: true } });
        },
      },
    });
    let ok = 0;
    let failed = 0;
    let lastErr = '';
    let lastResult: FsTypeIdent | null = null;
    // Persist findings from this batch together. Findings finished before cancellation or evidence
    // switch remain valid.
    const identified: Record<string, FsTypeIdent> = {};
    for (const f of files) {
      if (cancelled) break;
      if (gen !== options.data.generation()) {
        cancelled = true;
        break;
      }
      const cached = ftypeCache.get(f.id);
      if (cached) {
        lastResult = cached;
        ok++;
        continue;
      }
      try {
        const t = await fsIdentifyType({ imageId, nodeId: f.id, taskId: crypto.randomUUID() });
        if (gen !== options.data.generation()) {
          cancelled = true;
          break;
        }
        ftypeCache.set(f.id, t);
        lastResult = t;
        identified[f.id] = t;
        broadcastPreview({ kind: 'ident', imageId, nodeId: f.id, ident: t });
        ok++;
      } catch (err) {
        failed++;
        lastErr = String(err);
      }
      toast.update({ detail: `${ok + failed}/${files.length}${failed > 0 ? tr(" · 失败 {0}", { 0: failed }) : ''}` });
    }
    // Save identification results for reuse across case sessions. Without a case, persistence does
    // nothing.
    persistFtypes(imageId, identified);
    // Include the single-file finding in the completion notification.
    const single = files.length === 1 && lastResult !== null;
    const parts = single
      ? [`${lastResult!.label}（${lastResult!.mime_type}）`]
      : [tr("{0} 个成功", { 0: ok })];
    if (failed > 0) parts.push(tr("失败 {0}（{1}）", { 0: failed, 1: lastErr }));
    if (cancelled) parts.push(tr("未识别 {0}", { 0: files.length - ok - failed }));
    toast.update({
      kind: failed > 0 ? 'error' : cancelled ? 'info' : 'success',
      title: cancelled ? tr("类型识别已取消") : failed > 0 ? tr("类型识别完成（部分失败）") : tr("类型识别完成"),
      detail: tr("{0} · 结果已回填「识别类型」列", { 0: parts.join(' · ') }),
      action: undefined,
    });
    toast.dismiss(failed > 0 ? 6000 : 3200);
    if (ok > 0) options.revealColumns(['ftype']);
  }

  return { digestCheckedFiles, identifyCheckedFiles };
}
