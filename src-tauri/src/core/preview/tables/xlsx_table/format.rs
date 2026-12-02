//! Cell display text and spreadsheet number/date formatting.
use super::*;

/// Render calamine values as display text using the branches from `xlsx.ts::cellText`.
pub(super) fn render_cell(cell: &Data, numfmt: &str) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Data::Int(i) => {
            if numfmt.is_empty() {
                i.to_string()
            } else {
                format_number(*i as f64, numfmt)
            }
        }
        Data::Float(f) => {
            if numfmt.is_empty() {
                trim_float(*f)
            } else {
                format_number(*f, numfmt)
            }
        }
        Data::Error(e) => e.to_string(), // #REF! / #VALUE! / #DIV/0! …
        Data::DateTime(dt) => format_excel_datetime(dt, numfmt),
        Data::DateTimeIso(s) => s.clone(),
        Data::DurationIso(s) => s.clone(),
    }
}

/// Format f64 as its shortest round-trip string to match JS `String(value)`, for example 3.0 as "3"
/// and 3.5 as "3.5".
pub(super) fn trim_float(value: f64) -> String {
    value.to_string()
}

/// Apply numFmt percentages, decimal precision, thousands separators, and currency prefixes as in
/// `xlsx.ts::formatNumber`.
pub(super) fn format_number(value: f64, num_fmt: &str) -> String {
    if num_fmt.is_empty() {
        return trim_float(value);
    }
    if num_fmt.ends_with('%') {
        return match frac_digits_before_percent(num_fmt) {
            Some(p) => format!("{:.*}%", p, value * 100.0),
            None => format!("{}%", trim_float(value * 100.0)),
        };
    }
    if num_fmt.contains('0') {
        let prefix = if num_fmt.starts_with('$') {
            "$"
        } else if num_fmt.starts_with("\"¥") || num_fmt.starts_with('¥') {
            "¥"
        } else {
            ""
        };
        if value == 0.0 && num_fmt.starts_with('_') {
            return "-".to_string();
        }
        let precision = decimal_precision(num_fmt);
        let mut result = format!("{value:.precision$}");
        if num_fmt.contains("#,##") {
            result = group_thousands(&result);
        }
        return format!("{prefix}{result}");
    }
    trim_float(value)
}

/// Decimal places for a percentage, from `.(\d+)%`, or None if absent.
pub(super) fn frac_digits_before_percent(fmt: &str) -> Option<usize> {
    let bytes = fmt.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'.' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'%' {
                return Some(j - (i + 1));
            }
        }
    }
    None
}

/// Number of decimal zeroes in `0\.(0+)(_|;|$)`, or zero if absent.
pub(super) fn decimal_precision(fmt: &str) -> usize {
    let bytes = fmt.as_bytes();
    if bytes.len() < 2 {
        return 0;
    }
    for i in 0..bytes.len() - 1 {
        if bytes[i] == b'0' && bytes[i + 1] == b'.' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] == b'0' {
                j += 1;
            }
            let count = j - (i + 2);
            if count > 0 && (j == bytes.len() || bytes[j] == b'_' || bytes[j] == b';') {
                return count;
            }
        }
    }
    0
}

/// Group the integer part by threes, as in `xlsx.ts`. Leave the minus sign outside the grouping.
pub(super) fn group_thousands(result: &str) -> String {
    let (int_part, frac_part) = match result.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (result, None),
    };
    let digits: Vec<char> = int_part.chars().rev().collect();
    let mut grouped: Vec<char> = Vec::with_capacity(digits.len() + digits.len() / 3);
    for (i, &d) in digits.iter().enumerate() {
        grouped.push(d);
        if (i + 1) % 3 == 0 && i < digits.len() - 1 && digits[i + 1] != '-' {
            grouped.push(',');
        }
    }
    let int_grouped: String = grouped.iter().rev().collect();
    match frac_part {
        Some(f) => format!("{int_grouped}.{f}"),
        None => int_grouped,
    }
}

/// Render an ExcelDateTime with UTC components and the correct workbook epoch. Fall back to the raw
/// serial number if it cannot be converted.
pub(super) fn format_excel_datetime(dt: &ExcelDateTime, num_fmt: &str) -> String {
    match dt.as_datetime() {
        Some(ndt) => format_date(ndt, num_fmt),
        None => trim_float(dt.as_f64()),
    }
}

/// Port `xlsx.ts::formatDate`. Use HH:MM:SS for a time-only format, append time when the value has
/// a time component, and otherwise return YYYY-MM-DD. The NaiveDateTime components match the
/// original JavaScript UTC components.
pub(super) fn format_date(dt: NaiveDateTime, num_fmt: &str) -> String {
    let fmt = num_fmt.to_lowercase();
    let h = dt.hour();
    let mi = dt.minute();
    let s = dt.second();
    let has_time = fmt.contains('h') || fmt.contains('m') || fmt.contains('s');
    let has_date = fmt.contains('y') || fmt.contains('m') || fmt.contains('d');
    if has_time && !has_date {
        return format!("{h:02}:{mi:02}:{s:02}");
    }
    let date = format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day());
    if has_time || h != 0 || mi != 0 || s != 0 {
        return format!("{date} {h:02}:{mi:02}:{s:02}");
    }
    date
}
