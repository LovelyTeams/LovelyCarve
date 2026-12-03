import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, type EffectScope } from 'vue';
import type { GlobalSearchHashSummary } from '../../../lib/ipc/search';
import type { BackendTaskProgressEvent } from '../../../lib/ipc/taskRuntime';

const calls = vi.hoisted(() => ({
  hash: vi.fn(), cancel: vi.fn(), notify: vi.fn(), unlisten: vi.fn(),
  progress: null as ((event: { payload: BackendTaskProgressEvent }) => void) | null,
}));
vi.mock('../../../lib/ipc/search', () => ({
  globalSearchHash: calls.hash,
  globalSearchHashTaskId: (searchId: string) => `search-hash:${searchId}`,
}));
vi.mock('../../../lib/ipc/taskRuntime', () => ({
  taskCancel: calls.cancel,
  onTaskProgress: async (handler: typeof calls.progress) => { calls.progress = handler; return calls.unlisten; },
}));
vi.mock('../../../composables/useToast', () => ({ notifyError: calls.notify }));

import { useSearchHashes } from './useSearchHashes';

const summary: GlobalSearchHashSummary = {
  search_id: 'search-1', status: 'success', files: 3, reused: 1, hashed: 2, failed: 0, read_faults: 0,
};
let scope: EffectScope;
const finished = vi.fn();
async function settle() { for (let index = 0; index < 4; index++) await nextTick(); }
function start() {
  scope = effectScope();
  return scope.run(() => useSearchHashes({ finished }))!;
}
function progress(taskId: string, done: number, total: number) {
  calls.progress?.({ payload: { task: { id: taskId }, unit: 'entries', done, total, message: null } as unknown as BackendTaskProgressEvent });
}

beforeEach(() => {
  vi.resetAllMocks();
  calls.progress = null;
});
afterEach(() => scope?.stop());

describe('hash deduplication passes', () => {
  it('follows a pass by its task and hands its summary to the page', async () => {
    let resolve!: (value: GlobalSearchHashSummary) => void;
    calls.hash.mockReturnValue(new Promise(done => { resolve = done; }));
    const hashes = start();
    await settle();
    hashes.hash('disk', 'search-1');
    hashes.hash('disk', 'search-1');
    expect(calls.hash).toHaveBeenCalledExactlyOnceWith({ imageId: 'disk', searchId: 'search-1' });
    progress('search-hash:search-1', 2, 3);
    progress('search-hash:other', 9, 9);
    expect(hashes.runs.get('search-1')).toEqual({ done: 2, total: 3, cancelling: false });

    resolve(summary);
    await settle();
    expect(hashes.runs.has('search-1')).toBe(false);
    expect(hashes.outcomes.get('search-1')).toEqual(summary);
    expect(finished).toHaveBeenCalledExactlyOnceWith('search-1', summary);
  });

  it('cancels a pass through its task id', async () => {
    calls.hash.mockReturnValue(new Promise(() => {}));
    calls.cancel.mockResolvedValue(undefined);
    const hashes = start();
    hashes.hash('disk', 'search-1');
    await hashes.cancel('search-1');
    expect(calls.cancel).toHaveBeenCalledExactlyOnceWith({ taskId: 'search-hash:search-1' });
    expect(hashes.runs.get('search-1')?.cancelling).toBe(true);
  });

  it('reports a failed pass and ends it without a summary', async () => {
    calls.hash.mockRejectedValue(new Error('evidence closed'));
    const hashes = start();
    hashes.hash('disk', 'search-1');
    await settle();
    expect(calls.notify).toHaveBeenCalledExactlyOnceWith('计算命中文件 MD5 失败', 'Error: evidence closed');
    expect(finished).toHaveBeenCalledExactlyOnceWith('search-1', null);
    expect(hashes.runs.size).toBe(0);
  });

  it('stops listening when the page goes away', async () => {
    start();
    await settle();
    scope.stop();
    expect(calls.unlisten).toHaveBeenCalledOnce();
  });
});
