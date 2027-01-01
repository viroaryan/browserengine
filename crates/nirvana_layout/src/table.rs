//! CSS Table formatting context: spec-grade min-content / max-content intrinsic column width
//! solver (CSS 2.1 §17.5.2.2), `colspan` distribution, column clamping, and uniform row heights.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::length::{css_clamp_size, resolve_optional_length, resolve_px_nonneg};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{Display, Length};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IntrinsicWidth {
    pub(crate) min_content: f32,
    pub(crate) max_content: f32,
}

pub(crate) fn layout_standalone_table_row(lbox: &mut LayoutBox, style_tree: &StyleTree) {
    let row_w = lbox.dimensions.content.width().max(0.0);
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
    layout_table_row(lbox, origin_x, origin_y, row_w, &normalized, 0.0, style_tree);
}

/// The table's `border-spacing` (horizontal, vertical); none under `border-collapse`.
pub(crate) fn table_spacing(table: &LayoutBox, style_tree: &StyleTree) -> (f32, f32) {
    table
        .node_id()
        .and_then(|id| style_tree.get_style(id))
        .filter(|s| !s.border_collapse)
        .map_or((0.0, 0.0), |s| (s.border_spacing_h.max(0.0), s.border_spacing_v.max(0.0)))
}

/// Columns a fixed-width `<col>` creates still take space when no row reaches them
/// (CSS Tables 3 "missing cells fixup"); percentage columns do not.
fn defined_columns(col_defs: &[Length]) -> usize {
    col_defs
        .iter()
        .rposition(|d| matches!(d, Length::Px(w) if *w > 0.0))
        .map_or(0, |i| i + 1)
}

fn has_table_rows(children: &[LayoutBox]) -> bool {
    children.iter().any(|c| match c.display_mode {
        Display::TableRow => true,
        Display::TableRowGroup => c.children.iter().any(|r| r.display_mode == Display::TableRow),
        _ => false,
    })
}

/// Where each cell sits in the table grid (HTML §4.9.12 "forming a table"): for every row,
/// in document order (rows directly in the table, then rows inside each row group), the
/// start column and the used row span of each cell. Cells skip the columns that a `rowspan`
/// from a row above still covers. Row spans stay inside their row group; a run of rows
/// directly in the table counts as one group. Also returns the number of columns.
pub(crate) fn table_cell_slots(children: &[LayoutBox]) -> (Vec<Vec<(usize, usize)>>, usize) {
    let mut groups: Vec<Vec<&LayoutBox>> = Vec::new();
    let mut loose: Vec<&LayoutBox> = Vec::new();
    for child in children {
        match child.display_mode {
            Display::TableRow => loose.push(child),
            Display::TableRowGroup => {
                if !loose.is_empty() {
                    groups.push(std::mem::take(&mut loose));
                }
                groups.push(child.children.iter().filter(|r| r.display_mode == Display::TableRow).collect());
            }
            _ => {}
        }
    }
    if !loose.is_empty() {
        groups.push(loose);
    }
    // `groups` is in document order already: loose runs and groups alternate as they occur.
    let mut out = Vec::new();
    let mut cols = 0usize;
    for rows in groups {
        let n = rows.len();
        let mut covered: Vec<usize> = Vec::new(); // rows still covered per column, this one included
        for (ri, row) in rows.iter().enumerate() {
            let left = n - ri;
            let mut slots = Vec::with_capacity(row.children.len());
            let mut col = 0usize;
            for cell in &row.children {
                while covered.get(col).is_some_and(|&c| c > 0) {
                    col += 1;
                }
                let span = cell.colspan.max(1);
                let rs = if cell.rowspan == 0 { left } else { cell.rowspan.min(left) }.max(1);
                if covered.len() < col + span {
                    covered.resize(col + span, 0);
                }
                for c in &mut covered[col..col + span] {
                    *c = (*c).max(rs);
                }
                slots.push((col, rs));
                col += span;
                cols = cols.max(col);
            }
            cols = cols.max(covered.iter().rposition(|&c| c > 0).map_or(0, |i| i + 1));
            for c in &mut covered {
                *c = c.saturating_sub(1);
            }
            out.push(slots);
        }
    }
    (out, cols)
}

/// A row (its index among its siblings) and the grid slots of its cells.
type RowSlots = (usize, Vec<(usize, usize)>);

/// Grows a laid-out cell by `dy` at its bottom, keeping `vertical-align: middle | bottom`
/// content where [`align_cell_contents`] would put it in the taller box.
fn grow_cell(cell: &mut LayoutBox, dy: f32, style_tree: &StyleTree) {
    use nirvana_style::values::VerticalAlign;
    cell.dimensions.content.size.height += dy;
    let shift = match cell.node_id().and_then(|id| style_tree.get_style(id)).map(|s| s.vertical_align) {
        Some(VerticalAlign::Middle) => dy / 2.0,
        Some(VerticalAlign::Bottom) => dy,
        _ => return,
    };
    for run in &mut cell.text_runs {
        run.rect.origin.y += shift;
    }
    for child in &mut cell.children {
        if child.is_out_of_flow()
            && !child
                .effective_style(style_tree)
                .is_none_or(|s| matches!(s.top, Length::Auto) && matches!(s.bottom, Length::Auto))
        {
            continue;
        }
        child.shift_by(0.0, shift);
    }
}

fn cell_overhead(cell: &LayoutBox) -> f32 {
    let d = &cell.dimensions;
    d.margin.top + d.margin.bottom + d.border.top + d.border.bottom + d.padding.top + d.padding.bottom
}

