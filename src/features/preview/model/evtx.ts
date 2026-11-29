// Pure presentation model for the event log viewer: level labels and tones,
// the event ID criteria check and time text.
import type { EvtxLevelClass } from '../../../lib/ipc/evtx';
import { sourceText, type Translator } from '../../../i18n/translate';
import { formatEpochSeconds } from '../../../utils/format';

/** Levels in Event Viewer's order. */
export const EVTX_LEVEL_ORDER: readonly EvtxLevelClass[] = [
  'critical', 'error', 'warning', 'information', 'verbose', 'auditSuccess', 'auditFailure', 'other',
];

export function evtxLevelLabel(level: EvtxLevelClass, tr: Translator = sourceText): string {
  switch (level) {
    case 'critical': return tr('严重');
    case 'error': return tr('错误');
    case 'warning': return tr('警告');
    case 'information': return tr('信息');
    case 'verbose': return tr('详细');
    case 'auditSuccess': return tr('审核成功');
    case 'auditFailure': return tr('审核失败');
    case 'other': return tr('其他');
  }
}

/** The badge colour of a level; ordinary levels stay plain. */
export function evtxLevelTone(level: EvtxLevelClass): string | null {
  switch (level) {
    case 'critical':
    case 'error':
    case 'auditFailure':
      return 'var(--sev-critical-fg)';
    case 'warning':
      return 'var(--sev-warn-fg)';
    case 'auditSuccess':
      return 'var(--sev-success-fg)';
    case 'information':
    case 'verbose':
    case 'other':
      return null;
  }
}

const EVENT_ID_ITEM = /^-?\d{1,10}(-\d{1,10})?$/;

/** Whether `spec` is valid event ID criteria (`4624, 4688-4690, -4634`), as
 *  the backend reads them. A blank criterion is valid. */
export function validEventIds(spec: string): boolean {
  const items = spec.split(/[,，;；\s]+/).filter(Boolean);
  return items.every(item => {
    if (!EVENT_ID_ITEM.test(item)) return false;
    const [start, end] = item.replace(/^-/, '').split('-').map(Number);
    return start <= 0xffffffff && (end === undefined || (end <= 0xffffffff && start <= end));
  });
}

/** `2024-04-28 08:30:12.345` from the backend's ISO text (UTC, milliseconds). */
export function evtxTimeText(iso: string | null): string {
  if (!iso) return '—';
  return `${iso.slice(0, 10)} ${iso.slice(11, 23)}`;
}

/** The same time, local, for a tooltip. */
export function evtxLocalTime(iso: string | null): string {
  if (!iso) return '';
  const millis = Date.parse(iso);
  return Number.isNaN(millis) ? '' : formatEpochSeconds(millis / 1000, { timezone: 'local', zeroAsMissing: false });
}
