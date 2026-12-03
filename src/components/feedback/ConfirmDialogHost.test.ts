// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, ref, type App } from 'vue';
import ConfirmDialogHost from './ConfirmDialogHost.vue';
import { confirm, typedTextMatches, useConfirmHost, type ConfirmOptions } from '../../composables/useConfirm';

let app: App;
let host: HTMLElement;
/** Disables the opener, as callers do that mark their action pending before they ask. */
const pending = ref(false);

async function settle() {
  for (let index = 0; index < 4; index++) await nextTick();
}

/** The open dialog; a closed one may still be leaving through its transition. */
function dialog() {
  return [...document.querySelectorAll<HTMLElement>('.confirm-modal')].at(-1)!;
}

function button(label: string) {
  return [...dialog().querySelectorAll<HTMLButtonElement>('button')].find(element => element.textContent === label)!;
}

function press(target: Element, key: string, init: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  return event;
}

/** Open a confirmation from the opener button and record how it settles. */
async function ask(options: Partial<ConfirmOptions> = {}) {
  const opener = host.querySelector<HTMLButtonElement>('#opener')!;
  opener.focus();
  const outcome: { value: boolean | null } = { value: null };
  void confirm({ title: '删除案件', message: '此操作不可恢复。', confirmText: '删除案件', danger: true, ...options })
    .then(value => { outcome.value = value; });
  await settle();
  return { opener, outcome };
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  pending.value = false;
  app = createApp({ render: () => [h('button', { id: 'opener', disabled: pending.value }, '删除'), h(ConfirmDialogHost)] });
  app.mount(host);
});

afterEach(() => {
  useConfirmHost().onCancel();
  app.unmount();
  host.remove();
  document.querySelectorAll('.confirm-overlay').forEach(overlay => overlay.remove());
});

describe('confirm dialog keyboard safety', () => {
  it('starts a destructive confirmation on Cancel and returns focus to the opener', async () => {
    const { opener, outcome } = await ask();
    expect(document.activeElement).toBe(button('取消'));
    button('取消').click(); await settle();
    expect(outcome.value).toBe(false);
    expect(document.activeElement).toBe(opener);
  });

  it('returns focus to an opener that its caller disables until the answer arrives', async () => {
    const opener = host.querySelector<HTMLButtonElement>('#opener')!;
    opener.focus();
    const run = async () => {
      pending.value = true;
      try { await confirm({ title: '删除任务', message: '将删除该任务及其分析结果。', danger: true }); }
      finally { pending.value = false; }
    };
    const running = run(); await settle();
    expect([opener.disabled, document.activeElement]).toEqual([true, button('取消')]);
    button('取消').click(); await running;
    await vi.waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it('never turns Enter on Cancel or on the page into a confirmation', async () => {
    const { outcome } = await ask();
    button('取消').focus();
    press(button('取消'), 'Enter'); await settle();
    press(document.body, 'Enter'); await settle();
    expect(outcome.value).toBeNull();
  });

  it('starts other confirmations on the confirm button', async () => {
    const { outcome } = await ask({ danger: false, confirmText: '重新分析' });
    expect(document.activeElement).toBe(button('重新分析'));
    button('重新分析').click(); await settle();
    expect(outcome.value).toBe(true);
  });

  it('swallows a held Enter so it cannot press the button focus moved to', async () => {
    const { outcome } = await ask({ danger: false, confirmText: '重新分析' });
    expect(press(button('重新分析'), 'Enter', { repeat: true }).defaultPrevented).toBe(true);
    expect(press(button('重新分析'), 'Enter').defaultPrevented).toBe(false);
    await settle();
    expect(outcome.value).toBeNull();
  });

  it('keeps Tab inside the dialog and cancels on Escape', async () => {
    const { outcome } = await ask();
    press(document.activeElement!, 'Tab');
    expect(document.activeElement).toBe(button('删除案件'));
    press(document.activeElement!, 'Tab');
    expect(document.activeElement).toBe(button('取消'));
    press(document.activeElement!, 'Tab', { shiftKey: true });
    expect(document.activeElement).toBe(button('删除案件'));

    press(document.activeElement!, 'Escape'); await settle();
    expect(outcome.value).toBe(false);
  });

  it('names the dialog and its consequence for assistive technology', async () => {
    await ask();
    const element = dialog();
    expect(element.getAttribute('role')).toBe('alertdialog');
    expect(document.getElementById(element.getAttribute('aria-labelledby')!)?.textContent).toBe('删除案件');
    expect(document.getElementById(element.getAttribute('aria-describedby')!)?.textContent).toBe('此操作不可恢复。');
  });
});

describe('typed confirmation', () => {
  it('enables the confirm button only once the text matches, also when typed full-width', async () => {
    const { outcome } = await ask({ typeToConfirm: 'CASE-001' });
    const field = dialog().querySelector<HTMLInputElement>('input')!;
    expect(document.activeElement).toBe(field);
    expect(dialog().querySelector('label')?.textContent).toBe('输入「CASE-001」以确认');
    expect(button('删除案件').disabled).toBe(true);

    field.value = 'CASE-002'; field.dispatchEvent(new Event('input')); await settle();
    expect(button('删除案件').disabled).toBe(true);
    press(field, 'Enter'); await settle();
    expect(outcome.value).toBeNull();

    field.value = ' ｃａｓｅ－００１ '; field.dispatchEvent(new Event('input')); await settle();
    expect(button('删除案件').disabled).toBe(false);
    press(field, 'Enter', { isComposing: true }); await settle();
    expect(outcome.value).toBeNull();
    press(field, 'Enter'); await settle();
    expect(outcome.value).toBe(true);
  });

  it('ignores surrounding space, letter case and full-width forms only', () => {
    expect([
      typedTextMatches(' CASE-001 ', 'CASE-001'),
      typedTextMatches('case-001', 'CASE-001'),
      typedTextMatches('ＣＡＳＥ－００１', 'CASE-001'),
      typedTextMatches('CASE 001', 'CASE-001'),
      typedTextMatches('CASE-0011', 'CASE-001'),
    ]).toEqual([true, true, true, false, false]);
  });
});
