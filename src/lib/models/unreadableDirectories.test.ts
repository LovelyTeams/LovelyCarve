import { describe, expect, it } from 'vitest';
import type { UnreadableDirectory } from '../ipc/fs/types';
import { unreadableDirectoryLines, unreadableDirectoryName } from './unreadableDirectories';

function directory(extra: Partial<UnreadableDirectory>): UnreadableDirectory {
  return { volume_key: 'part:2', path: '', node_id: 'part:2', error: 'no clusters', ...extra };
}

describe('unreadable directories', () => {
  it('go by their path, their record or the top level they are', () => {
    expect(unreadableDirectoryName(directory({ path: '/a/b', node_id: 'exfat:part:2:2f612f62' }))).toBe('/a/b');
    expect(unreadableDirectoryName(directory({ node_id: 'ntfs:part:2:1234' }))).toBe('MFT 记录 1234');
    expect(unreadableDirectoryName(directory({}))).toBe('根目录');
  });
  it('are listed with their volume and error, and counted beyond the named ones', () => {
    const directories = [directory({ path: '/a/b' }), directory({ volume_key: '', path: '/c' })];
    expect(unreadableDirectoryLines({ count: 2, directories })).toBe('part:2 /a/b：no clusters\n/c：no clusters');
    expect(unreadableDirectoryLines({ count: 30, directories: directories.slice(0, 1) })).toBe('part:2 /a/b：no clusters\n另有 29 个');
  });
});
