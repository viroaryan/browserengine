//! CSS Flexible Box Layout solver supporting `order`, `row`/`row-reverse`/`column`/`column-reverse`,
//! shrink-to-fit natural widths, `flex-grow`/`shrink`/`basis`, `space-between`/`space-around`/`space-evenly`,
//! `align-items`, `align-self`, separate `row-gap`/`column-gap`, and horizontal carousels.

use crate::block_flow_text::flow_text_node;
use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::inline::InlineFlowCursor;
use crate::length::{
    css_clamp_size, length_to_px_or_pct, resolve_optional_length, resolve_px_nonneg,
    translate_layout_box,
};
use nirvana_core::geometry::Rect;
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{AlignSelf, ComputedValues, Display, Length};

pub(crate) fn layout_flex(lbox: &mut LayoutBox, style: &ComputedValues, style_tree: &StyleTree) {
    if lbox.children.is_empty() {
        return;
    }
    if style.is_grid {
        crate::grid::layout_grid(lbox, style, style_tree);
        return;
    }

    let container_w = lbox.dimensions.content.width().max(20.0);
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    let row_gap = if style.row_gap > 0.0 { style.row_gap } else { style.gap };
    let col_gap = if style.column_gap > 0.0 { style.column_gap } else { style.gap };

    let explicit_container_h = match style.height {
        Length::Px(h) => {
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
            Length::Px(mh) => mh.max(0.0),
            _ => 0.0,
        },
    };

    let is_ws_only_text = |c: &LayoutBox| -> bool {
        c.children.is_empty()
            && !c.is_replaced()
            && c.text_content.as_deref().is_some_and(|t| t.trim().is_empty())
    };

    // Build visual item order honoring CSS `order` + `*-reverse`
    let mut ordered_indices: Vec<usize> = lbox
        .children
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.is_out_of_flow() && !is_ws_only_text(c))
        .map(|(i, _)| i)
        .collect();
    ordered_indices.sort_by_key(|&i| {
        let ord = lbox.children[i]
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .map(|s| s.flex_order)
            .unwrap_or(0);
        (ord, i)
    });
    if style.flex_reverse {
        ordered_indices.reverse();
    }

    // Zero out skipped whitespace-only text items
    for child in &mut lbox.children {
        if is_ws_only_text(child) {
            child.dimensions.content = Rect::new(origin_x, origin_y, 0.0, 0.0);
        }
    }

    if style.flex_direction_column {
        let mut cursor_y = origin_y;
        let mut in_flow_seen = 0usize;
        for &idx in &ordered_indices {
            if in_flow_seen > 0 {
                cursor_y += row_gap;
            }
            let item_align = lbox.children[idx]
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .map(|s| s.align_self)
                .unwrap_or(AlignSelf::Auto);
            // CSS Flexbox §9.4: an item that is not stretched (align-self center/end, or
            // `align-items: center|end`) and has `width: auto` is sized to its max-content
            // width capped by the container, not filled to the line. Estimate it before
            // layout: laying the item out splits its text into line fragments.
            let stretched = match item_align {
                AlignSelf::Stretch => true,
                AlignSelf::Center | AlignSelf::Start | AlignSelf::End => false,
                AlignSelf::Auto => !(style.align_center || style.align_end),
            };
            let mut item_w = container_w;
            if !stretched
                && lbox.children[idx].text_content.is_none()
                && !lbox.children[idx].is_replaced()
                && lbox.children[idx]
                    .node_id()
                    .and_then(|id| style_tree.get_style(id))
                    .is_some_and(|s| {
                        s.width == Length::Auto
                            && !matches!(
                                s.position,
                                nirvana_style::values::Position::Absolute | nirvana_style::values::Position::Fixed
                            )
                    })
            {
                let natural =
                    estimate_flex_item_natural_width(&lbox.children[idx], style, style_tree, container_w);
                if natural > 0.5 {
                    item_w = (natural.ceil() + 1.0).min(container_w);
                }
            }
            let child_cb = Dimensions {
                content: Rect::new(origin_x, cursor_y, item_w, 0.0),
                ..Default::default()
            };
            if let Some(ref text) = lbox.children[idx].text_content.clone()
                && lbox.children[idx].children.is_empty()
                && !lbox.children[idx].is_replaced()
            {
                let mut tc = InlineFlowCursor::new(origin_x, cursor_y, container_w, style.text_align);
                flow_text_node(&mut lbox.children[idx], text.trim().to_string(), &mut tc, style);
            } else if lbox.children[idx].is_inline_level() {
                lbox.children[idx].layout_block(&child_cb, style_tree);
            } else {
                lbox.children[idx].layout(&child_cb, style_tree);
            }

            // Auto margins absorb the free space first (CSS Flexbox §8.1), which block
            // layout has already done; otherwise place the item by its own margins, since
            // block layout widens an over-constrained box's right margin to fill the line.
            let (cw, ml, auto_margins) = {
                let child = &lbox.children[idx];
                let d = &child.dimensions;
                match child.node_id().and_then(|id| style_tree.get_style(id)) {
                    Some(cs) => {
                        let auto = cs.margin_left == Length::Auto || cs.margin_right == Length::Auto;
                        let ml = length_to_px_or_pct(&cs.margin_left, container_w).max(0.0);
                        let mr = length_to_px_or_pct(&cs.margin_right, container_w).max(0.0);
                        (d.border_box().width() + ml + mr, ml, auto)
                    }
                    None => (d.margin_box().width(), d.margin.left, false),
                }
            };
            let offset = match item_align {
                AlignSelf::Center => Some(((container_w - cw) * 0.5).max(0.0)),
                AlignSelf::End => Some((container_w - cw).max(0.0)),
                AlignSelf::Start | AlignSelf::Stretch => None,
                AlignSelf::Auto => {
                    if style.align_center {
                        Some(((container_w - cw) * 0.5).max(0.0))
                    } else if style.align_end {
                        Some((container_w - cw).max(0.0))
                    } else {
                        None
                    }
                }
            };
            let dx = match offset {
                Some(off) if !auto_margins => {
                    let current_left = lbox.children[idx].dimensions.border_box().x() - ml;
                    origin_x + off - current_left
                }
                _ => 0.0,
            };
            if dx.abs() > 0.1 {
                translate_layout_box(&mut lbox.children[idx], dx, 0.0);
            }
            cursor_y += lbox.children[idx].dimensions.margin_box().height();
            in_flow_seen += 1;
        }
        return;
    }

    // Row flex layout
    let in_flow_count = ordered_indices.len().max(1);
    let is_horizontal_carousel = !style.flex_wrap
        && in_flow_count >= 2
        && style.overflow_x_scroll;

    let total_gaps = col_gap * (in_flow_count.saturating_sub(1) as f32);
    let raw_item_w = (container_w - total_gaps).max(20.0) / in_flow_count as f32;
    let force_wrap = !is_horizontal_carousel && style.flex_wrap;
    let default_item_w = if style.flex_wrap && raw_item_w < 120.0 {
        let cols_per_row = if container_w >= 360.0 { 3.0 } else { 2.0 };
        let target = (container_w - col_gap * (cols_per_row - 1.0)) / cols_per_row;
        target.max(84.0).min(container_w.max(20.0))
    } else {
        raw_item_w.max(24.0)
    };

    let use_natural_flex = true;
    let mut natural_widths = vec![0.0f32; lbox.children.len()];
    let mut min_content_floors = vec![20.0f32; lbox.children.len()];
    let mut is_growing = vec![false; lbox.children.len()];
    let mut is_rigid = vec![false; lbox.children.len()];
    let mut total_grow = 0.0f32;

    if use_natural_flex {
        for &idx in &ordered_indices {
            let child = &lbox.children[idx];
            let cs = child
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .cloned()
                .unwrap_or_default();
            let has_zero_basis = matches!(cs.flex_basis, Length::Px(v) | Length::Percent(v) if v.abs() <= 0.5);
            if cs.flex_grow > 0.0
                && !is_horizontal_carousel
                && (!force_wrap || has_zero_basis || cs.overflow_hidden)
            {
                is_growing[idx] = true;
                total_grow += cs.flex_grow;
            }
            let is_small_explicit_px = matches!(cs.flex_basis, Length::Px(w) if w > 0.5 && w <= 64.0)
                || (cs.flex_basis == Length::Auto
                    && matches!(cs.width, Length::Px(w) if w > 0.5 && w <= 64.0));
            let nat = estimate_flex_item_natural_width(child, style, style_tree, container_w);
            let is_small_replaced = child.intrinsic_size.is_some() && nat <= 64.0;
            let nowrap = has_nowrap_subtree(child, style, style_tree, 2);
            if cs.flex_shrink_zero
                || cs.flex_shrink <= 0.0
                || is_small_explicit_px
                || cs.min_width_fit_content
                || is_small_replaced
                || nowrap
            {
                is_rigid[idx] = true;
            }
            // W3C CSS Flexbox §4.5 automatic minimum size floor prevents text collisions
            // in flex nav bars (`overflow-x: auto` on an ancestor) when items shrink, while
            // honoring explicit `min-width` (including `min-width: 0`) and `overflow != visible`.
            if let Some(explicit_min) = resolve_optional_length(&cs.min_width, container_w) {
                min_content_floors[idx] = explicit_min.max(0.0).min(container_w);
            } else if cs.overflow_hidden {
                min_content_floors[idx] = 0.0;
            } else {
                let h_chrome = length_to_px_or_pct(&cs.margin_left, container_w).max(0.0)
                    + length_to_px_or_pct(&cs.margin_right, container_w).max(0.0)
                    + resolve_px_nonneg(&cs.padding_left, container_w)
                    + resolve_px_nonneg(&cs.padding_right, container_w)
                    + cs.border_left_width.max(0.0)
                    + cs.border_right_width.max(0.0);
                let word_min = estimate_min_word_width(child, &cs, style_tree) + h_chrome;
                min_content_floors[idx] = word_min.max(20.0).min(container_w);
            }
            natural_widths[idx] = nat.min(container_w);
        }
    }

    let mut assigned_widths = vec![0.0f32; lbox.children.len()];
    if use_natural_flex {
        let non_grow_sum: f32 = ordered_indices
            .iter()
            .filter(|&&i| !is_growing[i])
            .map(|&i| natural_widths[i])
            .sum();
        let row_gaps = col_gap * (ordered_indices.len().saturating_sub(1) as f32);

        if is_horizontal_carousel {
            // Horizontal scroll container (`overflow-x: auto|scroll`): items preserve their
            // natural/explicit widths and scroll horizontally rather than crushing together.
            for &idx in &ordered_indices {
                assigned_widths[idx] = natural_widths[idx].max(min_content_floors[idx]).min(container_w);
            }
        } else if total_grow > 0.0
            && non_grow_sum + row_gaps <= container_w + 1.0
            && (!force_wrap || non_grow_sum + row_gaps + 32.0 <= container_w)
        {
            let grow_free = (container_w - non_grow_sum - row_gaps).max(0.0);
            for &idx in &ordered_indices {
                if is_growing[idx] {
                    let g = lbox.children[idx]
                        .node_id()
                        .and_then(|id| style_tree.get_style(id))
                        .map(|s| s.flex_grow)
                        .unwrap_or(1.0);
                    assigned_widths[idx] = (grow_free * (g / total_grow)).max(24.0);
                } else {
                    assigned_widths[idx] = natural_widths[idx];
                }
            }
        } else if !force_wrap && non_grow_sum + row_gaps > container_w + 1.0 {
            // CSS Flexbox §9.7: shrink flexible items proportionally to `flex-shrink * flex_base_size`
            let rigid_sum: f32 = ordered_indices
                .iter()
                .filter(|&&i| is_rigid[i])
                .map(|&i| natural_widths[i])
                .sum();
            let scaled_shrink_sum: f32 = ordered_indices
                .iter()
                .filter(|&&i| !is_rigid[i])
                .map(|&i| {
                    let shrink = lbox.children[i]
                        .node_id()
                        .and_then(|id| style_tree.get_style(id))
                        .map(|s| s.flex_shrink)
                        .unwrap_or(1.0);
                    shrink * natural_widths[i]
                })
                .sum();
            let flex_sum: f32 = ordered_indices
                .iter()
                .filter(|&&i| !is_rigid[i])
                .map(|&i| natural_widths[i])
                .sum();
            let deficit = (rigid_sum + flex_sum + row_gaps - container_w).max(0.0);
            for &idx in &ordered_indices {
                if !is_rigid[idx] && scaled_shrink_sum > 0.0 {
                    let shrink = lbox.children[idx]
                        .node_id()
                        .and_then(|id| style_tree.get_style(id))
                        .map(|s| s.flex_shrink)
                        .unwrap_or(1.0);
                    let share = deficit * ((shrink * natural_widths[idx]) / scaled_shrink_sum);
                    assigned_widths[idx] = (natural_widths[idx] - share)
                        .max(min_content_floors[idx])
                        .min(container_w);
                } else {
                    assigned_widths[idx] = natural_widths[idx].min(container_w);
                }
            }
        } else {
            for &idx in &ordered_indices {
                assigned_widths[idx] = natural_widths[idx].min(container_w);
            }
        }
    }

    let finish_flex_row = |children: &mut [LayoutBox],
                           row_idxs: &[usize],
                           r_h: f32,
                           r_used_x: f32,
                           is_single_row: bool| {
        if row_idxs.is_empty() {
            return;
        }
        let used_w = (r_used_x - origin_x - col_gap).max(0.0);
        let free = (container_w - used_w).max(0.0);
        let align_h = if is_single_row {
            r_h.max(explicit_container_h)
        } else {
            r_h
        };
        let n = row_idxs.len();
        // CSS Flexbox §8.1: count auto horizontal margins on this row first
        let mut auto_margin_slots = 0usize;
        for &idx in row_idxs {
            if let Some(cs) = children[idx].node_id().and_then(|id| style_tree.get_style(id)) {
                if matches!(cs.margin_left, Length::Auto) {
                    auto_margin_slots += 1;
                }
                if matches!(cs.margin_right, Length::Auto) {
                    auto_margin_slots += 1;
                }
            }
        }
        let auto_unit = if auto_margin_slots > 0 {
            free / auto_margin_slots as f32
        } else {
            0.0
        };
        let mut auto_accum_x = 0.0f32;

        for (pos, &idx) in row_idxs.iter().enumerate() {
            let child_st = children[idx].node_id().and_then(|id| style_tree.get_style(id));
            let dx = if auto_margin_slots > 0 {
                let ml_auto = child_st.is_some_and(|s| matches!(s.margin_left, Length::Auto));
                let mr_auto = child_st.is_some_and(|s| matches!(s.margin_right, Length::Auto));
                if ml_auto {
                    auto_accum_x += auto_unit;
                }
                let item_dx = auto_accum_x;
                if mr_auto {
                    auto_accum_x += auto_unit;
                }
                item_dx
            } else if style.justify_center {
                free * 0.5
            } else if style.justify_end {
                free
            } else if style.justify_space_between && n > 1 {
                free * (pos as f32 / (n - 1) as f32)
            } else if style.justify_space_around {
                let slot = free / (n as f32);
                slot * 0.5 + slot * (pos as f32)
            } else if style.justify_space_evenly {
                let slot = free / ((n + 1) as f32);
                slot * ((pos + 1) as f32)
            } else {
                0.0
            };

            let item_align = child_st.map(|s| s.align_self).unwrap_or(AlignSelf::Auto);
            let ch = children[idx].dimensions.margin_box().height();
            let mt_auto = child_st.is_some_and(|s| matches!(s.margin_top, Length::Auto));
            let mb_auto = child_st.is_some_and(|s| matches!(s.margin_bottom, Length::Auto));
            let dy = if mt_auto && mb_auto {
                ((align_h - ch) * 0.5).max(0.0)
            } else if mt_auto {
                (align_h - ch).max(0.0)
            } else if mb_auto {
                0.0
            } else {
                match item_align {
                    AlignSelf::Center => ((align_h - ch) * 0.5).max(0.0),
                    AlignSelf::End => (align_h - ch).max(0.0),
                    AlignSelf::Start | AlignSelf::Stretch => 0.0,
                    AlignSelf::Auto => {
                        if style.align_center {
                            ((align_h - ch) * 0.5).max(0.0)
                        } else if style.align_end {
                            (align_h - ch).max(0.0)
                        } else {
                            0.0
                        }
                    }
                }
            };
            if dx.abs() > 0.1 || dy.abs() > 0.1 {
                translate_layout_box(&mut children[idx], dx, dy);
            }
        }
    };

    let mut cursor_x = origin_x;
    let mut cursor_y = origin_y;
    let mut row_h: f32 = 0.0;
    let mut row_items = 0usize;
    let mut row_count = 0usize;
    let mut row_indices: Vec<usize> = Vec::new();

    for &idx in &ordered_indices {
        let child_style = lbox.children[idx]
            .node_id()
            .and_then(|id| style_tree.get_style(id).cloned())
            .unwrap_or_default();

        let item_avail_w = if use_natural_flex {
            assigned_widths[idx].max(1.0).min(container_w)
        } else {
            let min_w_explicit =
                resolve_optional_length(&child_style.min_width, container_w).filter(|&mw| mw > 0.5);
            let basis_explicit =
                resolve_optional_length(&child_style.flex_basis, container_w).filter(|&b| b > 0.5);
            let base_w = basis_explicit
                .or_else(|| {
                    resolve_optional_length(&child_style.width, container_w).filter(|&w| w > 0.5)
                })
                .or(min_w_explicit)
                .unwrap_or_else(|| {
                    if let Some(intr) = lbox.children[idx].intrinsic_size {
                        intr.width
                    } else {
                        default_item_w
                    }
                });
            let min_w_floor = min_w_explicit.unwrap_or(20.0).max(20.0);
            css_clamp_size(
                base_w,
                min_w_floor.min(container_w.max(20.0)),
                container_w.max(20.0),
            )
        };

        let wraps_here = !is_horizontal_carousel
            && row_items > 0
            && cursor_x > origin_x
            && ((force_wrap && cursor_x + item_avail_w > origin_x + container_w + 1.0)
                || (!use_natural_flex && item_avail_w >= container_w * 0.6));
        if wraps_here {
            finish_flex_row(&mut lbox.children, &row_indices, row_h, cursor_x, false);
            row_indices.clear();
            cursor_x = origin_x;
            cursor_y += row_h + row_gap;
            row_h = 0.0;
            row_items = 0;
            row_count += 1;
        }

        if let Some(ref text) = lbox.children[idx].text_content.clone()
            && lbox.children[idx].children.is_empty()
            && !lbox.children[idx].is_replaced()
        {
            let mut tc =
                InlineFlowCursor::new(cursor_x, cursor_y, item_avail_w.max(8.0), style.text_align);
            flow_text_node(&mut lbox.children[idx], text.trim().to_string(), &mut tc, style);
        } else {
            // A `width: 80%` item has already been sized against the container; laying it
            // out in a block of its own width would take 80% again (git-scm's hero image
            // came out at 64%). Give it the block in which its percentage resolves to the
            // flexed width: the container itself when nothing grew or shrank.
            let cb_w = match child_style.width {
                Length::Percent(p) if p > 0.5 => item_avail_w * 100.0 / p,
                _ => item_avail_w,
            };
            let item_cb = Dimensions {
                content: Rect::new(cursor_x, cursor_y, cb_w, 0.0),
                ..Default::default()
            };
            lbox.children[idx].layout_block(&item_cb, style_tree);
            if cb_w != item_avail_w && !matches!(child_style.margin_right, Length::Auto) {
                // Block layout widened the right margin to fill that block; a flex item's
                // margins are what CSS says, leaving the rest as free space to justify.
                lbox.children[idx].dimensions.margin.right =
                    resolve_optional_length(&child_style.margin_right, container_w).unwrap_or(0.0);
            }
        }

        let mb = lbox.children[idx].dimensions.margin_box();
        cursor_x += mb.width() + col_gap;
        row_h = row_h.max(mb.height());
        row_items += 1;
        row_indices.push(idx);
    }
    finish_flex_row(
        &mut lbox.children,
        &row_indices,
        row_h,
        cursor_x,
        row_count == 0,
    );
}