/// CSS 2.1 §17.5.3: a cell that spans rows is as tall as those rows together (with the
/// spacing between them); when its content needs more, the last spanned row grows and
/// everything after it in `siblings` moves down. `rows` are indices into `siblings`, and
/// `slots[k]` the grid slots of `siblings[rows[k]]`'s cells. Returns how much taller the
/// rows became in total.
fn resolve_row_spans(
    siblings: &mut [LayoutBox],
    rows: &[usize],
    slots: &[Vec<(usize, usize)>],
    vs: f32,
    style_tree: &StyleTree,
) -> f32 {
    let span_of = |k: usize, rs: usize| (k + rs - 1).min(rows.len() - 1);
    let avail = |sib: &[LayoutBox], k: usize, last: usize| -> f32 {
        rows[k..=last].iter().map(|&i| sib[i].dimensions.content.height()).sum::<f32>() + vs * (last - k) as f32
    };
    let mut total = 0.0;
    for k in 0..rows.len() {
        for (ci, &(_, rs)) in slots[k].iter().enumerate() {
            if rs < 2 {
                continue;
            }
            let last = span_of(k, rs);
            let need = siblings[rows[k]].children[ci].dimensions.margin_box().height();
            let have = avail(siblings, k, last);
            let d = need - have;
            if d <= 0.01 {
                continue;
            }
            let li = rows[last];
            siblings[li].dimensions.content.size.height += d;
            for (cj, &(_, crs)) in slots[last].iter().enumerate() {
                if crs < 2 && cj < siblings[li].children.len() {
                    grow_cell(&mut siblings[li].children[cj], d, style_tree);
                }
            }
            for sib in &mut siblings[li + 1..] {
                sib.shift_by(0.0, d);
            }
            total += d;
        }
    }
    // Every spanning cell now fills its rows.
    for k in 0..rows.len() {
        for (ci, &(_, rs)) in slots[k].iter().enumerate() {
            if rs < 2 {
                continue;
            }
            let h = avail(siblings, k, span_of(k, rs));
            let cell = &mut siblings[rows[k]].children[ci];
            cell.dimensions.content.size.height = cell.dimensions.content.height().max(h - cell_overhead(cell));
            align_cell_contents(cell, style_tree);
        }
    }
    total
}

pub(crate) fn layout_table(lbox: &mut LayoutBox, style_tree: &StyleTree) {
    let mut table_w = lbox.dimensions.content.width().max(0.0);
    let origin_x = lbox.dimensions.content.x();
    let mut cursor_y = lbox.dimensions.content.y();

    let (slots, max_cols) = table_cell_slots(&lbox.children);
    let cols = max_cols.max(defined_columns(&lbox.column_widths)).max(1);
    // CSS 2.1 §17.6.1: `border-spacing` separates the cells from each other and from
    // the table's edges.
    let (hs, vs) = if has_table_rows(&lbox.children) { table_spacing(lbox, style_tree) } else { (0.0, 0.0) };
    let grid_w = (table_w - hs * (cols as f32 + 1.0)).max(0.0);
    let fixed = lbox
        .node_id()
        .and_then(|id| style_tree.get_style(id))
        .is_some_and(|s| s.table_layout_fixed && !matches!(s.width, Length::Auto));
    let col_widths = if fixed {
        let widths = fixed_column_widths(lbox, cols, grid_w, style_tree);
        // Columns wider than the table make the table wider (CSS 2.1 §17.5.2.1).
        let needed = widths.iter().sum::<f32>() + hs * (cols as f32 + 1.0);
        if needed > table_w + 0.01 {
            table_w = needed;
            lbox.dimensions.content.size.width = needed;
        }
        widths
    } else {
        compute_table_col_widths(&lbox.children, &lbox.column_widths, cols, grid_w, style_tree)
    };
    let mut first_row = true;
    let mut row_gap = |cursor_y: &mut f32| {
        if first_row {
            *cursor_y += vs;
            first_row = false;
        }
    };
    let table_cb = Dimensions {
        content: lbox.dimensions.content,
        ..Default::default()
    };

    // Row index into `slots`, in the same order `table_cell_slots` walks the rows.
    let mut slot_i = 0usize;
    let next_slots = |slot_i: &mut usize| -> Vec<(usize, usize)> {
        let s = slots.get(*slot_i).cloned().unwrap_or_default();
        *slot_i += 1;
        s
    };
    // Rows directly in the table that a row span may still reach: (child index, slots).
    let mut loose_rows: Vec<RowSlots> = Vec::new();
    let mut span_fixups: Vec<Vec<RowSlots>> = Vec::new();
    for (index, child) in lbox.children.iter_mut().enumerate() {
        match child.display_mode {
            Display::TableRow => {
                row_gap(&mut cursor_y);
                let row_slots = next_slots(&mut slot_i);
                layout_table_row_slots(child, origin_x, cursor_y, table_w, &col_widths, hs, Some(&row_slots), style_tree);
                cursor_y += child.dimensions.margin_box().height() + vs;
                shift_relative_table_part(child, &table_cb, style_tree);
                loose_rows.push((index, row_slots));
            }
            Display::TableRowGroup => {
                if !loose_rows.is_empty() {
                    span_fixups.push(std::mem::take(&mut loose_rows));
                }
                let group_start_y = cursor_y;
                child.dimensions.content.origin = Point::new(origin_x, cursor_y);
                child.dimensions.content.size.width = table_w;
                let mut group_rows: Vec<usize> = Vec::new();
                let mut group_slots: Vec<Vec<(usize, usize)>> = Vec::new();
                for (ri, row) in child.children.iter_mut().enumerate() {
                    if row.display_mode == Display::TableRow {
                        row_gap(&mut cursor_y);
                        let row_slots = next_slots(&mut slot_i);
                        layout_table_row_slots(row, origin_x, cursor_y, table_w, &col_widths, hs, Some(&row_slots), style_tree);
                        cursor_y += row.dimensions.margin_box().height() + vs;
                        shift_relative_table_part(row, &table_cb, style_tree);
                        group_rows.push(ri);
                        group_slots.push(row_slots);
                    } else {
                        let row_cb = Dimensions {
                            content: Rect::new(origin_x, cursor_y, table_w, 0.0),
                            ..Default::default()
                        };
                        row.layout(&row_cb, style_tree);
                        // Out-of-flow boxes keep this static position but take no room.
                        if !row.is_out_of_flow() {
                            cursor_y += row.dimensions.margin_box().height();
                        }
                    }
                }
                if group_slots.iter().flatten().any(|&(_, rs)| rs > 1) {
                    cursor_y += resolve_row_spans(&mut child.children, &group_rows, &group_slots, vs, style_tree);
                }
                child.dimensions.content.size.height = (cursor_y - group_start_y).max(0.0);
                shift_relative_table_part(child, &table_cb, style_tree);
            }
            _ => {
                let child_cb = Dimensions {
                    content: Rect::new(origin_x, cursor_y, table_w, 0.0),
                    ..Default::default()
                };
                child.layout(&child_cb, style_tree);
                // An absolutely positioned child (CSS 2.1 §17.2.1 leaves it out of the table
                // structure) keeps this static position but takes no room in the table.
                if !child.is_out_of_flow() {
                    cursor_y += child.dimensions.margin_box().height();
                }
            }
        }
    }
    if !loose_rows.is_empty() {
        span_fixups.push(loose_rows);
    }
    // Rows directly in the table: their row spans are resolved once they are all placed,
    // and growing a row moves every later child of the table.
    for run in span_fixups {
        if run.iter().all(|(_, sl)| sl.iter().all(|&(_, rs)| rs < 2)) {
            continue;
        }
        let rows: Vec<usize> = run.iter().map(|(i, _)| *i).collect();
        let run_slots: Vec<Vec<(usize, usize)>> = run.into_iter().map(|(_, sl)| sl).collect();
        cursor_y += resolve_row_spans(&mut lbox.children, &rows, &run_slots, vs, style_tree);
    }
    lbox.table_bottom = (vs > 0.0 && !first_row).then_some(cursor_y);
}

