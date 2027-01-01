//! Native W3C CSS Grid Level 1 layout solver (`#![forbid(unsafe_code)]`, zero external crates).
//!
//! Implements CSS Grid Level 1 placement (§8.5) and track sizing (§11):
//! - `grid-template-columns`, `grid-template-rows`, `grid-template-areas`, `grid-auto-columns`
//! - `grid-area`, `grid-column`/`grid-row` start/end/span, negative lines, and named lines
//! - `repeat(auto-fit, minmax(min, 1fr))`, `minmax()`, `min-content`/`max-content`, `fr`, `%`, `px`, `auto`
//! - `grid-auto-flow: row | column | dense`, `row-gap` / `column-gap`, `order`
//! - `justify-content` (`center`, `end`, `space-between`, `space-around`, `space-evenly`)
//! - `align-items` / `align-self` (`start`, `center`, `end`, `stretch`) and memoized `layout_block` probes.

use std::collections::HashMap;

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::flex::{estimate_flex_item_natural_width, estimate_grid_min_content_width};
use crate::length::{length_to_px_or_pct, resolve_optional_length, resolve_px_nonneg, translate_layout_box};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{AlignSelf, ComputedValues, GridTrack, Length};

/// Lays out in-flow children inside a CSS Grid container using Nirvana's native
/// W3C CSS Grid Level 1 solver.
pub(crate) fn layout_grid(lbox: &mut LayoutBox, style: &ComputedValues, style_tree: &StyleTree) {

    let container_w = lbox.dimensions.content.width().max(20.0);
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    for child in &mut lbox.children {
        if child.is_out_of_flow() {
            child.dimensions.content.origin = Point::new(origin_x, origin_y);
        }
    }
    let col_gap = style
        .column_gap_pct
        .map_or(style.column_gap, |p| p / 100.0 * lbox.dimensions.content.width())
        .max(0.0);
    let row_gap = style
        .row_gap_pct
        .map_or(style.row_gap, |p| match style.height {
            Length::Px(h) => p / 100.0 * h,
            _ => 0.0,
        })
        .max(0.0);

    // Order in-flow items stably respecting CSS `order`.
    let mut in_flow: Vec<(i32, usize)> = lbox
        .children
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            !c.is_out_of_flow()
                && !(c.children.is_empty()
                    && !c.is_replaced()
                    && c.text_content
                        .as_deref()
                        .is_some_and(crate::block_flow_text::is_css_blank))
        })
        .map(|(i, c)| {
            let ord = c
                .effective_style(style_tree)
                .map(|s| s.flex_order)
                .unwrap_or(0);
            (ord, i)
        })
        .collect();
    in_flow.sort_by_key(|&(ord, i)| (ord, i));
    let ordered: Vec<usize> = in_flow.into_iter().map(|(_, i)| i).collect();
    // A grid with no in-flow items still has its explicit tracks: they give it its
    // height, and its absolutely positioned children are placed against them.

    let auto_fit = style.grid_auto_fit_min > 0.0;
    let all_unit_span = ordered.iter().all(|&idx| {
        lbox.children[idx]
            .effective_style(style_tree)
            .is_none_or(|cs| {
                cs.grid_col_span <= 1 && cs.grid_col_start.is_none() && cs.grid_area.is_none()
            })
    });
    let mut explicit_col_tracks = build_initial_col_tracks(style, container_w, all_unit_span);
    if auto_fit {
        let min_px = style.grid_auto_fit_min.max(40.0).min(container_w);
        let reps = (((container_w + col_gap) / (min_px + col_gap)).floor() as usize).clamp(1, 32);
        explicit_col_tracks = vec![GridTrack::MinMax(min_px, 1.0); reps];
    }

    let mut explicit_row_tracks = style.grid_rows.clone();
    if !style.grid_template_areas.is_empty() && explicit_row_tracks.len() < style.grid_template_areas.len() {
        explicit_row_tracks.resize(style.grid_template_areas.len(), GridTrack::Auto);
    }

    let n_exp_cols = explicit_col_tracks.len();
    let n_exp_rows = explicit_row_tracks.len();

    // Parse item placement specs.
    let mut specs = Vec::with_capacity(ordered.len());
    for &idx in &ordered {
        let cs = lbox.children[idx]
            .effective_style(style_tree)
            .cloned()
            .unwrap_or_default();

        let (rs_raw, re_raw, cs_raw, ce_raw) = item_lines(style, &cs);

        let row_spec = parse_axis_spec(rs_raw, re_raw, cs.grid_row_span, n_exp_rows);
        let col_spec = parse_axis_spec(cs_raw, ce_raw, cs.grid_col_span, n_exp_cols);
        specs.push(ItemPlacementInput {
            child_idx: idx,
            row: row_spec,
            col: col_spec,
            cs,
        });
    }

    // Run CSS Grid L1 §8.5 placement.
    let placed = place_grid_items(
        &specs,
        n_exp_cols,
        n_exp_rows,
        style.grid_auto_flow_column,
        style.grid_auto_flow_dense,
    );
    let num_cols = placed
        .iter()
        .map(|p| p.col + p.col_span)
        .max()
        .unwrap_or(1)
        .max(n_exp_cols)
        .max(1);
    let num_rows = placed
        .iter()
        .map(|p| p.row + p.row_span)
        .max()
        .unwrap_or(1)
        .max(n_exp_rows)
        .max(1);

    // Build full column/row track definitions including implicit auto tracks.
    let mut col_defs = Vec::with_capacity(num_cols);
    for c in 0..num_cols {
        if c < explicit_col_tracks.len() {
            col_defs.push(explicit_col_tracks[c]);
        } else if !style.grid_auto_columns.is_empty() {
            let ac = &style.grid_auto_columns;
            col_defs.push(ac[(c - explicit_col_tracks.len()) % ac.len()]);
        } else {
            col_defs.push(GridTrack::Auto);
        }
    }
    let mut row_defs = Vec::with_capacity(num_rows);
    for r in 0..num_rows {
        if r < explicit_row_tracks.len() {
            row_defs.push(explicit_row_tracks[r]);
        } else if !style.grid_auto_rows.is_empty() {
            let ar = &style.grid_auto_rows;
            row_defs.push(ar[(r - explicit_row_tracks.len()) % ar.len()]);
        } else {
            row_defs.push(GridTrack::Auto);
        }
    }

    // Precompute intrinsic child min-content & max-content widths + horizontal margins.
    let mut nat_widths = vec![0.0f32; lbox.children.len()];
    let mut min_widths = vec![0.0f32; lbox.children.len()];
    let mut h_margins = vec![(0.0f32, 0.0f32); lbox.children.len()];
    let mut v_margins = vec![(0.0f32, 0.0f32); lbox.children.len()];
    for p in &placed {
        let idx = p.child_idx;
        let child = &lbox.children[idx];
        let cs = &p.cs;
        let ml = length_to_px_or_pct(&cs.margin_left, container_w);
        let mr = length_to_px_or_pct(&cs.margin_right, container_w);
        let mt = length_to_px_or_pct(&cs.margin_top, container_w);
        let mb = length_to_px_or_pct(&cs.margin_bottom, container_w);
        h_margins[idx] = (ml, mr);
        v_margins[idx] = (mt, mb);

        // Measured exactly, as for inline blocks and table cells: the 2px of slack the
        // estimate otherwise adds made `max-content` tracks wider than their text.
        let outer_exact = crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.replace(true));
        let est_nat = estimate_flex_item_natural_width(child, style, style_tree, container_w);
        crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.set(outer_exact));
        // A percentage width resolves against the grid area, which is what is being sized
        // here: for track sizing it behaves as `auto` (CSS Grid §6.6 / cyclic percentages).
        // Treating `width: 100%` as the full container width made an `auto` track as wide
        // as the container plus the item's margins, so the item overflowed the grid.
        let pct_dependent = |len: &Length| match len {
            Length::Percent(_) => true,
            Length::Calc(c) => (c.resolve(0.0) - c.resolve(container_w)).abs() > 0.01,
            _ => false,
        };
        let explicit_w = if pct_dependent(&cs.width) { None } else { resolve_optional_length(&cs.width, container_w) };
        let chrome = resolve_px_nonneg(&cs.padding_left, container_w)
            + resolve_px_nonneg(&cs.padding_right, container_w)
            + cs.border_left_width.max(0.0)
            + cs.border_right_width.max(0.0);
        let explicit_border_w = explicit_w.map(|w| {
            if cs.box_sizing_border_box {
                w.max(chrome)
            } else {
                w.max(0.0) + chrome
            }
        });
        let est_nat_border = (est_nat - ml - mr).max(0.0);
        let max_w = resolve_optional_length(&cs.max_width, container_w);
        let min_w_opt = resolve_optional_length(&cs.min_width, container_w);

        let mut nat = explicit_border_w.unwrap_or(est_nat_border);
        if let Some(mw) = max_w {
            let mw_b = if cs.box_sizing_border_box { mw.max(0.0) } else { mw.max(0.0) + chrome };
            nat = nat.min(mw_b);
        }
        if let Some(mn) = min_w_opt {
            let mn_b = if cs.box_sizing_border_box { mn.max(chrome) } else { mn.max(0.0) + chrome };
            nat = nat.max(mn_b);
        }
        nat_widths[idx] = nat.max(0.0);

        let min_content = if min_w_opt.is_some_and(|m| m <= 0.0) {
            0.0
        } else if cs.overflow_hidden {
            chrome.min(container_w)
        } else if let Some(ew) = explicit_border_w {
            ew.min(container_w).max(0.0)
        } else if let Some(mn) = min_w_opt {
            let mn_b = if cs.box_sizing_border_box { mn.max(chrome) } else { mn.max(0.0) + chrome };
            mn_b.min(container_w).max(0.0)
        } else if child.is_replaced() && (pct_dependent(&cs.width) || pct_dependent(&cs.max_width)) {
            // CSS Sizing 3 §5.2.2: a replaced box (an input, an image) sized in percentages
            // is compressible, so its min-content contribution is zero. Counting its natural
            // width made a `1fr 1fr` form row with `width: 100%` inputs overflow its card.
            chrome.min(container_w).max(0.0)
        } else if let Some(intr) = child.intrinsic_size {
            (intr.width + chrome).min(container_w).max(0.0)
        } else {
            (estimate_grid_min_content_width(child, cs, style_tree) + chrome)
                .min(nat_widths[idx])
                .min(container_w)
        };
        min_widths[idx] = min_content;
    }

    let occupied_cols: Option<Vec<bool>> = if auto_fit {
        let mut occ = vec![false; num_cols];
        for p in &placed {
            for col in &mut occ[p.col..(p.col + p.col_span).min(num_cols)] {
                *col = true;
            }
        }
        Some(occ)
    } else {
        None
    };

    let col_track_items: Vec<TrackItem> = placed
        .iter()
        .map(|p| {
            let (ml, mr) = h_margins[p.child_idx];
            let hm = ml + mr;
            let zero_flex_min = p.cs.overflow_hidden
                || matches!(p.cs.min_width, Length::Px(v) if v <= 0.0);
            TrackItem {
                start: p.col,
                span: p.col_span,
                min_size: (min_widths[p.child_idx] + hm).max(0.0),
                max_size: (nat_widths[p.child_idx] + hm).max(min_widths[p.child_idx] + hm),
                is_min_zero_in_flex: zero_flex_min,
            }
        })
        .collect();

    let stretch_cols = !(style.justify_center
        || style.justify_end
        || style.justify_space_between
        || style.justify_space_around
        || style.justify_space_evenly
        || style.justify_start);
    let col_widths = solve_tracks(
        &col_defs,
        &col_track_items,
        Some(container_w),
        Some(container_w),
        col_gap,
        stretch_cols,
        occupied_cols.as_deref(),
    );

    let col_offsets = compute_track_offsets(
        &col_widths,
        origin_x,
        container_w,
        col_gap,
        occupied_cols.as_deref(),
        style.justify_center,
        style.justify_end,
        style.justify_space_between,
        style.justify_space_around,
        style.justify_space_evenly,
    );

    // Measure / layout each child at its resolved column span width with memoization.
    let mut measure_cache: HashMap<(usize, i32), f32> = HashMap::with_capacity(placed.len() * 2);
    let mut last_laid_out_size: HashMap<usize, (f32, f32)> = HashMap::with_capacity(placed.len());
    let mut row_track_items = Vec::with_capacity(placed.len());

    for p in &placed {
        let idx = p.child_idx;
        let area_w = span_extent(&col_offsets, &col_widths, p.col, p.col_span).max(0.0);
        let cb_w = area_w;
        let q_w = cb_w.round() as i32;
        let item_justify = match p.cs.justify_self {
            AlignSelf::Auto => {
                if style.justify_items_center {
                    AlignSelf::Center
                } else if style.justify_items_end {
                    AlignSelf::End
                } else {
                    AlignSelf::Stretch
                }
            }
            other => other,
        };
        let wants_shrink = !matches!(item_justify, AlignSelf::Stretch)
            && p.cs.width == Length::Auto
            && lbox.children[idx].forced_width.is_none();
        let item_h = if let Some(&cached_h) = measure_cache.get(&(idx, q_w)) {
            cached_h
        } else {
            let prev_stf = lbox.children[idx].shrink_to_fit;
            if wants_shrink {
                lbox.children[idx].shrink_to_fit = true;
            }
            let cb = Dimensions {
                content: Rect::new(0.0, 0.0, cb_w, 0.0),
                ..Default::default()
            };
            lbox.children[idx].layout_block(&cb, style_tree);
            lbox.children[idx].shrink_to_fit = prev_stf;
            last_laid_out_size.insert(idx, (cb_w, 0.0));
            let h = lbox.children[idx].dimensions.border_box().height().max(0.0);
            measure_cache.insert((idx, q_w), h);
            h
        };
        let (mt, mb) = v_margins[idx];
        let total_h = (item_h + mt + mb).max(0.0);
        row_track_items.push(TrackItem {
            start: p.row,
            span: p.row_span,
            min_size: total_h,
            max_size: total_h,
            is_min_zero_in_flex: p.cs.overflow_hidden,
        });
    }

    let stretch_rows = !(style.align_content_center
        || style.align_content_end
        || style.align_content_space_between
        || style.align_content_space_around
        || style.align_content_space_evenly
        || style.align_content_start);
    let explicit_h = resolve_optional_length(&style.height, container_w);
    let row_heights = solve_tracks(
        &row_defs,
        &row_track_items,
        explicit_h,
        explicit_h,
        row_gap,
        stretch_rows && explicit_h.is_some(),
        None,
    );
    let row_offsets = compute_track_offsets(
        &row_heights,
        origin_y,
        explicit_h.unwrap_or(0.0),
        row_gap,
        None,
        style.align_content_center,
        style.align_content_end,
        style.align_content_space_between,
        style.align_content_space_around,
        style.align_content_space_evenly,
    );

    // Keep the tracks for absolutely positioned children (their grid areas).
    let (cx, cy) = (lbox.dimensions.content.x(), lbox.dimensions.content.y());
    let spans = |offsets: &[f32], sizes: &[f32], o: f32| offsets.iter().zip(sizes).map(|(s, w)| (s - o, s - o + w)).collect::<Vec<_>>();
    lbox.grid_tracks = Some(Box::new(crate::box_type::GridTracks {
        cols: spans(&col_offsets, &col_widths, cx),
        rows: spans(&row_offsets, &row_heights, cy),
        explicit_cols: n_exp_cols,
        explicit_rows: n_exp_rows,
    }));

    // Position and align each grid item into its final `(x, y, width, height)` cell.
    for p in &placed {
        let idx = p.child_idx;
        let area_x = col_offsets[p.col];
        let area_y = row_offsets[p.row];
        let area_w = span_extent(&col_offsets, &col_widths, p.col, p.col_span).max(0.0);
        let area_h = span_extent(&row_offsets, &row_heights, p.row, p.row_span).max(0.0);
        let (ml, mr) = h_margins[idx];
        let (mt, mb) = v_margins[idx];

        let item_justify = match p.cs.justify_self {
            AlignSelf::Auto => {
                if style.justify_items_center {
                    AlignSelf::Center
                } else if style.justify_items_end {
                    AlignSelf::End
                } else {
                    AlignSelf::Stretch
                }
            }
            other => other,
        };
        let wants_shrink = !matches!(item_justify, AlignSelf::Stretch)
            && p.cs.width == Length::Auto
            && lbox.children[idx].forced_width.is_none();
        let item_align = match p.cs.align_self {
            AlignSelf::Auto => {
                if style.align_center {
                    AlignSelf::Center
                } else if style.align_end {
                    AlignSelf::End
                } else if style.align_start {
                    AlignSelf::Start
                } else {
                    AlignSelf::Stretch
                }
            }
            other => other,
        };
        // CSS Grid §6.2 / CSS Box Alignment §6.1: a stretched item with an auto size and
        // no auto margins fills its area in that axis. An item with a natural aspect
        // ratio (an image) is sized like a block instead.
        let no_ratio = lbox.children[idx].natural_ratio().is_none() && lbox.children[idx].forced_width.is_none();
        let own_ratio = p.cs.aspect_ratio > 0.0;
        let stretch_w = (matches!(item_justify, AlignSelf::Stretch)
            && no_ratio
            && !own_ratio
            && p.cs.width == Length::Auto
            && p.cs.margin_left != Length::Auto
            && p.cs.margin_right != Length::Auto
            && (lbox.children[idx].shrink_to_fit || lbox.children[idx].is_replaced()))
        .then(|| (area_w - ml - mr).max(0.0));
        let stretch_h = (matches!(item_align, AlignSelf::Stretch)
            && no_ratio
            && !own_ratio
            && lbox.children[idx].forced_height.is_none()
            && p.cs.height == Length::Auto
            && p.cs.margin_top != Length::Auto
            && p.cs.margin_bottom != Length::Auto)
        .then(|| {
            let mut h = (area_h - mt - mb).max(0.0);
            if let Some(mx) = resolve_optional_length(&p.cs.max_height, area_h) {
                h = h.min(mx);
            }
            if let Some(mn) = resolve_optional_length(&p.cs.min_height, area_h) {
                h = h.max(mn);
            }
            h
        })
        .filter(|&h| h > lbox.children[idx].dimensions.border_box().height() + 0.25);
        // CSS Grid §6.6: an item that is not stretched is sized fit-content, which
        // never goes below its min-content width, even in a narrower track.
        let fit_w = if wants_shrink { area_w.max(min_widths[idx] + ml.max(0.0) + mr.max(0.0)) } else { area_w };
        let already_same_size = stretch_w.is_none()
            && stretch_h.is_none()
            && last_laid_out_size.get(&idx).is_some_and(|&(prev_w, prev_h)| {
                (prev_w - fit_w).abs() < 0.75
                    && ((prev_h - area_h).abs() < 0.75 || !matches!(p.cs.height, Length::Percent(_)))
            });
        if !already_same_size {
            let prev_stf = lbox.children[idx].shrink_to_fit;
            if wants_shrink {
                lbox.children[idx].shrink_to_fit = true;
            }
            if stretch_w.is_some() {
                lbox.children[idx].forced_width = stretch_w;
            }
            if stretch_h.is_some() {
                lbox.children[idx].forced_height = stretch_h;
            }
            let cb = Dimensions {
                content: Rect::new(area_x, area_y, fit_w, area_h),
                ..Default::default()
            };
            lbox.children[idx].layout_block(&cb, style_tree);
            lbox.children[idx].shrink_to_fit = prev_stf;
            if stretch_w.is_some() {
                lbox.children[idx].forced_width = None;
            }
            if stretch_h.is_some() {
                lbox.children[idx].forced_height = None;
            }
        }

        let bb = lbox.children[idx].dimensions.border_box();
        let avail_x = (area_w - ml - mr - bb.width()).max(0.0);
        let item_justify_dx = match item_justify {
            AlignSelf::Center => ml + avail_x * 0.5,
            AlignSelf::End => ml + avail_x,
            AlignSelf::Start | AlignSelf::Stretch | AlignSelf::Auto => ml,
        };
        let target_x = area_x + item_justify_dx;

        let avail_y = (area_h - mt - mb - bb.height()).max(0.0);
        let item_align_dy = match item_align {
            AlignSelf::Center => mt + avail_y * 0.5,
            AlignSelf::End => mt + avail_y,
            AlignSelf::Start | AlignSelf::Stretch | AlignSelf::Auto => mt,
        };
        let target_y = area_y + item_align_dy;

        // The item's own layout already applied its relative offset; place the box it
        // would be without one, so the offset survives.
        let area = Dimensions {
            content: Rect::new(area_x, area_y, area_w, area_h),
            ..Default::default()
        };
        let (rel_dx, rel_dy) = crate::position::relative_offset(&p.cs, &area);
        let dx = target_x - (bb.x() - rel_dx);
        let dy = target_y - (bb.y() - rel_dy);
        if dx.abs() > 0.1 || dy.abs() > 0.1 {
            translate_layout_box(&mut lbox.children[idx], dx, dy);
        }
    }
}

