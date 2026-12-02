//! Workbook parsing, bounded sheet projection and merge metadata.
use super::*;

/// Parse spreadsheet bytes from evidence into sheet tables and inline styles. Detect from contents
/// even if the extension was changed. The caller supplies `truncated_bytes` when the input hit the
/// read cap.
pub fn parse(data: &[u8], truncated_bytes: bool) -> anyhow::Result<XlsxTable> {
    // calamine detects XLSX, XLSM, XLS, XLSB, and ODS by magic bytes. Cursor<&[u8]> meets Read,
    // Seek, and Clone without copying the underlying bytes.
    let mut wb = open_workbook_auto_from_rs(Cursor::new(data)).map_err(|err| {
        anyhow::anyhow!("无法识别为 Excel 工作簿（仅支持 .xlsx/.xlsm/.xls/.xlsb/.ods）：{err}")
    })?;

    // Determine the format label and style availability. Sheets::Xlsx uses one reader for XLSX and
    // XLSM, so check for vbaProject.bin to distinguish their display labels.
    let (format, styles_unavailable) = match &wb {
        Sheets::Xlsx(_) => (
            if has_vba_project(data) {
                "xlsm"
            } else {
                "xlsx"
            }
            .to_string(),
            false,
        ),
        Sheets::Xls(_) => ("xls".to_string(), true),
        Sheets::Xlsb(_) => ("xlsb".to_string(), true),
        Sheets::Ods(_) => ("ods".to_string(), true),
    };

    // Collect owned sheet names and visibility before mutably borrowing the workbook to read
    // ranges.
    let sheets_meta: Vec<(String, bool, bool)> = wb
        .sheets_metadata()
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                !matches!(s.visible, SheetVisible::Visible),
                matches!(s.visible, SheetVisible::VeryHidden),
            )
        })
        .collect();

    // ── Phase 1: Stream raw cell values in each sheet's preview window ──
    // Rows arrive in increasing order, so stop beyond ROW_CAP. Also detect workbooks larger than
    // the preview window. Rich styles materialize the workbook through umya, and merge parsing
    // scans whole sheet XML. Reserve both passes for small enough workbooks and return values only
    // for large or tall ones. Delay text formatting until umya supplies numFmt.
    struct SheetVals {
        cells: HashMap<(u32, u32), Data>,
        max_row: u32,
        max_col: u32,
        read_ok: bool,
    }
    let mut per_sheet: Vec<SheetVals> = Vec::with_capacity(sheets_meta.len());
    let mut window_overflow = false;
    let mut in_window_cells = 0usize;
    for (name, _h, _vh) in &sheets_meta {
        let mut cells: HashMap<(u32, u32), Data> = HashMap::new();
        let mut max_row = 0u32;
        let mut max_col = 0u32;
        let mut read_ok = true;
        // calamine's worksheet_range materializes a dense bounding rectangle. Two cells at A1 and
        // XFD1048576 could require roughly 17 billion slots. For XLSX, XLSM, and XLSB stream one
        // cell at a time, discard cells outside the window, and stop past ROW_CAP because rows
        // arrive in order. XLS and ODS lack a streaming reader here and use worksheet_range, with
        // much smaller possible grids.
        macro_rules! drain_cells {
            ($reader:expr) => {{
                match $reader {
                    Ok(mut rdr) => {
                        while let Ok(Some(cell)) = rdr.next_cell() {
                            let (r0, c0) = cell.get_position();
                            if r0 as usize >= ROW_CAP {
                                max_row = max_row.max(r0.saturating_add(1));
                                break; // Rows arrive in order. Stop once one exceeds the row cap after marking overflow.
                            }
                            max_row = max_row.max(r0 + 1);
                            max_col = max_col.max(c0.saturating_add(1));
                            if c0 as usize >= COL_CAP {
                                continue;
                            }
                            let data: Data = cell.get_value().clone().into();
                            if matches!(data, Data::Empty) {
                                continue;
                            }
                            cells.insert((r0 + 1, c0 + 1), data);
                        }
                    }
                    Err(_) => read_ok = false,
                }
            }};
        }
        match &mut wb {
            Sheets::Xlsx(x) => drain_cells!(x.worksheet_cells_reader(name)),
            Sheets::Xlsb(x) => drain_cells!(x.worksheet_cells_reader(name)),
            other => match other.worksheet_range(name) {
                Ok(range) => {
                    let (sr, sc) = range.start().unwrap_or((0, 0));
                    let h = range.height() as u32;
                    let w = range.width() as u32;
                    max_row = if h == 0 { 0 } else { sr.saturating_add(h) };
                    max_col = if w == 0 { 0 } else { sc.saturating_add(w) };
                    for (i, row) in range.rows().enumerate() {
                        let r = sr + i as u32 + 1;
                        if r as usize > ROW_CAP {
                            break;
                        }
                        for (j, cell) in row.iter().enumerate() {
                            if matches!(cell, Data::Empty) {
                                continue;
                            }
                            let c = sc + j as u32 + 1;
                            if c as usize > COL_CAP {
                                continue;
                            }
                            cells.insert((r, c), cell.clone());
                        }
                    }
                }
                Err(_) => read_ok = false,
            },
        }
        if max_row as usize > ROW_CAP || max_col as usize > COL_CAP {
            window_overflow = true;
        }
        in_window_cells += cells.len();
        per_sheet.push(SheetVals {
            cells,
            max_row,
            max_col,
            read_ok,
        });
    }

    // Load styles and merges only when the workbook fits the window and the number of nonempty
    // cells is within budget. Otherwise, return values only.
    let do_heavy = !window_overflow && in_window_cells <= HEAVY_CELL_BUDGET;

    // Collect owned merged regions keyed by sheet name. Only call load_merged_regions when do_heavy
    // is true because it scans entire sheet XML. Only XLSX and XLS expose merge APIs. Tuples use
    // inclusive zero-based top, left, bottom, and right coordinates.
    let merges = if do_heavy {
        collect_merges(&mut wb, &sheets_meta)
    } else {
        HashMap::new()
    };

    // Load rich styles only for XLSX or XLSM when do_heavy is true. umya materializes the full
    // workbook and can panic on malformed OOXML. Catch that panic and return values with empty
    // styles instead.
    let umya_book = if do_heavy && !styles_unavailable {
        catch_unwind(AssertUnwindSafe(|| {
            umya_spreadsheet::reader::xlsx::read_reader(Cursor::new(data), true)
        }))
        .ok()
        .and_then(|r| r.ok())
    } else {
        None
    };

    // Let the frontend show an omission notice when size limits skip styles and merges for XLSX or
    // XLSM.
    let heavy_skipped = !do_heavy && !styles_unavailable;

    // ── Phase 3: Materialize sheet rows and render texts from raw data, umya styles, and merges ──
    let mut sheets = Vec::with_capacity(sheets_meta.len());
    let mut emitted_total = 0usize;
    let mut truncated_total = false;

    for ((name, hidden, very_hidden), vals) in sheets_meta.iter().zip(per_sheet) {
        // Return an empty model for an unreadable sheet and continue with the others.
        if !vals.read_ok {
            sheets.push(empty_sheet(name, *hidden, *very_hidden));
            continue;
        }

        // umya style and numFmt map keyed by one-based (row, col). Empty unless do_heavy is true on
        // XLSX or XLSM.
        let (style_map, style_max_row, style_max_col) = match umya_book.as_ref() {
            Some(book) => umya_sheet_styles(book, name),
            None => (HashMap::new(), 0, 0),
        };

        // Turn merged regions into anchor spans, a covered-cell set, and maximum row and column
        // positions.
        let mut anchor: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
        let mut covered: HashSet<(u32, u32)> = HashSet::new();
        let mut merge_max_row = 0u32;
        let mut merge_max_col = 0u32;
        if let Some(regions) = merges.get(name) {
            for &(r0, c0, r1, c1) in regions {
                // Normalize reversed ranges such as "B1:A1" before subtracting unsigned
                // coordinates.
                let (tr, br) = (r0.min(r1), r0.max(r1));
                let (tc, bc) = (c0.min(c1), c0.max(c1));
                merge_max_row = merge_max_row.max(br.saturating_add(1));
                merge_max_col = merge_max_col.max(bc.saturating_add(1));
                let rowspan = br - tr + 1;
                let colspan = bc - tc + 1;
                // Skip anchors outside the materialization window.
                if (rowspan > 1 || colspan > 1)
                    && (tr as usize) < ROW_CAP
                    && (tc as usize) < COL_CAP
                {
                    anchor.insert((tr + 1, tc + 1), (rowspan, colspan));
                }
                // Clip the covered rectangle to the one-based ROW_CAP by COL_CAP window before
                // expanding it. A whole-sheet merge would otherwise allocate billions of entries.
                // Skip empty clipped rectangles.
                let r_hi = br.min(ROW_CAP as u32 - 1);
                let c_hi = bc.min(COL_CAP as u32 - 1);
                for r in tr..=r_hi {
                    for c in tc..=c_hi {
                        if r == tr && c == tc {
                            continue;
                        }
                        covered.insert((r + 1, c + 1));
                    }
                }
            }
        }

        let max_row = vals.max_row.max(style_max_row).max(merge_max_row) as usize;
        let max_col = vals.max_col.max(style_max_col).max(merge_max_col) as usize;
        let mut truncated_rows = max_row > ROW_CAP;
        let truncated_cols = max_col > COL_CAP;
        let row_count = max_row.min(ROW_CAP);
        let col_count = max_col.min(COL_CAP);

        // When the total cell budget runs out, leave this sheet and following sheets empty and flag
        // them as truncated.
        if emitted_total >= TOTAL_CELL_CAP {
            truncated_total = true;
            sheets.push(XlsxSheet {
                name: name.clone(),
                hidden: *hidden,
                very_hidden: *very_hidden,
                rows: Vec::new(),
                col_count,
                truncated_rows: true,
                truncated_cols,
            });
            continue;
        }

        // Materialize rectangular rows, omitting cells covered by merges and setting spans on
        // anchors. Keep ordinary empty cells for alignment.
        let mut rows = Vec::with_capacity(row_count);
        for r in 1..=row_count as u32 {
            let mut row_cells = Vec::new();
            for c in 1..=col_count as u32 {
                let key = (r, c);
                if covered.contains(&key) {
                    continue;
                }
                let (rowspan, colspan) = match anchor.get(&key) {
                    Some(&(rs, cs)) => (Some(rs), Some(cs)),
                    None => (None, None),
                };
                let numfmt = style_map.get(&key).map(|m| m.numfmt.as_str()).unwrap_or("");
                let text = match vals.cells.get(&key) {
                    Some(data) => render_cell(data, numfmt),
                    None => String::new(),
                };
                let style = style_map
                    .get(&key)
                    .map(|m| m.css.clone())
                    .unwrap_or_default();
                row_cells.push(XlsxCell {
                    text,
                    style,
                    rowspan,
                    colspan,
                });
                emitted_total += 1;
            }
            rows.push(row_cells);
            // If materialization reaches the total budget, skip the remaining rows in this sheet
            // and mark it truncated.
            if emitted_total >= TOTAL_CELL_CAP && (r as usize) < row_count {
                truncated_total = true;
                truncated_rows = true;
                break;
            }
        }

        sheets.push(XlsxSheet {
            name: name.clone(),
            hidden: *hidden,
            very_hidden: *very_hidden,
            rows,
            col_count,
            truncated_rows,
            truncated_cols,
        });
    }

    Ok(XlsxTable {
        sheets,
        format,
        styles_unavailable,
        heavy_skipped,
        truncated_bytes,
        truncated_total,
    })
}

