<template>
  <ol class="message-list" :aria-label="nodeLabel(node)">
    <!--
      Show one bubble per record. Put locally sent messages on the right and insert a date divider
      when the day changes.
    -->
    <li v-for="item in items" :key="item.record.recordId" class="message-item">
      <p v-if="item.day" class="message-day"><span class="mono">{{ item.day }}</span></p>
      <article class="message" :class="{ outgoing: item.outgoing, active: selectedRecordId === item.record.recordId, deleted: item.deleted }"
        :data-record-id="item.record.recordId" @contextmenu="onContextMenu($event, item.record.recordId)">
        <span class="message-avatar" aria-hidden="true"><component :is="item.outgoing ? Smartphone : UserRound" :size="16" /></span>
        <div class="message-main">
          <header class="message-head">
            <span class="message-sender" :data-column="layout.sender?.id" :title="item.sender">{{ item.sender }}</span>
            <time v-if="item.time" class="message-time mono" :data-column="layout.time?.id">{{ item.time }}</time>
            <span v-if="item.deleted" class="ui-badge sm danger">{{ tr("已删除") }}</span>
            <span v-if="item.record.severity" class="ui-badge sm" :class="severityTone(item.record.severity)">{{ severityLabel(item.record.severity, tr) }}</span>
          </header>
          <div v-if="item.media" class="message-attachment" :data-column="mediaColumn?.id">
            <RecordMedia :media="item.media" :mode="item.media.kind === 'image' ? 'thumb' : 'full'" />
          </div>
          <button v-if="item.body || !item.media" class="message-bubble" :class="{ empty: !item.body }" type="button" :data-column="layout.body.id" :title="tr('查看记录详情')" @click="emit('openRecord', item.record.recordId)">{{ item.body || '—' }}</button>
          <p v-if="item.meta.length || sources(item.record).length" class="message-meta">
            <span v-for="entry in item.meta" :key="entry.id" class="meta-entry" :data-column="entry.id"><span class="meta-label">{{ entry.label }}</span> {{ entry.value }}</span>
            <button v-if="sources(item.record).length" class="ui-btn link sm source-link" :disabled="locating" :title="sourceTitle(item.record)" @click="locate(item.record)"><LocateFixed :size="12" aria-hidden="true" /><span class="mono">{{ sources(item.record)[0]?.label }}</span></button>
          </p>
        </div>
      </article>
    </li>
  </ol>
</template>

<script setup lang="ts">
/** A record type read as a conversation, from the roles its plugin declares
 *  (`MessageLayout`): body, time, sender and direction head each bubble, and
 *  the other visible fields follow it, so nothing the table shows is lost. */
import { computed } from 'vue';
import { LocateFixed, Smartphone, UserRound } from 'lucide-vue-next';
import { tr } from '../../../composables/useLocale';
import type { AnalysisRecord, AnalysisResultNode, RecordColumn } from '../../../lib/ipc/analysisResults';
import type { FileLocationTarget } from '../../../lib/models/fileLocation';
import { useAnalysisLabels } from '../composables/useAnalysisLabels';
import type { ResolvedMessageLayout } from '../model/analysisPresentation';
import { analysisSources } from '../model/analysisSource';
import { isEmptyValue, recordValueText, severityLabel, severityTone } from '../model/analysisValue';
import { recordMedia } from '../model/recordMedia';
import RecordMedia from './RecordMedia.vue';

const props = defineProps<{
  node: AnalysisResultNode;
  records: AnalysisRecord[];
  layout: ResolvedMessageLayout;
  /** The `bool` field marking deleted records. */
  deletedField: string | null;
  selectedRecordId: string | null;
  locating?: boolean;
  /** The `file` / `blob` field shown as each message's attachment. */
  mediaColumn?: RecordColumn | null;
}>();
const emit = defineEmits<{
  openRecord: [id: string];
  openFile: [target: FileLocationTarget];
  /** A right click on a message; `columnId` is the field under the pointer. */
  recordMenu: [event: MouseEvent, recordId: string, columnId: string | null];
}>();
const { nodeLabel, columnLabel, choiceLabel } = useAnalysisLabels();
const text = (record: AnalysisRecord, column: RecordColumn) =>
  recordValueText(record.values[column.id], column.kind, { detailed: true, choice: id => choiceLabel(props.node, column, id), tr });
const sources = (record: AnalysisRecord) => analysisSources(record, props.node.imageId);
const sourceTitle = (record: AnalysisRecord) => {
  const source = sources(record)[0];
  return source ? [tr('定位源文件'), source.label, source.note].filter(Boolean).join(' · ') : '';
};

const items = computed(() => {
  let previousDay = '';
  return props.records.map(record => {
    const { body, time, sender, outgoing, others } = props.layout;
    const timeText = time && !isEmptyValue(record.values[time.id]) ? text(record, time) : '';
    const day = timeText.slice(0, 10);
    const showDay = day !== '' && day !== previousDay;
    if (day) previousDay = day;
    const isOutgoing = !!outgoing && record.values[outgoing.id] === true;
    const senderText = sender && !isEmptyValue(record.values[sender.id]) ? text(record, sender) : '';
    return {
      record,
      day: showDay ? day : '',
      time: timeText,
      sender: senderText || (isOutgoing ? tr("本机") : tr("未知发送方")),
      outgoing: isOutgoing,
      deleted: !!props.deletedField && record.values[props.deletedField] === true,
      body: isEmptyValue(record.values[body.id]) ? '' : text(record, body),
      media: props.mediaColumn
        ? recordMedia(record.values[props.mediaColumn.id], props.mediaColumn, { imageId: record.imageId || props.node.imageId, recordId: record.recordId })
        : null,
      // The deletion flag shows as a badge; a selected sub-item's value is the same on every message;
      // the attachment shows above the bubble.
      meta: others
        .filter(column => column.id !== props.deletedField && column.id !== props.node.group?.column.id
          && column.id !== props.mediaColumn?.id && !isEmptyValue(record.values[column.id]))
        .map(column => ({ id: column.id, label: columnLabel(props.node, column), value: text(record, column) })),
    };
  });
});

