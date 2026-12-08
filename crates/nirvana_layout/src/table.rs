//! CSS Table formatting context: spec-grade min-content / max-content intrinsic column width
//! solver (CSS 2.1 §17.5.2.2), `colspan` distribution, column clamping, and uniform row heights.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::length::{css_clamp_size, resolve_optional_length, resolve_px_nonneg};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::Display;

#[derive(Debug, Clone, Copy, Default)]
struct IntrinsicWidth {
    min_content: f32,
    max_content: f32,
}

pub(crate) fn layout_standalone_table_row(lbox: &mut LayoutBox, style_tree: &StyleTree) {
    let row_w = lbox.dimensions.content.width().max(40.0);
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    let explicit: Vec<Option<f32>> = lbox
        .children
        .iter()
        .map(|c| {
            c.node_id()
                .and_then(|id| style_tree.get_style(id))
                .and_then(|s| resolve_optional_length(&s.width, row_w))
        })
        .collect();
    let explicit_sum: f32 = explicit.iter().flatten().sum();
    let auto_count = explicit.iter().filter(|w| w.is_none()).count();
    let normalized: Vec<f32> = if auto_count > 0 && explicit_sum < row_w {
        let rem = (row_w - explicit_sum).max(0.0);
        let auto_w = rem / auto_count as f32;
        explicit.into_iter().map(|w| w.unwrap_or(auto_w)).collect()
    } else {
        let cols = lbox.children.len().max(1);
        let raw: Vec<f32> = explicit
            .into_iter()
            .map(|w| w.unwrap_or(row_w / cols as f32))
            .collect();
        let sum: f32 = raw.iter().sum();
        if sum > 0.0 {
            raw.into_iter().map(|w| w * (row_w / sum)).collect()
        } else {
            vec![row_w / cols as f32; cols]
        }
    };
    layout_table_row(lbox, origin_x, origin_y, row_w, &normalized, style_tree);
}

pub(crate) fn layout_table(lbox: &mut LayoutBox, style_tree: &StyleTree) {
    let table_w = lbox.dimensions.content.width().max(40.0);
    let origin_x = lbox.dimensions.content.x();
    let mut cursor_y = lbox.dimensions.content.y();

    let row_col_sum = |row: &LayoutBox| -> usize {
        row.children.iter().map(|c| c.colspan.max(1)).sum()
    };
    let mut max_cols = 0usize;
    for child in &lbox.children {
        match child.display_mode {
            Display::TableRow => max_cols = max_cols.max(row_col_sum(child)),
            Display::TableRowGroup => {
                for row in &child.children {
                    if row.display_mode == Display::TableRow {
                        max_cols = max_cols.max(row_col_sum(row));
                    }
                }
            }
            _ => {}
        }
    }
    let cols = max_cols.max(1);
    let col_widths = compute_table_col_widths(&lbox.children, cols, table_w, style_tree);

    for child in &mut lbox.children {
        match child.display_mode {
            Display::TableRow => {
                layout_table_row(child, origin_x, cursor_y, table_w, &col_widths, style_tree);
                cursor_y += child.dimensions.margin_box().height();
            }
            Display::TableRowGroup => {
                let group_start_y = cursor_y;
                child.dimensions.content.origin = Point::new(origin_x, cursor_y);
                child.dimensions.content.size.width = table_w;
                for row in &mut child.children {
                    if row.display_mode == Display::TableRow {
                        layout_table_row(row, origin_x, cursor_y, table_w, &col_widths, style_tree);
                        cursor_y += row.dimensions.margin_box().height();
                    } else {
                        let row_cb = Dimensions {
                            content: Rect::new(origin_x, cursor_y, table_w, 0.0),
                            ..Default::default()
                        };
                        row.layout(&row_cb, style_tree);
                        cursor_y += row.dimensions.margin_box().height();
                    }
                }
                child.dimensions.content.size.height = (cursor_y - group_start_y).max(0.0);
            }
            _ => {
                let child_cb = Dimensions {
                    content: Rect::new(origin_x, cursor_y, table_w, 0.0),
                    ..Default::default()
                };
                child.layout(&child_cb, style_tree);
                cursor_y += child.dimensions.margin_box().height();
            }
        }
    }
}