/// Empty model for an unreadable or empty sheet.
pub(super) fn empty_sheet(name: &str, hidden: bool, very_hidden: bool) -> XlsxSheet {
    XlsxSheet {
        name: name.to_string(),
        hidden,
        very_hidden,
        rows: Vec::new(),
        col_count: 0,
        truncated_rows: false,
        truncated_cols: false,
    }
}

/// Check for `xl/vbaProject.bin` using the OOXML dependency's ZIP reader solely to distinguish XLSX
/// and XLSM labels.
pub(super) fn has_vba_project(data: &[u8]) -> bool {
    match zip::ZipArchive::new(Cursor::new(data)) {
        Ok(mut z) => z.by_name("xl/vbaProject.bin").is_ok(),
        Err(_) => false,
    }
}

/// Collect owned merged regions. Only the concrete XLSX and XLS readers have a merge API. XLSB and
/// ODS return an empty list. The tuple is a zero-based inclusive rectangle (top, left, bottom,
/// right).
pub(super) fn collect_merges(
    wb: &mut Sheets<Cursor<&[u8]>>,
    sheets_meta: &[(String, bool, bool)],
) -> HashMap<String, Vec<(u32, u32, u32, u32)>> {
    let mut merges: HashMap<String, Vec<(u32, u32, u32, u32)>> = HashMap::new();
    match wb {
        Sheets::Xlsx(xlsx) => {
            for (name, _hidden, _very_hidden) in sheets_meta {
                match xlsx.merge_cells_by_sheet_name(name) {
                    Ok(dimensions) => {
                        merges.insert(
                            name.clone(),
                            dimensions
                                .into_iter()
                                .map(|dimension| {
                                    (
                                        dimension.start.0,
                                        dimension.start.1,
                                        dimension.end.0,
                                        dimension.end.1,
                                    )
                                })
                                .collect(),
                        );
                    }
                    Err(error) => tracing::warn!("读取工作表 {name} 的合并区域失败：{error}"),
                }
            }
        }
        Sheets::Xls(xls) => {
            for (name, _hidden, _very_hidden) in sheets_meta {
                match xls.merge_cells_by_sheet_name(name) {
                    Ok(dimensions) => {
                        merges.insert(
                            name.clone(),
                            dimensions
                                .into_iter()
                                .map(|dimension| {
                                    (
                                        dimension.start.0,
                                        dimension.start.1,
                                        dimension.end.0,
                                        dimension.end.1,
                                    )
                                })
                                .collect(),
                        );
                    }
                    Err(error) => tracing::warn!("读取工作表 {name} 的合并区域失败：{error}"),
                }
            }
        }
        Sheets::Xlsb(_) | Sheets::Ods(_) => {}
    }
    merges
}

