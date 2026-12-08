//! W3C CSS Grid Level 1 layout solver backed by `taffy` (pure Rust, `#![forbid(unsafe_code)]`).
//!
//! Translates Nirvana's typed `ComputedValues` (`grid-template-columns`, `grid-template-rows`,
//! `grid-template-areas`, `grid-area`, `grid-column`/`grid-row` start/end/span, `repeat(auto-fit)`,
//! `minmax()`, `min-content`/`max-content`, `grid-auto-flow: row|column|dense`, gaps, alignment,
//! and `order`) into a `taffy::TaffyTree`, solves exact 2D track sizing and item placement using
//! real Nirvana content measurements, and lays out each child into its resolved grid cell.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::flex::{estimate_flex_item_natural_width, estimate_min_word_width};
use crate::length::{length_to_px_or_pct, resolve_optional_length, translate_layout_box};
use nirvana_core::geometry::Rect;
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{AlignSelf, ComputedValues, GridTrack, Length};
use taffy::prelude::*;

fn to_taffy_auto_track(t: &GridTrack) -> taffy::TrackSizingFunction {
    match *t {
        GridTrack::Px(px) => length(px.max(0.0)),
        GridTrack::Percent(pct) => percent((pct / 100.0).max(0.0)),
        GridTrack::Fr(v) => fr(v.max(0.01)),
        GridTrack::Auto => auto(),
        GridTrack::MinContent => min_content(),
        GridTrack::MaxContent => max_content(),
        GridTrack::MinMax(min_px, max_fr) => minmax(length(min_px.max(0.0)), fr(max_fr.max(0.01))),
        GridTrack::MinMaxPx(min_px, max_px) => minmax(length(min_px.max(0.0)), length(max_px.max(min_px).max(0.0))),
    }
}

fn to_taffy_track(t: &GridTrack) -> GridTemplateComponent<String> {
    taffy::GridTemplateComponent::Single(to_taffy_auto_track(t))
}

fn to_taffy_dim(len: &Length, basis: f32) -> Dimension {
    match *len {
        Length::Auto => Dimension::auto(),
        Length::Px(px) => Dimension::length(px.max(0.0)),
        Length::Percent(pct) => Dimension::percent((pct / 100.0).max(0.0)),
        Length::Calc(c) => {
            if basis > 0.0 {
                Dimension::length(c.resolve(basis).max(0.0))
            } else {
                Dimension::auto()
            }
        }
    }
}

fn to_taffy_lpa(len: &Length, basis: f32) -> LengthPercentageAuto {
    match *len {
        Length::Auto => LengthPercentageAuto::auto(),
        Length::Px(px) => LengthPercentageAuto::length(px),
        Length::Percent(pct) => LengthPercentageAuto::percent(pct / 100.0),
        Length::Calc(c) => {
            if basis > 0.0 {
                LengthPercentageAuto::length(c.resolve(basis))
            } else {
                LengthPercentageAuto::auto()
            }
        }
    }
}

