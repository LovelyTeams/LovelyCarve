<template>
            <div v-if="selectedRunning" class="status-banner running" role="status">
              <Loader2 :size="13" class="spin" />
              <span>{{ tr("正在扫描 {0} / {1} 个对象，已命中 {2} 处", { 0: filesDoneLabel, 1: filesTotalLabel, 2: totalMatchesLabel }) }}</span>
              <div class="banner-progress" :class="{ indeterminate: progressPercent === null }" role="progressbar" :aria-label="tr('搜索进度')" :aria-valuenow="progressPercent ?? undefined" aria-valuemin="0" aria-valuemax="100">
                <span :style="progressPercent === null ? undefined : { width: `${progressPercent}%` }"></span>
              </div>
              <span v-if="progressPercent !== null" class="banner-percent mono">{{ progressPercent }}%</span>
            </div>
            <div v-if="hashRun" class="status-banner running" role="status">
              <Loader2 :size="13" class="spin" />
              <span>{{ hashRun.total ? tr("正在计算命中文件的 MD5：{0} / {1}", { 0: hashRun.done.toLocaleString(), 1: hashRun.total.toLocaleString() }) : tr("正在计算命中文件的 MD5") }}</span>
              <div class="banner-progress" :class="{ indeterminate: hashPercent === null }" role="progressbar" :aria-label="tr('MD5 计算进度')" :aria-valuenow="hashPercent ?? undefined" aria-valuemin="0" aria-valuemax="100">
                <span :style="hashPercent === null ? undefined : { width: `${hashPercent}%` }"></span>
              </div>
              <button class="ui-btn link sm" type="button" :disabled="hashRun.cancelling" @click="$emit('cancel-hash')">{{ hashRun.cancelling ? tr("正在取消") : tr("取消") }}</button>
            </div>
            <div v-if="hashOutcome && (hashOutcome.status === 'cancelled' || hashOutcome.failed > 0 || hashOutcome.read_faults > 0)" class="status-banner warn" role="alert">
              <TriangleAlert :size="13" />
              <span v-if="hashOutcome.status === 'cancelled'">{{ tr("MD5 计算已取消") }}</span>
              <span v-if="hashOutcome.failed > 0">{{ tr("{0} 个文件读取失败，未计算 MD5", { 0: hashOutcome.failed.toLocaleString() }) }}</span>
              <span v-if="hashOutcome.read_faults > 0">{{ tr("{0} 个文件含坏扇区补零，未保存 MD5", { 0: hashOutcome.read_faults.toLocaleString() }) }}</span>
            </div>
            <div
              v-if="selectedTask.truncated || selectedTask.read_errors > 0 || selectedTask.unindexed"
              class="status-banner warn"
              role="alert"
            >
              <TriangleAlert :size="13" />
              <span v-if="selectedTask.truncated">{{ tr("总命中已达上限，结果不完整") }}</span>
              <span v-if="selectedTask.read_errors > 0">
                {{ selectedTask.read_errors.toLocaleString() }} {{ tr("个对象读取失败已跳过") }}
              </span>
              <span v-if="selectedTask.unindexed" :title="selectedTask.unindexed.join('\n')">{{ tr("{0} 个卷没有完整索引", { 0: selectedTask.unindexed.length }) }}</span>
            </div>
            <div v-if="selectedTask.status === 'failed'" class="status-banner error" role="alert">
              <CircleAlert :size="13" />
              <span>{{ tr("搜索失败：{0}", { 0: selectedTask.error ?? tr("未知错误") }) }}</span>
            </div>
            <div v-if="selectedTask.status === 'cancelled'" class="status-banner warn" role="status">
              <CircleSlash :size="13" />
              <span>{{ tr("搜索已取消，以下为部分结果") }}</span>
            </div>

</template>
<script setup lang="ts">
import { tr } from '../../../composables/useLocale';

import { computed } from 'vue';
import { Loader2, TriangleAlert, CircleAlert, CircleSlash } from 'lucide-vue-next';
import type { GlobalSearchHashSummary, GlobalSearchHistoryEntry } from '../../../lib/ipc/search';
import type { SearchHashRun } from '../composables/useSearchHashes';
const props = defineProps<{
  selectedTask: GlobalSearchHistoryEntry; selectedRunning: boolean; progressPercent: number | null;
  filesDoneLabel: string; filesTotalLabel: string; totalMatchesLabel: string;
  /** The selected search's running MD5 pass, and the summary of its last one. */
  hashRun?: SearchHashRun | null; hashOutcome?: GlobalSearchHashSummary | null;
}>();
defineEmits<{ 'cancel-hash': [] }>();
const hashPercent = computed(() => {
  const run = props.hashRun;
  return run?.total ? Math.min(100, Math.round(run.done / run.total * 100)) : null;
});
</script>
<style scoped src="../../../styles/analysis-workspace.css"></style>