fn build_initial_col_tracks(
    style: &ComputedValues,
    container_w: f32,
    all_unit_span: bool,
) -> Vec<GridTrack> {
    if !style.grid_tracks.is_empty() {
        let many_cols = style.grid_tracks.len() >= 6 && container_w <= 480.0;
        if many_cols && all_unit_span {
            vec![GridTrack::Fr(1.0)]
        } else {
            style.grid_tracks.clone()
        }
    } else if style.grid_auto_flow_column {
        Vec::new()
    } else if !style.grid_template_areas.is_empty() {
        let area_cols = style
            .grid_template_areas
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(1)
            .max(style.grid_cols);
        vec![GridTrack::Auto; area_cols]
    } else {
        vec![GridTrack::Fr(1.0); style.grid_cols.max(1)]
    }
}

/// Resolves a named `grid-area` into 1-based `(row_start, row_end, col_start, col_end)` lines
/// against the parent container's `grid-template-areas` matrix.
/// The grid lines an item names, as line numbers: from `grid-area: name` through the
/// container's template areas, or from `grid-row` / `grid-column` numbers and line names.
/// Returns (row start, row end, column start, column end); `None` is `auto`.
pub(crate) fn item_lines(style: &ComputedValues, cs: &ComputedValues) -> (Option<i16>, Option<i16>, Option<i16>, Option<i16>) {
    if let Some(ref area) = cs.grid_area
        && let Some((rs, re, cs_l, ce_l)) = resolve_named_area(&style.grid_template_areas, area)
    {
        return (Some(rs), Some(re), Some(cs_l), Some(ce_l));
    }
    (
        cs.grid_row_start
            .or_else(|| resolve_named_line(&style.grid_row_line_names, cs.grid_row_start_name.as_deref(), "-start")),
        cs.grid_row_end
            .or_else(|| resolve_named_line(&style.grid_row_line_names, cs.grid_row_end_name.as_deref(), "-end")),
        cs.grid_col_start
            .or_else(|| resolve_named_line(&style.grid_col_line_names, cs.grid_col_start_name.as_deref(), "-start")),
        cs.grid_col_end
            .or_else(|| resolve_named_line(&style.grid_col_line_names, cs.grid_col_end_name.as_deref(), "-end")),
    )
}

