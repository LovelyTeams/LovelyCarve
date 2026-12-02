<template>
  <div class="report-viewer gguf-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在解析 GGUF 结构…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法解析 GGUF 结构')" :description="error" mono-description />

    <template v-else-if="report">
      <!-- Overview with model name, tags, key counts, and technical details. -->
      <header class="report-head">
        <div class="report-icon"><Boxes :size="20" /></div>
        <div class="report-title">
          <h3 class="report-name">{{ displayName }}</h3>
          <div class="report-badges">
            <span class="ui-badge sm mono">GGUF v{{ report.version }}</span>
            <span v-if="report.architecture" class="ui-badge sm mono">{{ report.architecture }}</span>
          </div>
        </div>
      </header>

      <dl class="report-stats">
        <div class="report-stat"><dt>{{ tr("参数量") }}</dt><dd>{{ humanParams }}</dd></div>
        <div class="report-stat"><dt>{{ tr("张量") }}</dt><dd>{{ report.tensor_count.toLocaleString() }}</dd></div>
        <div class="report-stat"><dt>{{ tr("量化") }}</dt><dd>{{ report.quantization || '—' }}</dd></div>
        <div class="report-stat"><dt>{{ tr("文件大小") }}</dt><dd>{{ formatBytes(report.file_size) }}</dd></div>
      </dl>

      <dl class="report-fields">
        <div><dt>{{ tr("架构") }}</dt><dd>{{ report.architecture || '—' }}</dd></div>
        <div><dt>{{ tr("量化") }}</dt><dd>{{ quantLabel }}</dd></div>
        <div><dt>{{ tr("完整参数量") }}</dt><dd>{{ report.total_parameters.toLocaleString() }}</dd></div>
        <div><dt>{{ tr("对齐") }}</dt><dd>{{ report.alignment }} {{ tr("字节") }}</dd></div>
        <div><dt>{{ tr("张量数据偏移") }}</dt><dd>{{ formatBytes(report.tensor_data_offset) }} · 0x{{ report.tensor_data_offset.toString(16).toUpperCase() }}</dd></div>
        <div><dt>{{ tr("元数据项") }}</dt><dd>{{ report.metadata_kv_count.toLocaleString() }}</dd></div>
      </dl>

      <!-- Parse warnings. -->
      <section v-if="report.parse_warnings.length" class="ui-alert warn report-warnings" role="note">
        <AlertTriangle :size="14" />
        <div class="warn-body">
          <p class="warn-title">{{ tr("解析警告") }}</p>
          <p v-for="(w, i) in report.parse_warnings" :key="i" class="warn-line mono">{{ w }}</p>
        </div>
      </section>

      <!-- Tensor type distribution. -->
      <section v-if="report.tensor_types.length" class="section">
        <div class="section-head">
          <h4 class="section-title">{{ tr("张量类型分布") }}</h4>
        </div>
        <div class="share-bar" v-if="report.total_parameters > 0">
          <span
            v-for="(t, i) in report.tensor_types"
            :key="t.type_name"
            class="share-seg"
            :style="{ width: `${(t.parameters / report.total_parameters) * 100}%`, background: typeColor(i) }"
            :title="`${t.type_name} · ${paramPct(t.parameters)}`"
          ></span>
        </div>
        <div class="type-chips">
          <div v-for="(t, i) in report.tensor_types" :key="t.type_name" class="type-chip">
            <span class="type-dot" :style="{ background: typeColor(i) }"></span>
            <span class="type-name mono">{{ t.type_name }}</span>
            <span class="type-meta mono">{{ t.count }} {{ tr("个 ·") }} {{ paramPct(t.parameters) }}</span>
          </div>
        </div>
      </section>

      <!-- Metadata. -->
      <section class="section">
        <div class="section-head">
          <h4 class="section-title">{{ tr("元数据") }} <span class="ui-count">{{ report.metadata.length }}</span></h4>
          <label class="ui-search section-filter">
            <Search :size="13" aria-hidden="true" />
            <input v-model="metaFilter" type="text" :placeholder="tr('过滤键 / 值')" :aria-label="tr('过滤键 / 值')" spellcheck="false" />
          </label>
        </div>
        <div class="table-scroll">
          <table class="data-table g-table">
            <thead>
              <tr><th class="col-key">{{ tr("键") }}</th><th class="col-type">{{ tr("类型") }}</th><th>{{ tr("值") }}</th></tr>
            </thead>
            <tbody>
              <tr v-for="m in filteredMetadata" :key="m.key">
                <td class="meta-key">{{ m.key }}</td>
                <td class="meta-type">{{ m.type_name }}</td>
                <td class="meta-val">
                  <template v-if="m.array_len !== null">
                    <span class="arr-badge mono">[{{ m.array_len.toLocaleString() }}]</span>
                    <span class="arr-preview" :title="m.array_preview?.join(', ')">{{ arrayPreviewText(m) }}</span>
                  </template>
                  <span v-else class="scalar" :title="m.value">{{ m.value || '—' }}</span>
                </td>
              </tr>
              <tr v-if="filteredMetadata.length === 0">
                <td colspan="3" class="empty-row">{{ tr("无匹配项") }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <!-- Tensors. -->
      <section class="section">
        <div class="section-head">
          <h4 class="section-title">
            {{ tr("张量") }}
            <span class="ui-count">{{ report.tensors_truncated ? `${report.tensors.length} / ${report.tensor_count}` : report.tensors.length }}</span>
          </h4>
          <label class="ui-search section-filter">
            <Search :size="13" aria-hidden="true" />
            <input v-model="tensorFilter" type="text" :placeholder="tr('过滤名称 / 类型')" :aria-label="tr('过滤名称 / 类型')" spellcheck="false" />
          </label>
        </div>
        <div v-if="report.tensors.length === 0" class="empty-row pad">{{ tr("该文件不含张量。") }}</div>
        <template v-else>
          <div class="table-scroll">
            <table class="data-table g-table">
              <thead>
                <tr><th>{{ tr("名称") }}</th><th>{{ tr("类型") }}</th><th>{{ tr("形状") }}</th><th class="ralign">{{ tr("参数量") }}</th><th class="ralign">{{ tr("偏移") }}</th></tr>
              </thead>
              <tbody>
                <tr v-for="(t, i) in filteredTensors" :key="`${i}-${t.name}`">
                  <td class="t-name mono">{{ t.name }}</td>
                  <td><span class="t-type">{{ t.type_name }}</span></td>
                  <td class="mono t-shape">{{ t.dimensions.length ? t.dimensions.join(' × ') : tr("标量") }}</td>
                  <td class="mono ralign">{{ t.parameters.toLocaleString() }}</td>
                  <td class="mono ralign dim">0x{{ t.offset.toString(16).toUpperCase() }}</td>
                </tr>
                <tr v-if="filteredTensors.length === 0">
                  <td colspan="5" class="empty-row">{{ tr("无匹配项") }}</td>
                </tr>
              </tbody>
            </table>
          </div>
          <div v-if="report.tensors_truncated" class="trunc-note mono">
            {{ tr("仅显示前 {0} 个张量（共 {1} 个）", { 0: report.tensors.length.toLocaleString(), 1: report.tensor_count.toLocaleString() }) }}
          </div>
        </template>
      </section>

    </template>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Native view for llama.cpp and ggml's GGUF model container. Read the structured report from
// fs_gguf_preview and display architecture, quantization, parameter counts, tensor types, metadata,
// and tensor layout. Read the header area only, without reading the gigabytes of weight data.
import { computed, ref, watch } from 'vue';
import { AlertTriangle, Boxes, CircleAlert, Search } from 'lucide-vue-next';
import { fsGgufPreview, type GgufMetaEntry, type GgufReport } from '../../../../lib/ipc/gguf';
import { formatBytes } from '../../../../utils/format';
import PreviewState from '../PreviewState.vue';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
}>();

