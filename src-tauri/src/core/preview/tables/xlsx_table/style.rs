//! Spreadsheet styles mapped to bounded CSS metadata.
use super::*;

/// Map OOXML border styles to CSS width and line type as in `xlsx.ts::borderCss`.
pub(super) fn border_css(style: &str) -> &'static str {
    match style {
        "thick" => "3px solid",
        "medium" | "mediumDashed" | "mediumDashDot" | "mediumDashDotDot" => "2px solid",
        "double" => "3px double",
        "dotted" => "1px dotted",
        "dashed" | "dashDot" | "dashDotDot" | "slantDashDot" => "1px dashed",
        _ => "1px solid", // Use 1px solid for thin, hair, and other border styles.
    }
}

/// Map OOXML horizontal alignment to CSS text-align as in `xlsx.ts::ALIGN_H`.
pub(super) fn align_h_css(v: &str) -> Option<&'static str> {
    match v {
        "left" => Some("left"),
        "center" => Some("center"),
        "right" => Some("right"),
        "justify" => Some("justify"),
        "centerContinuous" => Some("center"),
        "distributed" => Some("justify"),
        "fill" => Some("left"),
        _ => None, // Inherit the default for general or unknown alignment.
    }
}

/// Map OOXML vertical alignment to CSS vertical-align as in `xlsx.ts::ALIGN_V`. In particular, use
/// middle for center.
pub(super) fn align_v_css(v: &str) -> Option<&'static str> {
    match v {
        "top" => Some("top"),
        "center" => Some("middle"),
        "bottom" => Some("bottom"),
        "distributed" => Some("middle"),
        "justify" => Some("middle"),
        _ => None,
    }
}

/// Convert eight-digit AARRGGBB or six-digit RGB to `#RRGGBB`, discarding alpha. Return None on
/// empty or invalid input so the caller omits the style instead of injecting unvalidated text.
/// Ported from `xlsx.ts::argbToHex`.
pub(super) fn argb_to_hex(argb: &str) -> Option<String> {
    let s = argb.trim();
    let h = s.trim_prefix('#');
    if h.len() == 8 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{}", h[2..].to_uppercase()));
    }
    if h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{}", h.to_uppercase()));
    }
    None
}

/// Resolve an umya Color to `#RRGGBB`, or None if it cannot be resolved.
///
/// Keep source colors where possible while protecting theme readability.
/// 1. Use explicit ARGB when `get_argb_str()` is nonempty.
/// 2. Resolve theme indexes of 2 or greater, such as dk2, lt2, accent colors, and hyperlinks, with
///    `get_argb_with_theme` including tint. Skip 0 and 1, the default text and background slots.
///    Uncolored cells often reference text1 and taking it literally can make all text black or
///    white in dark mode. Let those cells inherit `--text-primary`.
/// 3. Return None for unresolved legacy indexed colors.
#[allow(deprecated)]
pub(super) fn resolve_color(
    color: &umya_spreadsheet::Color,
    theme: &umya_spreadsheet::drawing::Theme,
) -> Option<String> {
    let raw = color.get_argb_str();
    if !raw.is_empty() {
        return argb_to_hex(&raw);
    }
    if color.get_theme_index() >= 2 {
        return argb_to_hex(&color.get_argb_with_theme(theme));
    }
    None
}

/// Build inline CSS from an umya Style using the same rules as `xlsx.ts::cellStyle`.
#[allow(deprecated)]
pub(super) fn cell_style(
    st: &umya_spreadsheet::Style,
    theme: &umya_spreadsheet::drawing::Theme,
) -> String {
    let mut css: Vec<String> = Vec::new();

    // For a solid pattern fill, use the foreground color. Ignore gradients and absent fills,
    // matching the earlier Vue viewer.
    if let Some(fill) = st.get_fill() {
        if let Some(pf) = fill.get_pattern_fill() {
            if matches!(
                pf.get_pattern_type(),
                umya_spreadsheet::PatternValues::Solid
            ) {
                if let Some(fg) = pf.get_foreground_color() {
                    if let Some(bg) = resolve_color(fg, theme) {
                        css.push(format!("background-color:{bg}"));
                    }
                }
            }
        }
    }

    if let Some(font) = st.get_font() {
        if let Some(fc) = resolve_color(font.get_color(), theme) {
            css.push(format!("color:{fc}"));
        }
        if font.get_bold() {
            css.push("font-weight:700".to_string());
        }
        if font.get_italic() {
            css.push("font-style:italic".to_string());
        }
        let underline = font.get_underline();
        if !underline.is_empty() && underline != "none" {
            css.push("text-decoration:underline".to_string());
        }
        // Excel font sizes are in points, which browsers support directly.
        let size = font.get_size();
        if size > 0.0 {
            css.push(format!("font-size:{}pt", trim_float(size)));
        }
    }

    if let Some(al) = st.get_alignment() {
        if let Some(h) = align_h_css(al.get_horizontal().value_string()) {
            css.push(format!("text-align:{h}"));
        }
        if let Some(v) = align_v_css(al.get_vertical().value_string()) {
            css.push(format!("vertical-align:{v}"));
        }
        if al.get_wrap_text() {
            css.push("white-space:normal".to_string());
        }
    }

    if let Some(bd) = st.get_borders() {
        for (side, border) in [
            ("top", bd.get_top()),
            ("right", bd.get_right()),
            ("bottom", bd.get_bottom()),
            ("left", bd.get_left()),
        ] {
            let style = border.get_border_style();
            if !style.is_empty() && style != "none" {
                let color = border
                    .get_color()
                    .as_ref()
                    .and_then(|c| resolve_color(c, theme))
                    .unwrap_or_else(|| "#000000".to_string());
                css.push(format!("border-{side}:{} {color}", border_css(style)));
            }
        }
    }

    css.join(";")
}
