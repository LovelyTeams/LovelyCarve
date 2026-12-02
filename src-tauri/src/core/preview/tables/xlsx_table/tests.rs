use super::*;

#[test]
fn argb_drops_alpha_and_uppercases() {
    assert_eq!(argb_to_hex("FFFF0000").as_deref(), Some("#FF0000"));
    assert_eq!(argb_to_hex("ff00ff00").as_deref(), Some("#00FF00"));
    assert_eq!(argb_to_hex("#1a2b3c").as_deref(), Some("#1A2B3C"));
    assert_eq!(argb_to_hex(""), None);
    assert_eq!(argb_to_hex("xyz"), None);
    assert_eq!(argb_to_hex("FFF"), None);
}

#[test]
fn number_plain_and_percent() {
    assert_eq!(format_number(3.0, ""), "3");
    assert_eq!(format_number(3.5, ""), "3.5");
    assert_eq!(format_number(0.5, "0%"), "50%");
    assert_eq!(format_number(0.1234, "0.00%"), "12.34%");
}

#[test]
fn number_decimals_thousands_currency() {
    assert_eq!(format_number(1234.5, "#,##0.00"), "1,234.50");
    assert_eq!(format_number(1234567.0, "#,##0"), "1,234,567");
    assert_eq!(format_number(12.0, "$#,##0.00"), "$12.00");
    assert_eq!(format_number(-1234.0, "#,##0"), "-1,234");
}

#[test]
fn decimal_precision_matches_regex() {
    assert_eq!(decimal_precision("0.00"), 2);
    assert_eq!(decimal_precision("#,##0.000"), 3);
    assert_eq!(decimal_precision("0.00_);(0.00)"), 2);
    assert_eq!(decimal_precision("#,##0"), 0);
}

#[test]
fn frac_digits_percent() {
    assert_eq!(frac_digits_before_percent("0.00%"), Some(2));
    assert_eq!(frac_digits_before_percent("0%"), None);
    assert_eq!(frac_digits_before_percent("0.0%"), Some(1));
}

#[test]
fn thousands_grouping() {
    assert_eq!(group_thousands("1234567"), "1,234,567");
    assert_eq!(group_thousands("-1234.50"), "-1,234.50");
    assert_eq!(group_thousands("100"), "100");
}

#[test]
fn date_formats_by_token() {
    let dt = chrono::NaiveDate::from_ymd_opt(2024, 3, 9)
        .unwrap()
        .and_hms_opt(9, 30, 5)
        .unwrap();
    // A time-only format has no y, d, or m marker. The earlier JS code also interprets m as a
    // month, so time-only formatting applies only to patterns without m.
    assert_eq!(format_date(dt, "hh:ss"), "09:30:05");
    // An m marker, even for minutes, is detected as a date marker by the original JS `[ymd]`
    // pattern, so display both date and time.
    assert_eq!(format_date(dt, "hh:mm:ss"), "2024-03-09 09:30:05");
    // With a date marker and a nonzero time component, display both date and time.
    assert_eq!(format_date(dt, "yyyy-mm-dd hh:mm"), "2024-03-09 09:30:05");
    // With no time component and no h, m, or s marker, display the date only. `yyyy` contributes a
    // year marker.
    let d2 = chrono::NaiveDate::from_ymd_opt(2024, 3, 9)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    assert_eq!(format_date(d2, "yyyy"), "2024-03-09");
    // The m in common date format `yyyy-mm-dd` also matches the old JS `[hms]` test, so append
    // 00:00:00 to match the previous preview.
    assert_eq!(format_date(d2, "yyyy-mm-dd"), "2024-03-09 00:00:00");
}

#[test]
fn border_and_align_maps() {
    assert_eq!(border_css("thick"), "3px solid");
    assert_eq!(border_css("double"), "3px double");
    assert_eq!(border_css("hair"), "1px solid");
    assert_eq!(align_h_css("centerContinuous"), Some("center"));
    assert_eq!(align_v_css("center"), Some("middle"));
    assert_eq!(align_h_css("general"), None);
}

