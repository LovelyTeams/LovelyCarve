import { sourceText, type Translator } from '../../../i18n/translate';
// Pure presentation logic for the timeline panel. Drilling into a histogram bar narrows the time
// range and decreases granularity. Push previous ranges onto a stack so drill-downs can be undone.
//
// The backend offsets timestamps by `time_zone_hours` before aggregating and formats bucket labels
// (`date_str`) with strftime in that display time zone. Subtract the same offset to recover the
// Unix-second interval from the label. This reverses the offset applied by `formatEpoch` in the
// event table.

/** Granularity levels: year, month, day, hour, minute, and second. Defaults to year. */
export const TIMELINE_UNITS = ['year', 'month', 'day', 'hour', 'minute', 'second'] as const;

export type TimelineUnitValue = (typeof TIMELINE_UNITS)[number];

export const UNIT_LABELS: Record<TimelineUnitValue, string> = {
  year: '年',
  month: '月',
  day: '日',
  hour: '时',
  minute: '分',
  second: '秒',
};

/**
 * Clicking a bar narrows the range to its bucket and moves down one granularity level, stopping at
 * seconds.
 */
export function drillDown(unit: TimelineUnitValue): TimelineUnitValue {
  const index = TIMELINE_UNITS.indexOf(unit);
  return TIMELINE_UNITS[Math.min(index + 1, TIMELINE_UNITS.length - 1)];
}

/** Zoom back out to the previous level. */
export function zoomUp(unit: TimelineUnitValue): TimelineUnitValue {
  const index = TIMELINE_UNITS.indexOf(unit);
  return TIMELINE_UNITS[Math.max(index - 1, 0)];
}

/**
 * The browser's local UTC offset in hours (8 for UTC+8). It can also be used for aggregation.
 */
export function localTimeZoneHours(): number {
  return -new Date().getTimezoneOffset() / 60;
}

/**
 * Parse zero-padded, fixed-width strftime bucket labels: `2024`, `2024-05`, `2024-05-12`,
 * `2024-05-12 08`, `2024-05-12 08:30`, and `2024-05-12 08:30:59`.
 */
function parseBucketParts(dateStr: string): {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
} {
  const [datePart, timePart] = dateStr.split(' ');
  const dateFields = datePart.split('-');
  while (dateFields.length < 3) dateFields.push('01');
  const timeFields = (timePart ?? '').split(':').filter((piece) => piece !== '');
  while (timeFields.length < 3) timeFields.push('00');
  return {
    year: Number(dateFields[0]),
    month: Number(dateFields[1]),
    day: Number(dateFields[2]),
    hour: Number(timeFields[0]),
    minute: Number(timeFields[1]),
    second: Number(timeFields[2]),
  };
}

function partsToEpoch(
  parts: ReturnType<typeof parseBucketParts>,
  tzHours: number,
): number {
  const epochMs = Date.UTC(
    parts.year,
    parts.month - 1,
    parts.day,
    parts.hour,
    parts.minute,
    parts.second,
  );
  // Bucket labels use the display time zone. Subtract the offset to convert back to the UTC epoch.
  return Math.round(epochMs / 1000 - tzHours * 3600);
}

/**
 * A bucket's inclusive Unix-second interval `[start, end]`. The end is one second before the next
 * bucket starts, so the bounds can go straight into the query's start and end parameters.
 */
export function bucketRange(
  dateStr: string,
  unit: TimelineUnitValue,
  tzHours: number,
): { start: number; end: number } {
  const startParts = parseBucketParts(dateStr);
  const start = partsToEpoch(startParts, tzHours);
  const bumped = { ...startParts };
  switch (unit) {
    case 'year':
      bumped.year += 1;
      break;
    case 'month':
      bumped.month += 1;
      break;
    case 'day':
      bumped.day += 1;
      break;
    case 'hour':
      bumped.hour += 1;
      break;
    case 'minute':
      bumped.minute += 1;
      break;
    case 'second':
      bumped.second += 1;
      break;
  }
  // `Date.UTC` carries overflow automatically. Month 13 becomes January of the next year, and
  // second 60 rolls into the next minute.
  return { start, end: partsToEpoch(bumped, tzHours) - 1 };
}

/**
 * Format the event table's Time column as `YYYY-MM-DD HH:MM:SS` in the aggregation time zone.
 */
export function formatEpoch(epoch: number, tzHours: number): string {
  const shifted = new Date((epoch + tzHours * 3600) * 1000);
  const pad = (value: number) => String(value).padStart(2, '0');
  return (
    `${shifted.getUTCFullYear()}-${pad(shifted.getUTCMonth() + 1)}-${pad(shifted.getUTCDate())} ` +
    `${pad(shifted.getUTCHours())}:${pad(shifted.getUTCMinutes())}:${pad(shifted.getUTCSeconds())}`
  );
}

/**
 * Use the rightmost meaningful component for the axis label. The tooltip still shows the full
 * `date_str`.
 */
export function bucketShortLabel(dateStr: string, unit: TimelineUnitValue, tr: Translator = sourceText): string {
  switch (unit) {
    case 'year':
      return dateStr;
    case 'month':
      return dateStr.slice(5);
    case 'day':
      return dateStr.slice(8);
    case 'hour':
      return tr("{0}时", { 0: dateStr.slice(11) });
    case 'minute':
      return dateStr.slice(14);
    case 'second':
      return dateStr.slice(17);
  }
}

/** Human-readable range text for drill-down hints and the Undo button's title. */
export function formatRange(start: number, end: number, tzHours: number): string {
  return `${formatEpoch(start, tzHours)} ~ ${formatEpoch(end, tzHours)}`;
}

/** Chinese status labels. */
export function statusLabel(status: string, tr: Translator = sourceText): string {
  switch (status) {
    case 'buildRequired':
      return tr("未创建");
    case 'running':
      return tr("构建中");
    case 'stale':
      return tr("有新数据未处理");
    case 'ready':
      return tr("已就绪");
    default:
      return status;
  }
}

/**
 * Map datatype IDs to display names, mirroring the backend registry (1 = file, 2 = plugin
 * timeline).
 */
export function dataTypeLabel(dataType: number, tr: Translator = sourceText): string {
  switch (dataType) {
    case 1:
      return tr("文件");
    case 2:
      return tr("插件时间线");
    case 3:
      return tr("NTFS 变更日志");
    default:
      return tr("类型 {0}", { 0: dataType });
  }
}

export function flagTone(flag: string): string {
  if (!flag) return 'var(--text-secondary)';
  if (flag.includes('删除')) return 'var(--sev-critical-fg)';
  if (flag.includes('创建')) return 'var(--chart-2)';
  if (flag.includes('重命名')) return 'var(--chart-4)';
  if (flag.includes('属性') || flag.includes('权限')) return 'var(--chart-6)';
  if (flag.includes('访问')) return 'var(--chart-1)';
  if (flag.includes('修改') || flag.includes('内容')) return 'var(--chart-3)';
  return 'var(--text-secondary)';
}