fn resolve_named_area(areas: &[Vec<String>], area_name: &str) -> Option<(i16, i16, i16, i16)> {
    let mut min_r = usize::MAX;
    let mut max_r = 0usize;
    let mut min_c = usize::MAX;
    let mut max_c = 0usize;
    let mut found = false;
    for (r, row) in areas.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell == area_name {
                found = true;
                min_r = min_r.min(r);
                max_r = max_r.max(r);
                min_c = min_c.min(c);
                max_c = max_c.max(c);
            }
        }
    }
    if !found {
        return None;
    }
    Some((
        (min_r + 1) as i16,
        (max_r + 2) as i16,
        (min_c + 1) as i16,
        (max_c + 2) as i16,
    ))
}

/// Resolves a named grid line against the container's `[name]` lines (CSS Grid §8.3.1):
/// `content` on a start edge matches `content-start` first, then `content`;
/// on an end edge, `content-end` then `content`.
fn resolve_named_line(names: &[(u16, String)], name: Option<&str>, suffix: &str) -> Option<i16> {
    let name = name?;
    let implicit = format!("{name}{suffix}");
    let find = |target: &str| {
        names
            .iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(target))
            .and_then(|(line, _)| i16::try_from(*line).ok())
    };
    find(&implicit).or_else(|| find(name))
}

