// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, type App } from 'vue';
import type { PlistNode, PlistReport } from '../../../../lib/ipc/plist';
import PlistViewer from './PlistViewer.vue';

const mocks = vi.hoisted(() => ({ preview: vi.fn() }));
vi.mock('../../../../lib/ipc/plist', () => ({ fsPlistPreview: mocks.preview }));

let app: App | null = null;
let host: HTMLDivElement;

async function settle(wait = 0) {
  for (let i = 0; i < 10; i++) await nextTick();
  await new Promise(resolve => setTimeout(resolve, wait));
  for (let i = 0; i < 4; i++) await nextTick();
}

function node(key: string, kind: PlistNode['kind'], value = '', children: PlistNode[] = []): PlistNode {
  return { key, kind, value, size: children.length, children };
}

const report: PlistReport = {
  encoding: 'binary', file_size: 512, nodes: 6, truncated: false,
  root: node('', 'dictionary', '', [
    node('$archiver', 'string', 'NSKeyedArchiver'),
    node('$objects', 'array', '', [node('0', 'string', '$null'), node('1', 'string', 'Alice')]),
  ]),
  archive: node('$top', 'dictionary', '', [node('root', 'string', 'Alice')]),
};

beforeEach(() => {
  vi.resetAllMocks();
  mocks.preview.mockResolvedValue(report);
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  app?.unmount();
  app = null;
  host.remove();
});

async function mount() {
  app = createApp({ render: () => h(PlistViewer, { imageId: 'img-1', nodeId: 'node-plist' }) });
  app.mount(host);
  await settle();
}

const keys = () => [...host.querySelectorAll('.plist-table tbody .key-text')].map(cell => cell.textContent);

describe('PlistViewer', () => {
  it('shows the tree, filters it and switches to the unarchived graph', async () => {
    await mount();
    expect(mocks.preview).toHaveBeenCalledExactlyOnceWith({ imageId: 'img-1', nodeId: 'node-plist' });
    expect(keys()).toEqual(['根', '$archiver', '$objects']);

    host.querySelectorAll<HTMLButtonElement>('.plist-toolbar .ui-toolbar-actions .ui-btn')[0].click();
    await settle();
    expect(keys()).toEqual(['根', '$archiver', '$objects', '0', '1']);

    const filter = host.querySelector<HTMLInputElement>('.plist-filter input')!;
    filter.value = 'alice';
    filter.dispatchEvent(new Event('input'));
    await settle(200);
    expect(keys()).toEqual(['根', '$objects', '1']);

    filter.value = '';
    filter.dispatchEvent(new Event('input'));
    await settle(200);
    host.querySelectorAll<HTMLButtonElement>('.ui-seg-item')[1].click();
    await settle();
    expect(keys()).toEqual(['$top', 'root']);
  });

  it('reports a file the backend cannot parse', async () => {
    mocks.preview.mockRejectedValue('不是属性列表');
    await mount();
    expect(host.querySelector('.preview-state.error .state-title')?.textContent).toBe('无法解析属性列表');
  });
});