/// Build the umya style/numFmt map keyed by one-based (row, col), and find the true maximum row and
/// column. Include cells with styles but no value to match ExcelJS eachCell's grid.
#[allow(deprecated)] // umya 3.0 deprecates get_* methods in favor of unprefixed names. Keep using the existing methods consistently.
pub(super) fn umya_sheet_styles(
    book: &umya_spreadsheet::Workbook,
    name: &str,
) -> (HashMap<(u32, u32), CellMeta>, u32, u32) {
    let mut map: HashMap<(u32, u32), CellMeta> = HashMap::new();
    let mut max_row = 0u32;
    let mut max_col = 0u32;
    let Some(ws) = book
        .get_sheet_collection()
        .iter()
        .find(|w| w.get_name() == name)
    else {
        return (map, 0, 0);
    };
    let theme = book.get_theme();
    for cell in ws.get_cells() {
        let coord = cell.get_coordinate();
        let col = coord.get_col_num();
        let row = coord.get_row_num();
        max_row = max_row.max(row);
        max_col = max_col.max(col);
        if row as usize > ROW_CAP || col as usize > COL_CAP {
            continue;
        }
        let style = cell.get_style();
        let css = cell_style(style, theme);
        let numfmt = style
            .get_number_format()
            .map(|nf| nf.get_format_code().to_string())
            .unwrap_or_default();
        if !css.is_empty() || !numfmt.is_empty() {
            map.insert((row, col), CellMeta { css, numfmt });
        }
    }
    (map, max_row, max_col)
}
