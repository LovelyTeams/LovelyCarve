// @vitest-environment happy-dom
import { afterEach, expect, it } from 'vitest';
import { createApp, h, nextTick, type App } from 'vue';
import DetailDock from './DetailDock.vue';

let app: App | null = null;
afterEach(() => {
  app?.unmount();
  app = null;
  document.body.replaceChildren();
  localStorage.clear();
});

it('sizes a dock below the table by its height and restores the default', async () => {
  const host = document.createElement('div');
  document.body.append(host);
  app = createApp({ render: () => h(DetailDock, { label: '文件详情', title: 'a.txt', closeLabel: '关闭', placement: 'bottom' }) });
  app.mount(host);
  await nextTick();
  const dock = host.querySelector<HTMLElement>('.detail-dock')!;
  const divider = host.querySelector<HTMLElement>('[role="separator"]')!;
  expect(dock.classList.contains('bottom')).toBe(true);
  expect(divider.getAttribute('aria-orientation')).toBe('horizontal');
  expect(dock.style.height).toBe('320px');

  divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
  await nextTick();
  expect(dock.style.height).toBe('344px');
  expect(localStorage.getItem('lovelycarve-detail-height')).toBe('344');
  // The width keys leave a dock below the table alone.
  divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
  await nextTick();
  expect(Number(divider.getAttribute('aria-valuenow'))).toBe(344);

  divider.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  await nextTick();
  await nextTick();
  expect(Number(divider.getAttribute('aria-valuenow'))).toBe(320);
  expect(dock.style.width).toBe('');
});