/// Resolves a named `grid-area` into 1-based `(row_start, row_end, col_start, col_end)` lines
/// against the parent container's `grid-template-areas` matrix.
fn resolve_named_area(
    areas: &[Vec<String>],
    area_name: &str,
) -> Option<(i16, i16, i16, i16)> {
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
/// `content` on a start edge matches a `content-start` line first, then `content`;
/// on an end edge, `content-end` then `content`. Areas from `grid-template-areas` are
/// handled separately by `resolve_named_area`.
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

fn build_grid_line(
    start: Option<i16>,
    end: Option<i16>,
    span: usize,
) -> taffy::Line<taffy::GridPlacement> {
    let s = match start {
        Some(v) => line(v),
        None => taffy::GridPlacement::Auto,
    };
    let e = match end {
        Some(v) => line(v),
        None if span > 1 => taffy::GridPlacement::Span(span.min(64) as u16),
        None => taffy::GridPlacement::Auto,
    };
    taffy::Line { start: s, end: e }
}

/// Solves CSS Grid Level 1 layout for `lbox` via `taffy`.
pub(crate) fn layout_grid_taffy(
    lbox: &mut LayoutBox,
    style: &ComputedValues,
    style_tree: &StyleTree,
) {
    if lbox.children.is_empty() {
        return;
    }

    let container_w = lbox.dimensions.content.width().max(20.0);
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    let col_gap = if style.column_gap > 0.0 {
        style.column_gap
    } else {
        style.gap
    };
    let row_gap = if style.row_gap > 0.0 {
        style.row_gap
    } else {
        style.gap
    };

    // Collect in-flow items ordered by CSS `order`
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
                        .is_some_and(|t| t.trim().is_empty()))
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
    in_flow.sort_by_key(|&(ord, _)| ord);
    let ordered: Vec<usize> = in_flow.into_iter().map(|(_, i)| i).collect();
    if ordered.is_empty() {
        return;
    }

    // Build column tracks for Taffy
    let col_tracks: Vec<GridTemplateComponent<String>> = if style.grid_auto_fit_min > 0.0 {
        let min_px = style.grid_auto_fit_min.max(40.0).min(container_w);
        vec![repeat(
            taffy::RepetitionCount::AutoFit,
            vec![minmax(length(min_px), fr(1.0))],
        )]
    } else if !style.grid_tracks.is_empty() {
        // Guard against desktop 12-col full-width templates crushing mobile viewports when
        // every child has no explicit multi-column span
        let many_cols = style.grid_tracks.len() >= 6 && container_w <= 480.0;
        let all_unit_span = ordered.iter().all(|&idx| {
            lbox.children[idx]
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .is_none_or(|cs| cs.grid_col_span <= 1 && cs.grid_col_start.is_none() && cs.grid_area.is_none())
        });
        if many_cols && all_unit_span {
            vec![fr(1.0)]
        } else {
            style.grid_tracks.iter().map(to_taffy_track).collect()
        }
    } else if style.grid_auto_flow_column {
        Vec::new()
    } else if !style.grid_template_areas.is_empty() {
        // CSS Grid L1 §7.3: columns defined solely by `grid-template-areas` default to `auto`
        // (content-sized), not `1fr`, so text columns aren't crushed to 50% by decorative tracks.
        let area_cols = style
            .grid_template_areas
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(1)
            .max(style.grid_cols);
        vec![auto(); area_cols]
    } else {
        let cols = style.grid_cols.max(1);
        vec![fr(1.0); cols]
    };

    let row_tracks: Vec<GridTemplateComponent<String>> =
        style.grid_rows.iter().map(to_taffy_track).collect();

    let mut taffy: TaffyTree<usize> = TaffyTree::new();
    let mut child_nodes: Vec<(usize, NodeId)> = Vec::with_capacity(ordered.len());

    // Pre-estimate intrinsic max-content and min-content widths for Taffy's measure callback
    let mut nat_widths = vec![0.0f32; lbox.children.len()];
    let mut min_widths = vec![0.0f32; lbox.children.len()];
    for &idx in &ordered {
        let child = &lbox.children[idx];
        nat_widths[idx] =
            estimate_flex_item_natural_width(child, style, style_tree, container_w);
        let cs = child
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .unwrap_or(style);
        min_widths[idx] = if cs.overflow_hidden {
            0.0
        } else if let Some(ew) = resolve_optional_length(&cs.width, container_w) {
            ew.min(container_w).max(0.0)
        } else if let Some(intr) = child.intrinsic_size {
            intr.width.min(container_w).max(0.0)
        } else {
            estimate_min_word_width(child, cs, style_tree).min(nat_widths[idx]).min(container_w)
        };
    }

    for &idx in &ordered {
        let cs = lbox.children[idx]
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .cloned()
            .unwrap_or_default();

        let (grid_row, grid_column) = if let Some(ref area) = cs.grid_area
            && let Some((rs, re, cs_line, ce_line)) =
                resolve_named_area(&style.grid_template_areas, area)
        {
            (
                taffy::Line {
                    start: line(rs),
                    end: line(re),
                },
                taffy::Line {
                    start: line(cs_line),
                    end: line(ce_line),
                },
            )
        } else {
            let row_start = cs.grid_row_start.or_else(|| {
                resolve_named_line(&style.grid_row_line_names, cs.grid_row_start_name.as_deref(), "-start")
            });
            let row_end = cs.grid_row_end.or_else(|| {
                resolve_named_line(&style.grid_row_line_names, cs.grid_row_end_name.as_deref(), "-end")
            });
            let col_start = cs.grid_col_start.or_else(|| {
                resolve_named_line(&style.grid_col_line_names, cs.grid_col_start_name.as_deref(), "-start")
            });
            let col_end = cs.grid_col_end.or_else(|| {
                resolve_named_line(&style.grid_col_line_names, cs.grid_col_end_name.as_deref(), "-end")
            });
            (
                build_grid_line(row_start, row_end, cs.grid_row_span),
                build_grid_line(col_start, col_end, cs.grid_col_span),
            )
        };

        let align_self = match cs.align_self {
            AlignSelf::Center => Some(taffy::AlignSelf::CENTER),
            AlignSelf::End => Some(taffy::AlignSelf::END),
            AlignSelf::Start => Some(taffy::AlignSelf::START),
            AlignSelf::Stretch => Some(taffy::AlignSelf::STRETCH),
            AlignSelf::Auto => None,
        };

        let child_tstyle = taffy::Style {
            size: taffy::Size {
                width: to_taffy_dim(&cs.width, container_w),
                height: to_taffy_dim(&cs.height, 0.0),
            },
            min_size: taffy::Size {
                width: to_taffy_lpa(&cs.min_width, container_w),
                height: to_taffy_lpa(&cs.min_height, 0.0),
            },
            max_size: taffy::Size {
                width: to_taffy_lpa(&cs.max_width, container_w),
                height: to_taffy_lpa(&cs.max_height, 0.0),
            },
            margin: taffy::Rect {
                left: to_taffy_lpa(&cs.margin_left, container_w),
                right: to_taffy_lpa(&cs.margin_right, container_w),
                top: to_taffy_lpa(&cs.margin_top, container_w),
                bottom: to_taffy_lpa(&cs.margin_bottom, container_w),
            },
            grid_column,
            grid_row,
            align_self,
            ..Default::default()
        };

        if let Ok(nid) = taffy.new_leaf_with_context(child_tstyle, idx) {
            child_nodes.push((idx, nid));
        }
    }

    let taffy_children: Vec<NodeId> = child_nodes.iter().map(|&(_, n)| n).collect();

    let grid_auto_flow = match (style.grid_auto_flow_column, style.grid_auto_flow_dense) {
        (true, true) => GridAutoFlow::ColumnDense,
        (true, false) => GridAutoFlow::Column,
        (false, true) => GridAutoFlow::RowDense,
        (false, false) => GridAutoFlow::Row,
    };

    let auto_cols = style.grid_auto_columns.iter().map(to_taffy_auto_track).collect();
    let explicit_h = resolve_optional_length(&style.height, container_w);
    let root_style = taffy::Style {
        display: taffy::Display::Grid,
        size: taffy::Size {
            width: Dimension::length(container_w),
            height: explicit_h.map(Dimension::length).unwrap_or(Dimension::auto()),
        },
        grid_template_columns: col_tracks,
        grid_template_rows: row_tracks,
        grid_auto_columns: auto_cols,
        grid_auto_flow,
        gap: taffy::Size {
            width: length(col_gap.max(0.0)),
            height: length(row_gap.max(0.0)),
        },
        justify_content: if style.justify_center {
            JustifyContent::CENTER
        } else if style.justify_end {
            JustifyContent::END
        } else if style.justify_space_between {
            JustifyContent::SPACE_BETWEEN
        } else if style.justify_space_around {
            JustifyContent::SPACE_AROUND
        } else if style.justify_space_evenly {
            JustifyContent::SPACE_EVENLY
        } else {
            JustifyContent::NORMAL
        },
        align_items: if style.align_center {
            AlignItems::CENTER
        } else if style.align_end {
            AlignItems::END
        } else {
            AlignItems::STRETCH
        },
        justify_items: if style.justify_center {
            AlignItems::CENTER
        } else if style.justify_end {
            AlignItems::END
        } else {
            AlignItems::STRETCH
        },
        ..Default::default()
    };

    let Ok(root_node) = taffy.new_with_children(root_style, &taffy_children) else {
        return;
    };

    let available = taffy::Size {
        width: AvailableSpace::Definite(container_w),
        height: explicit_h
            .map(AvailableSpace::Definite)
            .unwrap_or(AvailableSpace::MaxContent),
    };

    // Pass 1: Taffy solves 2D grid tracks with memoized child measurement so deeply nested
    // CSS Grids (e.g. wired.com / bbc.com) stay strictly O(N) instead of O(4^depth).
    let mut measure_cache: std::collections::HashMap<(usize, i32), (f32, f32)> =
        std::collections::HashMap::with_capacity(ordered.len() * 2);
    let mut last_laid_out_w: std::collections::HashMap<usize, f32> =
        std::collections::HashMap::with_capacity(ordered.len());
    let children_ref = &mut lbox.children;
    let _ = taffy.compute_layout_with_measure(
        root_node,
        available,
        |inputs: taffy::LayoutInput, _node_id, node_context, _style| {
            let Some(&mut idx) = node_context else {
                return taffy::LayoutOutput::HIDDEN;
            };
            let nat_w: f32 = nat_widths.get(idx).copied().unwrap_or(20.0);
            let min_w: f32 = min_widths.get(idx).copied().unwrap_or(0.0);
            let avail_w: f32 = inputs.known_dimensions.width.unwrap_or_else(|| {
                match inputs.available_space.width {
                    AvailableSpace::Definite(w) => w.max(8.0),
                    AvailableSpace::MinContent => min_w.min(container_w).max(0.0),
                    AvailableSpace::MaxContent => nat_w.max(8.0),
                }
            });

            if let Some(known_h) = inputs.known_dimensions.height {
                return taffy::LayoutOutput::from_outer_size(taffy::Size {
                    width: avail_w,
                    height: known_h,
                });
            }

            // Fast intrinsic width probe during Taffy's column-track sizing pass:
            // avoid recursively laying out complex nested subtrees when only width is requested.
            if inputs.sizing_mode == taffy::SizingMode::InherentSize
                && inputs.known_dimensions.width.is_none()
                && !matches!(inputs.available_space.width, AvailableSpace::Definite(_))
            {
                let est_w = match inputs.available_space.width {
                    AvailableSpace::MinContent => min_w.min(container_w).max(0.0),
                    _ => nat_w.max(8.0),
                };
                if let Some(&(_, cached_h)) = measure_cache.get(&(idx, est_w.round() as i32)) {
                    return taffy::LayoutOutput::from_outer_size(taffy::Size {
                        width: est_w,
                        height: cached_h,
                    });
                }
                return taffy::LayoutOutput::from_outer_size(taffy::Size {
                    width: est_w,
                    height: 20.0,
                });
            }

            let q_w = avail_w.round() as i32;
            if let Some(&(mw, mh)) = measure_cache.get(&(idx, q_w)) {
                return taffy::LayoutOutput::from_outer_size(taffy::Size {
                    width: mw,
                    height: mh,
                });
            }

            let cb = Dimensions {
                content: Rect::new(0.0, 0.0, avail_w.max(8.0), 0.0),
                ..Default::default()
            };
            children_ref[idx].layout_block(&cb, style_tree);
            last_laid_out_w.insert(idx, avail_w.max(8.0));
            let bb = children_ref[idx].dimensions.border_box();
            let measured_w = if inputs.known_dimensions.width.is_some() {
                avail_w
            } else {
                bb.width().max(nat_w).max(0.0)
            };
            let measured_h = bb.height().max(0.0);
            measure_cache.insert((idx, q_w), (measured_w, measured_h));
            taffy::LayoutOutput::from_outer_size(taffy::Size {
                width: measured_w,
                height: measured_h,
            })
        },
    );

    // Pass 2: Apply final Taffy-computed 2D coordinates `(x, y, w, h)` to each Nirvana LayoutBox.
    // Re-run `layout_block` ONLY if the final resolved cell width differs from Pass 1!
    for (idx, nid) in child_nodes {
        let Ok(lo) = taffy.layout(nid) else {
            continue;
        };
        let cell_x = origin_x + lo.location.x;
        let cell_y = origin_y + lo.location.y;
        let cell_w = lo.size.width.max(1.0);
        let cell_h = lo.size.height.max(0.0);

        // Taffy already subtracted child margins when computing `cell_w` (border-box width),
        // so add horizontal margins back to the containing block width passed to `layout_block`
        // to prevent `calculate_block_width` from subtracting margins a second time.
        let (ml, mr) = lbox.children[idx]
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .map(|cs| {
                (
                    length_to_px_or_pct(&cs.margin_left, container_w),
                    length_to_px_or_pct(&cs.margin_right, container_w),
                )
            })
            .unwrap_or((0.0, 0.0));
        let cb_w = (cell_w + ml + mr).max(1.0);

        let already_same_w = last_laid_out_w
            .get(&idx)
            .is_some_and(|&prev_w| (prev_w - cb_w).abs() < 0.75);
        if !already_same_w {
            let cb = Dimensions {
                content: Rect::new(cell_x, cell_y, cb_w, cell_h),
                ..Default::default()
            };
            lbox.children[idx].layout_block(&cb, style_tree);
        }

        // Snap child border-box origin precisely to Taffy's resolved `(cell_x, cell_y)`
        let bb = lbox.children[idx].dimensions.border_box();
        let dx = cell_x - bb.x();
        let dy = cell_y - bb.y();
        if dx.abs() > 0.1 || dy.abs() > 0.1 {
            translate_layout_box(&mut lbox.children[idx], dx, dy);
        }
    }
}