/// CSS 2.1 §17.4: a table's captions sit outside its border box, in the table wrapper
/// box, and are as wide as the border box. Layout first flows them inside the content box
/// like any other child; once the table's height is known this moves each caption that
/// comes before the rows above the border and the border box down below them. The space
/// goes into the table's top margin, so the margin box (and everything after the table)
/// stays where block layout put it.
pub(crate) fn hoist_leading_captions(table: &mut LayoutBox, style_tree: &StyleTree) {
    let is_caption = |c: &LayoutBox| {
        !c.is_out_of_flow()
            && !matches!(c.display_mode, Display::TableRow | Display::TableRowGroup)
            && c.node_id().and_then(|id| style_tree.get_style(id)).is_some_and(|s| s.table_group == 3)
    };
    let n = table.children.iter().take_while(|c| is_caption(c)).count();
    if n == 0 {
        return;
    }
    let border_box = table.dimensions.border_box();
    let old_room: f32 = table.children[..n].iter().map(|c| c.dimensions.margin_box().height()).sum();
    let mut y = border_box.y();
    for cap in &mut table.children[..n] {
        let cb = Dimensions {
            content: Rect::new(border_box.x(), y, border_box.width(), 0.0),
            ..Default::default()
        };
        cap.layout(&cb, style_tree);
        y += cap.dimensions.margin_box().height();
    }
    let new_room = y - border_box.y();
    let rows_dy = new_room - old_room;
    if rows_dy.abs() > 0.001 {
        for child in &mut table.children[n..] {
            child.shift_by(0.0, rows_dy);
        }
        if let Some(b) = table.table_bottom.as_mut() {
            *b += rows_dy;
        }
    }
    let d = &mut table.dimensions;
    d.content.origin.y += new_room;
    d.content.size.height = (d.content.size.height - old_room).max(0.0);
    d.margin.top += new_room;
}

