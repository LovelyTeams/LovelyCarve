<template>
  <span v-if="!media" class="media-empty">—</span>
  <span v-else-if="mode === 'thumb'" class="media-thumb" :class="media.kind" :title="label">
    <Loader2 v-if="loading" :size="14" class="spin" aria-hidden="true" />
    <img v-else-if="media.kind === 'image' && url" :src="url" :alt="label" loading="lazy" decoding="async" />
    <component :is="icon" v-else :size="16" aria-hidden="true" />
    <span v-if="media.kind !== 'image' || !url" class="media-thumb-label mono">{{ shortMime }}</span>
  </span>
  <figure v-else class="media-full">
    <div class="media-stage" :class="media.kind">
      <div v-if="loading" class="media-state" role="status"><Loader2 :size="20" class="spin" /></div>
      <div v-else-if="error" class="media-state error" role="alert"><CircleAlert :size="18" /><span>{{ error }}</span></div>
      <img v-else-if="media.kind === 'image' && url" :src="url" :alt="label" />
      <audio v-else-if="media.kind === 'audio' && url" :src="url" controls preload="metadata" />
      <video v-else-if="media.kind === 'video' && url" :src="url" controls preload="metadata" />
      <div v-else class="media-state"><component :is="icon" :size="22" aria-hidden="true" /></div>
    </div>
    <figcaption class="media-caption">
      <span v-if="caption" class="media-caption-text">{{ caption }}</span>
      <span class="ui-badge sm mono">{{ media.mime }}</span>
      <span v-if="media.source.type === 'blob'" class="ui-badge sm">{{ tr("插件解码") }}</span>
      <span v-if="media.source.type === 'blob' && media.source.size" class="ui-badge sm">{{ formatBytes(media.source.size) }}</span>
      <span v-if="media.source.type === 'blob' && media.source.sha256" class="media-hash mono" :title="media.source.sha256">SHA-256 {{ media.source.sha256.slice(0, 16) }}…</span>
      <span v-else-if="media.source.type === 'file'" class="media-hash mono" :title="media.source.path">{{ media.source.path }}</span>
    </figcaption>
  </figure>
</template>

<script setup lang="ts">
import { computed, toRef } from 'vue';
import { CircleAlert, FileQuestion, Film, ImageIcon, Loader2, Music } from 'lucide-vue-next';
import { useLocale } from '../../../composables/useLocale';
import { formatBytes } from '../../../utils/format';
import type { RecordMediaValue } from '../model/recordMedia';
import { useRecordMedia, type MediaMode } from '../composables/useRecordMedia';

const props = defineProps<{
  media: RecordMediaValue | null;
  mode: MediaMode;
  caption?: string;
}>();

const { tr } = useLocale();
const { url, loading, error } = useRecordMedia(toRef(props, 'media'), props.mode);

const icon = computed(() => {
  switch (props.media?.kind) {
    case 'image': return ImageIcon;
    case 'audio': return Music;
    case 'video': return Film;
    default: return FileQuestion;
  }
});
const shortMime = computed(() => props.media?.mime.split(';')[0]?.split('/')[1] ?? '');
const label = computed(() => props.caption || props.media?.mime || '');
</script>

<style scoped>
.media-empty { color: var(--text-secondary); }
.media-thumb {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  height: 32px;
  color: var(--text-secondary);
  vertical-align: middle;
}
.media-thumb img {
  height: 32px;
  max-width: 64px;
  border-radius: var(--radius-sm);
  object-fit: cover;
  background: var(--surface-tertiary);
}
.media-thumb-label { font-size: 12px; }
.media-full { display: flex; flex-direction: column; gap: 8px; margin: 0; }
.media-stage {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 96px;
  border-radius: var(--radius-md);
  background: var(--surface-tertiary);
  overflow: hidden;
}
.media-stage img,
.media-stage video { display: block; max-width: 100%; max-height: 420px; }
.media-stage audio { width: 100%; margin: 12px; }
.media-state { display: flex; align-items: center; gap: 8px; padding: 24px; color: var(--text-secondary); font-size: 13px; }
.media-state.error { color: var(--sev-critical-fg); }
.media-caption { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; font-size: 12px; color: var(--text-secondary); }
.media-caption-text { color: var(--text-primary); font-size: 13px; }
.media-hash { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 100%; }
</style>
