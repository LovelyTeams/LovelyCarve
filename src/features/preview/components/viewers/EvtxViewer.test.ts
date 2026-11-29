// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, type App } from 'vue';
import type { EvtxDigest, EvtxEvent, EvtxPage } from '../../../../lib/ipc/evtx';
import EvtxViewer from './EvtxViewer.vue';

const mocks = vi.hoisted(() => ({ preview: vi.fn(), records: vi.fn(), event: vi.fn() }));
vi.mock('../../../../lib/ipc/evtx', () => ({
  fsEvtxPreview: mocks.preview, fsEvtxRecords: mocks.records, fsEvtxEvent: mocks.event,
}));

let app: App | null = null;
let host: HTMLDivElement;

async function settle() {
  for (let i = 0; i < 10; i++) await nextTick();
  await new Promise(resolve => setTimeout(resolve, 0));
  for (let i = 0; i < 4; i++) await nextTick();
}

const digest: EvtxDigest = {
  file_size: 69632, version: '3.2', dirty: true, full: false, header_checksum_ok: true, header_chunks: 1, chunks: 1,
  next_record_id: 3, records: 2, recovered: 1, failed: 0, first_time: '2024-04-28T08:30:12.3456789Z', last_time: '2024-04-28T08:31:00.0000000Z',
  channels: ['Security'], computers: ['WS01'], providers: [{ name: 'Microsoft-Windows-Security-Auditing', count: 2 }],
  levels: [{ level: 'auditSuccess', count: 1 }, { level: 'auditFailure', count: 1 }], event_ids: [{ event_id: 4624, count: 1 }, { event_id: 4625, count: 1 }],
  warnings: [], warning_count: 0,
};

const page: EvtxPage = {
  total: 2, offset: 0,
  rows: [
    { index: 1, record_id: 2, time: '2024-04-28T08:31:00.0000000Z', level: 0, level_class: 'auditFailure', event_id: 4625, provider: 'Microsoft-Windows-Security-Auditing', summary: 'TargetUserName=admin', recovered: false, unreadable: false },
    { index: 0, record_id: 1, time: '2024-04-28T08:30:12.3456789Z', level: 0, level_class: 'auditSuccess', event_id: 4624, provider: 'Microsoft-Windows-Security-Auditing', summary: 'TargetUserName=alice', recovered: true, unreadable: false },
  ],
};

const event: EvtxEvent = {
  index: 1, record_id: 2, chunk: 1, file_offset: 4608, time: page.rows[0].time, recovered: false,
  system: [{ name: 'Provider.Name', value: 'Microsoft-Windows-Security-Auditing' }, { name: 'EventID', value: '4625' }],
  data_section: 'EventData', data: [{ name: 'TargetUserName', value: 'admin' }], message: null, xml: '<Event/>',
};

beforeEach(() => {
  vi.resetAllMocks();
  mocks.preview.mockResolvedValue(digest);
  mocks.records.mockResolvedValue(page);
  mocks.event.mockResolvedValue(event);
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  app?.unmount();
  app = null;
  host.remove();
});

async function mount() {
  app = createApp({ render: () => h(EvtxViewer, { imageId: 'img-1', nodeId: 'node-evtx' }) });
  app.mount(host);
  await settle();
}

const rowTexts = () => [...host.querySelectorAll('.evtx-table tbody tr:not(.virtual-spacer)')]
  .map(row => [...row.querySelectorAll('td')].map(cell => cell.textContent?.trim()));

describe('EvtxViewer', () => {
  it('lists the newest events first and shows the log state', async () => {
    await mount();
    expect(mocks.preview).toHaveBeenCalledExactlyOnceWith({ imageId: 'img-1', nodeId: 'node-evtx' });
    expect(mocks.records).toHaveBeenCalledExactlyOnceWith({
      imageId: 'img-1', nodeId: 'node-evtx', offset: 0, limit: 200,
      query: { levels: [], eventIds: '', provider: null, text: '', order: 'newest' },
    });
    expect(rowTexts()).toEqual([
      ['2024-04-28 08:31:00.000', '审核失败', '4625', 'Microsoft-Windows-Security-Auditing', 'TargetUserName=admin'],
      ['2024-04-28 08:30:12.345', '审核成功', '4624', 'Microsoft-Windows-Security-Auditing', '已恢复 TargetUserName=alice'],
    ]);
    expect([...host.querySelectorAll('.level-chip')].map(chip => chip.textContent?.replace(/\s+/g, ' ').trim())).toEqual(['审核成功 1', '审核失败 1']);
  });

  it('filters by level, refuses malformed event IDs and opens an event', async () => {
    await mount();
    host.querySelectorAll<HTMLButtonElement>('.level-chip')[1].click();
    await settle();
    expect(mocks.records).toHaveBeenLastCalledWith(expect.objectContaining({
      query: expect.objectContaining({ levels: ['auditFailure'] }),
    }));

    const calls = mocks.records.mock.calls.length;
    const ids = host.querySelector<HTMLInputElement>('.filter-ids')!;
    ids.value = '4624-';
    ids.dispatchEvent(new Event('input'));
    await settle();
    expect(ids.getAttribute('aria-invalid')).toBe('true');
    expect(host.querySelector('.filter-error')).not.toBeNull();
    expect(mocks.records.mock.calls.length).toBe(calls);

    host.querySelector<HTMLElement>('.evtx-table tbody tr:not(.virtual-spacer)')!.click();
    await settle();
    expect(mocks.event).toHaveBeenCalledExactlyOnceWith({ imageId: 'img-1', nodeId: 'node-evtx', index: 1 });
    expect(host.querySelector('.detail-title')?.textContent).toBe('事件 4625');
    expect(host.querySelector('.field-table')?.textContent).toContain('TargetUserName');
  });

  it('reports a log the backend cannot read', async () => {
    mocks.preview.mockRejectedValue('不是 Windows 事件日志（EVTX）');
    await mount();
    expect(host.querySelector('.preview-state.error .state-title')?.textContent).toBe('无法读取事件日志');
    expect(mocks.records).not.toHaveBeenCalled();
  });
});
