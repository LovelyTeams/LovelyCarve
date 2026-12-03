import { tr } from '../../../composables/useLocale';
import { onScopeDispose, reactive } from 'vue';
import { globalSearchHash, globalSearchHashTaskId, type GlobalSearchHashSummary } from '../../../lib/ipc/search';
import { onTaskProgress, taskCancel } from '../../../lib/ipc/taskRuntime';
import type { UnlistenFn } from '../../../lib/ipc/events';
import { notifyError } from '../../../composables/useToast';
import type { ImageId } from '../../../lib/ipc/ids';

/** A running MD5 pass: files done and in all (null until the backend counted them). */
export interface SearchHashRun {
  done: number;
  total: number | null;
  cancelling: boolean;
}

/**
 * The MD5 passes of hash deduplication started from this panel, by search id: progress while one
 * runs, its summary once it ended. A pass keeps running in the backend when the selection changes
 * or the panel goes away; the panel only stops observing it.
 */
export function useSearchHashes(options: {
  /** A pass ended; `summary` is null when it failed (already reported). */
  finished: (searchId: string, summary: GlobalSearchHashSummary | null) => void;
}) {
  const runs = reactive(new Map<string, SearchHashRun>());
  const outcomes = reactive(new Map<string, GlobalSearchHashSummary>());
  let disposed = false;
  let unlisten: UnlistenFn | null = null;

  async function subscribe() {
    try {
      const cleanup = await onTaskProgress(event => {
        for (const [searchId, run] of runs) {
          if (event.payload.task.id !== globalSearchHashTaskId(searchId)) continue;
          run.done = event.payload.done;
          run.total = event.payload.total;
        }
      });
      if (disposed) cleanup(); else unlisten = cleanup;
    } catch (error) {
      // Without progress events the banner still shows the pass running until it ends.
      if (!disposed) console.warn('subscribe search hash progress failed', error);
    }
  }

  function hash(imageId: ImageId, searchId: string) {
    if (disposed || runs.has(searchId)) return;
    outcomes.delete(searchId);
    runs.set(searchId, { done: 0, total: null, cancelling: false });
    void (async () => {
      let summary: GlobalSearchHashSummary | null = null;
      try {
        summary = await globalSearchHash({ imageId, searchId });
        if (!disposed) outcomes.set(searchId, summary);
      } catch (error) {
        if (!disposed) notifyError(tr("计算命中文件 MD5 失败"), String(error));
      } finally {
        runs.delete(searchId);
        if (!disposed) options.finished(searchId, summary);
      }
    })();
  }

  async function cancel(searchId: string) {
    const run = runs.get(searchId);
    if (!run || run.cancelling) return;
    run.cancelling = true;
    try {
      await taskCancel({ taskId: globalSearchHashTaskId(searchId) });
    } catch (error) {
      run.cancelling = false;
      notifyError(tr("取消失败"), String(error));
    }
  }

  onScopeDispose(() => { disposed = true; unlisten?.(); unlisten = null; });
  void subscribe();
  return { runs, outcomes, hash, cancel };
}
