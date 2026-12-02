<template>
  <div class="binary-viewer">
    <PreviewState v-if="loading" tone="loading" :title="tr('正在解析二进制结构…')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法解析二进制结构')" :description="error" mono-description />
    <PeViewer v-else-if="peReport" :report="peReport" />
    <ElfViewer v-else-if="elfReport" :report="elfReport" />
    <MachoViewer v-else-if="machoReport" :report="machoReport" />
    <ArchiveViewer v-else-if="archiveReport" :report="archiveReport" />
    <PreviewState v-else :icon="FileQuestionMark" :title="tr('无法识别的二进制格式。')" />
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../../composables/useLocale';

// Call fs_binary_preview and select the ELF, Mach-O, PE, or ar native view using the report's
// `kind`. Handle loading and errors here. Child views receive the parsed report as a prop.
import { computed, defineAsyncComponent, ref, watch } from 'vue';
import { CircleAlert, FileQuestionMark } from 'lucide-vue-next';
import { fsBinaryPreview, type NativeReport } from '../../../../lib/ipc/binary';
import PreviewState from '../PreviewState.vue';
import type { ImageId, NodeId } from '../../../../lib/ipc/ids';

const PeViewer = defineAsyncComponent(() => import('./PeViewer.vue'));
const ElfViewer = defineAsyncComponent(() => import('./ElfViewer.vue'));
const MachoViewer = defineAsyncComponent(() => import('./MachoViewer.vue'));
const ArchiveViewer = defineAsyncComponent(() => import('./ArchiveViewer.vue'));

const props = defineProps<{
  imageId: ImageId;
  nodeId: NodeId;
}>();

const loading = ref(false);
const error = ref<string | null>(null);
const report = ref<NativeReport | null>(null);

// Narrow by kind to pass the precise union member and its fields directly to each viewer.
const peReport = computed(() => (report.value?.kind === 'pe' ? report.value : null));
const elfReport = computed(() => (report.value?.kind === 'elf' ? report.value : null));
const machoReport = computed(() => (report.value?.kind === 'macho' ? report.value : null));
const archiveReport = computed(() => (report.value?.kind === 'archive' ? report.value : null));

async function load() {
  loading.value = true;
  error.value = null;
  report.value = null;
  try {
    report.value = await fsBinaryPreview({ imageId: props.imageId, nodeId: props.nodeId });
  } catch (err) {
    error.value = String(err);
  } finally {
    loading.value = false;
  }
}

watch(() => [props.imageId, props.nodeId], load, { immediate: true });
</script>

<style scoped>
.binary-viewer {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}

/* Let child viewers own their scrolling. */
.binary-viewer > * {
  flex: 1;
  min-height: 0;
}
</style>
