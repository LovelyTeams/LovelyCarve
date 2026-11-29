import type { RecordColumn, RecordFieldKind, RecordMessageLayout, RecordPropertyLayout } from '../../../lib/ipc/analysisResults';

export type AnalysisPresentation = 'messages' | 'properties' | 'table' | 'gallery';

export const ANALYSIS_PRESENTATIONS: readonly AnalysisPresentation[] = ['messages', 'properties', 'table', 'gallery'];

/** A conversation's columns: the message body, its time, sender and
 *  direction, and every other visible column (shown with the message). */
export interface ResolvedMessageLayout {
  body: RecordColumn;
  time: RecordColumn | null;
  sender: RecordColumn | null;
  outgoing: RecordColumn | null;
  others: RecordColumn[];
}

/** Resolve a conversation only when every role names a column of its kind;
 *  an outdated or malformed hint falls back to the other views. */
export function resolveMessageLayout(layout: RecordMessageLayout | null | undefined, columns: RecordColumn[]): ResolvedMessageLayout | null {
  if (!layout) return null;
  const byId = new Map(columns.map(column => [column.id, column]));
  const body = byId.get(layout.body);
  if (!body || body.hidden || body.kind !== 'text') return null;
  const role = (id: string | null | undefined, kinds: RecordFieldKind[]): RecordColumn | null | undefined => {
    if (!id) return null;
    const column = byId.get(id);
    return column && kinds.includes(column.kind) ? column : undefined;
  };
  const time = role(layout.time, ['timestamp']);
  const sender = role(layout.sender, ['text', 'enum']);
  const outgoing = role(layout.outgoing, ['bool']);
  if (time === undefined || sender === undefined || outgoing === undefined) return null;
  const named = new Set([body, time, sender, outgoing].flatMap(column => (column ? [column.id] : [])));
  return { body, time, sender, outgoing, others: columns.filter(column => !column.hidden && !named.has(column.id)) };
}

/** Narrowest share of a flexible (free text) table column. */
export const FLEXIBLE_COLUMN_WIDTH = 200;

/** Table column width (px) by field kind, never by record contents: counts and
 *  flags stay narrow, a time with its zone (`… UTC+08:00`) fits whole and
 *  paths get room. Free text, lists and JSON return null: they share whatever
 *  width is left, at least {@link FLEXIBLE_COLUMN_WIDTH} each. */
export function columnWidth(kind: RecordFieldKind): number | null {
  switch (kind) {
    case 'bool': return 88;
    case 'int':
    case 'float':
    case 'duration': return 112;
    case 'size': return 120;
    case 'enum': return 140;
    case 'ip': return 152;
    case 'timestamp':
    case 'hash': return 240;
    case 'path':
    case 'file': return 280;
    case 'blob': return 140;
    case 'ref':
    case 'geo': return 200;
    case 'text':
    case 'url':
    case 'list':
    case 'json': return null;
  }
}

/** Resolve only complete, distinct, visible roles; malformed or outdated hints fall back to a table. */
export function resolvePropertyLayout(layout: RecordPropertyLayout | null | undefined, columns: RecordColumn[]) {
  if (!layout) return null;
  const visible = columns.filter(column => !column.hidden);
  const byId = new Map(visible.map(column => [column.id, column]));
  const ids = [layout.value, layout.label, layout.secondary].filter((id): id is string => typeof id === 'string');
  if (ids.length !== visible.length || new Set(ids).size !== ids.length || ids.some(id => !byId.has(id))) return null;
  const value = byId.get(layout.value);
  if (!value) return null;
  return { value, label: layout.label ? byId.get(layout.label) ?? null : null, secondary: layout.secondary ? byId.get(layout.secondary) ?? null : null };
}

/** A new installed plugin may improve presentation of an older run only when its visible shape still matches. */
export function compatiblePropertyLayout(columns: RecordColumn[], declared: RecordColumn[], layout: RecordPropertyLayout | null | undefined) {
  const visible = columns.filter(column => !column.hidden);
  const current = declared.filter(column => !column.hidden);
  if (visible.length !== current.length || visible.some(column => !current.some(field => field.id === column.id && field.kind === column.kind))) return null;
  return resolvePropertyLayout(layout, columns) ? layout ?? null : null;
}
