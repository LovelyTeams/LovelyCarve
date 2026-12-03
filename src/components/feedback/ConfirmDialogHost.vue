<template>
  <Teleport to="body">
    <Transition name="ui-modal">
      <div
        v-if="active"
        class="ui-modal-overlay confirm-overlay"
        @click.self="onCancel"
      >
        <div
          ref="dialogRef"
          class="ui-modal confirm-modal"
          :class="{ danger: active.danger }"
          :role="active.danger ? 'alertdialog' : 'dialog'"
          aria-modal="true"
          :aria-labelledby="titleId"
          :aria-describedby="messageId"
          tabindex="-1"
          @keydown="onDialogKeydown"
        >
          <div class="confirm-body">
            <span class="ui-modal-icon" :class="{ danger: active.danger }" aria-hidden="true">
              <component :is="active.danger ? AlertTriangle : HelpCircle" :size="18" />
            </span>
            <div class="confirm-copy">
              <h2 :id="titleId" class="confirm-title">{{ active.title }}</h2>
              <p :id="messageId" class="confirm-message">{{ active.message }}</p>
              <div v-if="active.typeToConfirm" class="ui-field confirm-typed">
                <label class="ui-field-label" :for="typedId">{{ tr("输入「{0}」以确认", { 0: active.typeToConfirm }) }}</label>
                <input
                  :id="typedId"
                  ref="typedRef"
                  class="ui-input"
                  type="text"
                  autocomplete="off"
                  spellcheck="false"
                  :value="active.typedText"
                  @input="onTypedInput"
                  @keydown.enter="onTypedEnter"
                />
              </div>
              <label v-if="active.checkbox" class="ui-check confirm-option">
                <input
                  type="checkbox"
                  :checked="active.checkboxChecked"
                  @change="onCheckboxChange"
                />
                <span>{{ active.checkbox.label }}</span>
              </label>
            </div>
          </div>
          <footer class="ui-modal-footer">
            <button
              ref="cancelRef"
              type="button"
              class="ui-btn"
              @click="onCancel"
            >{{ active.cancelText }}</button>
            <button
              ref="confirmRef"
              type="button"
              class="ui-btn"
              :class="active.danger ? 'danger' : 'primary'"
              :disabled="!ready"
              @click="onConfirm"
            >{{ active.confirmText }}</button>
          </footer>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import { AlertTriangle, HelpCircle } from 'lucide-vue-next';
import { useConfirmHost } from '../../composables/useConfirm';
import { tr } from '../../composables/useLocale';

const { active, confirmReady, onConfirm, onCancel, setCheckboxChecked, setTypedText } = useConfirmHost();
const dialogRef = ref<HTMLElement | null>(null);
const cancelRef = ref<HTMLButtonElement | null>(null);
const confirmRef = ref<HTMLButtonElement | null>(null);
const typedRef = ref<HTMLInputElement | null>(null);
const titleId = useId();
const messageId = useId();
const typedId = useId();
const ready = computed(() => confirmReady());

// Focus starts where Enter is safe: on Cancel for a destructive question, so a second or held
// Enter can never confirm it, in the field of a typed confirmation, and on the confirm button
// otherwise (keyboard parity with `window.confirm`).
function initialFocus(): HTMLElement | null {
  if (!active.value) return null;
  if (active.value.typeToConfirm) return typedRef.value;
  return active.value.danger ? cancelRef.value : confirmRef.value;
}

// The element focused before the first of a run of confirmations opened. A replacing confirmation
// keeps it, and closing the last one gives focus back to it.
let opener: HTMLElement | null = null;

// Callers that mark their action pending before they ask keep the opener disabled until their
// `await` continues, which is after this flush: try again then, unless something else took focus.
async function returnFocus(target: HTMLElement, closing: HTMLElement | null) {
  target.focus();
  if (document.activeElement === target) return;
  await new Promise(resolve => setTimeout(resolve));
  const focused = document.activeElement;
  if (!active.value && (focused === document.body || closing?.contains(focused))) target.focus();
}

watch(active, async (current, previous) => {
  if (!current) {
    const target = opener;
    opener = null;
    if (target) await returnFocus(target, dialogRef.value);
    return;
  }
  if (!previous) opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  await nextTick();
  if (active.value === current) initialFocus()?.focus();
});

function onCheckboxChange(event: Event) {
  setCheckboxChecked((event.target as HTMLInputElement).checked);
}

function onTypedInput(event: Event) {
  setTypedText((event.target as HTMLInputElement).value);
}

// Enter in the typed field confirms once the text matches. Enter that commits an IME composition,
// or one repeated by a held key, is not a decision.
function onTypedEnter(event: KeyboardEvent) {
  if (event.isComposing || event.repeat) return;
  event.preventDefault();
  if (ready.value) onConfirm();
}

// Enter activates only the focused button, like any button: nothing here turns it into a
// confirmation. A held Enter is swallowed so it cannot press the button focus just moved to.
// Tab and Shift+Tab cycle through the dialog's controls instead of reaching the page behind.
function onDialogKeydown(event: KeyboardEvent) {
  if (event.key === 'Enter' && event.repeat) {
    event.preventDefault();
    return;
  }
  if (event.key !== 'Tab' || !dialogRef.value) return;
  const controls = [...dialogRef.value.querySelectorAll<HTMLButtonElement | HTMLInputElement>('button, input')]
    .filter(control => !control.disabled);
  if (!controls.length) return;
  event.preventDefault();
  const index = controls.indexOf(document.activeElement as HTMLButtonElement | HTMLInputElement);
  const next = event.shiftKey
    ? controls[index <= 0 ? controls.length - 1 : index - 1]
    : controls[(index + 1) % controls.length];
  next.focus();
}

// Esc cancels wherever focus is; the overlay itself never holds focus.
function onWindowKeydown(event: KeyboardEvent) {
  if (!active.value || event.key !== 'Escape' || event.isComposing) return;
  event.preventDefault();
  onCancel();
}
onMounted(() => window.addEventListener('keydown', onWindowKeydown));
onBeforeUnmount(() => window.removeEventListener('keydown', onWindowKeydown));
</script>

<style scoped>
/* Above every other dialog: confirmations can be raised from inside one. */
.confirm-overlay {
  z-index: 13000;
}

.confirm-modal {
  width: min(440px, 100%);
}

.confirm-body {
  display: flex;
  align-items: flex-start;
  gap: 14px;
  padding: 20px 22px 18px;
}

.confirm-copy {
  flex: 1;
  min-width: 0;
  padding-top: 2px;
}

.confirm-title {
  margin: 0;
  color: var(--text-primary);
  font-size: 15px;
  font-weight: 600;
  line-height: 1.45;
}

.confirm-message {
  margin: 6px 0 0;
  color: var(--text-secondary);
  font-size: 13px;
  line-height: 1.65;
  white-space: pre-wrap;
  word-break: break-word;
}

.confirm-typed {
  margin-top: 12px;
}

.confirm-typed .ui-field-label {
  overflow-wrap: anywhere;
}

.confirm-option {
  margin-top: 12px;
  color: var(--text-secondary);
}

.confirm-option:hover {
  color: var(--text-primary);
}
</style>