function locate(record: AnalysisRecord) {
  const source = sources(record)[0];
  if (!props.locating && source) emit('openFile', source.target);
}
function onContextMenu(event: MouseEvent, recordId: string) {
  const columnId = (event.target as Element | null)?.closest<HTMLElement>('[data-column]')?.dataset.column ?? null;
  emit('recordMenu', event, recordId, columnId);
}
</script>

<style scoped>
.message-list { display: flex; flex-direction: column; gap: 4px; min-height: 100%; margin: 0; padding: 16px 24px 32px; list-style: none; background: var(--surface-primary); }
.message-item { display: flex; flex-direction: column; gap: 4px; max-width: 1040px; width: 100%; margin: 0 auto; }

/* Center a compact monospaced date label. */
.message-day { display: flex; justify-content: center; margin: 12px 0 4px; }
.message-day span { padding: 2px 10px; border-radius: var(--radius-sm); background: var(--surface-tertiary); color: var(--text-secondary); font-size: 11px; line-height: 18px; }

/*
 * Show the avatar, sender, and time above the message bubble. Align locally sent messages to the
 * right.
 */
.message { display: grid; grid-template-columns: 32px minmax(0, 1fr); gap: 10px; padding: 6px 8px; border-radius: var(--radius-lg); transition: background var(--transition-fast); }
.message:hover { background: var(--hover-bg); }
.message.active { background: var(--sidebar-active-bg); outline: 1px solid color-mix(in srgb, var(--primary-color) 70%, transparent); outline-offset: -1px; }
.message.outgoing { grid-template-columns: minmax(0, 1fr) 32px; }
.message.outgoing .message-avatar { grid-column: 2; grid-row: 1; background: var(--primary-soft); color: var(--primary-color); }
.message.outgoing .message-main { grid-column: 1; grid-row: 1; align-items: flex-end; }
.message.outgoing .message-head { flex-direction: row-reverse; }
.message-avatar { display: grid; place-items: center; width: 32px; height: 32px; border-radius: 50%; background: var(--surface-tertiary); color: var(--text-secondary); }
.message-main { display: flex; flex-direction: column; align-items: flex-start; gap: 4px; min-width: 0; }
.message-head { display: flex; align-items: center; gap: 8px; max-width: 100%; min-width: 0; font-size: 12px; line-height: 18px; }
.message-sender { min-width: 0; overflow: hidden; color: var(--primary-color); font-weight: 500; text-overflow: ellipsis; white-space: nowrap; }
.message-time { flex-shrink: 0; color: var(--text-secondary); font-size: 11px; }
.message-head .ui-badge { flex-shrink: 0; }
.message-bubble { max-width: min(680px, 86%); padding: 8px 12px; border: 0; border-radius: var(--radius-lg); background: var(--surface-tertiary); color: var(--text-primary); font: inherit; font-size: 13px; line-height: 20px; text-align: left; white-space: pre-wrap; overflow-wrap: anywhere; cursor: pointer; transition: background var(--transition-fast); }
.message.outgoing .message-bubble { background: var(--primary-soft); }
.message-bubble.empty { color: var(--text-secondary); }
.message-attachment { max-width: min(420px, 86%); }
.message-attachment :deep(.media-thumb) { height: auto; }
.message-attachment :deep(.media-thumb img) { height: auto; max-width: 100%; max-height: 240px; border-radius: var(--radius-lg); }
.message-bubble:hover { background: color-mix(in srgb, var(--primary-color) 10%, var(--surface-tertiary)); }
.message-bubble:focus-visible { outline: 2px solid var(--primary-color); outline-offset: 2px; }
.message-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 2px 12px; max-width: min(680px, 86%); margin: 0; color: var(--text-secondary); font-size: 11px; line-height: 16px; }
.message.outgoing .message-meta { justify-content: flex-end; }
.meta-entry { overflow-wrap: anywhere; }
.meta-label { color: var(--text-secondary); opacity: 0.8; }
.source-link { --ui-btn-h: 20px; max-width: 240px; min-width: 0; color: var(--text-secondary); font-size: 11px; }
.source-link > span { overflow: hidden; text-overflow: ellipsis; }
.message:is(:hover, :focus-within, .active) .source-link:not(:disabled) { color: var(--primary-color); }

/*
 * For deleted messages, show the sender and text in red, strike through the sender, and add a
 * deletion badge. Use normal row fill and selection feedback.
 */
.message.deleted .message-sender { color: var(--sev-critical-fg); text-decoration: line-through; }
.message.deleted .message-bubble { color: var(--sev-critical-fg); }

@container analysis-records (max-width: 480px) {
  .message-list { padding: 12px; }
  .message-bubble, .message-meta { max-width: 100%; }
}
</style>