/// CSS 2.1 §17.5.2.1 fixed table layout: a column's width comes from its `<col>` width,
/// else from the cell in the first row that starts it (split across a `colspan`); the
/// columns left over share the rest of the table's width equally. When every column has a
/// width and they fall short of the table, each grows in proportion. Cell content never
/// changes a column, so huge tables lay out without measuring every cell.
fn fixed_column_widths(table: &LayoutBox, cols: usize, grid_w: f32, style_tree: &StyleTree) -> Vec<f32> {
    let mut widths: Vec<Option<f32>> = vec![None; cols];
    // Which widths came from a percentage: those give way when the columns overflow.
    let mut percent = vec![false; cols];
    for (i, def) in table.column_widths.iter().take(cols).enumerate() {
        if let Some(w) = resolve_optional_length(def, grid_w).filter(|w| w.is_finite() && *w >= 0.0) {
            widths[i] = Some(w);
            percent[i] = matches!(def, Length::Percent(_));
        }
    }
    let first_row = table.children.iter().find_map(|c| match c.display_mode {
        Display::TableRow => Some(c),
        Display::TableRowGroup => c.children.iter().find(|r| r.display_mode == Display::TableRow),
        _ => None,
    });
    if let Some(row) = first_row {
        let mut col = 0usize;
        for cell in &row.children {
            if col >= cols {
                break;
            }
            let span = cell.colspan.max(1).min(cols - col);
            if let Some(style) = cell.node_id().and_then(|id| style_tree.get_style(id))
                && let Some(w) = resolve_optional_length(&style.width, grid_w).filter(|w| w.is_finite() && *w >= 0.0)
            {
                let w = resolve_optional_length(&style.max_width, grid_w).map_or(w, |m| w.min(m.max(0.0)));
                let border_box = if style.box_sizing_border_box {
                    w
                } else {
                    w + resolve_px_nonneg(&style.padding_left, grid_w)
                        + resolve_px_nonneg(&style.padding_right, grid_w)
                        + style.border_left_width
                        + style.border_right_width
                };
                let each = border_box / span as f32;
                let is_pct = matches!(style.width, Length::Percent(_));
                for i in col..col + span {
                    if widths[i].is_none() {
                        widths[i] = Some(each);
                        percent[i] = is_pct;
                    }
                }
            }
            col += span;
        }
    }
    // Percentages that, with the fixed widths, ask for more than the table has shrink to
    // the room the fixed columns leave: `width: 100%` on one column beside a `136px` one
    // keeps the table at its own width, as browsers lay it out.
    let set_sum: f32 = widths.iter().flatten().sum();
    if set_sum > grid_w + 0.01 {
        let pct_sum: f32 = widths.iter().zip(&percent).filter(|(_, p)| **p).filter_map(|(w, _)| *w).sum();
        if pct_sum > 0.0 {
            let room = (grid_w - (set_sum - pct_sum)).max(0.0);
            let scale = (room / pct_sum).min(1.0);
            for (w, _) in widths.iter_mut().zip(&percent).filter(|(_, p)| **p) {
                if let Some(v) = w {
                    *v *= scale;
                }
            }
        }
    }
    let set_sum: f32 = widths.iter().flatten().sum();
    let unset = widths.iter().filter(|w| w.is_none()).count();
    if unset > 0 {
        let each = ((grid_w - set_sum) / unset as f32).max(0.0);
        return widths.into_iter().map(|w| w.unwrap_or(each)).collect();
    }
    let mut out: Vec<f32> = widths.into_iter().flatten().collect();
    if set_sum < grid_w {
        if set_sum > 0.0 {
            let scale = grid_w / set_sum;
            for w in &mut out {
                *w *= scale;
            }
        } else {
            out = vec![grid_w / cols as f32; cols];
        }
    }
    out
}

/// `position: relative` on a table row or row group moves it, and everything in it, after
/// the table has placed it; the rows after it keep their places (CSS Position 3 §3.4).
fn shift_relative_table_part(part: &mut LayoutBox, table_cb: &Dimensions, style_tree: &StyleTree) {
    let Some(style) = part.node_id().and_then(|id| style_tree.get_style(id)) else {
        return;
    };
    let (dx, dy) = crate::position::relative_offset(style, table_cb);
    if dx != 0.0 || dy != 0.0 {
        crate::length::translate_layout_box(part, dx, dy);
    }
}

pub(crate) fn layout_table_row(
    row: &mut LayoutBox,
    origin_x: f32,
    origin_y: f32,
    row_w: f32,
    col_widths: &[f32],
    h_spacing: f32,
    style_tree: &StyleTree,
) {
    layout_table_row_slots(row, origin_x, origin_y, row_w, col_widths, h_spacing, None, style_tree);
}

/// Lays out one row. `slots` gives each cell's start column and used row span (from
/// [`table_cell_slots`]); without it cells sit side by side and span one row. Cells that
/// span rows add nothing to this row's height: [`resolve_row_spans`] sizes them later.
#[allow(clippy::too_many_arguments)]
fn layout_table_row_slots(
    row: &mut LayoutBox,
    origin_x: f32,
    origin_y: f32,
    row_w: f32,
    col_widths: &[f32],
    h_spacing: f32,
    slots: Option<&[(usize, usize)]>,
    style_tree: &StyleTree,
) {
    row.dimensions.content.origin = Point::new(origin_x, origin_y);
    row.dimensions.content.size.width = row_w;

    let mut cell_x = origin_x + h_spacing;
    let mut max_row_h: f32 = 0.0;
    let cell_count = row.children.len().max(1);

    let mut col_idx = 0usize;
    let col_x = |col: usize| -> f32 {
        origin_x + h_spacing + col_widths[..col.min(col_widths.len())].iter().sum::<f32>() + h_spacing * col as f32
    };
    for (ci, cell) in row.children.iter_mut().enumerate() {
        let span = cell.colspan.max(1);
        let spans_rows = slots.and_then(|s| s.get(ci)).is_some_and(|&(_, rs)| rs > 1);
        if let Some(&(start, _)) = slots.and_then(|s| s.get(ci))
            && start < col_widths.len()
        {
            col_idx = start;
            cell_x = col_x(start);
        }
        let cw: f32 = if col_idx < col_widths.len() {
            let end = (col_idx + span).min(col_widths.len());
            col_widths[col_idx..end].iter().sum::<f32>() + h_spacing * (end - col_idx).saturating_sub(1) as f32
        } else {
            (row_w / cell_count as f32).max(20.0)
        };
        let cell_cb = Dimensions {
            content: Rect::new(cell_x, origin_y, cw, 0.0),
            ..Default::default()
        };
        cell.layout_block(&cell_cb, style_tree);
        // Table cell width must never overflow its allocated column track width.
        // A cell is exactly as wide as its columns (CSS 2.1 §17.5.2): narrower `width`
        // values grow to the column, wider ones are cut to it.
        let bb_w = cell.dimensions.border_box().width();
        if (bb_w - cw).abs() > 0.5 {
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
        }
        if !spans_rows {
            max_row_h = max_row_h.max(cell.dimensions.margin_box().height());
        }
        cell_x += cw + h_spacing;
        col_idx += span;
    }

    for (ci, cell) in row.children.iter_mut().enumerate() {
        if slots.and_then(|s| s.get(ci)).is_some_and(|&(_, rs)| rs > 1) {
            continue;
        }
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
        align_cell_contents(cell, style_tree);
    }

    row.dimensions.content.size.height = max_row_h;
}

