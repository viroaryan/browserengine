use crate::inline::InlineFlowCursor;
use crate::box_type::{LayoutBox, TextRun};
use crate::length::length_to_px_or_pct;
use crate::tree_builder::split_overlong_word;
use nirvana_core::geometry::Rect;
use nirvana_font::ResolvedFont;
use nirvana_style::values::{ComputedValues, Direction, OverflowWrap, WordBreak};

/// Measures a run with the face, letter spacing, and writing direction of a computed style.
pub(crate) fn measure_styled(
    font: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    rtl: bool,
) -> f32 {
    nirvana_font::measure_run_directed(font, text, font_size, letter_spacing, rtl)
}

/// The extra advance CSS `word-spacing` adds to `text`: its value once per word separator
/// (U+0020 and U+00A0, CSS Text 3 §7.1).
pub(crate) fn word_spacing_extra(text: &str, word_spacing: f32) -> f32 {
    if word_spacing.abs() < 0.001 {
        return 0.0;
    }
    word_spacing * text.chars().filter(|&c| c == ' ' || c == '\u{a0}').count() as f32
}

/// How far a run may pass the line's end and still fit: sums of separately measured runs
/// differ from one measurement in the last bits, and a shrink-to-fit box is exactly as wide
/// as its line (browsers lay out on a 1/64px grid for the same reason).
pub(crate) const FIT_EPSILON: f32 = 0.02;