/// Write a workbook containing values, styles, merged cells, a hidden sheet, and a number format
/// through umya. Parse the file bytes and verify values, merge anchors and covered cells, hidden
/// status, and formatted text.
#[test]
#[allow(deprecated)]
fn roundtrip_xlsx_values_styles_merge_hidden() {
    use umya_spreadsheet as umya;

    let mut book = umya::new_file();
    // The workbook starts with Sheet1.
    let ws = book.get_sheet_mut(&0).unwrap();
    ws.get_cell_mut("A1").set_value("Name");
    ws.get_cell_mut("B1").set_value("Amount");
    ws.get_cell_mut("A2").set_value("Alice");
    ws.get_cell_mut("B2").set_value_number(1234.5);
    // Merge A1:B1.
    ws.add_merge_cells("A1:B1");

    // Add a hidden sheet. The writer reads `set_state`'s enum value when emitting state="hidden" in
    // workbook.xml. `set_sheet_state` updates a different field.
    let hidden = book.new_sheet("Secret").unwrap();
    hidden.set_state(umya::SheetStateValues::Hidden);
    hidden.get_cell_mut("A1").set_value("hush");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rt.xlsx");
    umya::writer::xlsx::write(&book, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let table = parse(&bytes, false).expect("parse xlsx");
    assert_eq!(table.format, "xlsx");
    assert!(!table.styles_unavailable);
    assert_eq!(table.sheets.len(), 2);

    let s0 = &table.sheets[0];
    assert_eq!(s0.name, "Sheet1");
    assert!(!s0.hidden);
    // A1 is the merge anchor and spans two columns.
    let a1 = &s0.rows[0][0];
    assert_eq!(a1.text, "Name");
    assert_eq!(a1.colspan, Some(2));
    // B1 is covered by the merge, leaving one cell in the materialized row.
    assert_eq!(s0.rows[0].len(), 1);
    // A2 / B2。
    assert_eq!(s0.rows[1][0].text, "Alice");
    assert_eq!(s0.rows[1][1].text, "1234.5");

    let s1 = &table.sheets[1];
    assert_eq!(s1.name, "Secret");
    assert!(s1.hidden);
}

/// Regression for distant cells A1 and XFD1048576. A dense calamine range would allocate roughly 17
/// billion cells. The streaming reader bounds work to the preview window, keeps A1, and reports
/// truncation without allocating the entire grid.
#[test]
#[allow(deprecated)]
fn far_corner_cell_does_not_densify() {
    use umya_spreadsheet as umya;
    let mut book = umya::new_file();
    let ws = book.get_sheet_mut(&0).unwrap();
    ws.get_cell_mut("A1").set_value("near");
    ws.get_cell_mut("XFD1048576").set_value("far");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corner.xlsx");
    umya::writer::xlsx::write(&book, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let table = parse(&bytes, false).expect("parse far-corner xlsx");
    let s0 = &table.sheets[0];
    // The far cell is past the row cap. Stop streaming past ROW_CAP, retain A1, mark
    // truncated_rows, and skip expensive processing without reaching or materializing the far
    // corner.
    assert!(s0.truncated_rows);
    assert!(s0.rows.len() <= ROW_CAP);
    assert_eq!(s0.rows[0][0].text, "near"); // The cell within the preview window retains its value.
    assert!(table.heavy_skipped);
}

/// Regression for a whole-sheet merge such as A1:XFD1048576. Clip the covered set to the display
/// window to avoid allocating roughly 17 billion entries. Retain the anchor's full span for the
/// browser to clip.
#[test]
#[allow(deprecated)]
fn whole_sheet_merge_is_window_bounded() {
    use umya_spreadsheet as umya;
    let mut book = umya::new_file();
    let ws = book.get_sheet_mut(&0).unwrap();
    ws.get_cell_mut("A1").set_value("top");
    ws.add_merge_cells("A1:XFD1048576");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("merge.xlsx");
    umya::writer::xlsx::write(&book, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let table = parse(&bytes, false).expect("parse whole-sheet-merge xlsx");
    let s0 = &table.sheets[0];
    let anchor = &s0.rows[0][0];
    assert_eq!(anchor.text, "top");
    assert_eq!(anchor.rowspan, Some(1_048_576));
    assert_eq!(anchor.colspan, Some(16_384));
    assert!(s0.truncated_rows && s0.truncated_cols);
}

/// Regression for a sheet taller than ROW_CAP. Stop the stream at the cap and return values quickly
/// without expensive style and merge work. `heavy_skipped=true` records that the size, rather than
/// the format, caused the omission.
#[test]
#[allow(deprecated)]
fn tall_sheet_skips_heavy_styling() {
    use umya_spreadsheet as umya;
    let mut book = umya::new_file();
    let ws = book.get_sheet_mut(&0).unwrap();
    ws.get_cell_mut("A1").set_value("head");
    ws.get_cell_mut("A3000").set_value("tail"); // Row 3000 exceeds ROW_CAP (2000).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tall.xlsx");
    umya::writer::xlsx::write(&book, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let table = parse(&bytes, false).expect("parse tall xlsx");
    assert!(table.heavy_skipped); // The workbook size caused styles and merges to be skipped.
    assert!(!table.styles_unavailable); // The file format supports styles, even though this preview omitted them.
    let s0 = &table.sheets[0];
    assert!(s0.truncated_rows);
    assert_eq!(s0.rows[0][0].text, "head"); // Values inside the preview window retain their contents.
}

/// Return an error for non-spreadsheet input so the frontend can show an error state without a
/// panic.
#[test]
fn rejects_non_spreadsheet() {
    assert!(parse(b"not a spreadsheet at all", false).is_err());
    assert!(parse(&[], false).is_err());
}
