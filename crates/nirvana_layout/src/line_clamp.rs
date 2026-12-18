//! `line-clamp` / `-webkit-line-clamp` (CSS Overflow 4 §5): keep the first lines of a
//! block, hide everything after them, and end the last kept line with an ellipsis.
//!
//! Lines are counted through the block's own formatting context: text in nested block
//! boxes counts, but a child that starts an independent formatting context (a box with
//! `overflow: hidden`, a flex or grid container, an inline-block, an image) is one solid
//! piece whose lines do not count. Content after the clamp point is not drawn and takes
//! no room.

use crate::block_flow_text::{measure_styled, truncate_with_ellipsis};
use crate::box_type::LayoutBox;
use nirvana_style::values::Display;

/// Where the clamp point falls.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ClampLimit {
    /// After the Nth line (`line-clamp: N`); 0 clamps nothing.
    Lines(u32),
    /// After the last line that ends at or above this y (`line-clamp: auto` with a
    /// `max-height`).
    Bottom(f32),
}

/// Clamps `lbox`'s laid-out content.
///
/// Returns the bottom edge (absolute y) of the kept content, which the caller uses as the
/// block's auto height (floats left out), or `None` when the block holds no lines.
pub(crate) fn apply_line_clamp(lbox: &mut LayoutBox, limit: ClampLimit, right_edge: f32) -> Option<f32> {
    let mut spans: Vec<(f32, f32)> = Vec::new();
    for c in &lbox.children {
        collect_spans(c, &mut spans);
    }
    for run in &lbox.text_runs {
        if !run.text.trim().is_empty() {
            spans.push((run.rect.y(), run.rect.y() + run.rect.height()));
        }
    }
    if spans.is_empty() {
        return None;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Group runs into lines: a run starts a new line when it sits below the current one.
    let mut line_boxes: Vec<(f32, f32)> = Vec::new();
    for (top, bottom) in spans {
        match line_boxes.last_mut() {
            Some(last) if top < last.1 - 1.0 => last.1 = last.1.max(bottom),
            _ => line_boxes.push((top, bottom)),
        }
    }
    let keep = match limit {
        ClampLimit::Lines(n) => (n as usize).min(line_boxes.len()),
        ClampLimit::Bottom(y) => line_boxes.iter().take_while(|l| l.1 <= y + 0.5).count(),
    };
    if keep == 0 {
        return None;
    }
    let (last_top, last_bottom) = line_boxes[keep - 1];
    // Nothing after the clamp point: the block is shown whole (still without growing to
    // hold its floats, as a clamped block does not).
    if has_content_after(lbox, last_bottom) {
        hide_after(lbox, last_bottom);
        ellipsize_last_run(lbox, last_top, last_bottom, right_edge);
    }
    // The block ends at the clamp point, or at the bottom of a kept piece that reaches
    // further (a nested block's end padding, a monolithic child on the last line).
    let bottom = lbox
        .children
        .iter()
        .filter(|c| !c.is_out_of_flow() && !c.is_float && c.is_block_level())
        .map(|c| {
            let mb = c.dimensions.margin_box();
            mb.y() + mb.height()
        })
        .fold(last_bottom, f32::max);
    Some(bottom)
}

/// A box whose inside is its own formatting context: its lines are not the clamped
/// block's lines.
fn is_monolithic(b: &LayoutBox) -> bool {
    b.independent_fc
        || b.is_float
        || b.is_replaced()
        || matches!(
            b.display_mode,
            Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::Flex
                | Display::Grid
                | Display::Table
                | Display::TableRow
                | Display::TableRowGroup
                | Display::TableCell
        )
}

fn collect_spans(b: &LayoutBox, out: &mut Vec<(f32, f32)>) {
    if b.is_out_of_flow() || b.is_float {
        return;
    }
    if is_monolithic(b) {
        // An atomic inline sits on a line and makes it count; a block-level piece
        // (an `overflow: hidden` div, a table) is not a line.
        if b.is_inline_level() {
            let mb = b.dimensions.margin_box();
            if mb.height() > 0.0 {
                out.push((mb.y(), mb.y() + mb.height()));
            }
        }
        return;
    }
    for run in &b.text_runs {
        if !run.text.trim().is_empty() {
            out.push((run.rect.y(), run.rect.y() + run.rect.height()));
        }
    }
    for c in &b.children {
        collect_spans(c, out);
    }
}

fn starts_after(b: &LayoutBox, cutoff: f32) -> bool {
    let bb = b.dimensions.border_box();
    bb.y() >= cutoff - 0.5
}

/// Whether anything that would be drawn lies after the clamp point.
fn has_content_after(b: &LayoutBox, cutoff: f32) -> bool {
    if b.text_runs.iter().any(|r| !r.text.trim().is_empty() && r.rect.y() + r.rect.height() * 0.5 > cutoff) {
        return true;
    }
    b.children.iter().any(|c| {
        if c.is_out_of_flow() {
            return false;
        }
        if starts_after(c, cutoff) {
            let bb = c.dimensions.border_box();
            // An empty box (whitespace, a zero-height wrapper) does not count.
            return bb.height() > 0.0 || c.text_runs.iter().any(|r| !r.text.trim().is_empty());
        }
        !is_monolithic(c) && has_content_after(c, cutoff)
    })
}

/// Drops the text runs and boxes after the clamp point, and ends the boxes that hold the
/// last kept line at that line.
fn hide_after(b: &mut LayoutBox, cutoff: f32) {
    b.text_runs.retain(|r| r.rect.y() + r.rect.height() * 0.5 <= cutoff);
    b.children.retain(|c| c.is_out_of_flow() || !starts_after(c, cutoff));
    for c in &mut b.children {
        if c.is_out_of_flow() || is_monolithic(c) {
            continue;
        }
        hide_after(c, cutoff);
        // A block holding the clamp point ends there (keeping its own bottom padding
        // and border).
        if c.is_block_level() {
            let content = c.dimensions.content;
            if content.y() + content.height() > cutoff {
                let kept = c
                    .children
                    .iter()
                    .filter(|k| !k.is_out_of_flow() && !k.is_float && k.is_block_level())
                    .map(|k| {
                        let mb = k.dimensions.margin_box();
                        mb.y() + mb.height()
                    })
                    .fold(cutoff, f32::max);
                c.dimensions.content.size.height = (kept - content.y()).max(0.0);
            }
        } else {
            // An inline box spanning the clamp point (a `white-space: pre` text box holding
            // several lines) keeps only its kept lines, so the hidden ones are not
            // scrollable overflow (CSS Overflow 4 §5: they are ink overflow at most).
            let content = c.dimensions.content;
            if content.y() < cutoff && content.y() + content.height() > cutoff {
                c.dimensions.content.size.height = cutoff - content.y();
            }
        }
    }
}

fn ellipsize_last_run(b: &mut LayoutBox, top: f32, bottom: f32, right_edge: f32) {
    // Find the right-most run on the last kept line.
    let mut best: Option<f32> = None;
    find_last_x(b, top, bottom, &mut best);
    let Some(target_x) = best else { return };
    rewrite_run(b, top, bottom, target_x, right_edge);
}

fn on_line(y: f32, h: f32, top: f32, bottom: f32) -> bool {
    let mid = y + h * 0.5;
    mid >= top && mid <= bottom
}

fn find_last_x(b: &LayoutBox, top: f32, bottom: f32, best: &mut Option<f32>) {
    for r in &b.text_runs {
        if !r.text.trim().is_empty() && on_line(r.rect.y(), r.rect.height(), top, bottom) && best.is_none_or(|x| r.rect.x() > x) {
            *best = Some(r.rect.x());
        }
    }
    for c in &b.children {
        if !c.is_out_of_flow() && !is_monolithic(c) {
            find_last_x(c, top, bottom, best);
        }
    }
}

fn rewrite_run(b: &mut LayoutBox, top: f32, bottom: f32, target_x: f32, right_edge: f32) -> bool {
    for r in &mut b.text_runs {
        if !r.text.trim().is_empty()
            && on_line(r.rect.y(), r.rect.height(), top, bottom)
            && (r.rect.x() - target_x).abs() < 0.01
        {
            let avail = (right_edge - r.rect.x()).max(8.0);
            let with_ell = format!("{}\u{2026}", r.text.trim_end());
            let text = if measure_styled(&r.font, &with_ell, r.font_size, r.letter_spacing, false) <= avail {
                with_ell
            } else {
                truncate_with_ellipsis(&r.text, &r.font, r.font_size, r.letter_spacing, false, avail)
            };
            let w = measure_styled(&r.font, &text, r.font_size, r.letter_spacing, false);
            r.text = text;
            r.rect.size.width = w;
            return true;
        }
    }
    for c in &mut b.children {
        if !c.is_out_of_flow() && !is_monolithic(c) && rewrite_run(c, top, bottom, target_x, right_edge) {
            return true;
        }
    }
    false
}