/// Lays `text` out from `(sx, sy)` cut to `avail` px with a trailing "…" (CSS Overflow 3
/// §3.2): whole characters are hidden until the ellipsis fits, and the ellipsis is drawn in
/// the clipping block's font. Returns the width used.
#[allow(clippy::too_many_arguments)]
fn push_ellipsized(
    lbox: &mut LayoutBox,
    text: &str,
    sx: f32,
    sy: f32,
    line_h: f32,
    font: &ResolvedFont,
    font_size: f32,
    letter_spacing: f32,
    rtl: bool,
    avail: f32,
    ell: &(ResolvedFont, f32, f32),
) -> f32 {
    let (ef, es, els) = ell;
    let ell_w = measure_styled(ef, "\u{2026}", *es, *els, rtl);
    let budget = (avail - ell_w).max(0.0);
    let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).skip(1).chain(std::iter::once(text.len())).collect();
    let (mut lo, mut hi) = (0usize, bounds.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure_styled(font, &text[..bounds[mid - 1]], font_size, letter_spacing, rtl) <= budget + FIT_EPSILON {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let prefix = if lo == 0 { "" } else { text[..bounds[lo - 1]].trim_end() };
    let prefix_w = if prefix.is_empty() { 0.0 } else { measure_styled(font, prefix, font_size, letter_spacing, rtl) };
    // The ellipsis sits at the line's end edge: the right in left-to-right text, the left
    // in right-to-left text.
    let (text_x, ell_x) = if rtl { (sx + ell_w, sx) } else { (sx, sx + prefix_w) };
    if !prefix.is_empty() {
        lbox.text_runs.push(TextRun {
            text: prefix.to_string(),
            rect: Rect::new(text_x, sy, prefix_w, line_h),
            font_size,
            font: font.clone(),
            letter_spacing,
        });
    }
    lbox.text_runs.push(TextRun {
        text: "\u{2026}".to_string(),
        rect: Rect::new(ell_x, sy, ell_w, line_h),
        font_size: *es,
        font: ef.clone(),
        letter_spacing: *els,
    });
    prefix_w + ell_w
}

/// Splits a segment into UAX #14 breakable chunks when CJK/punctuation or `word-break: break-all`
/// applies; falls back to whitespace tokens for ordinary Latin prose.
///
/// Each token says whether whitespace preceded it: CJK text breaks between characters
/// that have no space between them, so the pieces must be rejoined without one.
fn segment_breakable_tokens(segment: &str, preserve: bool, break_all: bool) -> Vec<(String, bool)> {
    if preserve {
        return segment.split_inclusive(' ').map(|s| (s.to_string(), false)).collect();
    }
    if break_all {
        return segment.chars().map(|c| (c.to_string(), false)).collect();
    }
    let has_cjk_or_complex = segment.chars().any(|c| {
        matches!(
            c as u32,
            0x3000..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0x0E00..=0x0E7F
        )
    });
    if has_cjk_or_complex {
        let mut out = Vec::new();
        let mut start = 0usize;
        let mut space_before = false;
        let mut push = |slice: &str, space_before: &mut bool| {
            let t = slice.trim();
            if !t.is_empty() {
                out.push((t.to_string(), *space_before));
            }
            *space_before = slice.ends_with(char::is_whitespace) || (t.is_empty() && !slice.is_empty());
        };
        for (offset, _) in nirvana_font::line_break_opportunities(segment) {
            if offset > start && let Some(slice) = segment.get(start..offset) {
                push(slice, &mut space_before);
                start = offset;
            }
        }
        if start < segment.len() && let Some(slice) = segment.get(start..) {
            push(slice, &mut space_before);
        }
        return out;
    }
    // Only CSS white space separates words (CSS Text §4.1): a no-break space joins them.
    segment.split(is_css_space).filter(|s| !s.is_empty()).map(|s| (s.to_string(), true)).collect()
}

/// CSS document white space (CSS Text §4.1): space, tab, line feed, carriage return and
/// form feed. Unlike `char::is_whitespace` it leaves out the no-break space.
pub(crate) fn is_css_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// Text made only of CSS white space, which collapses away; `&nbsp;` is kept.
pub(crate) fn is_css_blank(text: &str) -> bool {
    text.chars().all(is_css_space)
}

pub(crate) fn flow_text_node(
    lbox: &mut LayoutBox,
    text: String,
    cursor: &mut InlineFlowCursor,
    style: &ComputedValues,
) {
    let font = &style.font;
    let font_size = style.font_size;
    let letter_spacing = style.letter_spacing;
    let word_spacing = style.word_spacing;
    let rtl = style.direction == Direction::Rtl;
    let text = style.text_transform.apply(&text);
    let line_h = used_line_height(style);

    lbox.text_runs.clear();

    // Apply CSS `text-indent` on the first line of the inline flow, including negative
    // indents (e.g. `text-indent: -9999px` image replacement).
    if cursor.cursor_x == cursor.origin_x && cursor.cursor_y == cursor.origin_y {
        let indent = length_to_px_or_pct(&style.text_indent, cursor.max_width);
        if indent.abs() > 0.1 {
            cursor.cursor_x += indent;
        }
    }

    if is_css_blank(&text) {
        let space_w = measure_styled(font, " ", font_size, letter_spacing, rtl) + word_spacing;
        if cursor.cursor_x > cursor.origin_x && cursor.cursor_x + space_w <= cursor.max_right {
            lbox.dimensions.content = Rect::new(cursor.cursor_x, cursor.cursor_y, space_w, line_h);
            cursor.cursor_x += space_w;
            cursor.line_height = cursor.line_height.max(line_h);
        } else {
            lbox.dimensions.content = Rect::new(cursor.cursor_x, cursor.cursor_y, 0.0, line_h);
        }
        return;
    }

    let preserve = style.white_space.preserves_spaces();
    let mut segments: Vec<String> = if style.white_space.preserves_newlines() {
        text.split('\n').map(|s| s.to_string()).collect()
    } else {
        vec![text.clone()]
    };
    if segments.is_empty() {
        segments.push(String::new());
    }
    let can_wrap = style.white_space.wraps();
    let allow_word_split = style.overflow_wrap != OverflowWrap::Normal
        || style.word_break == WordBreak::BreakAll;
    let last_segment = segments.len() - 1;

    // CSS Overflow 3 §3.2: `text-overflow: ellipsis` on a clipping block cuts the text at
    // the line's end, also inside nested inline boxes (`<div class=truncate><a>…`).
    // The block sets this on the cursor; a flex or grid container's text gets none.
    let ellipsis = cursor.ellipsis;
    if !can_wrap && ellipsis && cursor.ellipsis_line == Some(cursor.cursor_y) {
        // The line already ends in "…": the rest of it is clipped away.
        lbox.dimensions.content = Rect::new(cursor.cursor_x, cursor.cursor_y, 0.0, line_h);
        return;
    }
    if !can_wrap && ellipsis && cursor.max_width > 8.0 {
        let full = if preserve {
            segments[0].clone()
        } else {
            segments[0].split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let avail = (cursor.max_right - cursor.cursor_x).max(0.0);
        let full_w = measure_styled(font, &full, font_size, letter_spacing, rtl);
        let sx = cursor.cursor_x;
        let sy = cursor.cursor_y;
        let w = if full_w > avail + 0.5 {
            cursor.ellipsis_line = Some(cursor.cursor_y);
            let ell = cursor
                .ellipsis_font
                .clone()
                .unwrap_or_else(|| (font.clone(), font_size, letter_spacing));
            push_ellipsized(lbox, &full, sx, sy, line_h, font, font_size, letter_spacing, rtl, avail, &ell)
        } else {
            lbox.text_runs.push(TextRun {
                text: full,
                rect: Rect::new(sx, sy, full_w, line_h),
                font_size,
                font: font.clone(),
                letter_spacing,
            });
            full_w
        };
        cursor.cursor_x += w;
        cursor.line_height = cursor.line_height.max(line_h);
        lbox.dimensions.content = Rect::new(sx, sy, w, line_h);
        return;
    }

    let mut line_buf = String::new();
    let mut line_start_x = cursor.cursor_x;
    let mut line_start_y = cursor.cursor_y;

    for (seg_idx, segment) in segments.iter().enumerate() {
        let leading_space = segment.starts_with(char::is_whitespace);
        let trailing_space = segment.ends_with(char::is_whitespace);

        let words =
            segment_breakable_tokens(segment, preserve, style.word_break == WordBreak::BreakAll);

        // A `nowrap` run that won't fit on the rest of the line starts the next one, but
        // only at a soft wrap opportunity: a space before it, in its own text or at the end
        // of what the line already holds (`text <span nowrap>keep together</span>`). With no
        // space there, CSS Text 3 §5.1 gives no place to break, so the run overflows, as
        // KaTeX's formulas rely on (`b<span>²</span>−4ac` inside `nowrap`).
        if !can_wrap
            && style.white_space == nirvana_style::values::WhiteSpace::Nowrap
            && cursor.cursor_x > cursor.origin_x
            && (leading_space || cursor.after_space)
        {
            let collapsed = if preserve {
                segment.clone()
            } else {
                let mut joined = String::new();
                for (i, (w, space_before)) in words.iter().enumerate() {
                    if i > 0 && *space_before {
                        joined.push(' ');
                    }
                    joined.push_str(w);
                }
                joined
            };
            let prefix_sp = if leading_space { " " } else { "" };
            let seg_w = measure_styled(
                font,
                &format!("{prefix_sp}{collapsed}"),
                font_size,
                letter_spacing,
                rtl,
            );
            if cursor.cursor_x + seg_w > cursor.max_right + FIT_EPSILON {
                cursor.new_line(line_h);
                line_start_x = cursor.cursor_x;
                line_start_y = cursor.cursor_y;
            }
        }

        let mut emitted_word = false;
        let break_all = style.word_break == WordBreak::BreakAll;
        for (word, space_before) in words {
            if is_css_blank(&word) && !preserve {
                continue;
            }
            let need_space = if break_all {
                false
            } else if !emitted_word {
                leading_space && cursor.cursor_x > cursor.origin_x && !preserve
            } else {
                !preserve && space_before
            };
            let mut token_str = if need_space {
                format!(" {word}")
            } else {
                word.clone()
            };
            let mut token_w = measure_styled(font, &token_str, font_size, letter_spacing, rtl)
                + word_spacing_extra(&token_str, word_spacing);

            if can_wrap
                && cursor.cursor_x > cursor.origin_x
                && cursor.cursor_x + token_w > cursor.max_right + FIT_EPSILON
            {
                if let Some(run) = flush_run(
                    &mut line_buf,
                    line_start_x,
                    line_start_y,
                    line_h,
                    font,
                    font_size,
                    letter_spacing,
                    rtl,
                ) {
                    lbox.text_runs.push(run);
                }
                cursor.new_line(line_h);
                line_start_x = cursor.cursor_x;
                line_start_y = cursor.cursor_y;
                token_str = word.clone();
                token_w = measure_styled(font, &token_str, font_size, letter_spacing, rtl)
                    + word_spacing_extra(&token_str, word_spacing);
            }
            // A word that does not fit beside the floats on an empty line moves the line
            // down past them.
            if can_wrap && line_buf.is_empty() && cursor.cursor_x + token_w > cursor.max_right + FIT_EPSILON {
                let (bx, by) = (cursor.cursor_x, cursor.cursor_y);
                cursor.fit_first(token_w, line_h);
                if cursor.cursor_x != bx || cursor.cursor_y != by {
                    line_start_x = cursor.cursor_x;
                    line_start_y = cursor.cursor_y;
                }
            }

            // A word too wide for a whole line overflows it; in a clipping block with
            // `text-overflow: ellipsis` it is cut with "…" at the line's end instead.
            if can_wrap
                && ellipsis
                && !allow_word_split
                && line_buf.is_empty()
                && cursor.cursor_x + token_w > cursor.max_right + FIT_EPSILON
            {
                let avail = (cursor.max_right - cursor.cursor_x).max(0.0);
                let ell = cursor
                    .ellipsis_font
                    .clone()
                    .unwrap_or_else(|| (font.clone(), font_size, letter_spacing));
                let word_only = token_str.trim_start().to_string();
                let w = push_ellipsized(
                    lbox, &word_only, cursor.cursor_x, cursor.cursor_y, line_h, font, font_size, letter_spacing, rtl,
                    avail, &ell,
                );
                cursor.cursor_x += w;
                cursor.line_height = cursor.line_height.max(line_h);
                line_start_x = cursor.cursor_x;
                emitted_word = true;
                continue;
            }

            let trimmed_word = token_str.trim_start();
            let should_split_overlong = can_wrap
                && token_w > cursor.max_width
                && cursor.max_width >= 24.0
                && allow_word_split;

            if should_split_overlong {
                let parts =
                    split_overlong_word(trimmed_word, font, font_size, letter_spacing, cursor.max_width);
                for (p_idx, part) in parts.into_iter().enumerate() {
                    if p_idx > 0 {
                        if let Some(run) = flush_run(
                            &mut line_buf,
                            line_start_x,
                            line_start_y,
                            line_h,
                            font,
                            font_size,
                            letter_spacing,
                            rtl,
                        ) {
                            lbox.text_runs.push(run);
                        }
                        cursor.new_line(line_h);
                        line_start_x = cursor.cursor_x;
                        line_start_y = cursor.cursor_y;
                    }
                    let pw = measure_styled(font, &part, font_size, letter_spacing, rtl);
                    line_buf.push_str(&part);
                    cursor.cursor_x += pw;
                    cursor.line_height = cursor.line_height.max(line_h);
                }
            } else if word_spacing.abs() >= 0.001 && token_str.starts_with(' ') {
                // `word-spacing` widens the space before the word: the line so far ends at
                // the space, and the word starts a run of its own past the extra gap.
                let sp_w = measure_styled(font, " ", font_size, letter_spacing, rtl);
                if !line_buf.is_empty() {
                    line_buf.push(' ');
                    if let Some(run) = flush_run(
                        &mut line_buf,
                        line_start_x,
                        line_start_y,
                        line_h,
                        font,
                        font_size,
                        letter_spacing,
                        rtl,
                    ) {
                        lbox.text_runs.push(run);
                    }
                }
                cursor.cursor_x += sp_w + word_spacing;
                line_start_x = cursor.cursor_x;
                line_start_y = cursor.cursor_y;
                let word_part = &token_str[1..];
                line_buf.push_str(word_part);
                cursor.cursor_x += measure_styled(font, word_part, font_size, letter_spacing, rtl)
                    + word_spacing_extra(word_part, word_spacing);
                cursor.line_height = cursor.line_height.max(line_h);
            } else {
                line_buf.push_str(&token_str);
                cursor.cursor_x += token_w;
                cursor.line_height = cursor.line_height.max(line_h);
            }
            emitted_word = true;
        }

        if let Some(run) = flush_run(
            &mut line_buf,
            line_start_x,
            line_start_y,
            line_h,
            font,
            font_size,
            letter_spacing,
            rtl,
        ) {
            lbox.text_runs.push(run);
        }

        if trailing_space && !preserve && cursor.cursor_x > cursor.origin_x {
            let sp_w = measure_styled(font, " ", font_size, letter_spacing, rtl) + word_spacing;
            if cursor.cursor_x + sp_w <= cursor.max_right {
                cursor.cursor_x += sp_w;
            }
        }
        if emitted_word || trailing_space {
            cursor.after_space = trailing_space;
        }

        if seg_idx < last_segment {
            cursor.new_line(line_h);
            line_start_x = cursor.cursor_x;
            line_start_y = cursor.cursor_y;
        }
    }

    if let Some(first) = lbox.text_runs.first() {
        let mut min_x = first.rect.x();
        let mut min_y = first.rect.y();
        let mut max_x = first.rect.right();
        let mut max_y = first.rect.bottom();
        for run in &lbox.text_runs[1..] {
            min_x = min_x.min(run.rect.x());
            min_y = min_y.min(run.rect.y());
            max_x = max_x.max(run.rect.right());
            max_y = max_y.max(run.rect.bottom());
        }
        lbox.dimensions.content = Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(line_h),
        );
    } else {
        lbox.dimensions.content = Rect::new(cursor.cursor_x, cursor.cursor_y, 0.0, line_h);
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_run(
    buf: &mut String,
    sx: f32,
    sy: f32,
    line_h: f32,
    font: &ResolvedFont,
    font_size: f32,
    letter_spacing: f32,
    rtl: bool,
) -> Option<TextRun> {
    if buf.is_empty() {
        return None;
    }
    let w = measure_styled(font, buf, font_size, letter_spacing, rtl);
    Some(TextRun {
        text: std::mem::take(buf),
        rect: Rect::new(sx, sy, w, line_h),
        font_size,
        font: font.clone(),
        letter_spacing,
    })
}

/// The used line-height in px: the computed length, or for `normal` the font's own
/// rounded ascent + descent + line gap, as Blink resolves it.
pub(crate) fn used_line_height(style: &ComputedValues) -> f32 {
    if style.line_height > 0.0 {
        // An explicit `line-height: 0` is stored as a tiny length apart from `normal`.
        if style.line_height <= nirvana_style::values::LINE_HEIGHT_ZERO * 2.0 { 0.0 } else { style.line_height }
    } else {
        style.font.face.font.normal_line_height(style.font_size)
    }
}
