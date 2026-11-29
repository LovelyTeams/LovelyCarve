// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, type App } from 'vue';
import type { RegistryDigest, RegistryKeyView, RegistrySubkey } from '../../../../lib/ipc/registry';
import RegistryViewer from './RegistryViewer.vue';

const mocks = vi.hoisted(() => ({ preview: vi.fn(), key: vi.fn(), value: vi.fn(), search: vi.fn() }));
vi.mock('../../../../lib/ipc/registry', () => ({
  fsRegistryPreview: mocks.preview, fsRegistryKey: mocks.key, fsRegistryValue: mocks.value, fsRegistrySearch: mocks.search,
}));
vi.mock('../../../../composables/clipboard', () => ({ copyText: vi.fn() }));

let app: App | null = null;
let host: HTMLDivElement;

async function settle() {
  for (let i = 0; i < 10; i++) await nextTick();
  await new Promise(resolve => setTimeout(resolve, 0));
  for (let i = 0; i < 4; i++) await nextTick();
}

function subkey(path: string, subkeys = 0, values = 0): RegistrySubkey {
  return { name: path.split('\\').pop() ?? path, address: { kind: 'key', path }, last_written: null, subkeys, values, deleted: false, location: null };
}

const evil: RegistrySubkey = {
  name: 'Evil', address: { kind: 'deleted', parent: '', offset: 4664 }, last_written: null, subkeys: 0, values: 1, deleted: true, location: 'Software',
};

const root: RegistryKeyView = {
  address: { kind: 'key', path: '' }, name: 'ROOT', path: '', last_written: '2024-04-28T08:30:12.3456789Z', deleted: false, location: null,
  subkeys: [subkey('Software', 1, 5), subkey('System')], subkeys_truncated: false, values: [],
};

const digest: RegistryDigest = {
  file_size: 8192, version: '1.5', file_name: '\\??\\C:\\Fixture\\TEST.DAT', root_name: 'ROOT', last_written: root.last_written,
  primary_sequence: 2, secondary_sequence: 2, dirty: false, checksum_ok: true, transaction_logs: ['TEST.DAT.LOG1'],
  deleted_keys: [evil], deleted_keys_truncated: false, deleted_values: 2, warnings: [], root,
};

const software: RegistryKeyView = {
  address: { kind: 'key', path: 'Software' }, name: 'Software', path: 'Software', last_written: null, deleted: false, location: null,
  subkeys: [subkey('Software\\Tools')], subkeys_truncated: false,
  values: [
    { index: 0, name: 'Path', type_name: 'REG_SZ', size: 32, data: 'C:\\Tools\\nc.exe', deleted: false },
    { index: 1, name: '', type_name: 'REG_SZ', size: 16, data: 'default', deleted: false },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  mocks.preview.mockResolvedValue(digest);
  mocks.key.mockResolvedValue(software);
  mocks.value.mockResolvedValue({ name: 'Path', type_name: 'REG_SZ', type_code: 1, size: 32, deleted: false, text: 'C:\\Tools\\nc.exe', strings: null, hex: '43003a00', truncated: false });
  mocks.search.mockResolvedValue({
    hits: [{ address: { kind: 'key', path: 'Software' }, path: 'Software', value_name: 'Path', value_index: 0, matched: 'valueData', text: 'C:\\Tools\\nc.exe', deleted: false }],
    truncated: false, incomplete: false, keys: 4,
  });
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  app?.unmount();
  app = null;
  host.remove();
});

async function mount() {
  app = createApp({ render: () => h(RegistryViewer, { imageId: 'img-1', nodeId: 'node-hive', parentId: 'dir-config' }) });
  app.mount(host);
  await settle();
}

const treeNames = () => [...host.querySelectorAll('.tree-row .tree-name')].map(name => name.textContent);
const hive = { imageId: 'img-1', nodeId: 'node-hive', parentId: 'dir-config' };

describe('RegistryViewer', () => {
  it('opens on the root with the recovered cells beside it', async () => {
    await mount();
    expect(mocks.preview).toHaveBeenCalledExactlyOnceWith(hive);
    expect(treeNames()).toEqual(['ROOT', 'Software', 'System', '已删除的键', '已删除的值']);
    expect(host.querySelector('.key-path')?.textContent).toBe('ROOT');
    expect(host.querySelector('.empty-cell')?.textContent).toBe('没有值');
    expect(mocks.key).not.toHaveBeenCalled();
  });

  it('lists a key and shows a value in full', async () => {
    await mount();
    host.querySelectorAll<HTMLElement>('.tree-row')[1].click();
    await settle();
    expect(mocks.key).toHaveBeenCalledExactlyOnceWith({ ...hive, address: { kind: 'key', path: 'Software' } });
    expect(host.querySelector('.key-path')?.textContent).toBe('ROOT\\Software');
    const names = [...host.querySelectorAll('.values-table tbody tr td:first-child')].map(cell => cell.textContent?.trim());
    expect(names).toEqual(['Path', '（默认）']);

    host.querySelector<HTMLElement>('.values-table tbody tr')!.click();
    await settle();
    expect(mocks.value).toHaveBeenCalledExactlyOnceWith({ ...hive, address: { kind: 'key', path: 'Software' }, index: 0 });
    expect(host.querySelector('.value-text')?.textContent).toBe('C:\\Tools\\nc.exe');
    expect(host.querySelector('.hex-line .hex-text')?.textContent).toBe('C.:.');
  });

  it('searches the hive and opens a hit', async () => {
    await mount();
    const input = host.querySelector<HTMLInputElement>('.registry-search input')!;
    input.value = 'nc.exe';
    input.dispatchEvent(new Event('input'));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
    await settle();
    expect(mocks.search).toHaveBeenCalledExactlyOnceWith({ ...hive, query: 'nc.exe' });
    expect(host.querySelector('.hit-path')?.textContent).toBe('Software');
    expect(host.querySelector('.tree-row')).toBeNull();

    host.querySelector<HTMLButtonElement>('.hit-row')!.click();
    await settle();
    expect(mocks.key).toHaveBeenCalledWith({ ...hive, address: { kind: 'key', path: 'Software' } });
    expect(mocks.value).toHaveBeenCalledWith({ ...hive, address: { kind: 'key', path: 'Software' }, index: 0 });
  });
});