/// Moves a cell's content down inside its (stretched) content box for
/// `vertical-align: middle` and `bottom` (CSS 2.1 §17.5.3). Absolutely positioned
/// children move with it only when their static position decides where they go
/// (`top` and `bottom` both `auto`); the others keep their offsets from the cell.
fn align_cell_contents(cell: &mut LayoutBox, style_tree: &StyleTree) {
    use nirvana_style::values::VerticalAlign;
    let Some(style) = cell.node_id().and_then(|id| style_tree.get_style(id)) else { return };
    let middle = match style.vertical_align {
        VerticalAlign::Middle => true,
        VerticalAlign::Bottom => false,
        _ => return,
    };
    let top = cell.dimensions.content.y();
    let mut bottom = top;
    for run in &cell.text_runs {
        bottom = bottom.max(run.rect.bottom());
    }
    for child in &cell.children {
        if child.is_out_of_flow() {
            continue;
        }
        bottom = bottom.max(child.dimensions.margin_box().bottom());
    }
    let free = cell.dimensions.content.height() - (bottom - top);
    if free <= 0.5 {
        return;
    }
    let dy = if middle { free / 2.0 } else { free };
    for run in &mut cell.text_runs {
        run.rect.origin.y += dy;
    }
    for child in &mut cell.children {
        if child.is_out_of_flow() {
            let static_decides = child
                .effective_style(style_tree)
                .is_none_or(|s| matches!(s.top, Length::Auto) && matches!(s.bottom, Length::Auto));
            if !static_decides {
                continue;
            }
        }
        child.shift_by(0.0, dy);
    }
}

/// Solves table column widths using CSS 2.1 §17.5.2.2 auto table layout:
/// 1. Compute per-column `min_content` and `max_content` from single-column cells.
/// 2. Distribute `colspan > 1` cell minimums/maximums across their spanned tracks.
/// 3. Allocate available `table_w` between `min_content` and `max_content`.
fn compute_table_col_widths(
    table_children: &[LayoutBox],
    col_defs: &[Length],
    cols: usize,
    table_w: f32,
    style_tree: &StyleTree,
) -> Vec<f32> {
    let (col_min, col_max, col_explicit, col_pct) =
        table_column_extents(table_children, col_defs, cols, table_w, style_tree);
    distribute_with_percent_columns(col_min, col_max, col_explicit, &col_pct, table_w)
}

/// Number of columns in a table: the widest row, counting `colspan`.
pub(crate) fn table_column_count(table_children: &[LayoutBox]) -> usize {
    table_cell_slots(table_children).1.max(1)
}

/// The min-content and max-content widths of a table's columns together (CSS 2.1 §17.5.2.2),
/// which bound the used width of an `auto`-width table.
pub(crate) fn table_intrinsic_width(
    table: &LayoutBox,
    avail: f32,
    style_tree: &StyleTree,
) -> IntrinsicWidth {
    let table_children = &table.children;
    let cols = table_column_count(table_children).max(defined_columns(&table.column_widths));
    let (hs, _) = table_spacing(table, style_tree);
    let spacing = if has_table_rows(table_children) { hs * (cols as f32 + 1.0) } else { 0.0 };
    let (col_min, col_max, _, _) =
        table_column_extents(table_children, &table.column_widths, cols, (avail - spacing).max(0.0), style_tree);
    let mut out = IntrinsicWidth {
        min_content: col_min.iter().sum::<f32>() + spacing,
        max_content: col_max.iter().sum::<f32>() + spacing,
    };
    // Captions and other non-row children span the table, so it is at least as wide
    // as they need, margins included.
    for child in table_children {
        if matches!(child.display_mode, Display::TableRow | Display::TableRowGroup) || child.is_out_of_flow() {
            continue;
        }
        if child.children.is_empty() && child.text_content.as_deref().is_some_and(|t| t.trim().is_empty()) {
            continue;
        }
        let c = measure_subtree_intrinsic(child, style_tree, 1);
        let margins = child
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .map_or(0.0, |s| {
                (match s.margin_left { Length::Px(v) => v, _ => 0.0 }).max(0.0)
                    + (match s.margin_right { Length::Px(v) => v, _ => 0.0 }).max(0.0)
            });
        out.min_content = out.min_content.max(c.min_content + margins);
        out.max_content = out.max_content.max(c.max_content + margins);
    }
    out
}