#[derive(Debug, Clone, Copy)]
enum AxisSpec {
    Definite { start: isize, span: usize },
    Auto { span: usize },
}

fn line_to_zero_based(line: i16, n_explicit: usize) -> Option<isize> {
    if line > 0 {
        Some((line - 1) as isize)
    } else if line < 0 {
        let end_line = (n_explicit.max(1) as isize) + 1;
        Some(end_line + (line as isize))
    } else {
        None
    }
}

fn parse_axis_spec(
    start_raw: Option<i16>,
    end_raw: Option<i16>,
    span_fallback: usize,
    n_explicit: usize,
) -> AxisSpec {
    let s = start_raw.and_then(|v| line_to_zero_based(v, n_explicit));
    let e = end_raw.and_then(|v| line_to_zero_based(v, n_explicit));
    let span = span_fallback.clamp(1, 64);
    match (s, e) {
        (Some(start), Some(end)) => AxisSpec::Definite {
            start,
            span: (end - start).max(1) as usize,
        },
        (Some(start), None) => AxisSpec::Definite { start, span },
        (None, Some(end)) => AxisSpec::Definite {
            start: end - (span as isize),
            span,
        },
        (None, None) => AxisSpec::Auto { span },
    }
}

struct ItemPlacementInput {
    child_idx: usize,
    row: AxisSpec,
    col: AxisSpec,
    cs: ComputedValues,
}

