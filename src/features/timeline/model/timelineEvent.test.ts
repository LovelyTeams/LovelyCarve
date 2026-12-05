import { describe, expect, it } from 'vitest';

import { eventLabel, roleLabel, sourceLabel } from './timelineEvent';

describe('timeline events', () => {
  it('names what plugin times mean and keeps the words of file events', () => {
    expect(eventLabel({ data_type: 2, tl_flag: 'message' })).toBe('消息');
    expect(eventLabel({ data_type: 1, tl_flag: '修改' })).toBe('修改');
    expect(eventLabel({ data_type: 1, tl_flag: '' })).toBe('文件');
    expect(roleLabel('custom_role')).toBe('custom_role');
  });

  it('names plugins by name and file events by volume', () => {
    const name = (id: string) => (id === 'org.example' ? '示例插件' : id);
    expect(sourceLabel({ data_type: 2, from_app: 'org.example' }, name)).toBe('示例插件');
    expect(sourceLabel({ data_type: 1, from_app: 'part:3' }, name)).toBe('part:3');
    expect(sourceLabel({ data_type: 1, from_app: '' }, name)).toBe('文件系统');
  });
});
