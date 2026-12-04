import { ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import type { SnapshotInfo } from '../../../lib/ipc/cases';
import { useVolumeSnapshotStatus } from './useVolumeSnapshotStatus';

const session = vi.hoisted(() => ({ snapshots: [] as SnapshotInfo[] }));
vi.mock('../../cases/api', () => ({
  useCaseSnapshots: () => ({ activeCase: ref(null), snapshots: ref(session.snapshots), buildProgress: ref(new Map()) }),
}));

const snapshot: SnapshotInfo = {
  image_id: 'disk', volume_key: 'part:2', entry_count: 1200, truncated: false,
  built_at: '', source_volume_size: 512, indexed: true, stale: false,
};

function status(extra: Partial<SnapshotInfo>) {
  session.snapshots = [{ ...snapshot, ...extra }];
  return useVolumeSnapshotStatus({ imageId: () => 'disk', stack: ref([{ id: 'root' }, { id: 'part:2' }]) }).snapshotStatus.value;
}

describe('volume snapshot status', () => {
  it('does not call a snapshot that lacks directories ready', () => {
    expect(status({})).toEqual({ state: 'ready', label: '快照就绪 · 1,200 条' });
    const directory = { volume_key: 'part:2', path: '/a', node_id: 'dir-a', error: 'no clusters' };
    expect(status({ unreadable: { count: 1, directories: [directory] } })).toEqual({
      state: 'partial', label: '快照就绪 · 1,200 条，1 个目录读不出', unreadable: 'part:2 /a：no clusters',
    });
  });
});
