//! CSS Grid Layout solver supporting `px`, `%`, `fr`, `auto`, `minmax()`,
//! `repeat(auto-fit/auto-fill, minmax(...))`, `grid-column: span N`, separate
//! `row-gap` / `column-gap`, uniform row heights, and `align-items`/`align-self`.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::length::translate_layout_box;
use nirvana_core::geometry::Rect;
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{AlignSelf, ComputedValues, GridTrack};

/// Computes concrete pixel widths for each column track of a CSS Grid container.
pub(crate) fn resolve_grid_column_widths(
    style: &ComputedValues,
    container_w: f32,
    col_gap: f32,
    intrinsic_col_widths: &[f32],
) -> Vec<f32> {
    if style.grid_auto_fit_min > 0.0 {
        let min_px = style.grid_auto_fit_min.max(40.0);
        let cols = (((container_w + col_gap) / (min_px + col_gap)).floor() as usize).clamp(1, 12);
        let total_gaps = col_gap * (cols.saturating_sub(1) as f32);
        let col_w = ((container_w - total_gaps) / cols as f32).max(20.0);
        return vec![col_w; cols];
    }

    if !style.grid_tracks.is_empty() {
        let cols = style.grid_tracks.len();
        let active_cols = (0..cols)
            .filter(|&i| {
                !matches!(
                    style.grid_tracks[i],
                    GridTrack::MinContent | GridTrack::MaxContent
                ) || intrinsic_col_widths.get(i).copied().unwrap_or(0.0) > 0.0
            })
            .count()
            .max(1);
        let total_gaps = col_gap * (active_cols.saturating_sub(1) as f32);
        let avail = (container_w - total_gaps).max(0.0);

        let mut widths = vec![0.0f32; cols];
        let mut fixed_sum = 0.0f32;
        let mut fr_sum = 0.0f32;

        for (i, track) in style.grid_tracks.iter().enumerate() {
            match *track {
                GridTrack::Px(px) => {
                    widths[i] = px.max(0.0);
                    fixed_sum += widths[i];
                }
                GridTrack::Percent(pct) => {
                    widths[i] = (container_w * (pct / 100.0)).max(0.0);
                    fixed_sum += widths[i];
                }
                GridTrack::MinContent | GridTrack::MaxContent => {
                    let intr = intrinsic_col_widths.get(i).copied().unwrap_or(0.0);
                    widths[i] = intr.max(0.0);
                    fixed_sum += widths[i];
                }
                GridTrack::Fr(fr) => {
                    fr_sum += fr.max(0.1);
                }
                GridTrack::Auto => {
                    fr_sum += 1.0;
                }
                GridTrack::MinMax(min_px, max_fr) => {
                    widths[i] = min_px.max(0.0);
                    fixed_sum += widths[i];
                    fr_sum += max_fr.max(0.1);
                }
                GridTrack::MinMaxPx(min_px, max_px) => {
                    // Grows toward its maximum before `fr` tracks take the leftover.
                    widths[i] = max_px.min((avail - fixed_sum).max(0.0)).max(min_px).max(0.0);
                    fixed_sum += widths[i];
                }
            }
        }

        let remaining = (avail - fixed_sum).max(0.0);
        if fr_sum > 0.0 {
            for (i, track) in style.grid_tracks.iter().enumerate() {
                match *track {
                    GridTrack::Fr(fr) => {
                        widths[i] = (remaining * (fr.max(0.1) / fr_sum)).max(12.0);
                    }
                    GridTrack::Auto => {
                        let intr = intrinsic_col_widths.get(i).copied().unwrap_or(0.0);
                        let share = remaining * (1.0 / fr_sum);
                        widths[i] = share.max(intr.min(avail)).max(12.0);
                    }
                    GridTrack::MinMax(min_px, max_fr) => {
                        widths[i] = (min_px + remaining * (max_fr.max(0.1) / fr_sum)).max(min_px);
                    }
                    _ => {}
                }
            }
        }

        // Scale down gracefully if explicit tracks exceed container width
        let sum: f32 = widths.iter().sum();
        if sum > avail + 1.0 && sum > 0.0 && avail > 20.0 {
            let scale = avail / sum;
            for w in &mut widths {
                *w = (*w * scale).max(8.0);
            }
        }
        return widths;
    }

    if style.grid_auto_flow_column && !intrinsic_col_widths.is_empty() {
        let cols = intrinsic_col_widths.len().clamp(1, 12);
        let total_gaps = col_gap * (cols.saturating_sub(1) as f32);
        let avail = (container_w - total_gaps).max(0.0);
        let mut widths: Vec<f32> = intrinsic_col_widths
            .iter()
            .take(cols)
            .map(|&w| w.max(8.0))
            .collect();
        let sum: f32 = widths.iter().sum();
        if sum > avail + 1.0 && sum > 0.0 && avail > 20.0 {
            let scale = avail / sum;
            for w in &mut widths {
                *w = (*w * scale).max(8.0);
            }
        }
        return widths;
    }

    let cols = style.grid_cols.max(1).min(12);
    if cols > 1 && !intrinsic_col_widths.is_empty() {
        let total_gaps = col_gap * (cols.saturating_sub(1) as f32);
        let avail = (container_w - total_gaps).max(0.0);
        let sum: f32 = intrinsic_col_widths.iter().take(cols).sum();
        if sum > 0.0 && sum <= avail + 1.0 {
            let mut widths: Vec<f32> = intrinsic_col_widths.iter().take(cols).copied().collect();
            while widths.len() < cols {
                widths.push(0.0);
            }
            return widths;
        }
    }
    let total_gaps = col_gap * (cols.saturating_sub(1) as f32);
    let col_w = ((container_w - total_gaps) / cols as f32).max(20.0);
    vec![col_w; cols]
}