struct PlacedItem {
    child_idx: usize,
    row: usize,
    row_span: usize,
    col: usize,
    col_span: usize,
    cs: ComputedValues,
}

fn place_grid_items(
    items: &[ItemPlacementInput],
    n_exp_cols: usize,
    n_exp_rows: usize,
    col_flow: bool,
    dense: bool,
) -> Vec<PlacedItem> {
    // Shift negative explicit coordinates so all placed indices fit cleanly >= 0.
    let min_r = items
        .iter()
        .filter_map(|it| match it.row {
            AxisSpec::Definite { start, .. } => Some(start),
            _ => None,
        })
        .min()
        .unwrap_or(0)
        .min(0);
    let min_c = items
        .iter()
        .filter_map(|it| match it.col {
            AxisSpec::Definite { start, .. } => Some(start),
            _ => None,
        })
        .min()
        .unwrap_or(0)
        .min(0);
    let r_shift = -min_r;
    let c_shift = -min_c;

    let mut max_span_cols = n_exp_cols;
    let mut max_span_rows = n_exp_rows;
    let mut max_def_col = n_exp_cols;
    let mut max_def_row = n_exp_rows;

    let shifted: Vec<(AxisSpec, AxisSpec)> = items
        .iter()
        .map(|it| {
            let r = match it.row {
                AxisSpec::Definite { start, span } => {
                    let s = (start + r_shift) as usize;
                    max_def_row = max_def_row.max(s + span);
                    AxisSpec::Definite { start: s as isize, span }
                }
                AxisSpec::Auto { span } => {
                    max_span_rows = max_span_rows.max(span);
                    AxisSpec::Auto { span }
                }
            };
            let c = match it.col {
                AxisSpec::Definite { start, span } => {
                    let s = (start + c_shift) as usize;
                    max_def_col = max_def_col.max(s + span);
                    AxisSpec::Definite { start: s as isize, span }
                }
                AxisSpec::Auto { span } => {
                    max_span_cols = max_span_cols.max(span);
                    AxisSpec::Auto { span }
                }
            };
            (r, c)
        })
        .collect();

    let mut occ: Vec<Vec<bool>> = Vec::new();
    let ensure_cell = |occ: &mut Vec<Vec<bool>>, r_end: usize, c_end: usize| {
        if occ.len() < r_end {
            occ.resize_with(r_end, Vec::new);
        }
        for row in occ.iter_mut() {
            if row.len() < c_end {
                row.resize(c_end, false);
            }
        }
    };
    let is_free = |occ: &[Vec<bool>], r: usize, rs: usize, c: usize, cs: usize| -> bool {
        for rr in r..(r + rs) {
            if let Some(row) = occ.get(rr) {
                for cc in c..(c + cs) {
                    if row.get(cc).copied().unwrap_or(false) {
                        return false;
                    }
                }
            }
        }
        true
    };
    let mark = |occ: &mut Vec<Vec<bool>>, r: usize, rs: usize, c: usize, cs: usize| {
        ensure_cell(occ, r + rs, c + cs);
        for row in occ.iter_mut().skip(r).take(rs) {
            for cell in row.iter_mut().skip(c).take(cs) {
                *cell = true;
            }
        }
    };

    let mut coords: Vec<Option<(usize, usize, usize, usize)>> = vec![None; items.len()];

    // Stage 1: Definite row AND definite column items.
    for (i, &(r_spec, c_spec)) in shifted.iter().enumerate() {
        if let (
            AxisSpec::Definite { start: rs_i, span: r_span },
            AxisSpec::Definite { start: cs_i, span: c_span },
        ) = (r_spec, c_spec)
        {
            let r = rs_i as usize;
            let c = cs_i as usize;
            mark(&mut occ, r, r_span, c, c_span);
            coords[i] = Some((r, r_span, c, c_span));
        }
    }

    // Stage 2: Definite primary axis (row in row-flow, col in column-flow), auto cross axis.
    for (i, &(r_spec, c_spec)) in shifted.iter().enumerate() {
        if coords[i].is_some() {
            continue;
        }
        if !col_flow {
            if let (AxisSpec::Definite { start: rs_i, span: r_span }, AxisSpec::Auto { span: c_span }) =
                (r_spec, c_spec)
            {
                let r = rs_i as usize;
                let mut c = 0usize;
                while !is_free(&occ, r, r_span, c, c_span) {
                    c += 1;
                }
                mark(&mut occ, r, r_span, c, c_span);
                max_def_col = max_def_col.max(c + c_span);
                coords[i] = Some((r, r_span, c, c_span));
            }
        } else if let (AxisSpec::Auto { span: r_span }, AxisSpec::Definite { start: cs_i, span: c_span }) =
            (r_spec, c_spec)
        {
            let c = cs_i as usize;
            let mut r = 0usize;
            while !is_free(&occ, r, r_span, c, c_span) {
                r += 1;
            }
            mark(&mut occ, r, r_span, c, c_span);
            max_def_row = max_def_row.max(r + r_span);
            coords[i] = Some((r, r_span, c, c_span));
        }
    }

    // Stage 3: Establish implicit grid size on the inline axis (cols for row-flow, rows for col-flow).
    let fixed_cols = max_def_col.max(max_span_cols).max(1);
    let fixed_rows = max_def_row.max(max_span_rows).max(1);

    // Stage 4: Place remaining items via auto-placement cursor.
    let mut cur_r = 0usize;
    let mut cur_c = 0usize;
    for (i, &(r_spec, c_spec)) in shifted.iter().enumerate() {
        if coords[i].is_some() {
            continue;
        }
        if dense {
            cur_r = 0;
            cur_c = 0;
        }
        if !col_flow {
            let r_span = match r_spec {
                AxisSpec::Auto { span } => span,
                AxisSpec::Definite { span, .. } => span,
            };
            match c_spec {
                AxisSpec::Definite { start: cs_i, span: c_span } => {
                    let c = cs_i as usize;
                    if !dense && c < cur_c {
                        cur_r += 1;
                    }
                    cur_c = c;
                    while !is_free(&occ, cur_r, r_span, cur_c, c_span) {
                        cur_r += 1;
                    }
                    mark(&mut occ, cur_r, r_span, cur_c, c_span);
                    coords[i] = Some((cur_r, r_span, cur_c, c_span));
                    cur_c += c_span;
                    if cur_c >= fixed_cols {
                        cur_c = 0;
                        cur_r += 1;
                    }
                }
                AxisSpec::Auto { span: c_span } => {
                    let cs_clamped = c_span.min(fixed_cols).max(1);
                    loop {
                        if cur_c + cs_clamped > fixed_cols {
                            cur_c = 0;
                            cur_r += 1;
                            continue;
                        }
                        if is_free(&occ, cur_r, r_span, cur_c, cs_clamped) {
                            mark(&mut occ, cur_r, r_span, cur_c, cs_clamped);
                            coords[i] = Some((cur_r, r_span, cur_c, cs_clamped));
                            cur_c += cs_clamped;
                            break;
                        }
                        cur_c += 1;
                    }
                }
            }
        } else {
            let c_span = match c_spec {
                AxisSpec::Auto { span } => span,
                AxisSpec::Definite { span, .. } => span,
            };
            match r_spec {
                AxisSpec::Definite { start: rs_i, span: r_span } => {
                    let r = rs_i as usize;
                    if !dense && r < cur_r {
                        cur_c += 1;
                    }
                    cur_r = r;
                    while !is_free(&occ, cur_r, r_span, cur_c, c_span) {
                        cur_c += 1;
                    }
                    mark(&mut occ, cur_r, r_span, cur_c, c_span);
                    coords[i] = Some((cur_r, r_span, cur_c, c_span));
                    cur_r += r_span;
                    if cur_r >= fixed_rows {
                        cur_r = 0;
                        cur_c += 1;
                    }
                }
                AxisSpec::Auto { span: r_span } => {
                    let rs_clamped = r_span.min(fixed_rows).max(1);
                    loop {
                        if cur_r + rs_clamped > fixed_rows {
                            cur_r = 0;
                            cur_c += 1;
                            continue;
                        }
                        if is_free(&occ, cur_r, rs_clamped, cur_c, c_span) {
                            mark(&mut occ, cur_r, rs_clamped, cur_c, c_span);
                            coords[i] = Some((cur_r, rs_clamped, cur_c, c_span));
                            cur_r += rs_clamped;
                            break;
                        }
                        cur_r += 1;
                    }
                }
            }
        }
    }

    items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let (r, rs, c, cs) = coords[i].unwrap_or((0, 1, 0, 1));
            PlacedItem {
                child_idx: it.child_idx,
                row: r,
                row_span: rs,
                col: c,
                col_span: cs,
                cs: it.cs.clone(),
            }
        })
        .collect()
}

