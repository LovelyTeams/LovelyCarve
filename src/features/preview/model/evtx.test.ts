import { describe, expect, it } from 'vitest';
import { EVTX_LEVEL_ORDER, evtxLevelLabel, evtxLevelTone, evtxTimeText, validEventIds } from './evtx';

describe('evtx model', () => {
  it('accepts the criteria the backend reads', () => {
    for (const spec of ['', ' ', '4624', '4624, 4625', '4688-4690 -4634', '1，2；3', '-7036']) {
      expect(validEventIds(spec), spec).toBe(true);
    }
    for (const spec of ['46x', '10-5', '4624-', '--1', '99999999999', '1-2-3']) {
      expect(validEventIds(spec), spec).toBe(false);
    }
  });

  it('labels and colours every level', () => {
    expect(EVTX_LEVEL_ORDER.map(level => evtxLevelLabel(level))).toEqual([
      '严重', '错误', '警告', '信息', '详细', '审核成功', '审核失败', '其他',
    ]);
    expect(evtxLevelTone('information')).toBeNull();
    expect(evtxLevelTone('auditFailure')).toBe('var(--sev-critical-fg)');
  });

  it('shortens times to milliseconds', () => {
    expect(evtxTimeText('2024-04-28T08:30:12.3456789Z')).toBe('2024-04-28 08:30:12.345');
    expect(evtxTimeText(null)).toBe('—');
  });
});
