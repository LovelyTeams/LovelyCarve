<template>
  <div class="rich-preview">
    <PreviewState v-if="loading" tone="loading" :title="phaseLabel" />
    <PreviewState v-else-if="tooLarge" :icon="FileWarning" :title="tr('文件过大，不渲染预览')"
      :description="formatBytes(node.size)" />
    <PreviewState v-else-if="empty" :icon="FileX" :title="tr('空文件')" />
    <PreviewState v-else-if="error" tone="error" :icon="CircleAlert" :title="tr('无法渲染此文件')" :description="error" mono-description />
    <!--
      Let Flyfish File Viewer own the container. Its toolbar and surface are isolated in Shadow
      DOM. Pass the app theme through options and change the component key to remount on a theme
      switch because its options reactivity has not been verified.
    -->
    <FileViewer
      v-else
      :key="`${node.id}:${currentTheme}:${locale}`"
      class="rich-viewer"
      :file="sourceFile ?? undefined"
      :url="sourceUrl ?? undefined"
      :name="node.name"
      :options="viewerOptions"
    />
  </div>
</template>

<script setup lang="ts">
import { tr, useLocale } from '../../../../composables/useLocale';

// Render documents, Office files, mail, non-ZIP archives, CAD, 3D, and diagrams through
// @file-viewer/vue3-full. Load renderers lazily by extension using the `name` prop so a temporary
// path such as `<md5>.bin` from fs_media_temp still routes the original `a.tar.gz` to its viewer.
//
// Use cancellable memory reads up to 16 MiB for small files. PDF can stream byte ranges through the
// asset protocol. Cap viewers without streaming support at 64 MiB to prevent a full multi-GiB URL
// fetch into memory.
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { CircleAlert, FileWarning, FileX } from 'lucide-vue-next';
import PreviewState from '../PreviewState.vue';
import { FileViewer } from '@file-viewer/vue3-full';
import type { FileViewerOptions } from '@file-viewer/vue3-full';
import '@file-viewer/vue3/dist/file-viewer3.css';
import type { FsNode } from '../../../../lib/ipc/fs/types';
import { createPreviewRequest } from '../../composables/previewRequest';
import { mediaStreamUrl } from '../../../../lib/ipc/media';
import { formatBytes } from '../../../../utils/format';
import { useTheme } from '../../../../composables/useTheme';
import type { ImageId } from '../../../../lib/ipc/ids';

const props = defineProps<{
  imageId: ImageId;
  node: FsNode;
}>();

// Original-byte budget. The backend separately enforces memory-read and disk-cache limits.
const READ_CAP = 16 * 1024 * 1024;
const NON_STREAM_CAP = 64 * 1024 * 1024;
const TEMP_CAP = 4 * 1024 * 1024 * 1024;

const { currentTheme } = useTheme();
const { locale } = useLocale();

const loading = ref(true);
const error = ref<string | null>(null);
const tooLarge = ref(false);
const empty = ref(false);
const sourceFile = ref<File | null>(null);
const sourceUrl = ref<string | null>(null);
// Show progress for byte reads and temporary-file preparation. The library handles renderer loading
// and parsing.
const phase = ref<'read' | 'materialize'>('read');
const phaseLabel = computed(() =>
  phase.value === 'read' ? tr("正在读取文件字节…") : tr("正在准备预览文件…"),
);

// Use unmount guards and increasing request IDs to prevent late loads from updating a disposed
// component or overwriting another file. The parent normally remounts with node.id as the key.
let disposed = false;
let loadSeq = 0;
let request: ReturnType<typeof createPreviewRequest> | null = null;
function cancelInFlight() { request?.cancel(); request = null; }

async function load() {
  const my = ++loadSeq;
  error.value = null;
  tooLarge.value = false;
  empty.value = false;
  sourceFile.value = null;
  sourceUrl.value = null;
  cancelInFlight();

  if (props.node.size === 0) {
    empty.value = true;
    loading.value = false;
    return;
  }
  const streaming = props.node.name.toLowerCase().endsWith('.pdf');
  if (props.node.size > (streaming ? TEMP_CAP : NON_STREAM_CAP)) {
    tooLarge.value = true;
    loading.value = false;
    return;
  }

  loading.value = true;
  const nodeId = props.node.id;
  const activeRequest = createPreviewRequest();
  request = activeRequest;
  try {
    if (props.node.size <= READ_CAP) {
      phase.value = 'read';
      const buf = await activeRequest.read({ imageId: props.imageId, nodeId });
      if (!buf || disposed || my !== loadSeq) return;
      // Wrap memory bytes in a named File so renderer routing can read the extension.
      sourceFile.value = new File([buf], props.node.name);
    } else {
      phase.value = 'materialize';
      const path = await activeRequest.materialize({ imageId: props.imageId, nodeId });
      if (!path || disposed || my !== loadSeq) return;
      sourceUrl.value = mediaStreamUrl(path);
    }
    if (disposed || my !== loadSeq) return;
    loading.value = false;
  } catch (e) {
    if (disposed || my !== loadSeq) return;
    error.value = String(e);
    loading.value = false;
  }
}

watch(() => [props.imageId, props.node.id], () => load(), { immediate: true });

onBeforeUnmount(() => {
  disposed = true;
  cancelInFlight();
});

const viewerOptions = computed<FileViewerOptions>(() => ({
  i18n: { locale: locale.value === 'en' ? 'en-US' : 'zh-CN' },
  theme: currentTheme.value,
  locale: locale.value === 'en' ? 'en-US' : 'zh-CN',
  // The auto default uses Shadow DOM, isolating styles in both directions between the app and the
  // viewer.
  styleIsolation: 'auto',
  pdf: {
    // Enable range streaming for large files served through asset URLs so the library avoids
    // fetching the whole file into memory.
    streaming: true,
  },
  archive: {
    maxEntryPreviewSize: 64 * 1024 * 1024,
  },
  ui: { density: 'compact' },
  toolbar: {
    // The app's useTheme owns the theme. Hide the library's own light and dark toggle.
    theme: false,
  },
}));
</script>

<style scoped>
.rich-preview {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--bg-primary);
}

.rich-viewer {
  flex: 1;
  min-height: 0;
}
</style>