struct TrackItem {
    start: usize,
    span: usize,
    min_size: f32,
    max_size: f32,
    is_min_zero_in_flex: bool,
}

#[derive(Clone, Copy)]
struct TrackState {
    base: f32,
    desired: f32,
    cap: f32,
    flex: f32,
    is_auto: bool,
    is_intrinsic: bool,
    collapsed: bool,
}

/// Solves CSS Grid Level 1 §11 track sizes for either columns or rows.
fn solve_tracks(
    defs: &[GridTrack],
    items: &[TrackItem],
    avail: Option<f32>,
    pct_basis: Option<f32>,
    gap: f32,
    stretch_auto: bool,
    occupied_mask: Option<&[bool]>,
) -> Vec<f32> {
    let n = defs.len();
    if n == 0 {
        return Vec::new();
    }

    let mut tracks: Vec<TrackState> = defs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let collapsed = occupied_mask.is_some_and(|m| !m.get(i).copied().unwrap_or(true));
            if collapsed {
                return TrackState {
                    base: 0.0,
                    desired: 0.0,
                    cap: 0.0,
                    flex: 0.0,
                    is_auto: false,
                    is_intrinsic: false,
                    collapsed: true,
                };
            }
            match *d {
                GridTrack::Px(px) => {
                    let v = px.max(0.0);
                    TrackState {
                        base: v,
                        desired: v,
                        cap: v,
                        flex: 0.0,
                        is_auto: false,
                        is_intrinsic: false,
                        collapsed: false,
                    }
                }
                GridTrack::Percent(pct) => {
                    if let Some(basis) = pct_basis {
                        let v = (basis * pct / 100.0).max(0.0);
                        TrackState {
                            base: v,
                            desired: v,
                            cap: v,
                            flex: 0.0,
                            is_auto: false,
                            is_intrinsic: false,
                            collapsed: false,
                        }
                    } else {
                        TrackState {
                            base: 0.0,
                            desired: 0.0,
                            cap: f32::INFINITY,
                            flex: 0.0,
                            is_auto: true,
                            is_intrinsic: true,
                            collapsed: false,
                        }
                    }
                }
                GridTrack::Fr(f) => TrackState {
                    base: 0.0,
                    desired: 0.0,
                    cap: f32::INFINITY,
                    flex: f.max(0.01),
                    is_auto: false,
                    is_intrinsic: true,
                    collapsed: false,
                },
                GridTrack::MinMax(min_px, max_fr) => TrackState {
                    base: min_px.max(0.0),
                    desired: min_px.max(0.0),
                    cap: f32::INFINITY,
                    flex: max_fr.max(0.01),
                    is_auto: false,
                    is_intrinsic: min_px <= 0.0,
                    collapsed: false,
                },
                GridTrack::MinMaxPx(min_px, max_px) => {
                    let lo = min_px.max(0.0);
                    let hi = max_px.max(lo);
                    TrackState {
                        base: lo,
                        desired: hi,
                        cap: hi,
                        flex: 0.0,
                        is_auto: false,
                        is_intrinsic: true,
                        collapsed: false,
                    }
                }
                GridTrack::MinContent => TrackState {
                    base: 0.0,
                    desired: 0.0,
                    cap: f32::INFINITY,
                    flex: 0.0,
                    is_auto: false,
                    is_intrinsic: true,
                    collapsed: false,
                },
                GridTrack::MaxContent => TrackState {
                    base: 0.0,
                    desired: 0.0,
                    cap: f32::INFINITY,
                    flex: 0.0,
                    is_auto: false,
                    is_intrinsic: true,
                    collapsed: false,
                },
                GridTrack::Auto => TrackState {
                    base: 0.0,
                    desired: 0.0,
                    cap: f32::INFINITY,
                    flex: 0.0,
                    is_auto: true,
                    is_intrinsic: true,
                    collapsed: false,
                },
            }
        })
        .collect();

    // §11.5 Intrinsic sizing: span == 1 first, then ascending multi-track spans.
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| items[i].span);

    for i in order {
        let it = &items[i];
        let s = it.start.min(n - 1);
        let e = (it.start + it.span).min(n);
        if e <= s {
            continue;
        }
        let inner_gaps = gap * (e - s).saturating_sub(1) as f32;
        if e - s == 1 {
            let t = &mut tracks[s];
            if t.collapsed || t.cap <= t.base && t.flex == 0.0 && !t.is_intrinsic {
                continue;
            }
            let min_c = if t.flex > 0.0 && it.is_min_zero_in_flex {
                0.0
            } else {
                it.min_size
            };
            match defs[s] {
                GridTrack::MinContent => {
                    t.base = t.base.max(min_c);
                    t.desired = t.desired.max(min_c);
                }
                GridTrack::MaxContent | GridTrack::Auto => {
                    t.base = t.base.max(min_c);
                    t.desired = t.desired.max(it.max_size);
                }
                GridTrack::Percent(_) if pct_basis.is_none() => {
                    t.base = t.base.max(min_c);
                    t.desired = t.desired.max(it.max_size);
                }
                GridTrack::MinMaxPx(_, _) => {
                    t.base = t.base.max(min_c).min(t.cap);
                }
                GridTrack::Fr(_) | GridTrack::MinMax(_, _) => {
                    // Preserve explicit min_px on MinMax(min_px, fr) while respecting min_content floor.
                    t.base = t.base.max(min_c);
                }
                _ => {}
            }
        } else {
            let cur_base: f32 = tracks[s..e].iter().map(|t| t.base).sum::<f32>() + inner_gaps;
            let req_min = it.min_size;
            if req_min > cur_base + 0.05 {
                let mut deficit = req_min - cur_base;
                let elig: Vec<usize> = (s..e)
                    .filter(|&k| {
                        !tracks[k].collapsed
                            && (tracks[k].is_intrinsic || tracks[k].flex > 0.0)
                            && tracks[k].base < tracks[k].cap
                    })
                    .collect();
                if !elig.is_empty() {
                    let share = deficit / elig.len() as f32;
                    for &k in &elig {
                        let room = (tracks[k].cap - tracks[k].base).max(0.0);
                        let add = share.min(room);
                        tracks[k].base += add;
                        tracks[k].desired = tracks[k].desired.max(tracks[k].base);
                        deficit -= add;
                    }
                    if deficit > 0.1 {
                        // Overflow remaining deficit evenly across non-fixed eligible tracks
                        let unfixed: Vec<usize> = elig
                            .into_iter()
                            .filter(|&k| tracks[k].cap.is_infinite())
                            .collect();
                        if !unfixed.is_empty() {
                            let extra = deficit / unfixed.len() as f32;
                            for k in unfixed {
                                tracks[k].base += extra;
                                tracks[k].desired = tracks[k].desired.max(tracks[k].base);
                            }
                        }
                    }
                }
            }

            let cur_des: f32 =
                tracks[s..e].iter().map(|t| t.desired.max(t.base)).sum::<f32>() + inner_gaps;
            if it.max_size > cur_des + 0.05 {
                let mut deficit = it.max_size - cur_des;
                let elig: Vec<usize> = (s..e)
                    .filter(|&k| {
                        !tracks[k].collapsed
                            && matches!(
                                defs[k],
                                GridTrack::Auto | GridTrack::MaxContent | GridTrack::MinMaxPx(_, _)
                            )
                            && tracks[k].desired < tracks[k].cap
                    })
                    .collect();
                if !elig.is_empty() {
                    let share = deficit / elig.len() as f32;
                    for k in elig {
                        let room = (tracks[k].cap - tracks[k].desired.max(tracks[k].base)).max(0.0);
                        let add = share.min(room).min(deficit);
                        tracks[k].desired = tracks[k].desired.max(tracks[k].base) + add;
                        deficit -= add;
                    }
                }
            }
        }
    }

    let active_count = tracks.iter().filter(|t| !t.collapsed).count();
    let total_gaps = gap * active_count.saturating_sub(1) as f32;

    // §11.6 Maximize tracks up to `desired`.
    if let Some(avail_px) = avail {
        let used_base: f32 = tracks.iter().map(|t| t.base).sum();
        let mut free = (avail_px - total_gaps - used_base).max(0.0);
        while free > 0.05 {
            let growable: Vec<usize> = (0..n)
                .filter(|&i| !tracks[i].collapsed && tracks[i].base + 0.01 < tracks[i].desired)
                .collect();
            if growable.is_empty() {
                break;
            }
            let min_rem = growable
                .iter()
                .map(|&i| tracks[i].desired - tracks[i].base)
                .fold(f32::INFINITY, f32::min);
            let step = min_rem.min(free / growable.len() as f32);
            if step <= 0.001 {
                break;
            }
            for i in &growable {
                tracks[*i].base += step;
            }
            free -= step * growable.len() as f32;
        }
    } else {
        for t in &mut tracks {
            if !t.collapsed && t.flex == 0.0 {
                t.base = t.base.max(t.desired).min(t.cap);
            }
        }
    }

    // §11.7 Expand flexible (`fr` / `minmax(_, fr)`) tracks.
    let flex_sum: f32 = tracks
        .iter()
        .filter(|t| !t.collapsed && t.flex > 0.0)
        .map(|t| t.flex)
        .sum();
    if flex_sum > 0.0 {
        if let Some(avail_px) = avail {
            let mut frozen = vec![false; n];
            for (i, t) in tracks.iter().enumerate() {
                if t.collapsed || t.flex <= 0.0 {
                    frozen[i] = true;
                }
            }
            let mut leftover = (avail_px
                - total_gaps
                - tracks
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| frozen[i])
                    .map(|(_, t)| t.base)
                    .sum::<f32>())
            .max(0.0);

            loop {
                let rem_fr: f32 = tracks
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| !frozen[i])
                    .map(|(_, t)| t.flex)
                    .sum();
                if rem_fr <= 0.0 {
                    break;
                }
                let unit = leftover / rem_fr.max(1.0);
                let mut any_frozen = false;
                for i in 0..n {
                    if !frozen[i] && tracks[i].base > unit * tracks[i].flex + 0.01 {
                        frozen[i] = true;
                        leftover = (leftover - tracks[i].base).max(0.0);
                        any_frozen = true;
                    }
                }
                if !any_frozen {
                    for i in 0..n {
                        if !frozen[i] {
                            tracks[i].base = tracks[i].base.max(unit * tracks[i].flex);
                        }
                    }
                    break;
                }
            }
        } else {
            // Indefinite available size (e.g. `fr` rows without container height):
            // find hypothetical fr size fitting every item without shrinking bases.
            let mut unit = 0.0f32;
            for t in &tracks {
                if !t.collapsed && t.flex > 0.0 {
                    unit = unit.max(t.base / t.flex);
                }
            }
            for t in &mut tracks {
                if !t.collapsed && t.flex > 0.0 {
                    t.base = t.base.max(unit * t.flex);
                }
            }
        }
    }

    // §11.8 Stretch `auto` tracks when no flexible tracks absorbed free space.
    if stretch_auto && flex_sum == 0.0 && let Some(avail_px) = avail {
        let used: f32 = tracks.iter().map(|t| t.base).sum();
        let free = (avail_px - total_gaps - used).max(0.0);
        let auto_indices: Vec<usize> = (0..n)
            .filter(|&i| !tracks[i].collapsed && tracks[i].is_auto)
            .collect();
        if free > 0.5 && !auto_indices.is_empty() {
            let add = free / auto_indices.len() as f32;
            for i in auto_indices {
                tracks[i].base += add;
            }
        }
    }

    tracks.into_iter().map(|t| t.base.max(0.0)).collect()
}

