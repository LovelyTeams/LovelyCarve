export interface JsonExportEnvelope {
  exported_at: string;
  title: string;
  data: unknown;
  meta?: Record<string, unknown>;
}

const FILENAME_REPLACEMENT = '_';

export function sanitizeExportFilename(value: string, fallback = 'export', maxLength = 120): string {
  const safe = value
    .trim()
    .replace(/[\\/:*?"<>|]+/g, FILENAME_REPLACEMENT)
    .replace(/\s+/g, FILENAME_REPLACEMENT)
    .replace(/_+/g, FILENAME_REPLACEMENT)
    .replace(/^_+|_+$/g, '')
    .slice(0, maxLength);
  return safe || fallback;
}

export function stringifyExportValue(value: unknown): string {
  if (value === null || value === undefined) return '';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean' || typeof value === 'bigint') {
    return String(value);
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

export function previewExportValue(value: unknown, maxLength = 160): string {
  const text = stringifyExportValue(value);
  if (maxLength <= 0 || text.length <= maxLength) return text;
  return `${text.slice(0, Math.max(0, maxLength - 3))}...`;
}

export function isExportValueTruncated(value: unknown, maxLength = 160): boolean {
  return maxLength > 0 && stringifyExportValue(value).length > maxLength;
}

export function buildJsonExport(title: string, data: unknown, meta?: Record<string, unknown>): string {
  const envelope: JsonExportEnvelope = {
    exported_at: new Date().toISOString(),
    title,
    data,
  };
  if (meta) envelope.meta = meta;
  return JSON.stringify(envelope, null, 2);
}

export function recordsToCsv(rows: Array<Record<string, unknown>>, columns?: string[]): string {
  const resolvedColumns = columns && columns.length > 0
    ? columns
    : Array.from(rows.reduce((set, row) => {
      for (const key of Object.keys(row)) set.add(key);
      return set;
    }, new Set<string>()));

  const lines = [resolvedColumns.map(csvEscape).join(',')];
  for (const row of rows) {
    lines.push(resolvedColumns.map(column => csvEscape(stringifyExportValue(row[column]))).join(','));
  }
  return lines.join('\n');
}

// Treat evidence values such as file names, paths, registry values, and plugin values as untrusted.
// Excel, WPS, and LibreOffice can interpret cells starting with `=`, `+`, `-`, `@`, tab, or
// carriage return as formulas, including `=HYPERLINK(...)` and DDE. Prefix an apostrophe to force
// text interpretation, following OWASP's CSV injection guidance. Preserve plain negatives such as
// `-12` and `-3.5` because they are interpreted as numbers and should keep their numeric type. This
// matches the backend's `commands::quote_csv_field`.
const FORMULA_LEAD = /^[-=+@\t\r]/;
const PLAIN_NEGATIVE_NUMBER = /^-\d+(\.\d+)?$/;

function neutralizeFormula(value: string): string {
  return FORMULA_LEAD.test(value) && !PLAIN_NEGATIVE_NUMBER.test(value) ? `'${value}` : value;
}

function csvEscape(value: string): string {
  const cell = neutralizeFormula(value);
  if (/[",\r\n]/.test(cell)) {
    return `"${cell.replace(/"/g, '""')}"`;
  }
  return cell;
}

// Tab-separated clipboard text uses the same formula rule. Replace embedded tabs, carriage returns,
// newlines, and other controls with visible control pictures such as ␉, ␍, and ␊. CSV-style quoting
// works in spreadsheets that parse quoted fields, while tools such as Word and Notepad still split
// on embedded newlines. That can leave a new row whose first character bypassed the formula rule.
// Substitution keeps one row per record and a fixed column count wherever the text is pasted, and
// exposes hidden control characters in file names. Also prefix an apostrophe before a leading
// double quote because Excel can strip quotes from `"=1+1"` and then evaluate the formula.
const CONTROL_CHAR = /[\u0000-\u001f\u007f]/g;

export function tsvEscape(value: string): string {
  const cell = value.startsWith('"') ? `'${value}` : neutralizeFormula(value);
  return cell.replace(CONTROL_CHAR, char => {
    const code = char.charCodeAt(0);
    return String.fromCharCode(code === 0x7f ? 0x2421 : 0x2400 + code);
  });
}
