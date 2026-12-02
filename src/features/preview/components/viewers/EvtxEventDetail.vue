<template>
  <section class="evtx-detail" :aria-label="tr('事件详情')">
    <PreviewState v-if="loading" tone="loading" :title="tr('加载中…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('读取事件失败')" :description="error" mono-description />
    <template v-else-if="event">
      <header class="detail-head">
        <span class="detail-title mono">{{ eventIdText }}</span>
        <span v-if="levelBadge" class="ui-badge sm tone" :style="{ '--badge-tone': levelBadge.tone }">{{ levelBadge.label }}</span>
        <span v-if="event.recovered" class="ui-badge sm info">{{ tr("已恢复") }}</span>
        <span class="detail-provider" :title="provider">{{ provider }}</span>
        <div class="ui-seg detail-tabs" role="tablist" :aria-label="tr('事件详情')">
          <button type="button" role="tab" class="ui-seg-item" :aria-selected="tab === 'fields'" @click="tab = 'fields'">{{ tr("字段") }}</button>
          <button type="button" role="tab" class="ui-seg-item" :aria-selected="tab === 'xml'" @click="tab = 'xml'">XML</button>
        </div>
        <button type="button" class="ui-icon-btn sm" :title="tr('复制 XML')" :aria-label="tr('复制 XML')" @click="copyXml"><Copy :size="14" /></button>
      </header>

      <div v-if="tab === 'fields'" class="detail-body">
        <p v-if="event.message" class="detail-message">{{ event.message }}</p>
        <table class="data-table field-table">
          <colgroup><col class="col-name" /><col /></colgroup>
          <tbody>
            <tr v-if="event.data.length" class="section-row"><th colspan="2">{{ event.data_section ?? tr("事件数据") }}</th></tr>
            <tr v-for="(field, index) in event.data" :key="`d${index}`">
              <td class="mono field-name" :title="field.name">{{ field.name }}</td>
              <td class="mono field-value">{{ field.value }}</td>
            </tr>
            <tr class="section-row"><th colspan="2">System</th></tr>
            <tr v-for="(field, index) in event.system" :key="`s${index}`">
              <td class="mono field-name" :title="field.name">{{ field.name }}</td>
              <td class="mono field-value">{{ field.value }}</td>
            </tr>
            <tr>
              <td class="mono field-name">{{ tr("位置") }}</td>
              <td class="mono field-value">{{ tr("第 {0} 块，偏移 0x{1}", { 0: event.chunk, 1: event.file_offset.toString(16).toUpperCase() }) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <pre v-else class="detail-body detail-xml mono">{{ event.xml }}</pre>
    </template>
  </section>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// One event shown as its data and System fields or the XML written by Windows.
import { computed, ref, watch } from 'vue';
import { CircleAlert, Copy } from 'lucide-vue-next';
import { copyText } from '../../../../composables/clipboard';
import { fsEvtxEvent, type EvtxEvent, type EvtxLevelClass } from '../../../../lib/ipc/evtx';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';
import { evtxLevelLabel, evtxLevelTone } from '../../model/evtx';
import PreviewState from '../PreviewState.vue';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
  index: number;
  levelClass: EvtxLevelClass;
}>();

const event = ref<EvtxEvent | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);
const tab = ref<'fields' | 'xml'>('fields');
let sequence = 0;

const field = (name: string) => event.value?.system.find(entry => entry.name === name)?.value ?? '';
const eventIdText = computed(() => tr('事件 {0}', { 0: field('EventID') || '—' }));
const provider = computed(() => field('Provider.Name') || field('Provider.EventSourceName'));
const levelBadge = computed(() => {
  const tone = evtxLevelTone(props.levelClass);
  return tone ? { tone, label: evtxLevelLabel(props.levelClass, tr) } : null;
});

function copyXml() {
  if (event.value) void copyText(event.value.xml, 'XML');
}

async function load() {
  const current = ++sequence;
  loading.value = true;
  error.value = null;
  try {
    const loaded = await fsEvtxEvent({ imageId: props.imageId, nodeId: props.nodeId, index: props.index });
    if (current === sequence) event.value = loaded;
  } catch (err) {
    if (current === sequence) {
      event.value = null;
      error.value = String(err);
    }
  } finally {
    if (current === sequence) loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId, props.index], load, { immediate: true });
</script>

<style scoped src="../../../../styles/data-table.css"></style>
<style scoped>
.evtx-detail {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--surface-secondary);
}

.detail-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  flex-shrink: 0;
  padding: 8px 12px;
  border-bottom: 1px solid var(--border-color);
}

.detail-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
}

.detail-provider {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  color: var(--text-secondary);
  font-size: 12px;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.detail-tabs {
  flex-shrink: 0;
}

.detail-body {
  flex: 1;
  min-height: 0;
  margin: 0;
  overflow: auto;
}

.detail-message {
  margin: 0;
  padding: 10px 12px;
  border-bottom: 1px solid var(--border-color);
  color: var(--text-primary);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
}

.field-table {
  table-layout: fixed;
}

.col-name {
  width: 34%;
}

.field-table td {
  height: auto;
  min-height: 30px;
}

.field-name {
  color: var(--text-secondary);
}

.field-value {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--text-primary);
}

.section-row th {
  position: static;
  height: 30px;
}

.detail-xml {
  padding: 10px 12px;
  color: var(--text-primary);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
