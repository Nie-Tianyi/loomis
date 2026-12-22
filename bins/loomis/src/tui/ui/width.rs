//! Split styled text on UTF-8 boundaries and measure terminal columns.
//! Always consume a character on narrow terminals so wrapping terminates.
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// Truncates `text` to fit within `max_width` display columns,
/// appending `…` when truncation occurs. Always cuts at a
/// valid UTF-8 character boundary.
pub(super) fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.width() <= max_width {
        return text.to_owned();
    }
    let ellipsis_width = 1; // '…' is 1 column wide
    let limit = max_width.saturating_sub(ellipsis_width);
    let mut current_width = 0usize;
    let mut byte_end = 0usize;

    for (idx, ch) in text.char_indices() {
        let ch_width = UnicodeWidthStr::width(ch.encode_utf8(&mut [0u8; 4]));
        if current_width + ch_width > limit {
            break;
        }
        current_width += ch_width;
        byte_end = idx + ch.len_utf8();
    }

    format!("{}…", &text[..byte_end])
}

/// Wraps each [`Line`] to `max_width` display columns, splitting wide
/// lines so the returned `Vec` length accurately reflects visual rows.
///
/// Ratatui's `Paragraph` would wrap lines internally, but we can't count
/// those extra rows — so we wrap manually here for correct scroll math.
///
/// Wrapping is span-aware: each span keeps its own style, and we only
/// split individual wide spans at display-width boundaries. This
/// preserves markdown styling (bold, italic, code blocks, links, etc.)
/// across wrapped lines.
pub(super) fn wrap_to_width(lines: Vec<Line<'_>>, max_width: u16) -> Vec<Line<'_>> {
    let max_w = max_width.max(1) as usize;
    let mut out = Vec::with_capacity(lines.len());

    for line in lines {
        let total_w: usize = line
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();

        if total_w <= max_w {
            out.push(line);
            continue;
        }

        // Line is too wide — wrap span-by-span, preserving each style.
        let mut current_spans: Vec<Span<'_>> = Vec::new();
        let mut current_w: usize = 0;

        for span in line.spans.into_iter() {
            let span_w = UnicodeWidthStr::width(span.content.as_ref());

            if current_w + span_w <= max_w {
                // Fits on the current wrapped line.
                current_spans.push(span);
                current_w += span_w;
            } else if current_w == 0 {
                // Single span is wider than max_w — split it across
                // multiple lines, each inheriting this span's style.
                let mut rem: &str = span.content.as_ref();
                while !rem.is_empty() {
                    let (chunk, rest) = split_at_display_width(rem, max_w);
                    if chunk.is_empty() {
                        break;
                    }
                    out.push(Line::from(Span::styled(chunk.to_string(), span.style)));
                    rem = rest;
                }
            } else {
                // Doesn't fit on current line — flush current line.
                out.push(Line::from(std::mem::take(&mut current_spans)));
                if span_w > max_w {
                    // Span itself is wider than max_w — split it across
                    // multiple lines, each inheriting this span's style.
                    let mut rem: &str = span.content.as_ref();
                    while !rem.is_empty() {
                        let (chunk, rest) = split_at_display_width(rem, max_w);
                        if chunk.is_empty() {
                            break;
                        }
                        out.push(Line::from(Span::styled(chunk.to_string(), span.style)));
                        rem = rest;
                    }
                    current_w = 0;
                } else {
                    current_spans.push(span);
                    current_w = span_w;
                }
            }
        }

        if !current_spans.is_empty() {
            out.push(Line::from(current_spans));
        }
    }

    out
}

/// Splits `text` at the closest valid boundary to `max_width` display columns.
///
/// Returns `(before, after)` where `before` fits within `max_width` columns
/// and `after` is the rest (possibly empty).
/// If the first glyph is wider than the row, consume it to guarantee progress.
pub(super) fn split_at_display_width(text: &str, max_width: usize) -> (&str, &str) {
    if text.is_empty() {
        return ("", "");
    }

    let mut width = 0usize;
    let mut byte_pos = 0usize;

    for (idx, ch) in text.char_indices() {
        let ch_w = UnicodeWidthStr::width(ch.encode_utf8(&mut [0u8; 4]));
        if width + ch_w > max_width {
            break;
        }
        width += ch_w;
        byte_pos = idx + ch.len_utf8();
    }

    if byte_pos == 0
        && let Some(first) = text.chars().next()
    {
        byte_pos = first.len_utf8();
    }
    text.split_at(byte_pos)
}