const loading = ref(false);
const error = ref<string | null>(null);
const report = ref<GgufReport | null>(null);
const metaFilter = ref('');
const tensorFilter = ref('');

const displayName = computed(
  () => report.value?.name || report.value?.architecture || tr("未命名 GGUF 模型"),
);

const quantLabel = computed(() => {
  const r = report.value;
  if (!r || !r.quantization) return '—';
  return r.file_type !== null ? `${r.quantization}（ID ${r.file_type}）` : r.quantization;
});

// Abbreviate parameter counts, for example 663000000 as "663M" and 7000000000 as "7B".
function compactCount(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '—';
  const units: [number, string][] = [
    [1e12, 'T'],
    [1e9, 'B'],
    [1e6, 'M'],
    [1e3, 'K'],
  ];
  for (const [scale, suffix] of units) {
    if (n >= scale) {
      const v = n / scale;
      const digits = v >= 100 ? 0 : v >= 10 ? 1 : 2;
      return v.toFixed(digits).replace(/\.?0+$/, '') + suffix;
    }
  }
  return String(n);
}

const humanParams = computed(() => (report.value ? compactCount(report.value.total_parameters) : ''));

// Cycle through the theme's category colors for tensor distribution.
function typeColor(i: number): string {
  return `var(--chart-${(i % 6) + 1})`;
}

