// Shared CSV and TSV delimiter values and types. The backend parses evidence files through
// fs_csv_preview and core/csv_table.rs. The frontend uses these constants to set delimiter choices
// and hints, then handles rendering, find, and sorting.

/** Supported delimiters include tab for TSV and semicolon and pipe variants of CSV. */
export const DELIMITERS = [',', ';', '\t', '|'] as const;
export type Delimiter = (typeof DELIMITERS)[number];
