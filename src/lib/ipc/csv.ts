import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';



// CSV and TSV preview in the native-format view. These types mirror the camelCase serialized output
// of `core/csv_table.rs`. Rust parses the data, and the frontend renders it and handles search and
// sort interactions.

/** CSV or TSV table parsed by the backend. */
export interface CsvTable {
  /** Delimiter actually used: one of `","`, `";"`, `"\t"`, or the pipe character. */
  delimiter: string;
  /**
   * True if the backend detected the delimiter automatically, false if the caller specified it.
   */
  sniffed: boolean;
  /**
   * All returned rows in file order, including any header. Rows can have different lengths and are
   * padded to `colCount`.
   */
  rows: string[][];
  /** Maximum column count across returned rows. Pad to this width when rendering. */
  colCount: number;
  /** Total rows parsed within the read window, for the “N rows” indicator. */
  totalRows: number;
  /** The row limit was exceeded, so `rows` contains only the first rows. */
  truncatedRows: boolean;
  /** The file exceeded the read limit, so only its initial bytes were parsed. */
  truncatedBytes: boolean;
}

/**
 * Parse a CSV or TSV file in the image into a table. Omit `delimiter` or pass `'auto'` to let the
 * backend detect it. Pass `','`, `';'`, `'\t'`, or `'|'` to select it explicitly. The frontend
 * calls again when the delimiter changes.
 */
export function fsCsvPreview(args: {
  imageId: ImageId;
  nodeId: NodeId;
  delimiter?: string;
}): Promise<CsvTable> {
  return invokeCmd<CsvTable>('fs_csv_preview', args);
}
