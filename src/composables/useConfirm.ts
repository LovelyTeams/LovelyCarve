
import { tr } from './useLocale';
// Promise-based custom confirm dialog.
//
// Replaces `window.confirm()` — which in Tauri's webview is either
// silently no-op or blocking the renderer thread, depending on platform.
// All callers `await confirm(opts)` and receive a boolean. Wired through
// a module-level singleton so the dialog state is reachable from any
// component without prop-drilling; mounted by `<ConfirmDialogHost />`
// in the App root.
//
// Why not a stack: at most one confirm should be open at a time —
// stacking them is bad UX (which one is the "current" question?) and
// the previous request's promise would dangle. If a second `confirm()`
// fires while one is already showing, we resolve the prior one to
// `false` (cancel) and replace it. Cheap and predictable.

import { ref, readonly } from 'vue';

export interface ConfirmOptions {
  /** Bold heading row of the dialog. */
  title: string;
  /** Body text. Plain string; rendered as-is (no v-html). */
  message: string;
  /** Defaults to "Confirm". Name the action and its object ("Delete case"), not "OK". */
  confirmText?: string;
  /** Defaults to "Cancel". */
  cancelText?: string;
  /**
   * Show a red confirmation button and alert icon for destructive actions such as deleting,
   * clearing, or discarding edits. Focus then starts on Cancel, so Enter never confirms by default.
   */
  danger?: boolean;
  /** Optional checkbox for one-off preferences such as "don't ask again". */
  checkbox?: {
    label: string;
    initialChecked?: boolean;
  };
  /**
   * Text the user must type before the confirm button enables, such as a case number. Reserve it
   * for irreversible actions on a whole case; matching follows `typedTextMatches`.
   */
  typeToConfirm?: string;
}

export interface ConfirmResult {
  confirmed: boolean;
  checkboxChecked: boolean;
}

interface ActiveConfirm extends Required<Omit<ConfirmOptions, 'danger' | 'checkbox' | 'typeToConfirm'>> {
  danger: boolean;
  checkbox: NonNullable<ConfirmOptions['checkbox']> | null;
  checkboxChecked: boolean;
  /** Text the confirm button waits for, or `null` when it needs none. */
  typeToConfirm: string | null;
  typedText: string;
  /** Resolver bound at `confirm()` call time so the caller's await
   *  fires when the user clicks a button or presses Esc. */
  resolve: (result: ConfirmResult) => void;
}

const active = ref<ActiveConfirm | null>(null);

/**
 * Whether `typed` matches the text a confirmation asks for. Surrounding whitespace, letter case
 * and full-width forms are ignored, so the same characters typed through an IME still match.
 */
export function typedTextMatches(typed: string, expected: string): boolean {
  const normalize = (text: string) => text.normalize('NFKC').trim().toLowerCase();
  return normalize(typed) === normalize(expected);
}

/**
 * Open a custom confirmation dialog. Resolve `true` for confirmation and `false` for Cancel, Esc,
 * an overlay click, or a new confirmation that replaces it.
 *
 * Usage:
 *     if (await confirm({ title: 'Delete', message: '...', danger: true })) {
 *       doDelete();
 *     }
 */
function openConfirm(opts: ConfirmOptions): Promise<ConfirmResult> {
  // If something is already pending, resolve it `false` first so the
  // prior caller doesn't hang forever and so we never have two dialogs
  // visible at once.
  if (active.value) {
    active.value.resolve({ confirmed: false, checkboxChecked: active.value.checkboxChecked });
    active.value = null;
  }
  return new Promise<ConfirmResult>((resolve) => {
    active.value = {
      title: opts.title,
      message: opts.message,
      confirmText: opts.confirmText ?? tr("确认"),
      cancelText: opts.cancelText ?? tr("取消"),
      danger: Boolean(opts.danger),
      checkbox: opts.checkbox ?? null,
      checkboxChecked: Boolean(opts.checkbox?.initialChecked),
      typeToConfirm: opts.typeToConfirm?.trim() ? opts.typeToConfirm : null,
      typedText: '',
      resolve,
    };
  });
}

export function confirm(opts: ConfirmOptions): Promise<boolean> {
  return openConfirm(opts).then((result) => result.confirmed);
}

export function confirmWithResult(opts: ConfirmOptions): Promise<ConfirmResult> {
  return openConfirm(opts);
}

/** Whether the active confirmation may be accepted: its typed text, if any, matches. */
function confirmReady(confirmation: ActiveConfirm): boolean {
  return confirmation.typeToConfirm === null || typedTextMatches(confirmation.typedText, confirmation.typeToConfirm);
}

/** Resolve the active confirm with the given choice and clear state.
 *  Intended for `<ConfirmDialogHost>` to call from its button handlers. */
function resolveActive(ok: boolean) {
  const a = active.value;
  if (!a || (ok && !confirmReady(a))) return;
  active.value = null;
  a.resolve({ confirmed: ok, checkboxChecked: a.checkboxChecked });
}

function setCheckboxChecked(checked: boolean) {
  if (active.value?.checkbox) active.value.checkboxChecked = checked;
}

function setTypedText(text: string) {
  if (active.value) active.value.typedText = text;
}

export function useConfirmHost() {
  return {
    active: readonly(active),
    confirmReady: () => active.value !== null && confirmReady(active.value),
    onConfirm: () => resolveActive(true),
    onCancel: () => resolveActive(false),
    setCheckboxChecked,
    setTypedText,
  };
}
