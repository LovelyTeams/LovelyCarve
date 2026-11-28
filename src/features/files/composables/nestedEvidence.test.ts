import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DiskFsNode } from '../model/model';
import { openNestedEvidence, registerNestedEvidenceOpener } from './nestedEvidence';

const mocks = vi.hoisted(() => ({ nestedPath: vi.fn(), notifyError: vi.fn() }));
vi.mock('../../../lib/ipc/image', () => ({ imageNestedPath: mocks.nestedPath }));
vi.mock('../../../composables/useToast', () => ({ notifyError: mocks.notifyError }));

const node = (kind: DiskFsNode['kind']) => ({
  id: 'ntfs:part:2:44', name: 'inner.E01', parent_id: 'ntfs:part:2:5', kind, size: 4096,
}) as DiskFsNode;

let stop: (() => void) | null = null;

beforeEach(() => {
  vi.resetAllMocks();
});

afterEach(() => {
  stop?.();
  stop = null;
});

describe('openNestedEvidence', () => {
  it('opens the nested path of the file in its folder', async () => {
    const open = vi.fn().mockResolvedValue(true);
    stop = registerNestedEvidenceOpener(open);
    mocks.nestedPath.mockResolvedValue('nested://parent/6e/6f/inner.E01');
    await expect(openNestedEvidence('parent', node('file'))).resolves.toBe(true);
    expect(mocks.nestedPath).toHaveBeenCalledExactlyOnceWith({
      imageId: 'parent', nodeId: 'ntfs:part:2:44', directoryId: 'ntfs:part:2:5', name: 'inner.E01',
    });
    expect(open).toHaveBeenCalledExactlyOnceWith('nested://parent/6e/6f/inner.E01');
  });

  it('reports a refused file and opens nothing', async () => {
    const open = vi.fn();
    stop = registerNestedEvidenceOpener(open);
    mocks.nestedPath.mockRejectedValue(new Error('源镜像不可用'));
    await expect(openNestedEvidence('parent', node('file'))).resolves.toBe(false);
    expect(open).not.toHaveBeenCalled();
    expect(mocks.notifyError).toHaveBeenCalledExactlyOnceWith('作为检材打开失败', expect.stringContaining('源镜像不可用'));
  });

  it('ignores folders and an unregistered window', async () => {
    const open = vi.fn();
    stop = registerNestedEvidenceOpener(open);
    await expect(openNestedEvidence('parent', node('dir'))).resolves.toBe(false);
    stop();
    stop = null;
    await expect(openNestedEvidence('parent', node('file'))).resolves.toBe(false);
    expect(mocks.nestedPath).not.toHaveBeenCalled();
    expect(open).not.toHaveBeenCalled();
  });
});
