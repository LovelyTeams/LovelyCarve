<template>
  <details v-disclosure-motion class="ui-disclosure">
    <summary><ChevronRight :size="13" class="ui-chevron" /><span class="ui-badge sm warn">{{ tr("{0} 个目录读不出", { 0: unreadable.count.toLocaleString() }) }}</span></summary>
    <ul>
      <li v-for="directory in unreadable.directories" :key="directory.node_id"><span class="mono">{{ unreadableDirectoryName(directory, tr) }}</span>{{ directory.error }}</li>
      <li v-if="unnamed > 0">{{ tr("另有 {0} 个", { 0: unnamed.toLocaleString() }) }}</li>
    </ul>
  </details>
</template>

<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { computed } from 'vue';
import { ChevronRight } from 'lucide-vue-next';
import { vDisclosureMotion } from '../../../composables/uiMotionDirectives';
import { unreadableDirectoryName } from '../../../lib/models/unreadableDirectories';
import type { UnreadableDirectories } from '../../../lib/ipc/fs/types';

const props = defineProps<{ unreadable: UnreadableDirectories }>();
const unnamed = computed(() => props.unreadable.count - props.unreadable.directories.length);
</script>

<style scoped>
ul { display: grid; gap: 8px; margin: 8px 0 0; padding: 0 0 0 20px; list-style: none; font-size: 12px; }
li { display: grid; gap: 2px; color: var(--text-secondary); overflow-wrap: anywhere; user-select: text; }
.mono { color: var(--text-primary); }
</style>