fn table_column_extents(
    table_children: &[LayoutBox],
    col_defs: &[Length],
    cols: usize,
    table_w: f32,
    style_tree: &StyleTree,
) -> (Vec<f32>, Vec<f32>, Vec<Option<f32>>, Vec<bool>) {
    let mut col_min = vec![0.0f32; cols];
    let mut col_max = vec![0.0f32; cols];
    let mut col_explicit: Vec<Option<f32>> = vec![None; cols];
    // Which explicit widths are percentages of the table.
    let mut col_pct = vec![false; cols];
    let mut spanned_cells: Vec<(usize, usize, IntrinsicWidth)> = Vec::new();
    // A `<col>` width works like a cell width in that column.
    for (i, def) in col_defs.iter().take(cols).enumerate() {
        if let Some(w) = resolve_optional_length(def, table_w).filter(|w| w.is_finite() && *w > 0.0) {
            let w = w.min(table_w.max(0.0));
            col_explicit[i] = Some(w);
            col_pct[i] = matches!(def, Length::Percent(_));
            col_max[i] = col_max[i].max(w);
        }
    }

    let (slots, _) = table_cell_slots(table_children);
    let mut slot_i = 0usize;
    let mut inspect_row = |row: &LayoutBox| {
        let row_slots = slots.get(slot_i).cloned().unwrap_or_default();
        slot_i += 1;
        let mut col_idx = 0usize;
        for (ci, cell) in row.children.iter().enumerate() {
            if let Some(&(start, _)) = row_slots.get(ci) {
                col_idx = start;
            }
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
                    // `max-width` limits a cell's width as for any box.
                    let w = resolve_optional_length(&style.max_width, table_w).map_or(w, |m| w.min(m.max(0.0)));
                    // A column holds the cell's border box, so a content-box width grows by
                    // the cell's padding and borders. A percentage names the column's share
                    // of the table, chrome included, as other engines lay it out.
                    let w = if style.box_sizing_border_box || matches!(style.width, Length::Percent(_)) {
                        w
                    } else {
                        w + resolve_px_nonneg(&style.padding_left, table_w)
                            + resolve_px_nonneg(&style.padding_right, table_w)
                            + style.border_left_width
                            + style.border_right_width
                    };
                    let clamped = css_clamp_size(w, min_w.unwrap_or(16.0), table_w);
                    col_explicit[col_idx] = Some(col_explicit[col_idx].map_or(clamped, |p| p.max(clamped)));
                    col_pct[col_idx] |= matches!(style.width, Length::Percent(_));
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

    // Pass 2: distribute colspan > 1 requirements across spanned columns. A column with
    // a width already covers that much of the span, and what the span still needs goes
    // to its columns without a width first (CSS Tables 3 §3.9.3): a spanning line of text
    // over a `width: 90%` column and an auto one widens the auto column, not both.
    for (start, span, intr) in spanned_cells {
        let end = (start + span).min(cols);
        if end <= start {
            continue;
        }
        let free: Vec<usize> = (start..end).filter(|&i| col_explicit[i].is_none()).collect();
        let targets: Vec<usize> = if free.is_empty() { (start..end).collect() } else { free };
        let spread = |need: f32, cur: &mut [f32], weights: &[f32]| {
            let wsum: f32 = targets.iter().map(|&i| weights[i]).sum();
            for &i in &targets {
                let share = if wsum > 0.0 { weights[i] / wsum } else { 1.0 / targets.len() as f32 };
                cur[i] += need * share;
            }
        };
        let covered = |v: &[f32], i: usize| v[i].max(col_explicit[i].unwrap_or(0.0));
        let span_min: f32 = (start..end).map(|i| covered(&col_min, i)).sum();
        if intr.min_content > span_min {
            let weights = col_max.clone();
            spread(intr.min_content - span_min, &mut col_min, &weights);
        }
        let span_max: f32 = (start..end).map(|i| covered(&col_max, i)).sum();
        if intr.max_content > span_max {
            let weights = col_max.clone();
            spread(intr.max_content - span_max, &mut col_max, &weights);
        }
    }

    for i in 0..cols {
        if col_max[i] < col_min[i] {
            col_max[i] = col_min[i];
        }
    }

    (col_min, col_max, col_explicit, col_pct)
}

/// Columns with a percentage width take that share of the table first (at least their
/// minimum), and the other columns share what is left (CSS Tables 3 §3.9.3). When the
/// percentages leave too little for the rest, every column falls back to the min/max
/// distribution.
fn distribute_with_percent_columns(
    col_min: Vec<f32>,
    col_max: Vec<f32>,
    col_explicit: Vec<Option<f32>>,
    col_pct: &[bool],
    table_w: f32,
) -> Vec<f32> {
    let cols = col_min.len();
    if !col_pct.iter().any(|p| *p) {
        return distribute_table_columns(col_min, col_max, col_explicit, cols, table_w);
    }
    let pct_w: Vec<f32> = (0..cols)
        .map(|i| if col_pct[i] { col_explicit[i].unwrap_or(0.0).max(col_min[i]) } else { 0.0 })
        .collect();
    let pct_sum: f32 = pct_w.iter().sum();
    let rest: Vec<usize> = (0..cols).filter(|&i| !col_pct[i]).collect();
    let rest_min: f32 = rest.iter().map(|&i| col_min[i]).sum();
    if pct_sum + rest_min > table_w + 0.01 || pct_sum <= 0.0 {
        return distribute_table_columns(col_min, col_max, col_explicit, cols, table_w);
    }
    let mut out = pct_w.clone();
    if rest.is_empty() {
        // Percentages that fall short of the table grow in proportion.
        let scale = table_w / pct_sum;
        return out.into_iter().map(|w| w * scale).collect();
    }
    let sub = distribute_table_columns(
        rest.iter().map(|&i| col_min[i]).collect(),
        rest.iter().map(|&i| col_max[i]).collect(),
        rest.iter().map(|&i| col_explicit[i]).collect(),
        rest.len(),
        table_w - pct_sum,
    );
    for (k, &i) in rest.iter().enumerate() {
        out[i] = sub[k];
    }
    out
}

fn distribute_table_columns(
    col_min: Vec<f32>,
    col_max: Vec<f32>,
    col_explicit: Vec<Option<f32>>,
    cols: usize,
    table_w: f32,
) -> Vec<f32> {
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
    // An anonymous cell (CSS 2.1 §17.2.1) adds no padding or border: it is as wide as the
    // widest block it wraps, each measured the way a cell holding its content would be.
    if cell.node_id().is_none()
        && cell.display_mode == Display::TableCell
        && cell.children.iter().any(|c| !c.is_out_of_flow())
        && cell.children.iter().all(|c| c.is_out_of_flow() || c.is_block_level())
    {
        return cell.children.iter().filter(|c| !c.is_out_of_flow()).fold(IntrinsicWidth::default(), |acc, c| {
            let m = measure_cell_intrinsic(c, table_w, style_tree);
            IntrinsicWidth { min_content: acc.min_content.max(m.min_content), max_content: acc.max_content.max(m.max_content) }
        });
    }
    let mut raw = measure_subtree_intrinsic(cell, style_tree, 0);
    // A cell of text and inline boxes is as wide on one line as the inline layout makes it;
    // the shrink-to-fit estimate shapes its runs the same way, so the line fits exactly.
    if !cell.children.is_empty() && cell.children.iter().all(|c| c.is_inline_level() || c.is_out_of_flow()) {
        static DEFAULT_STYLE: std::sync::LazyLock<nirvana_style::values::ComputedValues> =
            std::sync::LazyLock::new(nirvana_style::values::ComputedValues::default);
        // A column wants the exact line, without the estimate's safety pad on each text run.
        let outer = crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.replace(true));
        let est = crate::flex::estimate_flex_item_natural_width(cell, &DEFAULT_STYLE, style_tree, table_w);
        crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.set(outer));
        // White space at the start and end of the cell's line is not drawn.
        let edge_space = |text: Option<(&str, &LayoutBox)>, at_start: bool| -> f32 {
            let Some((t, b)) = text else { return 0.0 };
            let has = if at_start { t.starts_with(char::is_whitespace) } else { t.ends_with(char::is_whitespace) };
            if !has {
                return 0.0;
            }
            b.node_id().and_then(|id| style_tree.get_style(id)).map_or(0.0, |st| {
                nirvana_font::measure_run(&st.font, " ", st.font_size, st.letter_spacing)
            })
        };
        let est = est - edge_space(edge_text(cell, true), true) - edge_space(edge_text(cell, false), false);
        raw.max_content = raw.max_content.max(est);
    }
    // Content that cannot be narrower than the table keeps its width (the table grows
    // past its container); what it would like beyond the table's width is cut to it.
    let mut min_content = raw.min_content.max(0.0);
    // A cell's own `max-width` caps what its content asks for (its content overflows, or
    // scrolls with `overflow: auto`).
    if let Some(s) = cell.node_id().and_then(|id| style_tree.get_style(id))
        && let Length::Px(m) = s.max_width
    {
        let chrome = if s.box_sizing_border_box {
            0.0
        } else {
            resolve_px_nonneg(&s.padding_left, table_w)
                + resolve_px_nonneg(&s.padding_right, table_w)
                + s.border_left_width
                + s.border_right_width
        };
        min_content = min_content.min(m.max(0.0) + chrome);
        raw.max_content = raw.max_content.min(m.max(0.0) + chrome);
    }
    IntrinsicWidth {
        min_content,
        max_content: css_clamp_size(raw.max_content, min_content, table_w.max(min_content)),
    }
}