pub(crate) fn layout_table_row(
    row: &mut LayoutBox,
    origin_x: f32,
    origin_y: f32,
    row_w: f32,
    col_widths: &[f32],
    style_tree: &StyleTree,
) {
    row.dimensions.content.origin = Point::new(origin_x, origin_y);
    row.dimensions.content.size.width = row_w;

    let mut cell_x = origin_x;
    let mut max_row_h: f32 = 0.0;
    let cell_count = row.children.len().max(1);

    let mut col_idx = 0usize;
    for cell in &mut row.children {
        let span = cell.colspan.max(1);
        let cw: f32 = if col_idx < col_widths.len() {
            let end = (col_idx + span).min(col_widths.len());
            col_widths[col_idx..end].iter().sum()
        } else {
            (row_w / cell_count as f32).max(20.0)
        };
        let cell_cb = Dimensions {
            content: Rect::new(cell_x, origin_y, cw, 0.0),
            ..Default::default()
        };
        cell.layout_block(&cell_cb, style_tree);
        // Table cell width must never overflow its allocated column track width.
        let bb_w = cell.dimensions.border_box().width();
        if bb_w > cw + 0.5 {
            let h_chrome = cell.dimensions.padding.left
                + cell.dimensions.padding.right
                + cell.dimensions.border.left
                + cell.dimensions.border.right;
            let clamped_content_w = (cw - h_chrome).max(0.0);
            cell.dimensions.content.size.width = clamped_content_w;
            cell.dimensions.margin.left = 0.0;
            cell.dimensions.margin.right = 0.0;
            cell.dimensions.content.origin.x =
                cell_x + cell.dimensions.border.left + cell.dimensions.padding.left;
            let default_style = nirvana_style::values::ComputedValues::default();
            let cstyle = cell
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .unwrap_or(&default_style);
            cell.layout_block_or_inline_children(cstyle, style_tree);
            cell.calculate_block_height(cstyle);
            cell.layout_absolute_children(style_tree);
        }
        max_row_h = max_row_h.max(cell.dimensions.margin_box().height());
        cell_x += cw;
        col_idx += span;
    }

    for cell in &mut row.children {
        let overhead = cell.dimensions.margin.top
            + cell.dimensions.margin.bottom
            + cell.dimensions.border.top
            + cell.dimensions.border.bottom
            + cell.dimensions.padding.top
            + cell.dimensions.padding.bottom;
        cell.dimensions.content.size.height = cell
            .dimensions
            .content
            .size
            .height
            .max((max_row_h - overhead).max(0.0));
    }

    row.dimensions.content.size.height = max_row_h;
}

