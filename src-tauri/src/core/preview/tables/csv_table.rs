//! Parse CSV and TSV into a row-and-column model for the native CsvViewer. Read evidence bytes
//! through `fs_tree::read_file_limited` and return parsed rows. The frontend handles rendering,
//! search, and sorting, as with the other structured native previews.
//!
//! Use the permissive RFC 4180 interpretation from `src/lib/table/csv.ts`.
//! - Split fields on the delimiter and records on `\n`, `\r\n`, or bare `\r`.
//! - Double quotes can wrap a field. Inside quotes, delimiters and line breaks are literal, and
//!   `""` represents one quote.
//! - A quote starts a quoted field only at its beginning. Treat the quote in `a"b` as literal.
//! - A final newline does not add another record. Keep interior blank lines as records with one
//!   empty field.
//! - Preserve field whitespace exactly.

use serde::Serialize;

/// Delimiter candidates in tie-breaking order: tab for TSV and CSV variants including semicolon and
/// pipe.
pub const DELIMITERS: [char; 4] = [',', ';', '\t', '|'];

/// Cap returned data at `MAX_ROWS` and set `truncated_rows` when exceeded. `total_rows` still
/// counts all parsed rows in the read window. This bounds IPC even if the frontend virtualizes more
/// rows.
pub const MAX_ROWS: usize = 50_000;

/// Parse result serialized in camelCase to match the frontend `CsvTable` contract.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvTable {
    /// The delimiter used, as a one-character string.
    pub delimiter: String,
    /// True for a detected delimiter and false for one selected by the caller.
    pub sniffed: bool,
    /// Rows in file order, including any header row. The frontend pads shorter rows to `col_count`.
    /// Return at most `MAX_ROWS` rows.
    pub rows: Vec<Vec<String>>,
    /// Maximum displayed column count, used to pad ragged rows.
    pub col_count: usize,
    /// Total parsed rows in the read window, for the row-count notice.
    pub total_rows: usize,
    /// The total exceeded `MAX_ROWS`, and only that many leading rows are returned.
    pub truncated_rows: bool,
    /// The caller sets this flag when the read cap allowed only a prefix of the file to be parsed.
    pub truncated_bytes: bool,
}

/// Parse a delimiter such as comma or tab as one character. Empty or `"auto"` requests detection
/// and returns None. Take the first character of a longer value.
pub fn delimiter_from_str(s: Option<&str>) -> Option<char> {
    match s {
        None => None,
        Some(s) if s.is_empty() || s == "auto" => None,
        Some(s) => s.chars().next(),
    }
}

/// Count each delimiter candidate outside quotes in the first few rows. Use the most frequent. If
/// all counts are zero, default to comma. Break ties in `DELIMITERS` order.
fn sniff_delimiter(chars: &[char]) -> char {
    let mut counts = [0usize; DELIMITERS.len()];
    let mut in_quotes = false;
    let mut lines = 0usize;
    // Detect from an initial sample capped at roughly 64K characters.
    let cap = chars.len().min(64 * 1024);
    let mut i = 0;
    while i < cap {
        let c = chars[i];
        if in_quotes {
            if c == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    i += 2; // Skip the two characters in an escaped quote.
                    continue;
                }
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_quotes = true;
            i += 1;
            continue;
        }
        if c == '\n' {
            lines += 1;
            if lines >= 20 {
                break;
            }
            i += 1;
            continue;
        }
        for (k, d) in DELIMITERS.iter().enumerate() {
            if c == *d {
                counts[k] += 1;
                break;
            }
        }
        i += 1;
    }
    let mut best = 0usize;
    let mut best_n = 0usize;
    for (k, &n) in counts.iter().enumerate() {
        if n > best_n {
            best_n = n;
            best = k;
        }
    }
    if best_n > 0 {
        DELIMITERS[best]
    } else {
        ','
    }
}

