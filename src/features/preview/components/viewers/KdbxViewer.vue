<template>
  <div class="kdbx-viewer">
    <PreviewState v-if="headerLoading" tone="loading" :title="tr('正在读取 KDBX 头部…')" />
    <PreviewState v-else-if="headerError" tone="error" :icon="CircleAlert" :title="tr('无法读取 KDBX 数据库')" :description="headerError" mono-description />
    <KdbxDatabaseView v-else-if="database" :key="nodeId" :database="database" :credentials="sessionCredentials"
      :image-id="imageId" :node-id="nodeId" @lock="lock" />
    <KdbxUnlockForm v-else-if="header" :key="nodeId" :header="header" :image-id="imageId" :node-id="nodeId"
      :parent-id="parentId ?? null" :unlocking="unlocking" :error="unlockError" @unlock="unlock" />
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native KeePass KDBX preview. Inspect the outer header before decrypting with a password, keyfile,
// or transformed key. After unlocking, browse groups, entries, history, attachments, and database
// metadata.
import { ref, watch } from 'vue';
import { CircleAlert } from 'lucide-vue-next';
import { IpcCommandError } from '../../../../lib/ipc/client';
import { fsKdbxHeader, fsKdbxOpen, type KdbxCredentials, type KdbxDatabase, type KdbxHeader } from '../../../../lib/ipc/kdbx';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import PreviewState from '../PreviewState.vue';
import KdbxDatabaseView from './KdbxDatabaseView.vue';
import KdbxUnlockForm, { type KdbxUnlockError } from './KdbxUnlockForm.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  /** Directory containing the database provides candidates for a sibling keyfile. */
  parentId?: NodeId | null;
}>();

const header = ref<KdbxHeader | null>(null);
const headerLoading = ref(false);
const headerError = ref<string | null>(null);
const database = ref<KdbxDatabase | null>(null);
// Read decrypted attachments with the transformed key. Drop the password and reuse the key
// derivation result.
const sessionCredentials = ref<KdbxCredentials>({});
const unlocking = ref(false);
const unlockError = ref<KdbxUnlockError | null>(null);
let sequence = 0;

async function loadHeader() {
  const current = ++sequence;
  header.value = null;
  database.value = null;
  sessionCredentials.value = {};
  headerError.value = null;
  unlockError.value = null;
  unlocking.value = false;
  headerLoading.value = true;
  try {
    const result = await fsKdbxHeader({ imageId: props.imageId, nodeId: props.nodeId });
    if (current === sequence) header.value = result;
  } catch (error) {
    if (current === sequence) headerError.value = String(error);
  } finally {
    if (current === sequence) headerLoading.value = false;
  }
}

async function unlock(credentials: KdbxCredentials) {
  const current = sequence;
  unlocking.value = true;
  unlockError.value = null;
  try {
    const result = await fsKdbxOpen({ imageId: props.imageId, nodeId: props.nodeId, credentials });
    if (current !== sequence) return;
    database.value = result;
    sessionCredentials.value = { transformedKey: result.transformed_key };
  } catch (error) {
    if (current !== sequence) return;
    unlockError.value = {
      message: String(error),
      credentials: error instanceof IpcCommandError && error.code === 'invalidInput',
    };
  } finally {
    if (current === sequence) unlocking.value = false;
  }
}

function lock() {
  database.value = null;
  sessionCredentials.value = {};
  unlockError.value = null;
}

watch(() => [props.imageId, props.nodeId], loadHeader, { immediate: true });
</script>

<style scoped>
.kdbx-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}
</style>