/// Solves table column widths using CSS 2.1 §17.5.2.2 auto table layout:
/// 1. Compute per-column `min_content` and `max_content` from single-column cells.
/// 2. Distribute `colspan > 1` cell minimums/maximums across their spanned tracks.
/// 3. Allocate available `table_w` between `min_content` and `max_content`.
fn compute_table_col_widths(
    table_children: &[LayoutBox],
    cols: usize,
    table_w: f32,
    style_tree: &StyleTree,
) -> Vec<f32> {
    let mut col_min = vec![16.0f32; cols];
    let mut col_max = vec![24.0f32; cols];
    let mut col_explicit: Vec<Option<f32>> = vec![None; cols];
    let mut spanned_cells: Vec<(usize, usize, IntrinsicWidth)> = Vec::new();

    let mut inspect_row = |row: &LayoutBox| {
        let mut col_idx = 0usize;
        for cell in &row.children {
            let span = cell.colspan.max(1);
            if col_idx >= cols {
                break;
            }
            let intr = measure_cell_intrinsic(cell, table_w, style_tree);
            if span == 1 {
                let min_w = cell
                    .node_id()
                    .and_then(|id| style_tree.get_style(id))
                    .and_then(|style| resolve_optional_length(&style.min_width, table_w))
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .map(|w| w.min(table_w));
                if let Some(mw) = min_w {
                    col_min[col_idx] = col_min[col_idx].max(mw);
                    col_max[col_idx] = col_max[col_idx].max(mw);
                }
                if let Some(id) = cell.node_id()
                    && let Some(style) = style_tree.get_style(id)
                    && let Some(w) = resolve_optional_length(&style.width, table_w)
                    && w > 0.0
                {
                    let clamped = css_clamp_size(w, min_w.unwrap_or(16.0), table_w);
                    col_explicit[col_idx] = Some(col_explicit[col_idx].map_or(clamped, |p| p.max(clamped)));
                    col_min[col_idx] = col_min[col_idx].max(intr.min_content.min(clamped));
                    col_max[col_idx] = col_max[col_idx].max(clamped);
                    col_idx += span;
                    continue;
                }
                col_min[col_idx] = col_min[col_idx].max(intr.min_content);
                col_max[col_idx] = col_max[col_idx].max(intr.max_content.max(intr.min_content));
            } else {
                spanned_cells.push((col_idx, span.min(cols - col_idx), intr));
            }
            col_idx += span;
        }
    };

    for child in table_children {
        match child.display_mode {
            Display::TableRow => inspect_row(child),
            Display::TableRowGroup => {
                for row in &child.children {
                    if row.display_mode == Display::TableRow {
                        inspect_row(row);
                    }
                }
            }
            _ => {}
        }
    }

    // Pass 2: distribute colspan > 1 requirements across spanned columns
    for (start, span, intr) in spanned_cells {
        let end = (start + span).min(cols);
        if end <= start {
            continue;
        }
        let span_min: f32 = col_min[start..end].iter().sum();
        if intr.min_content > span_min {
            let add = (intr.min_content - span_min) / (end - start) as f32;
            for c in &mut col_min[start..end] {
                *c += add;
            }
        }
        let span_max: f32 = col_max[start..end].iter().sum();
        if intr.max_content > span_max {
            let add = (intr.max_content - span_max) / (end - start) as f32;
            for c in &mut col_max[start..end] {
                *c += add;
            }
        }
    }

    for i in 0..cols {
        if col_max[i] < col_min[i] {
            col_max[i] = col_min[i];
        }
    }

    let sum_max: f32 = col_max.iter().sum();
    let sum_min: f32 = col_min.iter().sum();

    // Case 1: All preferred max-content widths fit inside table_w
    if sum_max <= table_w && sum_max > 0.0 {
        let slack = table_w - sum_max;
        let flex_indices: Vec<usize> = (0..cols).filter(|&i| col_explicit[i].is_none()).collect();
        if !flex_indices.is_empty() {
            let flex_sum: f32 = flex_indices.iter().map(|&i| col_max[i]).sum();
            let mut out = col_max;
            for &i in &flex_indices {
                let share = if flex_sum > 0.0 {
                    out[i] / flex_sum
                } else {
                    1.0 / flex_indices.len() as f32
                };
                out[i] += slack * share;
            }
            return out;
        }
        let extra = slack / cols as f32;
        return col_max.into_iter().map(|w| w + extra).collect();
    }

    // Case 2: min-content fits, interpolate between min_content and max_content
    if sum_min <= table_w && sum_max > sum_min {
        let extra = table_w - sum_min;
        let diff_sum: f32 = (0..cols).map(|i| (col_max[i] - col_min[i]).max(0.0)).sum();
        if diff_sum > 0.0 {
            return (0..cols)
                .map(|i| col_min[i] + extra * ((col_max[i] - col_min[i]).max(0.0) / diff_sum))
                .collect();
        }
    }

    // Case 3: even min-content exceeds table_w -> proportionally compress with safe floor
    if sum_min > 0.0 {
        let min_col = (if cols <= 4 { 28.0f32 } else { 20.0f32 }).min(table_w / cols as f32);
        let scale = table_w / sum_min;
        let scaled: Vec<f32> = col_min.iter().map(|w| (w * scale).max(min_col)).collect();
        let scaled_sum: f32 = scaled.iter().sum();
        if scaled_sum > 0.0 {
            let norm = table_w / scaled_sum;
            return scaled.into_iter().map(|w| w * norm).collect();
        }
    }

    vec![table_w / cols as f32; cols]
}

fn measure_cell_intrinsic(cell: &LayoutBox, table_w: f32, style_tree: &StyleTree) -> IntrinsicWidth {
    let raw = measure_subtree_intrinsic(cell, style_tree, 0);
    IntrinsicWidth {
        min_content: css_clamp_size(raw.min_content, 16.0, table_w),
        max_content: css_clamp_size(raw.max_content, 20.0, table_w.max(24.0)),
    }
}