#[allow(clippy::too_many_arguments)]
fn compute_track_offsets(
    sizes: &[f32],
    origin: f32,
    container_span: f32,
    base_gap: f32,
    occupied_mask: Option<&[bool]>,
    justify_center: bool,
    justify_end: bool,
    space_between: bool,
    space_around: bool,
    space_evenly: bool,
) -> Vec<f32> {
    let n = sizes.len();
    let mut offsets = vec![origin; n];
    let active_indices: Vec<usize> = (0..n)
        .filter(|&i| occupied_mask.is_none_or(|m| m.get(i).copied().unwrap_or(true)))
        .collect();
    let k = active_indices.len();
    if k == 0 {
        return offsets;
    }

    let track_sum: f32 = active_indices.iter().map(|&i| sizes[i]).sum();
    let free = (container_span - track_sum - base_gap * k.saturating_sub(1) as f32).max(0.0);

    let (lead, gap) = if space_between && k > 1 {
        (0.0, base_gap + free / (k - 1) as f32)
    } else if space_around {
        let pad = free / (2 * k) as f32;
        (pad, base_gap + free / k as f32)
    } else if space_evenly {
        let pad = free / (k + 1) as f32;
        (pad, base_gap + pad)
    } else if justify_center {
        (free * 0.5, base_gap)
    } else if justify_end {
        (free, base_gap)
    } else {
        (0.0, base_gap)
    };

    let mut cursor = origin + lead;
    let mut last_active_x = origin + lead;
    for i in 0..n {
        if occupied_mask.is_some_and(|m| !m.get(i).copied().unwrap_or(true)) {
            offsets[i] = last_active_x;
            continue;
        }
        offsets[i] = cursor;
        cursor += sizes[i] + gap;
        last_active_x = cursor;
    }
    offsets
}

fn span_extent(offsets: &[f32], sizes: &[f32], start: usize, span: usize) -> f32 {
    if offsets.is_empty() || sizes.is_empty() || start >= offsets.len() {
        return 0.0;
    }
    let end = (start + span).min(offsets.len()) - 1;
    ((offsets[end] + sizes[end]) - offsets[start]).max(0.0)
}
