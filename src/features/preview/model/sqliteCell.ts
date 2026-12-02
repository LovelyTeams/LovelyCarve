// Display text and classes for the backend SqliteCell type, shared by the table and Deleted
// Records. Blob previews include the byte count without the contents.
import type { SqliteCell, SqliteQueryCell } from '../../../lib/ipc/sqlite';
import { formatBytes } from '../../../utils/format';

export function sqliteCellText(cell: SqliteCell | SqliteQueryCell): string {
  switch (cell.kind) {
    case 'null': return 'NULL';
    case 'integer': return String(cell.value);
    case 'real': return String(cell.value);
    case 'text': return cell.value;
    case 'blob': return `<BLOB ${formatBytes(cell.value.size)}>`;
  }
}

export function sqliteCellClass(cell: SqliteCell | SqliteQueryCell): string {
  if (cell.kind === 'null') return 'cell-null';
  if (cell.kind === 'blob') return 'cell-blob';
  return '';
}
