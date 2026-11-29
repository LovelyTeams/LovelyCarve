<template>
  <ul class="gallery ui-stagger" role="listbox" :aria-label="tr('相册视图')">
    <li v-for="record in records" :key="record.recordId" role="option" class="gallery-tile"
      :class="{ active: selectedRecordId === record.recordId, deleted: deleted(record) }"
      :aria-selected="selectedRecordId === record.recordId" tabindex="0"
      @click="emit('openRecord', record.recordId)" @keydown.enter.prevent="emit('openRecord', record.recordId)"
      @contextmenu="event => emit('recordMenu', event, record)">
      <RecordMedia :media="recordMedia(record.values[mediaColumn.id], mediaColumn, record)" mode="thumb" />
      <span class="gallery-caption" :title="caption(record)">{{ caption(record) }}</span>
    </li>
  </ul>
</template>

<script setup lang="ts">
import { useLocale } from '../../../composables/useLocale';
import type { AnalysisRecord, RecordColumn } from '../../../lib/ipc/analysisResults';
import { recordMedia } from '../model/recordMedia';
import RecordMedia from './RecordMedia.vue';

const props = defineProps<{
  records: AnalysisRecord[];
  mediaColumn: RecordColumn;
  captionColumn: RecordColumn | null;
  deletedField: string | null;
  selectedRecordId: string | null;
}>();
const emit = defineEmits<{
  openRecord: [recordId: string];
  recordMenu: [event: MouseEvent, record: AnalysisRecord];
}>();
const { tr } = useLocale();

function caption(record: AnalysisRecord): string {
  const value = props.captionColumn ? record.values[props.captionColumn.id] : null;
  return typeof value === 'string' && value ? value : record.title;
}

function deleted(record: AnalysisRecord): boolean {
  return !!props.deletedField && record.values[props.deletedField] === true;
}
</script>

<style scoped>
.gallery {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
  gap: 12px;
  margin: 0;
  padding: 16px;
  list-style: none;
}
.gallery-tile {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px;
  border-radius: var(--radius-lg);
  background: var(--surface-secondary);
  cursor: pointer;
  transition: background-color var(--transition-fast);
}
.gallery-tile:hover { background: var(--surface-tertiary); }
.gallery-tile.active { background: var(--primary-soft); color: var(--primary-color); }
.gallery-tile:focus-visible { outline: 2px solid var(--primary-color); outline-offset: 2px; }
.gallery-tile :deep(.media-thumb) { justify-content: center; width: 100%; height: 140px; }
.gallery-tile :deep(.media-thumb img) { width: 100%; height: 140px; max-width: none; }
.gallery-caption { overflow: hidden; font-size: 12px; text-overflow: ellipsis; white-space: nowrap; }
.gallery-tile.deleted .gallery-caption { color: var(--sev-critical-fg); text-decoration: line-through; }
</style>