function paramPct(parameters: number): string {
  const total = report.value?.total_parameters ?? 0;
  if (!total) return '—';
  return `${((parameters / total) * 100).toFixed(1)}%`;
}

function arrayPreviewText(m: GgufMetaEntry): string {
  const preview = m.array_preview ?? [];
  const more = (m.array_len ?? 0) > preview.length;
  return preview.join(', ') + (more ? ' …' : '');
}

const filteredMetadata = computed<GgufMetaEntry[]>(() => {
  const r = report.value;
  if (!r) return [];
  const q = metaFilter.value.trim().toLowerCase();
  if (!q) return r.metadata;
  return r.metadata.filter(
    (m) => m.key.toLowerCase().includes(q) || m.value.toLowerCase().includes(q),
  );
});

const filteredTensors = computed(() => {
  const r = report.value;
  if (!r) return [];
  const q = tensorFilter.value.trim().toLowerCase();
  if (!q) return r.tensors;
  return r.tensors.filter(
    (t) => t.name.toLowerCase().includes(q) || t.type_name.toLowerCase().includes(q),
  );
});

async function load() {
  loading.value = true;
  error.value = null;
  report.value = null;
  metaFilter.value = '';
  tensorFilter.value = '';
  try {
    report.value = await fsGgufPreview({ imageId: props.imageId, nodeId: props.nodeId });
  } catch (err) {
    error.value = String(err);
  } finally {
    loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId], load, { immediate: true });
</script>

<style scoped src="../../../../styles/data-table.css"></style>

<style scoped src="../../../../styles/report-viewer.css"></style>
<style scoped>
/* ── Tensor type distribution ── */
.share-bar {
  display: flex;
  height: 8px;
  border-radius: 999px;
  overflow: hidden;
  margin-bottom: 12px;
  background: var(--surface-tertiary);
}
.share-seg {
  height: 100%;
  min-width: 2px;
}
.type-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 16px;
}
.type-chip {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
}
.type-dot {
  width: 10px;
  height: 10px;
  border-radius: 3px;
  flex: none;
}
.type-name {
  color: var(--text-primary);
  font-weight: 600;
}
.type-meta {
  color: var(--text-secondary);
  font-size: 11px;
}

.col-key {
  width: 34%;
}
.col-type {
  width: 96px;
}

.meta-key {
  font-family: var(--font-mono);
  color: var(--text-primary);
  word-break: break-all;
}
.meta-type {
  font-family: var(--font-mono);
  color: var(--text-secondary);
  white-space: nowrap;
}
.meta-val {
  font-family: var(--font-mono);
  max-width: 0;
}
.arr-badge {
  color: var(--primary-color);
  margin-right: 6px;
}
.meta-val .scalar,
.meta-val .arr-preview {
  display: inline-block;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  vertical-align: bottom;
  color: var(--text-secondary);
}
.t-name {
  color: var(--text-primary);
  word-break: break-all;
}
.t-type {
  display: inline-block;
  font-family: var(--font-mono);
  font-size: 11px;
  padding: 2px 6px;
  border-radius: var(--radius-sm);
  background: var(--chip-count-bg);
  color: var(--text-primary);
  white-space: nowrap;
}
.t-shape {
  color: var(--text-secondary);
  white-space: nowrap;
}
.empty-row.pad {
  padding: 18px;
}
</style>