fn measure_subtree_intrinsic(
    lbox: &LayoutBox,
    style_tree: &StyleTree,
    depth: usize,
) -> IntrinsicWidth {
    if depth > 24 {
        return IntrinsicWidth {
            min_content: 20.0,
            max_content: 40.0,
        };
    }

    let style = lbox.node_id().and_then(|id| style_tree.get_style(id));
    let h_chrome = style.map_or(0.0, |s| {
        resolve_px_nonneg(&s.padding_left, 0.0)
            + resolve_px_nonneg(&s.padding_right, 0.0)
            + s.border_left_width
            + s.border_right_width
    });

    if let Some(ref txt) = lbox.text_content
        && lbox.children.is_empty()
        && !lbox.is_replaced()
    {
        let trimmed = txt.trim();
        if trimmed.is_empty() {
            return IntrinsicWidth::default();
        }
        let default_font = nirvana_font::default_resolved();
        let font = style.map_or(&default_font, |s| &s.font);
        let font_size = style.map_or(14.0, |s| s.font_size);
        let ls = style.map_or(0.0, |s| s.letter_spacing);
        let wraps = style.is_none_or(|s| s.white_space.wraps());

        let max_w = nirvana_font::measure_run(font, trimmed, font_size, ls) + h_chrome;
        let min_w = if !wraps {
            max_w
        } else {
            let mut widest_word = 0.0f32;
            for word in trimmed.split_whitespace() {
                let w = nirvana_font::measure_run(font, word, font_size, ls);
                if w > widest_word {
                    widest_word = w;
                }
            }
            // Cap single unbreakable word contribution so one long URL doesn't starve sibling columns
            widest_word.min(180.0) + h_chrome
        };
        return IntrinsicWidth {
            min_content: min_w,
            max_content: max_w,
        };
    }

    if let Some(intr) = lbox.intrinsic_size {
        let w = style
            .and_then(|s| resolve_optional_length(&s.width, 0.0))
            .unwrap_or(intr.width);
        let total = w + h_chrome;
        return IntrinsicWidth {
            min_content: total,
            max_content: total,
        };
    }

    if lbox.children.is_empty() {
        return IntrinsicWidth {
            min_content: h_chrome,
            max_content: h_chrome,
        };
    }

    let is_flex_row = matches!(lbox.display_mode, Display::Flex | Display::InlineFlex)
        && style.is_none_or(|s| !s.flex_direction_column && !s.is_grid);
    let all_inline = lbox.children.iter().all(|c| c.is_inline_level());

    if is_flex_row || all_inline {
        let mut min_w = 0.0f32;
        let mut max_w = 0.0f32;
        let gap = if is_flex_row {
            style.map_or(0.0, |s| if s.column_gap > 0.0 { s.column_gap } else { s.gap })
        } else {
            0.0
        };
        let mut count = 0usize;
        for child in &lbox.children {
            if child.is_out_of_flow() {
                continue;
            }
            let c = measure_subtree_intrinsic(child, style_tree, depth + 1);
            if is_flex_row && style.is_none_or(|s| !s.flex_wrap) {
                min_w += c.min_content;
            } else {
                min_w = min_w.max(c.min_content);
            }
            max_w += c.max_content;
            count += 1;
        }
        if count > 1 && gap > 0.0 {
            let total_gap = gap * (count - 1) as f32;
            max_w += total_gap;
            if is_flex_row && style.is_none_or(|s| !s.flex_wrap) {
                min_w += total_gap;
            }
        }
        IntrinsicWidth {
            min_content: min_w + h_chrome,
            max_content: max_w + h_chrome,
        }
    } else {
        // Block-level container: children stack vertically, so width is the MAX of children
        let mut min_w = 0.0f32;
        let mut max_w = 0.0f32;
        for child in &lbox.children {
            if child.is_out_of_flow() {
                continue;
            }
            let c = measure_subtree_intrinsic(child, style_tree, depth + 1);
            min_w = min_w.max(c.min_content);
            max_w = max_w.max(c.max_content);
        }
        IntrinsicWidth {
            min_content: min_w + h_chrome,
            max_content: max_w + h_chrome,
        }
    }
}
