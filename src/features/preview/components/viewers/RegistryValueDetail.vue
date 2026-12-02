<template>
  <section class="value-detail" :aria-label="tr('值详情')">
    <PreviewState v-if="loading" tone="loading" :title="tr('加载中…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('读取值失败')" :description="error" mono-description />
    <template v-else-if="detail">
      <header class="value-head">
        <span class="value-name mono" :class="{ deleted: detail.deleted }">{{ registryValueName(detail.name, tr) }}</span>
        <span v-if="detail.deleted" class="ui-badge sm danger">{{ tr("已删除") }}</span>
        <span class="ui-badge sm mono">{{ detail.type_name }}</span>
        <span class="value-size mono">{{ formatBinaryBytes(detail.size, 0) }}</span>
        <button type="button" class="ui-icon-btn sm" :title="tr('复制数据')" :aria-label="tr('复制数据')" @click="copyData"><Copy :size="14" /></button>
      </header>
      <div class="value-body">
        <ol v-if="detail.strings" class="value-strings mono">
          <li v-for="(text, index) in detail.strings" :key="index">{{ text }}</li>
        </ol>
        <pre v-else-if="detail.text !== null" class="value-text mono">{{ detail.text }}</pre>
        <div v-if="lines.length" class="hex-dump mono">
          <div v-for="line in lines" :key="line.offset" class="hex-line">
            <span class="hex-offset">{{ line.offset }}</span><span class="hex-bytes">{{ line.bytes }}</span><span class="hex-text">{{ line.text }}</span>
          </div>
        </div>
        <p v-if="shownBytes < detail.size" class="value-note mono">
          {{ tr("仅显示前 {0}", { 0: formatBinaryBytes(shownBytes, 0) }) }}
        </p>
      </div>
    </template>
  </section>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Full registry value data as a string, multi-string, or number, with its original bytes in hex.
import { computed, ref, watch } from 'vue';
import { CircleAlert, Copy } from 'lucide-vue-next';
import { copyText } from '../../../../composables/clipboard';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import { fsRegistryValue, type RegistryKeyAddress, type RegistryValueDetail } from '../../../../lib/ipc/registry';
import { formatBinaryBytes } from '../../../../utils/format';
import { hexDumpLines, registryValueName } from '../../model/registryTree';
import PreviewState from '../PreviewState.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  parentId: NodeId | null;
  address: RegistryKeyAddress;
  index: number;
}>();

/** Bytes the hex dump shows. */
const DUMP_BYTES = 4096;

const detail = ref<RegistryValueDetail | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);
let sequence = 0;

const lines = computed(() => hexDumpLines(detail.value?.hex ?? '', DUMP_BYTES));
const shownBytes = computed(() => Math.min(Math.floor((detail.value?.hex.length ?? 0) / 2), DUMP_BYTES));

function copyData() {
  const value = detail.value;
  if (!value) return;
  const text = value.strings?.join('\n') ?? value.text ?? value.hex;
  void copyText(text, tr('值数据'));
}

async function load() {
  const current = ++sequence;
  loading.value = true;
  error.value = null;
  try {
    const loaded = await fsRegistryValue({
      imageId: props.imageId, nodeId: props.nodeId, parentId: props.parentId, address: props.address, index: props.index,
    });
    if (current === sequence) detail.value = loaded;
  } catch (err) {
    if (current === sequence) {
      detail.value = null;
      error.value = String(err);
    }
  } finally {
    if (current === sequence) loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId, props.address, props.index], load, { immediate: true });
</script>

<style scoped>
.value-detail {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--surface-secondary);
}

.value-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
  padding: 8px 12px;
  border-bottom: 1px solid var(--border-color);
}

.value-name {
  min-width: 0;
  overflow: hidden;
  color: var(--text-primary);
  font-size: 12px;
  font-weight: 600;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.value-name.deleted {
  color: var(--sev-critical-fg);
  text-decoration: line-through;
}

.value-size {
  flex: 1;
  color: var(--text-secondary);
  font-size: 11px;
}

.value-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 10px 12px;
}

.value-strings,
.value-text {
  margin: 0 0 10px;
  color: var(--text-primary);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.value-strings {
  padding-left: 28px;
}

.hex-dump {
  font-size: 12px;
  line-height: 1.6;
  white-space: pre;
}

.hex-line {
  display: flex;
  gap: 16px;
}

.hex-offset,
.hex-text {
  color: var(--text-secondary);
}

.hex-bytes {
  min-width: 47ch;
  color: var(--text-primary);
}

.value-note {
  margin: 8px 0 0;
  color: var(--text-secondary);
  font-size: 11px;
}
</style>
