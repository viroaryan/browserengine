//! `line-clamp` / `-webkit-line-clamp`: keep the first N lines of a block and end the last
//! one with an ellipsis.

use crate::block_flow_text::{measure_styled, truncate_with_ellipsis};
use crate::box_type::LayoutBox;

/// Clamps `lbox`'s laid-out text to `lines` lines.
///
/// Text runs below the last kept line are dropped, and the last kept line ends in `…` when
/// anything was cut. Returns the bottom edge (absolute y) of the last kept line, which the
/// caller uses as the block's auto height, or `None` when the block holds no text.
pub(crate) fn apply_line_clamp(lbox: &mut LayoutBox, lines: u32, right_edge: f32) -> Option<f32> {
    let mut spans: Vec<(f32, f32)> = Vec::new();
    collect_spans(lbox, &mut spans);
    if spans.is_empty() || lines == 0 {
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
    let keep = (lines as usize).min(line_boxes.len());
    let (last_top, last_bottom) = line_boxes[keep - 1];
    if line_boxes.len() > keep {
        drop_runs_below(lbox, last_bottom);
        ellipsize_last_run(lbox, last_top, last_bottom, right_edge);
    }
    Some(last_bottom)
}

fn collect_spans(b: &LayoutBox, out: &mut Vec<(f32, f32)>) {
    for run in &b.text_runs {
        if !run.text.trim().is_empty() {
            out.push((run.rect.y(), run.rect.y() + run.rect.height()));
        }
    }
    for c in &b.children {
        if !c.is_out_of_flow() {
            collect_spans(c, out);
        }
    }
}

fn drop_runs_below(b: &mut LayoutBox, cutoff: f32) {
    b.text_runs
        .retain(|r| r.rect.y() + r.rect.height() * 0.5 <= cutoff);
    for c in &mut b.children {
        if !c.is_out_of_flow() {
            drop_runs_below(c, cutoff);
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
        if on_line(r.rect.y(), r.rect.height(), top, bottom) && best.is_none_or(|x| r.rect.x() > x) {
            *best = Some(r.rect.x());
        }
    }
    for c in &b.children {
        if !c.is_out_of_flow() {
            find_last_x(c, top, bottom, best);
        }
    }
}

fn rewrite_run(b: &mut LayoutBox, top: f32, bottom: f32, target_x: f32, right_edge: f32) -> bool {
    for r in &mut b.text_runs {
        if on_line(r.rect.y(), r.rect.height(), top, bottom) && (r.rect.x() - target_x).abs() < 0.01 {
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
        if !c.is_out_of_flow() && rewrite_run(c, top, bottom, target_x, right_edge) {
            return true;
        }
    }
    false
}