fn has_nowrap_subtree(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
    depth: usize,
) -> bool {
    let style = lbox
        .pseudo_style()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id)))
        .unwrap_or(parent_style);
    if style.white_space == nirvana_style::values::WhiteSpace::Nowrap {
        return true;
    }
    if depth == 0 {
        return false;
    }
    lbox.children
        .iter()
        .any(|c| has_nowrap_subtree(c, style, style_tree, depth - 1))
}

pub(crate) fn estimate_flex_item_natural_width(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
    max_w: f32,
) -> f32 {
    let style_opt = lbox
        .pseudo_style()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id)));
    let style = style_opt.unwrap_or(parent_style);

    let (ml, mr, h_chrome) = if style_opt.is_some() {
        let ml = length_to_px_or_pct(&style.margin_left, max_w).max(0.0);
        let mr = length_to_px_or_pct(&style.margin_right, max_w).max(0.0);
        let pl = resolve_px_nonneg(&style.padding_left, max_w);
        let pr = resolve_px_nonneg(&style.padding_right, max_w);
        let bl = style.border_left_width.max(0.0);
        let br = style.border_right_width.max(0.0);
        (ml, mr, ml + mr + pl + pr + bl + br)
    } else {
        (0.0, 0.0, 0.0)
    };

    if style_opt.is_some() {
        // W3C CSS Flexbox §4.5: flex items with `overflow: visible` and `min-width: auto`
        // have an automatic minimum size equal to their unbreakable min-content width.
        let auto_min_content = if !style.overflow_hidden && style.min_width == Length::Auto {
            estimate_min_word_width(lbox, style, style_tree) + h_chrome
        } else {
            0.0
        };
        if let Some(bw) = resolve_optional_length(&style.flex_basis, max_w).filter(|&v| v > 0.5) {
            let total = if style.box_sizing_border_box { bw + ml + mr } else { bw + h_chrome };
            return total.max(auto_min_content).min(max_w);
        }
        if let Some(ew) = resolve_optional_length(&style.width, max_w).filter(|&v| v > 0.5) {
            let total = if style.box_sizing_border_box { ew + ml + mr } else { ew + h_chrome };
            return total.max(auto_min_content).min(max_w);
        }
    }

    if let Some(intr) = lbox.intrinsic_size {
        let w = if let Some(eh) = resolve_optional_length(&style.height, max_w).filter(|&h| h > 0.5)
            && intr.height > 0.0
        {
            eh * (intr.width / intr.height)
        } else {
            intr.width
        };
        return (w + h_chrome).min(max_w);
    }

    if let Some(ref text) = lbox.text_content
        && lbox.children.is_empty()
    {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            // Inter-element whitespace renders as one space inside an inline flow; account for
            // its advance so inline icon groups (e.g. two `<a>` icons separated by whitespace)
            // don't under-estimate their natural width and wrap onto a second line.
            if !text.is_empty() {
                let sp = nirvana_font::measure_run(&style.font, " ", style.font_size, 0.0);
                return (sp + h_chrome).min(max_w);
            }
            return 0.0;
        }
        let transformed = style.text_transform.apply(trimmed);
        let tw = nirvana_font::measure_run(
            &style.font,
            &transformed,
            style.font_size,
            style.letter_spacing,
        );
        return (tw + 2.0 + h_chrome).min(max_w);
    }

    if lbox.children.is_empty() {
        return h_chrome.min(max_w);
    }

    let inner_max = (max_w - h_chrome).max(12.0);
    let is_horizontal_grid = (lbox.display_mode.is_grid() || style.is_grid)
        && (style.grid_tracks.len() > 1 || style.grid_cols > 1 || style.grid_auto_flow_column);
    let is_row_flex = matches!(
        lbox.display_mode,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    ) && ((!style.flex_direction_column && !style.is_grid && !lbox.display_mode.is_grid())
        || is_horizontal_grid);

    if is_row_flex {
        let mut sum = 0.0f32;
        let mut count = 0usize;
        for c in &lbox.children {
            if c.is_out_of_flow() {
                continue;
            }
            if c.children.is_empty()
                && !c.is_replaced()
                && c.text_content.as_deref().is_some_and(|t| t.trim().is_empty())
            {
                continue;
            }
            sum += estimate_flex_item_natural_width(c, style, style_tree, inner_max);
            count += 1;
        }
        let cg = if style.column_gap > 0.0 { style.column_gap } else { style.gap };
        let track_count = if is_horizontal_grid {
            count.max(style.grid_tracks.len())
        } else {
            count
        };
        if track_count > 1 {
            sum += cg * ((track_count - 1) as f32);
        }
        return (sum + h_chrome).min(max_w);
    }

    let all_inline = lbox.children.iter().all(|c| c.is_inline_level());
    let inner_w = if all_inline {
        let mut line_sum = 0.0f32;
        let mut max_line = 0.0f32;
        for c in &lbox.children {
            if c.is_line_break {
                max_line = max_line.max(line_sum);
                line_sum = 0.0;
                continue;
            }
            line_sum += estimate_flex_item_natural_width(c, style, style_tree, inner_max);
        }
        max_line.max(line_sum)
    } else {
        lbox.children
            .iter()
            .filter(|c| !c.is_out_of_flow())
            .map(|c| estimate_flex_item_natural_width(c, style, style_tree, inner_max))
            .fold(0.0f32, f32::max)
    };

    (inner_w + h_chrome).min(max_w)
}

