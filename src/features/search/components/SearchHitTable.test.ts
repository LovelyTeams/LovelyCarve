// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, type App } from 'vue';
import SearchHitTable from './SearchHitTable.vue';
import type { GlobalSearchHit } from '../../../lib/ipc/search';

const hit = (seq: number, context: string, overrides: Partial<GlobalSearchHit> = {}): GlobalSearchHit => ({
  hit_seq: seq, node_id: `ext4:part:0:${seq}`, volume_key: 'part:0', file_path: `part:0:/etc/file${seq}`,
  file_name: `file${seq}`, file_size: 128, file_offset: 6, match_len: 4, encoding: 'ASCII', pattern: 'pass',
  pattern_kind: 'keyword', match_count: 1, context_preview: context, context_full: context, md5: '', sha256: '',
  source_kind: 'file', ...overrides,
});

let app: App | null = null;
afterEach(() => {
  app?.unmount();
  app = null;
  document.body.replaceChildren();
});

async function mount(hits: GlobalSearchHit[]) {
  const events = { select: vi.fn(), open: vi.fn() };
  const host = document.createElement('div');
  document.body.append(host);
  app = createApp({
    render: () => h(SearchHitTable, {
      hits, hitsTotal: hits.length, loadingHits: false, selectedRunning: false, filterKeyword: '', readError: '',
      selectedHitSeq: null, contextKey: 'disk:search', onSelect: events.select, onOpen: events.open,
    }),
  });
  app.mount(host);
  for (let index = 0; index < 4; index++) await nextTick();
  return { host, events };
}
const menuItem = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role^=menuitem]')]
  .find(item => item.querySelector('.ui-context-menu-text')?.textContent === label);

it('lists hits without a locate column', async () => {
  const { host } = await mount([hit(0, 'x pass y')]);
  expect([...host.querySelectorAll('thead th')].map(header => header.textContent)).toEqual(['文件', '路径 / 来源', '命中内容']);
  expect(host.querySelector('tbody tr[tabindex] .locate-link')).toBeNull();
});

it('opens only the menu on right-click; the menu shows details and locates the source file', async () => {
  const { host, events } = await mount([hit(0, 'x pass y'), hit(1, 'pass')]);
  const row = host.querySelectorAll<HTMLElement>('tbody tr[tabindex]')[1];
  row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 40 }));
  await nextTick();
  await nextTick();
  expect(events.select).not.toHaveBeenCalled();
  expect(menuItem('查看详情')).toBeDefined();
  menuItem('定位源文件')!.click();
  await nextTick();
  expect(events.open).toHaveBeenCalledWith(expect.objectContaining({ hit_seq: 1 }));

  row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 40 }));
  await nextTick();
  await nextTick();
  menuItem('查看详情')!.click();
  await nextTick();
  expect(events.select).toHaveBeenCalledWith(1);
});

it('splits each context around the match nearest its hit', async () => {
  const { host } = await mount([hit(0, 'pass: pass word', { file_offset: 6 })]);
  const cell = host.querySelector('.context-preview')!;
  expect(cell.querySelector('.context-side.before')?.textContent).toBe('pass: ');
  expect(cell.querySelector('.context-anchor')?.textContent).toBe('pass');
  expect(cell.querySelector('.context-side.after')?.textContent).toBe(' word');
  expect(cell.querySelector('.context-side.before mark')?.textContent).toBe('pass');
});
