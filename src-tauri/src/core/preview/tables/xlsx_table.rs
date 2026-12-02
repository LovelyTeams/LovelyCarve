//! Build per-sheet preview models for XLSX, XLSM, XLS, XLSB, and ODS for XlsxViewer. Read evidence
//! bytes through `fs_tree::read_file_limited`. calamine supplies values, merges, and visibility
//! across formats. For XLSX and XLSM, umya-spreadsheet adds fonts, fills, borders, alignment,
//! formats, and built-in theme colors. Return formatted cell text and inline CSS. The frontend
//! renders the table and highlights search terms.
//!
//! Preserve spreadsheet colors and borders from the evidence without mapping them to UI theme
//! tokens. Value, format, merge, and visibility semantics follow the earlier ExcelJS-backed
//! `src/lib/office/xlsx.ts` preview.
//!
//! umya can panic while reading well-formed ZIPs with malformed OOXML, such as a missing sheetId or
//! name. Run the style overlay inside `std::panic::catch_unwind` and fall back to values with empty
//! styles. Release builds use `panic = "unwind"` so this works there too. calamine uses owned
//! `worksheet_range` because the zero-copy `*_ref` paths are unimplemented for XLS and ODS. Its
//! failures return `Err`.

mod workbook;
pub use workbook::parse;
mod format;
use format::*;
mod style;
use style::*;

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};

use calamine::{open_workbook_auto_from_rs, Data, ExcelDateTime, Reader, SheetVisible, Sheets};
use chrono::{Datelike, NaiveDateTime, Timelike};
use serde::Serialize;
use umya_spreadsheet::EnumTrait;

/// Maximum sheet rows, matching the frontend's former DEFAULT_ROW_CAP. Flag and truncate sheets
/// above it.
pub const ROW_CAP: usize = 2000;
/// Maximum sheet columns, matching the former DEFAULT_COL_CAP. Bounds spreadsheets containing many
/// ghost columns.
pub const COL_CAP: usize = 200;
/// Maximum materialized cells across the workbook. Multiple sheets can exceed the IPC budget even
/// when each is within ROW_CAP and COL_CAP. Stop materializing later rows at this limit.
pub const TOTAL_CELL_CAP: usize = 400_000;

/// Budget for rich styles and merged-cell parsing. umya materializes a full workbook, and merge
/// parsing scans whole sheet XML. Run them only if all sheets fit the preview window and nonempty
/// cells within it fit this budget. Large workbooks return values only and show a styles and merges
/// omitted notice.
pub const HEAVY_CELL_BUDGET: usize = 200_000;

/// One visible cell with text and prebuilt CSS for color, font, alignment, and borders. Covered
/// merge cells are omitted. The anchor carries rowspan and colspan for the browser. The camelCase
/// shape matches the former frontend `{ text, style, rowspan?, colspan? }`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XlsxCell {
    /// Formatted cell text for numbers and dates. Empty cells use an empty string.
    pub text: String,
    /// Inline CSS passed directly to Vue `:style`. Always empty for XLS, XLSB, and ODS, and empty
    /// when no styles are available.
    pub style: String,
    /// Row span of a merged anchor, present when greater than one. Covered cells are absent from
    /// the rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rowspan: Option<u32>,
    /// Column span of a merged anchor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colspan: Option<u32>,
}

/// One worksheet.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XlsxSheet {
    /// Worksheet name.
    pub name: String,
    /// Hidden or very hidden, meaning visibility differs from Visible. Expose this to forensic
    /// users.
    pub hidden: bool,
    /// VeryHidden can be made visible only through VBA. This flag lets the frontend distinguish it
    /// from ordinary hidden sheets.
    pub very_hidden: bool,
    /// Rows of visible cells, excluding covered merge cells and padded to col_count. At most
    /// ROW_CAP rows.
    pub rows: Vec<Vec<XlsxCell>>,
    /// Rendered width for A, B, C, and later column headers. Capped at COL_CAP.
    pub col_count: usize,
    /// The actual row count exceeded ROW_CAP. Return only the first ROW_CAP rows.
    pub truncated_rows: bool,
    /// The actual column count exceeded COL_CAP. Return only the first COL_CAP columns.
    pub truncated_cols: bool,
}

/// Parsed workbook serialized in camelCase for the frontend XlsxTable interface.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XlsxTable {
    /// Sheet models in workbook order.
    pub sheets: Vec<XlsxSheet>,
    /// Detected format: xlsx, xlsm, xls, xlsb, or ods.
    pub format: String,
    /// The format has no rich styles available here, as with XLS, XLSB, or ODS. The frontend uses
    /// this for its unavailable notice.
    pub styles_unavailable: bool,
    /// Styles and merged cells were skipped in a format that can support them because it exceeded
    /// the preview window or cell budget. Show values and expose the omission in the frontend.
    pub heavy_skipped: bool,
    /// File exceeds the read limit and only its prefix was parsed. A truncated ZIP or compound file
    /// can fail or return incomplete results.
    pub truncated_bytes: bool,
    /// Stopped materializing rows when TOTAL_CELL_CAP was reached across the workbook.
    pub truncated_total: bool,
}

/// umya cell style overlay, with inline CSS and a numeric format string for the calamine value
/// renderer.
struct CellMeta {
    css: String,
    /// numFmt string, such as "#,##0.00" or "yyyy-mm-dd". An empty string means no format.
    numfmt: String,
}

#[cfg(test)]
mod tests;