/// Estimates the widest unbreakable word or replaced child width inside a flex item
/// (W3C CSS Flexbox §4.5 automatic `min-width: auto` floor).
pub(crate) fn estimate_min_word_width(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
) -> f32 {
    let style = lbox
        .pseudo_style()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id)))
        .unwrap_or(parent_style);
    if let Some(ref txt) = lbox.text_content
        && lbox.children.is_empty()
    {
        let mut widest = 0.0f32;
        for word in txt.split_whitespace() {
            let w = nirvana_font::measure_run(
                &style.font,
                word,
                style.font_size,
                style.letter_spacing,
            );
            if w > widest {
                widest = w;
            }
        }
        return widest.min(220.0);
    }
    // CSS Flexbox §4.5: a definite specified width caps the content-size suggestion.
    let specified = match style.width {
        Length::Px(w) if w > 0.5 => Some(w),
        _ => None,
    };
    if let Some(intr) = lbox.intrinsic_size {
        // A replaced element's min-content width is its used width, not its natural size:
        // a 256px icon styled `width: 18px` contributes 18px.
        let used = specified.unwrap_or_else(|| match style.height {
            Length::Px(h) if h > 0.5 && intr.height > 0.0 => h * (intr.width / intr.height),
            _ => intr.width,
        });
        return used.min(220.0);
    }
    let mut best = 0.0f32;
    for child in &lbox.children {
        if child.is_out_of_flow() {
            continue;
        }
        let cw = estimate_min_word_width(child, style, style_tree);
        if cw > best {
            best = cw;
        }
    }
    match specified {
        Some(w) => best.min(w),
        None => best,
    }
}