pub(crate) fn measure_subtree_intrinsic(
    lbox: &LayoutBox,
    style_tree: &StyleTree,
    depth: usize,
) -> IntrinsicWidth {
    measure_subtree_intrinsic_inner(lbox, style_tree, depth, None)
}

/// `inherited` is the nearest styled ancestor's style: a text box has no style of its
/// own and is measured in its element's font and `white-space`.
fn measure_subtree_intrinsic_inner(
    lbox: &LayoutBox,
    style_tree: &StyleTree,
    depth: usize,
    inherited: Option<&nirvana_style::values::ComputedValues>,
) -> IntrinsicWidth {
    if depth > 24 {
        return IntrinsicWidth {
            min_content: 20.0,
            max_content: 40.0,
        };
    }

    // A generated box (`::before`, a marker) shares its host's node id but has its own
    // style: the host's padding and borders are not its own.
    let is_pseudo = matches!(lbox.box_type, crate::box_type::BoxType::PseudoElement { .. });
    let style = lbox
        .pseudo_style
        .as_deref()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id)));
    let h_chrome = style.filter(|_| !is_pseudo || lbox.pseudo_style.is_some()).map_or(0.0, |s| {
        resolve_px_nonneg(&s.padding_left, 0.0)
            + resolve_px_nonneg(&s.padding_right, 0.0)
            + s.border_left_width
            + s.border_right_width
    });

    // Size containment: the box is measured as if it had no content (CSS Contain 2 §3.2).
    if let Some(s) = style
        && !is_pseudo
        && s.inline_size_contained()
        && !matches!(s.width, Length::Px(_))
    {
        let floor = match s.min_width {
            Length::Px(v) => v.max(0.0) + if s.box_sizing_border_box { 0.0 } else { h_chrome },
            _ => 0.0,
        };
        let w = h_chrome.max(floor);
        return IntrinsicWidth { min_content: w, max_content: w };
    }

    if let Some(ref txt) = lbox.text_content
        && lbox.children.is_empty()
        && !lbox.is_replaced()
    {
        let tstyle = style.or(inherited);
        let preserve = tstyle.is_some_and(|s| s.white_space.preserves_spaces());
        let trimmed = if preserve { txt.as_str() } else { txt.trim() };
        if trimmed.is_empty() {
            return IntrinsicWidth::default();
        }
        let default_font = nirvana_font::default_resolved();
        let font = tstyle.map_or(&default_font, |s| &s.font);
        let font_size = tstyle.map_or(14.0, |s| s.font_size);
        let ls = tstyle.map_or(0.0, |s| s.letter_spacing);
        let wraps = tstyle.is_none_or(|s| s.white_space.wraps());

        // The spaces at either end separate this text from the boxes beside it on the
        // line, so they count toward the one-line width; a space too many only leaves a
        // little room, a space too few wraps the last word.
        let mut one_line = String::with_capacity(txt.len());
        if txt.starts_with(char::is_whitespace) {
            one_line.push(' ');
        }
        one_line.push_str(&trimmed.split_whitespace().collect::<Vec<_>>().join(" "));
        if txt.ends_with(char::is_whitespace) {
            one_line.push(' ');
        }
        if preserve {
            // Preserved white space keeps every space; the widest line sets the width.
            one_line = txt.lines().max_by_key(|l| l.len()).unwrap_or("").to_string();
        }
        let ws = tstyle.map_or(0.0, |s| s.word_spacing);
        let max_w = nirvana_font::measure_run(font, &one_line, font_size, ls)
            + crate::block_flow_text::word_spacing_extra(&one_line, ws)
            + h_chrome;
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

    // A box with a fixed `width` is that wide whatever it holds (CSS Sizing 3 §5.1).
    if let Some(s) = style
        && let Length::Px(w) = s.width
        && !matches!(lbox.display_mode, Display::Inline | Display::TableCell)
    {
        let w = if s.box_sizing_border_box { (w - h_chrome).max(0.0) } else { w.max(0.0) };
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

    if lbox.display_mode == Display::Table {
        let t = table_intrinsic_width(lbox, 4096.0, style_tree);
        return IntrinsicWidth {
            min_content: t.min_content + h_chrome,
            max_content: t.max_content + h_chrome,
        };
    }
    if lbox.display_mode == Display::TableRow {
        let mut sum = IntrinsicWidth::default();
        for cell in lbox.children.iter().filter(|c| !c.is_out_of_flow()) {
            let c = measure_subtree_intrinsic_inner(cell, style_tree, depth + 1, style.or(inherited));
            sum.min_content += c.min_content;
            sum.max_content += c.max_content;
        }
        return IntrinsicWidth {
            min_content: sum.min_content + h_chrome,
            max_content: sum.max_content + h_chrome,
        };
    }

    let is_flex_row = matches!(lbox.display_mode, Display::Flex | Display::InlineFlex)
        && style.is_none_or(|s| !s.flex_direction_column && !s.is_grid);
    // A flex container's children are flex items, never inline content: in a column
    // they stack, whatever their own display was.
    let is_flex = matches!(lbox.display_mode, Display::Flex | Display::InlineFlex);
    let all_inline = !is_flex && lbox.children_flow_inline();

    if is_flex_row || all_inline {
        let mut min_w = 0.0f32;
        let mut max_w = 0.0f32;
        let gap = if is_flex_row {
            style.map_or(0.0, |s| s.column_gap)
        } else {
            0.0
        };
        let mut count = 0usize;
        for child in &lbox.children {
            if child.is_out_of_flow() {
                continue;
            }
            let c = measure_subtree_intrinsic_inner(child, style_tree, depth + 1, style.or(inherited));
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
            let c = measure_subtree_intrinsic_inner(child, style_tree, depth + 1, style.or(inherited));
            min_w = min_w.max(c.min_content);
            max_w = max_w.max(c.max_content);
        }
        IntrinsicWidth {
            min_content: min_w + h_chrome,
            max_content: max_w + h_chrome,
        }
    }
}

/// The first (or last) text run in a box's in-flow inline content, with its box.
fn edge_text(b: &LayoutBox, first: bool) -> Option<(&str, &LayoutBox)> {
    if b.children.is_empty() {
        return b.text_content.as_deref().map(|t| (t, b));
    }
    let mut kids: Vec<&LayoutBox> = b.children.iter().filter(|c| !c.is_out_of_flow()).collect();
    if !first {
        kids.reverse();
    }
    for k in kids {
        if k.intrinsic_size.is_some() {
            return None;
        }
        if let Some(found) = edge_text(k, first) {
            return Some(found);
        }
    }
    None
}