/// Lays out in-flow children inside a CSS Grid container using the W3C CSS Grid Level 1
/// solver backed by `taffy`.
pub(crate) fn layout_grid(lbox: &mut LayoutBox, style: &ComputedValues, style_tree: &StyleTree) {
    crate::taffy_grid::layout_grid_taffy(lbox, style, style_tree);
}

#[allow(dead_code)]
fn _legacy_layout_grid(lbox: &mut LayoutBox, style: &ComputedValues, style_tree: &StyleTree) {
    if lbox.children.is_empty() {
        return;
    }
    let container_w = lbox.dimensions.content.width().max(20.0);
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    let col_gap = if style.column_gap > 0.0 { style.column_gap } else { style.gap };
    let row_gap = if style.row_gap > 0.0 { style.row_gap } else { style.gap };

    // Order in-flow items respecting CSS `order`
    let mut in_flow: Vec<(i32, usize)> = lbox
        .children
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            !c.is_out_of_flow()
                && !(c.children.is_empty()
                    && !c.is_replaced()
                    && c.text_content.as_deref().is_some_and(|t| t.trim().is_empty()))
        })
        .map(|(i, c)| {
            let ord = c
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .map(|s| s.flex_order)
                .unwrap_or(0);
            (ord, i)
        })
        .collect();
    in_flow.sort_by_key(|&(ord, i)| (ord, i));

    let prelim_cols = if !style.grid_tracks.is_empty() {
        style.grid_tracks.len()
    } else if style.grid_auto_flow_column {
        in_flow.len().clamp(1, 12)
    } else {
        style.grid_cols.max(1).min(12)
    };
    let mut intrinsic_col_widths = vec![0.0f32; prelim_cols];
    for (pos, &(_, idx)) in in_flow.iter().enumerate() {
        let col = pos % prelim_cols;
        let nat_w = crate::flex::estimate_flex_item_natural_width(
            &lbox.children[idx],
            style,
            style_tree,
            container_w,
        );
        if nat_w > intrinsic_col_widths[col] {
            intrinsic_col_widths[col] = nat_w;
        }
    }

    let col_widths = resolve_grid_column_widths(style, container_w, col_gap, &intrinsic_col_widths);
    let num_cols = col_widths.len().max(1);

    let explicit_container_h = match style.height {
        nirvana_style::values::Length::Px(h) => {
            if style.box_sizing_border_box {
                let v_chrome = lbox.dimensions.padding.top
                    + lbox.dimensions.padding.bottom
                    + lbox.dimensions.border.top
                    + lbox.dimensions.border.bottom;
                (h - v_chrome).max(0.0)
            } else {
                h.max(0.0)
            }
        }
        _ => match style.min_height {
            nirvana_style::values::Length::Px(mh) => mh.max(0.0),
            _ => 0.0,
        },
    };

    // Precompute column start X offsets
    let mut col_starts = Vec::with_capacity(num_cols);
    let mut cx = origin_x;
    for &w in &col_widths {
        col_starts.push(cx);
        cx += w + col_gap;
    }

    let mut cur_col = 0usize;
    let mut cur_y = origin_y;
    let mut row_h = 0.0f32;
    let mut row_count = 0usize;
    let mut row_indices: Vec<(usize, f32)> = Vec::new();

    let finish_grid_row = |children: &mut [LayoutBox], row_idxs: &[(usize, f32)], r_h: f32| {
        // Horizontal centering of the whole grid row inside container_w when justify-content: center
        let row_dx = if !row_idxs.is_empty() && (style.justify_center || style.justify_end) {
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            for &(idx, _) in row_idxs {
                let mb = children[idx].dimensions.margin_box();
                min_x = min_x.min(mb.x());
                max_x = max_x.max(mb.right());
            }
            if min_x.is_finite() {
                let used_w = (max_x - min_x).max(0.0);
                let free = (container_w - used_w).max(0.0);
                if style.justify_center {
                    (origin_x + free * 0.5) - min_x
                } else {
                    (origin_x + free) - min_x
                }
            } else {
                0.0
            }
        } else {
            0.0
        };

        for &(idx, track_w) in row_idxs {
            let item_align = children[idx]
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .map(|s| s.align_self)
                .unwrap_or(AlignSelf::Auto);
            let ch = children[idx].dimensions.margin_box().height();
            let cw = children[idx].dimensions.margin_box().width();
            let cell_dx = if row_dx.abs() <= 0.1 && style.justify_center && cw < track_w - 0.5 {
                ((track_w - cw) * 0.5).max(0.0)
            } else {
                row_dx
            };
            let dy = match item_align {
                AlignSelf::Center => ((r_h - ch) * 0.5).max(0.0),
                AlignSelf::End => (r_h - ch).max(0.0),
                AlignSelf::Start => 0.0,
                AlignSelf::Stretch => 0.0,
                AlignSelf::Auto => {
                    if style.align_center {
                        ((r_h - ch) * 0.5).max(0.0)
                    } else if style.align_end {
                        (r_h - ch).max(0.0)
                    } else {
                        0.0
                    }
                }
            };
            if cell_dx.abs() > 0.1 || dy.abs() > 0.1 {
                translate_layout_box(&mut children[idx], cell_dx, dy);
            }
        }
    };

    for (_, idx) in in_flow {
        let mut span = lbox.children[idx]
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .map(|s| s.grid_col_span)
            .unwrap_or(1)
            .clamp(1, num_cols);

        // Guard against 12-column desktop grids squashing multi-word content into ~28px tracks on mobile
        if span == 1 && num_cols >= 6 && container_w <= 480.0 && col_widths[cur_col] < 52.0 {
            let nat_w = crate::flex::estimate_flex_item_natural_width(
                &lbox.children[idx],
                style,
                style_tree,
                container_w,
            );
            if nat_w > col_widths[cur_col] * 2.0 {
                let needed = ((nat_w / col_widths[cur_col].max(16.0)).ceil() as usize)
                    .clamp(1, num_cols);
                span = needed;
            }
        }

        if cur_col > 0 && cur_col + span > num_cols {
            finish_grid_row(&mut lbox.children, &row_indices, row_h);
            row_indices.clear();
            cur_col = 0;
            cur_y += row_h + row_gap;
            row_h = 0.0;
            row_count += 1;
        }

        let item_x = col_starts[cur_col];
        let end_col = (cur_col + span).min(num_cols);
        let item_w: f32 = col_widths[cur_col..end_col].iter().sum::<f32>()
            + col_gap * ((end_col - cur_col).saturating_sub(1) as f32);

        let item_cb = Dimensions {
            content: Rect::new(item_x, cur_y, item_w.max(8.0), 0.0),
            ..Default::default()
        };
        lbox.children[idx].layout_block(&item_cb, style_tree);

        row_h = row_h.max(lbox.children[idx].dimensions.margin_box().height());
        row_indices.push((idx, item_w));
        cur_col = end_col;

        if cur_col >= num_cols {
            let eff_h = if row_count == 0 {
                row_h.max(explicit_container_h)
            } else {
                row_h
            };
            finish_grid_row(&mut lbox.children, &row_indices, eff_h);
            row_indices.clear();
            cur_col = 0;
            cur_y += eff_h + row_gap;
            row_h = 0.0;
            row_count += 1;
        }
    }

    if !row_indices.is_empty() {
        let eff_h = if row_count == 0 {
            row_h.max(explicit_container_h)
        } else {
            row_h
        };
        finish_grid_row(&mut lbox.children, &row_indices, eff_h);
    }
}