/// Parse CSV or TSV into potentially ragged rows. Empty input returns no rows.
fn parse_rows(chars: &[char], delimiter: char) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    // Track whether any character has been appended to the field. At its start, a quote can open a
    // quoted field. Later quotes are literal.
    let mut field_start = true;
    let n = chars.len();
    let mut i = 0;

    while i < n {
        let c = chars[i];
        if in_quotes {
            if c == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    field.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
                i += 1;
                continue;
            }
            field.push(c);
            i += 1;
            continue;
        }
        if c == '"' && field_start {
            in_quotes = true;
            field_start = false;
            i += 1;
            continue;
        }
        if c == delimiter {
            row.push(std::mem::take(&mut field));
            field_start = true;
            i += 1;
            continue;
        }
        if c == '\n' {
            row.push(std::mem::take(&mut field));
            field_start = true;
            rows.push(std::mem::take(&mut row));
            i += 1;
            continue;
        }
        if c == '\r' {
            row.push(std::mem::take(&mut field));
            field_start = true;
            rows.push(std::mem::take(&mut row));
            i += if chars.get(i + 1) == Some(&'\n') {
                2
            } else {
                1
            }; // Treat CRLF and bare CR as one record separator each.
            continue;
        }
        field.push(c);
        field_start = false;
        i += 1;
    }

    // At EOF, append a final record only when there is pending content. A trailing newline does not
    // produce an empty row.
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Parse bytes as a table. A missing `delimiter` requests detection. The caller supplies
/// `truncated_bytes` when the file exceeded its read window.
pub fn parse(data: &[u8], delimiter: Option<char>, truncated_bytes: bool) -> CsvTable {
    // Decode lossy UTF-8, replacing invalid bytes with U+FFFD as the frontend's nonfatal
    // TextDecoder does. Strip a leading BOM.
    let mut text = String::from_utf8_lossy(data).into_owned();
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    let chars: Vec<char> = text.chars().collect();

    let (delim, sniffed) = match delimiter {
        Some(d) => (d, false),
        None => (sniff_delimiter(&chars), true),
    };

    let mut rows = parse_rows(&chars, delim);
    let total_rows = rows.len();
    let truncated_rows = total_rows > MAX_ROWS;
    if truncated_rows {
        rows.truncate(MAX_ROWS);
    }
    let col_count = rows.iter().map(|r| r.len()).max().unwrap_or(0);

    CsvTable {
        delimiter: delim.to_string(),
        sniffed,
        rows,
        col_count,
        total_rows,
        truncated_rows,
        truncated_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, delim: char) -> Vec<Vec<String>> {
        parse_rows(&text.chars().collect::<Vec<_>>(), delim)
    }

    fn sniff(text: &str) -> char {
        sniff_delimiter(&text.chars().collect::<Vec<_>>())
    }

    #[test]
    fn parses_simple_comma_table() {
        assert_eq!(
            rows("a,b,c\n1,2,3", ','),
            vec![vec!["a", "b", "c"], vec!["1", "2", "3"]]
        );
    }

    #[test]
    fn no_trailing_empty_row_for_final_newline() {
        assert_eq!(
            rows("a,b\n1,2\n", ','),
            vec![vec!["a", "b"], vec!["1", "2"]]
        );
    }

    #[test]
    fn handles_crlf_and_final_crlf() {
        assert_eq!(
            rows("a,b\r\n1,2\r\n", ','),
            vec![vec!["a", "b"], vec!["1", "2"]]
        );
    }

    #[test]
    fn keeps_delimiters_and_newlines_inside_quotes() {
        assert_eq!(
            rows("\"a,1\",\"line\nbreak\",z", ','),
            vec![vec!["a,1", "line\nbreak", "z"]]
        );
    }

    #[test]
    fn unescapes_doubled_quotes() {
        assert_eq!(
            rows("\"she said \"\"hi\"\"\",ok", ','),
            vec![vec!["she said \"hi\"", "ok"]]
        );
    }

    #[test]
    fn quote_not_at_field_start_is_literal() {
        assert_eq!(rows("a\"b,c", ','), vec![vec!["a\"b", "c"]]);
    }

    #[test]
    fn empty_fields_and_ragged_rows() {
        assert_eq!(rows("a,,c\nd", ','), vec![vec!["a", "", "c"], vec!["d"]]);
    }

    #[test]
    fn keeps_blank_middle_line_as_single_empty_field() {
        assert_eq!(rows("a\n\nb", ','), vec![vec!["a"], vec![""], vec!["b"]]);
    }

    #[test]
    fn parses_tsv() {
        assert_eq!(
            rows("a\tb\n1\t2", '\t'),
            vec![vec!["a", "b"], vec!["1", "2"]]
        );
    }

    #[test]
    fn empty_input_is_empty() {
        assert!(rows("", ',').is_empty());
    }

    #[test]
    fn sniffs_comma_semicolon_tab() {
        assert_eq!(sniff("a,b,c\n1,2,3"), ',');
        assert_eq!(sniff("a;b;c\n1;2;3"), ';');
        assert_eq!(sniff("a\tb\tc\n1\t2\t3"), '\t');
    }

    #[test]
    fn sniff_ignores_delimiters_inside_quotes() {
        assert_eq!(sniff("\"a,a,a\";b\n\"c,c,c\";d"), ';');
    }

    #[test]
    fn sniff_falls_back_to_comma_for_single_column() {
        assert_eq!(sniff("single-column\nvalue"), ',');
    }

    #[test]
    fn parse_strips_bom_and_reports_sniffed() {
        let table = parse("\u{feff}a,b\n1,2".as_bytes(), None, false);
        assert_eq!(table.delimiter, ",");
        assert!(table.sniffed);
        assert_eq!(table.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert_eq!(table.col_count, 2);
        assert_eq!(table.total_rows, 2);
        assert!(!table.truncated_rows);
    }

    #[test]
    fn parse_honors_explicit_delimiter() {
        let table = parse("a;b\n1;2".as_bytes(), delimiter_from_str(Some(";")), false);
        assert_eq!(table.delimiter, ";");
        assert!(!table.sniffed);
        assert_eq!(table.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
    }

    #[test]
    fn parse_caps_rows_and_reports_total() {
        let mut text = String::new();
        for i in 0..(MAX_ROWS + 100) {
            text.push_str(&format!("r{i}\n"));
        }
        let table = parse(text.as_bytes(), Some(','), false);
        assert_eq!(table.rows.len(), MAX_ROWS);
        assert_eq!(table.total_rows, MAX_ROWS + 100);
        assert!(table.truncated_rows);
    }
}
