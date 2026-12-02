import type { RecordColumn } from '../../../lib/ipc/analysisResults';

/**
 * One record type's column choices: column id → shown in the table. Only choices that differ from
 * the plugin's declaration are kept, so a field that a newer plugin version adds, or whose default
 * it changes, follows the declaration until the user chooses otherwise.
 */
export type ColumnChoices = Readonly<Record<string, boolean>>;

/** The column choices of every record type, keyed by {@link recordTypeKey}. */
export type ColumnPreferences = Readonly<Record<string, ColumnChoices>>;

/** The key a record type's reading preferences are kept under, shared by every evidence and case. */
export function recordTypeKey(node: { pluginId: string; artifactType: string }): string {
  return `${node.pluginId}::${node.artifactType}`;
}

/** Whether the table shows a column: the user's choice, else the plugin's declaration (`hidden`). */
export function isColumnShown(column: RecordColumn, choices: ColumnChoices): boolean {
  return choices[column.id] ?? !column.hidden;
}

/** The table's columns, in declaration order. */
export function shownColumns(columns: readonly RecordColumn[], choices: ColumnChoices): RecordColumn[] {
  return columns.filter(column => isColumnShown(column, choices));
}

/** The choices after showing or hiding one column; a choice equal to the declaration is dropped. */
export function chooseColumn(choices: ColumnChoices, column: RecordColumn, shown: boolean): ColumnChoices {
  const next: Record<string, boolean> = { ...choices };
  delete next[column.id];
  if (shown === column.hidden) next[column.id] = shown;
  return next;
}

/** Whether any of these columns is shown differently from the plugin's declaration. */
export function columnsCustomized(columns: readonly RecordColumn[], choices: ColumnChoices): boolean {
  return columns.some(column => isColumnShown(column, choices) === column.hidden);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

/**
 * Read stored column choices, keeping only well-formed entries: storage that another version wrote,
 * or that was damaged, must not keep the records from showing.
 */
export function parseColumnPreferences(raw: string | null): ColumnPreferences {
  if (!raw) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (!isPlainObject(parsed)) return {};
  const preferences: Record<string, ColumnChoices> = {};
  for (const [key, value] of Object.entries(parsed)) {
    if (!isPlainObject(value)) continue;
    const choices = Object.fromEntries(Object.entries(value).filter((entry): entry is [string, boolean] => typeof entry[1] === 'boolean'));
    if (Object.keys(choices).length) preferences[key] = choices;
  }
  return preferences;
}
