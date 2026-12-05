//! Estimates of how big Excalidraw draws text, so the server can aim arrows
//! at a shape grown to fit its label and tell the agent what doesn't fit. The
//! app measures with the real font when it draws, so these are approximate.

use super::diagram::Element;

/// Excalidraw's default size.
pub const DEFAULT_FONT_SIZE: f64 = 20.0;
/// Helvetica's line height.
const LINE_HEIGHT: f64 = 1.15;
/// The gap inside a shape.
const LABEL_PADDING: f64 = 5.0;
/// Helvetica averages about half its size per character.
const CHAR_WIDTH: f64 = 0.5;

/// How much of a shape's width and height a label can use: Excalidraw fits
/// it inside the outline.
fn label_share(kind: &str) -> f64 {
    match kind {
        "ellipse" => 0.7,
        "diamond" => 0.5,
        _ => 1.0,
    }
}

/// Lines after wrapping at word boundaries to `width`, as Excalidraw does, or
/// as written with no width.
fn text_lines(text: &str, font_size: f64, width: Option<f64>) -> f64 {
    let per_line = match width {
        Some(w) if w != 0.0 => ((w / (font_size * CHAR_WIDTH)).floor()).max(1.0) as usize,
        _ => usize::MAX,
    };
    let mut lines = 0usize;
    for paragraph in text.split('\n') {
        let mut used = 0usize;
        lines += 1;
        for word in paragraph.split(' ') {
            let len = word.chars().count();
            let needed = if used == 0 {
                len
            } else {
                used.saturating_add(1).saturating_add(len)
            };
            if needed <= per_line {
                used = needed;
                continue;
            }
            // A word longer than a line is broken across as many lines as it needs.
            let spans = len.div_ceil(per_line);
            lines += if used == 0 { spans - 1 } else { spans };
            used = match len % per_line {
                0 => per_line,
                rest => rest,
            };
        }
    }
    lines as f64
}

/// A free text element's size: it isn't wrapped, so its width is its longest line.
pub fn text_box(text: &str, font_size: f64) -> (f64, f64) {
    let longest = text
        .split('\n')
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0) as f64;
    (
        (longest * font_size * CHAR_WIDTH).ceil(),
        (text_lines(text, font_size, None) * font_size * LINE_HEIGHT).ceil(),
    )
}

/// The height a shape ends up, once Excalidraw has grown it downward to fit its label.
pub fn shape_height(shape: &Element) -> f64 {
    let height = shape.num("height").unwrap_or_default();
    let Some(text) = shape.label_text().filter(|t| !t.is_empty()) else {
        return height;
    };
    let font_size = shape.label_font_size().unwrap_or(DEFAULT_FONT_SIZE);
    let share = label_share(shape.kind());
    let room = shape.num("width").unwrap_or_default() * share - LABEL_PADDING * 2.0;
    let needed =
        text_lines(text, font_size, Some(room)) * font_size * LINE_HEIGHT + LABEL_PADDING * 2.0;
    height.max((needed / share).ceil())
}
