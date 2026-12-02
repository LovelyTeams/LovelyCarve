<template>
  <div class="disk-image-info">
    <div v-if="!info" class="ui-empty">
      <span class="ui-empty-icon"><HardDrive :size="26" /></span>
      <p class="ui-empty-title">{{ tr("未加载镜像") }}</p>
    </div>
    <div v-else class="overview ui-stagger">
      <!--
        The header identifies the evidence by name, format, full path, and capacity. Show detected
        platform and raw image export on the right. Keep the header plain because the sidebar
        already names the page.
      -->
      <EvidenceHeader :info="info" @copy="copyText" />
      <div v-if="info.index_only" class="ui-alert info" role="status">{{ tr("离线索引：源镜像不可用") }}</div>
      <IosBackupCard v-if="info.ios_backup" :key="info.id" :info="info" @open-image="emit('open-image', $event)" />

      <EvidenceVolumes v-if="!info.index_only && !info.ios_backup" :key="info.id" :info="info" :can-unlock-container="supportsBlockOperations" :case-directory="activeCase?.dir"
        @open-image="emit('open-image', $event)" @copy="copyText" />

      <!-- Hide RAID detection when the image is irrelevant. -->
      <RaidStackPanel v-if="supportsBlockOperations" :info="info" @open-image="emit('open-image', $event)" />

      <div v-if="!info.index_only" class="overview-grid">
        <EvidenceIntegrityCard :info="info" @copy="copyText" />
        <EvidenceAcquisitionCard :info="info" @copy="copyText" />
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { computed } from 'vue';
import { HardDrive } from 'lucide-vue-next';
import type { ImageInfo } from '../../../lib/ipc/image';
import { notifySuccess, notifyError } from '../../../composables/useToast';
import { useCaseContext } from '../../cases/api';
import RaidStackPanel from '../../raid/components/RaidStackPanel.vue';
import EvidenceHeader from './EvidenceHeader.vue';
import IosBackupCard from './IosBackupCard.vue';
import EvidenceVolumes from './EvidenceVolumes.vue';
import EvidenceIntegrityCard from './EvidenceIntegrityCard.vue';
import EvidenceAcquisitionCard from './EvidenceAcquisitionCard.vue';

const props = defineProps<{ info: ImageInfo | null }>();
const emit = defineEmits<{ 'open-image': [path: string] }>();

const { activeCase } = useCaseContext();
const LOGICAL_FORMATS = new Set(['folder', 'tar', 'zip', 'sevenz', 'ad1', 'docker', 'android_backup']);
const supportsBlockOperations = computed(() => !!props.info && !props.info.index_only && !props.info.ios_backup && !LOGICAL_FORMATS.has(props.info.source_format));

async function copyText(label: string, value: string) {
  try {
    await navigator.clipboard.writeText(value);
    notifySuccess(tr("已复制"), label);
  } catch (e) {
    notifyError(tr("复制失败"), String(e));
  }
}

</script>

<style scoped>
.disk-image-info {
  height: 100%;
  min-width: 0;
  overflow-y: auto;
  padding: 20px 24px 28px;
  color: var(--text-primary);
  background: var(--surface-primary);
  font-family: var(--font-ui);
  container: image-info / inline-size;
}

.overview {
  display: flex;
  flex-direction: column;
  gap: 16px;
  max-width: 1200px;
  margin-inline: auto;
  --ui-stagger-step: 60ms;
}

/* ── Integrity checks and details ── */
.overview-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 360px), 1fr)); align-items: start; gap: 16px; }
</style>
