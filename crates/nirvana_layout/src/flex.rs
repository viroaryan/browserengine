//! CSS Flexible Box Layout solver supporting `order`, `row`/`row-reverse`/`column`/`column-reverse`,
//! shrink-to-fit natural widths, `flex-grow`/`shrink`/`basis`, `space-between`/`space-around`/`space-evenly`,
//! `align-items`, `align-self`, separate `row-gap`/`column-gap`, and horizontal carousels.

use crate::block_flow_text::{flow_text_node, is_css_blank, is_css_space};
use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::inline::InlineFlowCursor;
use crate::length::{
    length_to_px_or_pct, resolve_optional_length, resolve_px_nonneg,
    translate_layout_box,
};
use nirvana_core::geometry::{Point, Rect};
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
    let col_gap = style
        .column_gap_pct
        .map_or(style.column_gap, |p| p / 100.0 * lbox.dimensions.content.width());

    let forced_inner_h = lbox.forced_height.map(|bh| {
        (bh - lbox.dimensions.padding.top
            - lbox.dimensions.padding.bottom
            - lbox.dimensions.border.top
            - lbox.dimensions.border.bottom)
            .max(0.0)
    });
    // A definite height in percent of a definite containing block (CSS Flexbox §9.8 /
    // CSS Sizing §5.1), already resolved by block layout, counts as explicit too.
    // `height` and `min-height` name the border box under `box-sizing: border-box`.
    let v_chrome = lbox.dimensions.padding.top
        + lbox.dimensions.padding.bottom
        + lbox.dimensions.border.top
        + lbox.dimensions.border.bottom;
    let to_content_h = |h: f32| if style.box_sizing_border_box { (h - v_chrome).max(0.0) } else { h.max(0.0) };
    let explicit_container_h = if let Some(h) = forced_inner_h.or(lbox.percent_base_height) { h } else { match style.height {
        Length::Px(h) => to_content_h(h),
        _ => {
            // A settings row with `min-height: 52px; padding: 12px` under border-box is
            // 52px tall, not 76px.
            let min_h = match style.min_height {
                Length::Px(mh) => to_content_h(mh),
                _ => 0.0,
            };
            // CSS Sizing 4 §5.1: with `height: auto`, `aspect-ratio` gives the box a height
            // from its width. Like `min-height`, content can still make it taller, but its
            // items align inside that height (a banner's centred or bottom-aligned text).
            match lbox.aspect_ratio_content_height(style.aspect_ratio, style.box_sizing_border_box) {
                Some(ratio_h) if matches!(style.height, Length::Auto) => min_h.max(ratio_h),
                _ => min_h,
            }
        }
    } };
    // A percentage row-gap needs a definite height; otherwise it is zero.
    let row_gap = style.row_gap_pct.map_or(style.row_gap, |p| p / 100.0 * explicit_container_h);

    let is_ws_only_text = |c: &LayoutBox| -> bool {
        c.children.is_empty()
            && !c.is_replaced()
            && c.text_content.as_deref().is_some_and(is_css_blank)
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
            .effective_style(style_tree)
            .map(|s| s.flex_order)
            .unwrap_or(0);
        (ord, i)
    });
    // Items are held in visual order, left to right (top to bottom for columns). In a
    // right-to-left row, main-start is the right edge, so `row` runs like `row-reverse`.
    let rtl_row = !style.flex_direction_column && style.direction == nirvana_style::values::Direction::Rtl;
    let main_reverse = style.flex_reverse != rtl_row;
    if main_reverse {
        ordered_indices.reverse();
    }

    // Zero out skipped whitespace-only text items and anchor out-of-flow static origins
    // to the flex container's content origin (CSS Flexbox §4.1).
    for child in &mut lbox.children {
        if is_ws_only_text(child) {
            child.dimensions.content = Rect::new(origin_x, origin_y, 0.0, 0.0);
        } else if child.is_out_of_flow() {
            child.dimensions.content.origin = Point::new(origin_x, origin_y);
        }
    }

    if style.flex_direction_column {
        let mut cursor_y = origin_y;
        for (in_flow_seen, &idx) in ordered_indices.iter().enumerate() {
            if in_flow_seen > 0 {
                cursor_y += row_gap;
            }
            let item_align = lbox.children[idx]
                .effective_style(style_tree)
                .map(|s| s.align_self)
                .unwrap_or(AlignSelf::Auto);
            // CSS Flexbox §9.4: an item that is not stretched (align-self center/end, or
            // `align-items: center|end`) and has `width: auto` is sized to its max-content
            // width capped by the container, not filled to the line. Estimate it before
            // layout: laying the item out splits its text into line fragments.
            let stretched = match item_align {
                AlignSelf::Stretch => true,
                AlignSelf::Center | AlignSelf::Start | AlignSelf::End => false,
                AlignSelf::Auto => !(style.align_center || style.align_end || style.align_start),
            };
            let mut item_w = container_w;
            if !stretched
                && lbox.children[idx].text_content.is_none()
                && !lbox.children[idx].is_replaced()
                && lbox.children[idx]
                    .effective_style(style_tree)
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
            // Percentage heights of column items resolve against the container's
            // definite height, if it has one.
            let child_cb = Dimensions {
                content: Rect::new(origin_x, cursor_y, item_w, lbox.percent_base_height.unwrap_or(0.0)),
                ..Default::default()
            };
            lbox.children[idx].forced_width = None;
            lbox.children[idx].forced_height = None;
            // A stretched form control with `width: auto` fills the line's cross size
            // (CSS Flexbox §9.4 step 11). It has no natural ratio, so block layout alone
            // would keep its intrinsic width: 13px for a check box, 160px for a text field.
            if stretched
                && lbox.children[idx].no_natural_ratio
                && let Some(cs) = lbox.children[idx].effective_style(style_tree)
                && cs.width == Length::Auto
                && cs.margin_left != Length::Auto
                && cs.margin_right != Length::Auto
                && !matches!(
                    cs.position,
                    nirvana_style::values::Position::Absolute | nirvana_style::values::Position::Fixed
                )
            {
                let chrome = resolve_px_nonneg(&cs.padding_left, container_w)
                    + resolve_px_nonneg(&cs.padding_right, container_w)
                    + cs.border_left_width.max(0.0)
                    + cs.border_right_width.max(0.0);
                let to_border = |v: f32| if cs.box_sizing_border_box { v.max(chrome) } else { v.max(0.0) + chrome };
                let margins = length_to_px_or_pct(&cs.margin_left, container_w).max(0.0)
                    + length_to_px_or_pct(&cs.margin_right, container_w).max(0.0);
                let mut target = (container_w - margins).max(chrome);
                if let Some(max) = resolve_optional_length(&cs.max_width, container_w).map(to_border) {
                    target = target.min(max);
                }
                if let Some(min) = resolve_optional_length(&cs.min_width, container_w).map(to_border) {
                    target = target.max(min);
                }
                lbox.children[idx].forced_width = Some(target);
            }
            if let Some(ref text) = lbox.children[idx].text_content.clone()
                && lbox.children[idx].children.is_empty()
                && !lbox.children[idx].is_replaced()
            {
                let mut tc = InlineFlowCursor::new(origin_x, cursor_y, container_w, style.text_align);
                flow_text_node(&mut lbox.children[idx], text.trim_matches(is_css_space).to_string(), &mut tc, style);
            } else if lbox.children[idx].is_inline_level() {
                lbox.children[idx].layout_block(&child_cb, style_tree);
            } else {
                lbox.children[idx].layout(&child_cb, style_tree);
                // A definite `flex-basis` sets the column item's main size (CSS Flexbox
                // §9.2 step 3), clamped by its min/max heights and its automatic minimum
                // (§4.5); laying it out again at that height lets percentage heights
                // inside it resolve.
                if let Some(target) = column_basis_height(&lbox.children[idx], explicit_container_h, style_tree) {
                    let bb = lbox.children[idx].dimensions.border_box();
                    if (bb.height() - target).abs() > 0.5 {
                        lbox.children[idx].forced_height = Some(target);
                        lbox.children[idx].layout(&child_cb, style_tree);
                    }
                }
            }

            // Auto margins absorb the free space first (CSS Flexbox §8.1), which block
            // layout has already done; otherwise place the item by its own margins, since
            // block layout widens an over-constrained box's right margin to fill the line.
            let (cw, ml, auto_margins) = {
                let child = &lbox.children[idx];
                let d = &child.dimensions;
                match child.effective_style(style_tree) {
                    Some(cs) => {
                        let auto = cs.margin_left == Length::Auto || cs.margin_right == Length::Auto;
                        let ml = length_to_px_or_pct(&cs.margin_left, container_w).max(0.0);
                        let mr = length_to_px_or_pct(&cs.margin_right, container_w).max(0.0);
                        (d.border_box().width() + ml + mr, ml, auto)
                    }
                    None => (d.margin_box().width(), d.margin.left, false),
                }
            };
            // `wrap-reverse` swaps cross-start and cross-end (CSS Flexbox §5.2), so on a
            // single-line column flex-start items (and baseline items, which have no
            // baseline in the horizontal cross axis and fall back to flex-start) sit at the
            // right edge and flex-end items at the left.
            let end_off = Some((container_w - cw).max(0.0));
            let (at_start, at_end) = if style.flex_wrap_reverse { (end_off, None) } else { (None, end_off) };
            let offset = match item_align {
                AlignSelf::Center => Some(((container_w - cw) * 0.5).max(0.0)),
                AlignSelf::End => at_end,
                // A stretched item with a definite width also sits at cross-start.
                AlignSelf::Start | AlignSelf::Stretch => at_start,
                AlignSelf::Auto => {
                    if style.align_center {
                        Some(((container_w - cw) * 0.5).max(0.0))
                    } else if style.align_end {
                        at_end
                    } else {
                        at_start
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
        }
        if style.flex_wrap_reverse && style.align_items_baseline {
            align_column_baselines_wrap_reverse(lbox, &ordered_indices, origin_x + container_w, style_tree);
        }
        // Main axis of a column: when the items overflow a definite height (or a
        // `max-height`), resolve flexible lengths properly so items shrink (or flex-basis 0
        // items share the space) instead of pushing later items off the end.
        let used = cursor_y - origin_y;
        if let Some(avail) = column_main_limit(lbox, style)
            && used > avail + 0.5
        {
            if style.flex_wrap {
                wrap_column_lines(lbox, &ordered_indices, avail, row_gap, col_gap, style, style_tree);
                return;
            }
            if resolve_column_flex(lbox, &ordered_indices, avail, row_gap, container_w, style_tree) {
                return;
            }
        }
        // Otherwise, with a definite (or minimum) height, free space goes to flex-grow
        // items first, then justify-content places the items.
        let free = explicit_container_h - used;
        if free > 0.5 && !ordered_indices.is_empty() {
            let grows: Vec<f32> = ordered_indices
                .iter()
                .map(|&i| {
                    lbox.children[i]
                        .effective_style(style_tree)
                        .map(|s| s.flex_grow)
                        .unwrap_or(0.0)
                })
                .collect();
            let total_grow: f32 = grows.iter().sum();
            // Growing items share the free space under their min and max sizes by the
            // same freeze loop as shrinking ones (CSS Flexbox §9.7).
            if total_grow > 0.0
                && explicit_container_h > 0.0
                && resolve_column_flex(lbox, &ordered_indices, explicit_container_h, row_gap, container_w, style_tree)
            {
                return;
            }
            let mut shift = 0.0f32;
            if total_grow > 0.0 {
                let share = free * total_grow.min(1.0);
                for (j, &idx) in ordered_indices.iter().enumerate() {
                    if shift.abs() > 0.05 {
                        translate_layout_box(&mut lbox.children[idx], 0.0, shift);
                    }
                    if grows[j] > 0.0 && lbox.children[idx].text_content.is_none() {
                        let extra = share * grows[j] / total_grow;
                        grow_column_item(&mut lbox.children[idx], extra, container_w, style_tree);
                        shift += extra;
                    }
                }
            } else {
                let n = ordered_indices.len();
                for (j, &idx) in ordered_indices.iter().enumerate() {
                    let dy = if style.justify_center {
                        free * 0.5
                    } else if style.justify_end {
                        free
                    } else if style.justify_space_between && n > 1 {
                        free * j as f32 / (n - 1) as f32
                    } else if style.justify_space_around {
                        let slot = free / n as f32;
                        slot * 0.5 + slot * j as f32
                    } else if style.justify_space_evenly {
                        free / (n + 1) as f32 * (j + 1) as f32
                    } else {
                        0.0
                    };
                    if dy > 0.05 {
                        translate_layout_box(&mut lbox.children[idx], 0.0, dy);
                    }
                }
            }
        }
        return;
    }

    // Row flex layout: CSS Flexbox §9. Each item gets a flex base size and a hypothetical
    // main size clamped by its min/max; items are collected into lines; free space in each
    // line is shared out by the freeze loop of §9.7; then main-axis (justify-content, auto
    // margins) and cross-axis (align-items/self, stretch) alignment place the boxes.
    let wrap = style.flex_wrap;
    let mut items: Vec<FlexItem> = Vec::with_capacity(ordered_indices.len());
    for &idx in &ordered_indices {
        items.push(flex_item_sizes(&lbox.children[idx], idx, style, style_tree, container_w));
    }

    // §9.3 collect items into flex lines.
    let mut lines: Vec<Vec<usize>> = Vec::new();
    {
        let mut cur: Vec<usize> = Vec::new();
        let mut cur_w = 0.0f32;
        // Lines fill in order-modified document order; `row-reverse` only flips where
        // each line's items sit, so its items (held right to left) are taken backwards.
        let seq: Vec<usize> = if main_reverse {
            (0..items.len()).rev().collect()
        } else {
            (0..items.len()).collect()
        };
        for k in seq {
            let it = &items[k];
            let outer = it.hyp + it.ml + it.mr;
            let add = if cur.is_empty() { outer } else { col_gap + outer };
            if wrap && !cur.is_empty() && cur_w + add > container_w + 0.5 {
                lines.push(std::mem::take(&mut cur));
                cur_w = outer;
            } else {
                cur_w += add;
            }
            cur.push(k);
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        if main_reverse {
            for line in &mut lines {
                line.sort_unstable();
            }
        }
    }

    // §9.7 resolve the flexible lengths of each line.
    for line in &lines {
        resolve_flexible_lengths(&mut items, line, container_w - col_gap * (line.len().saturating_sub(1) as f32));
    }

    let definite_h = explicit_container_h > 0.0 && !matches!(style.height, Length::Auto)
        || lbox.forced_height.is_some();
    let cb_h = if definite_h { explicit_container_h } else { 0.0 };

    // Lay the items out line by line, then align them.
    let mut line_boxes: Vec<(f32, f32)> = Vec::with_capacity(lines.len()); // (top, cross size)
    let mut cursor_y = origin_y;
    for line in &lines {
        let mut cursor_x = origin_x;
        let mut line_h = 0.0f32;
        for (pos, &k) in line.iter().enumerate() {
            if pos > 0 {
                cursor_x += col_gap;
            }
            let (idx, target, ml, mr, text) = {
                let it = &items[k];
                (it.idx, it.target, it.ml, it.mr, it.text)
            };
            let child = &mut lbox.children[idx];
            if text {
                if let Some(t) = child.text_content.clone() {
                    let mut tc = InlineFlowCursor::new(cursor_x, cursor_y, target.max(1.0), style.text_align);
                    flow_text_node(child, t.trim_matches(is_css_space).to_string(), &mut tc, style);
                }
            } else {
                child.forced_width = Some(target);
                child.forced_height = None;
                let cb = Dimensions {
                    content: Rect::new(cursor_x, cursor_y, container_w, cb_h),
                    ..Default::default()
                };
                child.layout_block(&cb, style_tree);
                // layout_block placed the border box at cursor_x + margin-left already.
            }
            let mb = child.dimensions.margin_box();
            line_h = line_h.max(mb.height());
            cursor_x += target + ml + mr;
        }
        line_boxes.push((cursor_y, line_h));
        cursor_y += line_h + row_gap;
    }

    // A single-line container with a definite height gives its line that whole height.
    // §9.4 step 15: a single-line container with a definite cross size gives its line
    // exactly that size (taller items overflow); otherwise min-height can still grow it.
    if lines.len() == 1 {
        line_boxes[0].1 = if definite_h {
            explicit_container_h
        } else {
            line_boxes[0].1.max(explicit_container_h)
        };
    }
    // align-content spreads several lines inside a definite height.
    if lines.len() > 1 && definite_h {
        let used: f32 = line_boxes.iter().map(|l| l.1).sum::<f32>() + row_gap * (lines.len() - 1) as f32;
        let free = explicit_container_h - used;
        if free > 0.5 {
            let n = lines.len() as f32;
            let (start, between) = if style.align_content_center {
                (free * 0.5, 0.0)
            } else if style.align_content_end {
                (free, 0.0)
            } else if style.align_content_space_between {
                (0.0, free / (n - 1.0))
            } else if style.align_content_space_around {
                (free / n * 0.5, free / n)
            } else if style.align_content_space_evenly {
                (free / (n + 1.0), free / (n + 1.0))
            } else {
                (0.0, 0.0)
            };
            for (li, lb) in line_boxes.iter_mut().enumerate() {
                let dy = start + between * li as f32;
                if dy > 0.0 {
                    for &k in &lines[li] {
                        translate_layout_box(&mut lbox.children[items[k].idx], 0.0, dy);
                    }
                    lb.0 += dy;
                }
            }
        }
    }

    // `wrap-reverse` swaps cross-start and cross-end: the first line sits at the bottom.
    if style.flex_wrap_reverse && !line_boxes.is_empty() {
        let total = if definite_h {
            explicit_container_h
        } else {
            line_boxes.iter().map(|l| l.0 + l.1).fold(origin_y, f32::max) - origin_y
        };
        for (li, lb) in line_boxes.iter_mut().enumerate() {
            let top = origin_y + total - (lb.0 - origin_y) - lb.1;
            let dy = top - lb.0;
            if dy.abs() > 0.01 {
                for &k in &lines[li] {
                    translate_layout_box(&mut lbox.children[items[k].idx], 0.0, dy);
                }
                lb.0 = top;
            }
        }
    }

    let (pack_center, pack_end) = {
        let (c, e) = (style.justify_center, style.justify_end);
        // row-reverse lays items from the right: flex-start is the right edge.
        if main_reverse && !c { (false, !e) } else { (c, e) }
    };
    // Items that `align-items: baseline` places (their own `align-self` is auto): how far
    // each one's first baseline sits below its margin-box top (CSS Flexbox §8.3). An item
    // with no line of text uses its bottom margin edge.
    let baseline_off = |c: &LayoutBox| -> Option<f32> {
        let cs = c.pseudo_style().or_else(|| c.node_id().and_then(|id| style_tree.get_style(id)));
        let auto = cs.is_none_or(|s| s.align_self == AlignSelf::Auto);
        // Layout containment leaves an item with no baseline (CSS Containment §3.2), so
        // one is synthesized from its border box, like an item with no text.
        let contained = cs.is_some_and(|s| s.contain_layout);
        (style.align_items_baseline && auto).then(|| {
            let mb = c.dimensions.margin_box();
            let synthesized = || {
                let bb = c.dimensions.border_box();
                bb.y() + bb.height() - mb.y()
            };
            if contained {
                synthesized()
            } else {
                crate::inline::line_baseline(c, true).map_or(mb.height(), |b| b - mb.y())
            }
        })
    };
    for (li, line) in lines.iter().enumerate() {
        let line_cross = line_boxes[li].1;
        let line_base = line
            .iter()
            .filter_map(|&k| baseline_off(&lbox.children[items[k].idx]))
            .fold(None, |m: Option<f32>, o| Some(m.map_or(o, |m| m.max(o))));
        let used: f32 = line
            .iter()
            .map(|&k| items[k].target + items[k].ml + items[k].mr)
            .sum::<f32>()
            + col_gap * (line.len().saturating_sub(1) as f32);
        let free = container_w - used;
        // `justify-content: safe …` never pushes overflowing items past the start edge.
        let free = if style.justify_content_safe { free.max(0.0) } else { free };
        let n = line.len();
        let auto_slots: usize = line.iter().map(|&k| items[k].auto_ml as usize + items[k].auto_mr as usize).sum();
        let mut shift = 0.0f32;
        for (pos, &k) in line.iter().enumerate() {
            let it = &items[k];
            // Main axis (§8.1 auto margins first, then justify-content).
            let dx = if auto_slots > 0 {
                let unit = free.max(0.0) / auto_slots as f32;
                if it.auto_ml {
                    shift += unit;
                }
                let d = shift;
                if it.auto_mr {
                    shift += unit;
                }
                d
            } else if pack_center {
                free * 0.5
            } else if pack_end {
                free
            } else if style.justify_space_between && n > 1 && free > 0.0 {
                free * pos as f32 / (n - 1) as f32
            } else if style.justify_space_around && free > 0.0 {
                let slot = free / n as f32;
                slot * 0.5 + slot * pos as f32
            } else if style.justify_space_evenly && free > 0.0 {
                let slot = free / (n + 1) as f32;
                slot * (pos + 1) as f32
            } else if (style.justify_space_between || style.justify_space_around || style.justify_space_evenly) && n == 1 && free > 0.0 && !style.justify_space_between {
                free * 0.5
            } else {
                0.0
            };

            // Cross axis.
            let idx = it.idx;
            let cs = lbox.children[idx]
                .pseudo_style()
                .or_else(|| lbox.children[idx].node_id().and_then(|id| style_tree.get_style(id)))
                .cloned();
            let align = match cs.as_ref().map(|s| s.align_self).unwrap_or(AlignSelf::Auto) {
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
                a => a,
            };
            let (mt_auto, mb_auto) = cs
                .as_ref()
                .map(|s| (s.margin_top == Length::Auto, s.margin_bottom == Length::Auto))
                .unwrap_or((false, false));
            let outer_h = lbox.children[idx].dimensions.margin_box().height();
            let mut dy = 0.0f32;
            let room = line_cross - outer_h;
            let safe = match cs.as_ref().map(|s| s.align_self) {
                Some(AlignSelf::Auto) | None => style.align_items_safe,
                _ => cs.as_ref().is_some_and(|s| s.align_self_safe),
            };
            let room = if safe { room.max(0.0) } else { room };
            let own_base = line_base.and_then(|_| baseline_off(&lbox.children[idx]));
            if let (Some(lb), Some(off)) = (line_base, own_base)
                && !(mt_auto || mb_auto)
            {
                dy += lb - off;
            } else if mt_auto || mb_auto {
                if mt_auto && mb_auto {
                    dy += (room * 0.5).max(0.0);
                } else if mt_auto {
                    dy += room.max(0.0);
                }
            } else {
                match align {
                    AlignSelf::Center => dy += room * 0.5,
                    AlignSelf::End => dy += room,
                    AlignSelf::Stretch => {
                        if room > 0.5 && !it.text
                            && let Some(cs) = cs.as_ref()
                            && cs.height == Length::Auto
                        {
                            stretch_item(&mut lbox.children[idx], cs, outer_h + room, container_w, cb_h, style_tree);
                        }
                    }
                    AlignSelf::Start | AlignSelf::Auto => {}
                }
            }
            if dx.abs() > 0.05 || dy.abs() > 0.05 {
                translate_layout_box(&mut lbox.children[idx], dx, dy);
            }
        }
    }
}

/// Sizes of one flex item along the main (horizontal) axis, all as border-box widths.
struct FlexItem {
    idx: usize,
    ml: f32,
    mr: f32,
    auto_ml: bool,
    auto_mr: bool,
    base: f32,
    hyp: f32,
    min: f32,
    max: f32,
    grow: f32,
    shrink: f32,
    target: f32,
    frozen: bool,
    /// An anonymous run of text, flowed instead of laid out as a block.
    text: bool,
}

/// §9.2 flex base size and hypothetical main size, plus the §4.5 automatic minimum.
fn flex_item_sizes(
    child: &LayoutBox,
    idx: usize,
    parent: &ComputedValues,
    style_tree: &StyleTree,
    cw: f32,
) -> FlexItem {
    let cs = child
        .pseudo_style()
        .or_else(|| child.node_id().and_then(|id| style_tree.get_style(id)));
    let is_text = child.text_content.is_some() && child.children.is_empty() && !child.is_replaced();
    let Some(cs) = cs.filter(|_| !is_text) else {
        let nat = estimate_flex_item_natural_width(child, parent, style_tree, cw);
        let nowrap = parent.white_space == nirvana_style::values::WhiteSpace::Nowrap;
        let min = if nowrap { nat } else { estimate_min_word_width(child, parent, style_tree).min(nat) };
        return FlexItem {
            idx, ml: 0.0, mr: 0.0, auto_ml: false, auto_mr: false,
            base: nat, hyp: nat.max(min), min, max: f32::INFINITY,
            grow: 0.0, shrink: 1.0, target: nat, frozen: false, text: true,
        };
    };
    let auto_ml = cs.margin_left == Length::Auto;
    let auto_mr = cs.margin_right == Length::Auto;
    let ml = if auto_ml { 0.0 } else { length_to_px_or_pct(&cs.margin_left, cw) };
    let mr = if auto_mr { 0.0 } else { length_to_px_or_pct(&cs.margin_right, cw) };
    let chrome = resolve_px_nonneg(&cs.padding_left, cw)
        + resolve_px_nonneg(&cs.padding_right, cw)
        + cs.border_left_width.max(0.0)
        + cs.border_right_width.max(0.0);
    let to_border = |v: f32| if cs.box_sizing_border_box { v.max(chrome) } else { v.max(0.0) + chrome };
    let specified_w = resolve_optional_length(&cs.width, cw).map(to_border);
    let natural = || (estimate_flex_item_natural_width(child, parent, style_tree, cw) - ml - mr).max(chrome);

    let base = match resolve_optional_length(&cs.flex_basis, cw) {
        Some(b) => to_border(b),
        None => specified_w.unwrap_or_else(natural),
    };
    let max = resolve_optional_length(&cs.max_width, cw).map(to_border).unwrap_or(f32::INFINITY);
    let min = match resolve_optional_length(&cs.min_width, cw) {
        Some(m) => to_border(m),
        None if cs.overflow_hidden || cs.overflow_x_scroll => chrome,
        None => {
            // Content-based minimum (CSS Flexbox §4.5): the item's intrinsic min-content
            // width, capped by any definite specified main size.
            let content_min = if cs.min_width_fit_content {
                natural()
            } else {
                estimate_min_word_width(child, cs, style_tree) + chrome
            };
            let m = match specified_w {
                Some(w) => content_min.min(w),
                None => content_min,
            };
            m.min(max)
        }
    };
    let hyp = base.min(max).max(min);
    FlexItem {
        idx, ml, mr, auto_ml, auto_mr, base, hyp, min, max,
        grow: cs.flex_grow.max(0.0),
        shrink: if cs.flex_shrink_zero { 0.0 } else { cs.flex_shrink.max(0.0) },
        target: hyp,
        frozen: false,
        text: false,
    }
}

/// §9.7 Resolving Flexible Lengths for one line: grow or shrink unfrozen items, clamp
/// them to min/max, freeze the violators and repeat until every item is frozen.
fn resolve_flexible_lengths(items: &mut [FlexItem], line: &[usize], avail: f32) {
    let sum_hyp: f32 = line.iter().map(|&k| items[k].hyp + items[k].ml + items[k].mr).sum();
    let growing = sum_hyp < avail;
    for &k in line {
        let it = &mut items[k];
        let factor = if growing { it.grow } else { it.shrink };
        it.frozen = factor <= 0.0 || (growing && it.base > it.hyp) || (!growing && it.base < it.hyp);
        it.target = if it.frozen { it.hyp } else { it.base };
    }
    let outer = |it: &FlexItem| it.target + it.ml + it.mr;
    let initial_free = avail - line.iter().map(|&k| outer(&items[k])).sum::<f32>();
    for _ in 0..line.len() + 1 {
        if line.iter().all(|&k| items[k].frozen) {
            break;
        }
        let mut free = avail
            - line
                .iter()
                .map(|&k| {
                    let it = &items[k];
                    if it.frozen { outer(it) } else { it.base + it.ml + it.mr }
                })
                .sum::<f32>();
        let sum_factors: f32 = line
            .iter()
            .filter(|&&k| !items[k].frozen)
            .map(|&k| if growing { items[k].grow } else { items[k].shrink })
            .sum();
        if sum_factors < 1.0 {
            let scaled = initial_free * sum_factors;
            if scaled.abs() < free.abs() {
                free = scaled;
            }
        }
        if growing && free > 0.0 && sum_factors > 0.0 {
            for &k in line {
                let it = &mut items[k];
                if !it.frozen {
                    it.target = it.base + free * it.grow / sum_factors;
                }
            }
        } else if !growing && free < 0.0 {
            let scaled_sum: f32 = line
                .iter()
                .filter(|&&k| !items[k].frozen)
                .map(|&k| items[k].shrink * items[k].base)
                .sum();
            for &k in line {
                let it = &mut items[k];
                if !it.frozen {
                    it.target = if scaled_sum > 0.0 {
                        it.base + free * (it.shrink * it.base) / scaled_sum
                    } else {
                        it.base
                    };
                }
            }
        } else {
            for &k in line {
                let it = &mut items[k];
                if !it.frozen {
                    it.target = it.base;
                }
            }
        }
        // Clamp and freeze (§9.7 step 4d/e).
        let mut total_violation = 0.0f32;
        let mut viol = vec![0i8; line.len()];
        for (j, &k) in line.iter().enumerate() {
            let it = &mut items[k];
            if it.frozen {
                continue;
            }
            let clamped = it.target.min(it.max).max(it.min).max(0.0);
            if clamped > it.target {
                viol[j] = 1;
            } else if clamped < it.target {
                viol[j] = -1;
            }
            total_violation += clamped - it.target;
            it.target = clamped;
        }
        for (j, &k) in line.iter().enumerate() {
            let it = &mut items[k];
            if it.frozen {
                continue;
            }
            if total_violation.abs() < 0.01
                || (total_violation > 0.0 && viol[j] == 1)
                || (total_violation < 0.0 && viol[j] == -1)
            {
                it.frozen = true;
            }
        }
    }
    // Browsers keep layout sizes in 1/64 px units, so a size that the float division
    // leaves at 113.99999 is 114: snap the same way, or borders and dotted patterns
    // land a hair off from a box sized by hand.
    for &k in line {
        let it = &mut items[k];
        it.target = ((it.target.max(0.0)) * 64.0).round() / 64.0;
    }
}

/// `align-items: baseline` on a single-line `wrap-reverse` column (CSS Flexbox §8.3):
/// horizontal text has no baseline in the horizontal cross axis, so each item's baseline
/// is synthesized at its line-left (start) margin edge. Measured from cross-start, which
/// `wrap-reverse` puts at the right edge, the widest item has the largest baseline
/// distance and sits flush right; every other `align-self: auto` item lines its left
/// edge up with that item's.
fn align_column_baselines_wrap_reverse(
    lbox: &mut LayoutBox,
    ordered: &[usize],
    cross_start_x: f32,
    style_tree: &StyleTree,
) {
    let mut members: Vec<(usize, f32, f32)> = Vec::new();
    for &idx in ordered {
        let child = &lbox.children[idx];
        let Some(cs) = child.effective_style(style_tree) else { continue };
        if cs.align_self != AlignSelf::Auto
            || cs.margin_left == Length::Auto
            || cs.margin_right == Length::Auto
            || matches!(cs.position, nirvana_style::values::Position::Absolute | nirvana_style::values::Position::Fixed)
        {
            continue;
        }
        let mb = child.dimensions.margin_box();
        members.push((idx, mb.x(), mb.width()));
    }
    let Some(widest) = members.iter().map(|m| m.2).reduce(f32::max) else { return };
    let left = cross_start_x - widest;
    for (idx, x, _) in members {
        let dx = left - x;
        if dx.abs() > 0.1 {
            translate_layout_box(&mut lbox.children[idx], dx, 0.0);
        }
    }
}

/// Gives a column item `extra` height from the container's free space (flex-grow).
/// The inner height a column flex container's items must fit into: its definite height,
/// or for an `auto` height its definite `max-height`.
fn column_main_limit(lbox: &LayoutBox, style: &ComputedValues) -> Option<f32> {
    if style.vertical_writing_mode {
        return None;
    }
    if let Some(h) = lbox.percent_base_height {
        return Some(h);
    }
    if style.height != Length::Auto {
        return None;
    }
    let Length::Px(mh) = style.max_height else { return None };
    let d = &lbox.dimensions;
    let v_chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
    Some(if style.box_sizing_border_box { (mh - v_chrome).max(0.0) } else { mh.max(0.0) })
}

/// CSS Flexbox §9.3 for a wrapping column: break the stacked items into lines that fit
/// `avail`, then set the lines side by side, each as wide as its widest item.
fn wrap_column_lines(
    lbox: &mut LayoutBox,
    ordered: &[usize],
    avail: f32,
    row_gap: f32,
    col_gap: f32,
    style: &ComputedValues,
    style_tree: &StyleTree,
) {
    let balance = style.flex_wrap_balance;
    let container_w = lbox.dimensions.content.width();
    // Outer size of each item by its own non-auto margins (auto margins take free space
    // later; block layout may already have resolved them to something large).
    let outer: Vec<(f32, f32, f32, f32, f32, f32)> = ordered
        .iter()
        .map(|&i| {
            let c = &lbox.children[i];
            let bb = c.dimensions.border_box();
            let m = |l: &Length| match l {
                Length::Auto => 0.0,
                l => length_to_px_or_pct(l, container_w),
            };
            let (mt, mb, ml, mr) = c.effective_style(style_tree).map_or(
                (c.dimensions.margin.top, c.dimensions.margin.bottom, c.dimensions.margin.left, c.dimensions.margin.right),
                |cs| (m(&cs.margin_top), m(&cs.margin_bottom), m(&cs.margin_left), m(&cs.margin_right).max(0.0)),
            );
            (bb.width(), bb.height(), mt, mb, ml, mr)
        })
        .collect();
    let heights: Vec<f32> = outer.iter().map(|o| o.1 + o.2 + o.3).collect();
    let greedy = |limit: f32| -> Vec<std::ops::Range<usize>> {
        let mut lines = Vec::new();
        let (mut start, mut acc) = (0usize, 0.0f32);
        for (k, &h) in heights.iter().enumerate() {
            let need = if k == start { h } else { acc + row_gap + h };
            if k > start && need > limit + 0.5 {
                lines.push(start..k);
                start = k;
                acc = h;
            } else {
                acc = need;
            }
        }
        if start < heights.len() {
            lines.push(start..heights.len());
        }
        lines
    };
    let mut lines = greedy(avail);
    if balance && lines.len() > 1 {
        // The shortest limit that still needs no more lines (CSS Flexbox 2 `balance`).
        let target = lines.len();
        let (mut lo, mut hi) = (heights.iter().cloned().fold(0.0f32, f32::max), avail);
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if greedy(mid).len() <= target { hi = mid } else { lo = mid }
        }
        lines = greedy(hi);
    }
    let origin_x = lbox.dimensions.content.x();
    let origin_y = lbox.dimensions.content.y();
    // Cross size of each line: the widest item by its own margins.
    let line_widths: Vec<f32> = lines
        .iter()
        .map(|line| line.clone().map(|k| outer[k].0 + outer[k].4 + outer[k].5).fold(0.0f32, f32::max))
        .collect();
    // align-content across the lines (CSS Flexbox §9.4 step 15 / §8.4): `normal` and
    // `stretch` grow every line equally.
    let n_lines = lines.len();
    let used_cross: f32 = line_widths.iter().sum::<f32>() + col_gap * n_lines.saturating_sub(1) as f32;
    let free_cross = (container_w - used_cross).max(0.0);
    let nl = n_lines as f32;
    let (cross_start, cross_between, cross_grow) = if free_cross <= 0.5 || n_lines == 0 {
        (0.0, 0.0, 0.0)
    } else if style.align_content_center {
        (free_cross * 0.5, 0.0, 0.0)
    } else if style.align_content_end {
        (free_cross, 0.0, 0.0)
    } else if style.align_content_space_between {
        (0.0, if n_lines > 1 { free_cross / (nl - 1.0) } else { 0.0 }, 0.0)
    } else if style.align_content_space_around {
        (free_cross / nl * 0.5, free_cross / nl, 0.0)
    } else if style.align_content_space_evenly {
        (free_cross / (nl + 1.0), free_cross / (nl + 1.0), 0.0)
    } else if style.align_content_start {
        (0.0, 0.0, 0.0)
    } else {
        (0.0, 0.0, free_cross / nl)
    };
    let mut x = origin_x + cross_start;
    for (li, line) in lines.into_iter().enumerate() {
        // Main axis: auto margins first, then justify-content.
        let used_main: f32 = line.clone().map(|k| heights[k]).sum::<f32>()
            + row_gap * line.len().saturating_sub(1) as f32;
        let free_main = (avail - used_main).max(0.0);
        let autos: Vec<(bool, bool)> = line
            .clone()
            .map(|k| {
                lbox.children[ordered[k]]
                    .effective_style(style_tree)
                    .map_or((false, false), |cs| {
                        (cs.margin_top == Length::Auto, cs.margin_bottom == Length::Auto)
                    })
            })
            .collect();
        let autos_x: Vec<bool> = line
            .clone()
            .map(|k| {
                lbox.children[ordered[k]]
                    .effective_style(style_tree)
                    .is_some_and(|cs| cs.margin_left == Length::Auto && cs.margin_right != Length::Auto)
            })
            .collect();
        let auto_slots: usize = autos.iter().map(|&(t, b)| t as usize + b as usize).sum();
        let n = line.len();
        let (main_start, main_between) = if auto_slots > 0 || free_main <= 0.0 {
            (0.0, 0.0)
        } else if style.justify_center {
            (free_main * 0.5, 0.0)
        } else if style.justify_end {
            (free_main, 0.0)
        } else if style.justify_space_between && n > 1 {
            (0.0, free_main / (n - 1) as f32)
        } else if style.justify_space_around {
            let slot = free_main / n as f32;
            (slot * 0.5, slot)
        } else if style.justify_space_evenly {
            let slot = free_main / (n + 1) as f32;
            (slot, slot)
        } else {
            (0.0, 0.0)
        };
        let unit = if auto_slots > 0 { free_main / auto_slots as f32 } else { 0.0 };
        let mut y = origin_y + main_start;
        for (pos, k) in line.enumerate() {
            let (auto_t, auto_b) = autos[pos];
            if auto_t {
                y += unit;
            }
            let (bw, bh, mt, mbot, ml, mr) = outer[k];
            let auto_l = autos_x[pos];
            let child = &mut lbox.children[ordered[k]];
            let bb = child.dimensions.border_box();
            // Cross-axis auto margin (left) pushes the item to the line's end.
            let cross_off = if auto_l { (line_widths[li] + cross_grow - bw - mr).max(ml) } else { ml };
            let (dx, dy) = (x + cross_off - bb.x(), y + mt - bb.y());
            if dx.abs() > 0.05 || dy.abs() > 0.05 {
                translate_layout_box(child, dx, dy);
            }
            y += mt + bh + mbot + row_gap + main_between;
            if auto_b {
                y += unit;
            }
        }
        x += line_widths[li] + cross_grow + col_gap + cross_between;
    }
}

/// CSS Flexbox §9.7 on a single-line column whose items overflow `avail`: build each item's
/// flex base size and §4.5 automatic minimum from its laid-out box, resolve the lengths,
/// lay the changed items out again at their new heights and restack the column. Returns
/// false when nothing could change (every item is inflexible), so the caller goes on.
fn resolve_column_flex(
    lbox: &mut LayoutBox,
    ordered: &[usize],
    avail: f32,
    gap: f32,
    container_w: f32,
    style_tree: &StyleTree,
) -> bool {
    let mut items: Vec<FlexItem> = Vec::with_capacity(ordered.len());
    for &idx in ordered {
        let child = &lbox.children[idx];
        let d = &child.dimensions;
        let bb_h = d.border_box().height();
        let (mt, mb) = (d.margin.top, d.margin.bottom);
        let frozen_item = |h: f32| FlexItem {
            idx, ml: mt, mr: mb, auto_ml: false, auto_mr: false,
            base: h, hyp: h, min: h, max: h, grow: 0.0, shrink: 0.0,
            target: h, frozen: true, text: true,
        };
        let is_text = child.text_content.is_some() && child.children.is_empty() && !child.is_replaced();
        let Some(cs) = child.effective_style(style_tree).filter(|_| !is_text) else {
            items.push(frozen_item(bb_h));
            continue;
        };
        let chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
        let to_border = |v: f32| if cs.box_sizing_border_box { v.max(chrome) } else { v.max(0.0) + chrome };
        let specified = resolve_optional_length(&cs.height, avail).map(to_border);
        // `flex-basis: auto` takes the item's fixed `height` (§9.2 3B); otherwise the
        // laid-out height (which min-height may already have raised) stands in. A
        // percentage height against an indefinite column is treated as auto.
        let base = resolve_optional_length(&cs.flex_basis, avail).map(to_border).or(specified.filter(|_| matches!(cs.height, Length::Px(_)))).unwrap_or(bb_h);
        let max = resolve_optional_length(&cs.max_height, avail).map(to_border).unwrap_or(f32::INFINITY);
        // The item's content height: its laid-out height when that was auto, otherwise
        // what its children take up (stacked, for a column flex container whose
        // justify-content may have moved them).
        let content_h = || -> f32 {
            // A box laid out at a forced height (its flex-basis) no longer shows its
            // content height directly: measure its children instead.
            if (specified.is_none() && child.forced_height.is_none()) || child.is_replaced() {
                return bb_h;
            }
            let kids = child.children.iter().filter(|c| !c.is_out_of_flow());
            let column = cs.flex_direction_column
                && matches!(child.display_mode, Display::Flex | Display::InlineFlex)
                && !cs.is_grid;
            let extent = if column {
                kids.map(|c| c.dimensions.margin_box().height()).sum::<f32>()
            } else {
                let top = d.content.y();
                kids.map(|c| c.dimensions.margin_box().bottom() - top).fold(0.0f32, f32::max)
            };
            extent + chrome
        };
        let min = if cs.min_height_content {
            content_h()
        } else {
            match resolve_optional_length(&cs.min_height, avail) {
                Some(m) => to_border(m),
                None if cs.is_scroll_container() => chrome,
                // Content-based minimum (§4.5): the content height, capped by a
                // specified height.
                None => content_h().min(specified.unwrap_or(f32::INFINITY)).min(max),
            }
        };
        let hyp = base.min(max).max(min);
        items.push(FlexItem {
            idx, ml: mt, mr: mb, auto_ml: false, auto_mr: false, base, hyp, min, max,
            grow: cs.flex_grow.max(0.0),
            shrink: if cs.flex_shrink_zero { 0.0 } else { cs.flex_shrink.max(0.0) },
            target: hyp, frozen: false, text: false,
        });
    }
    let gaps = gap * ordered.len().saturating_sub(1) as f32;
    let line: Vec<usize> = (0..items.len()).collect();
    resolve_flexible_lengths(&mut items, &line, (avail - gaps).max(0.0));
    let changed = items.iter().any(|it| {
        (it.target - lbox.children[it.idx].dimensions.border_box().height()).abs() > 0.5
    });
    if !changed {
        return false;
    }
    let mut shift = 0.0f32;
    for it in &items {
        let child = &mut lbox.children[it.idx];
        if shift.abs() > 0.05 {
            translate_layout_box(child, 0.0, shift);
        }
        let old_h = child.dimensions.border_box().height();
        let target = it.target.max(0.0);
        if (target - old_h).abs() > 0.5 {
            set_column_item_height(child, target, container_w, style_tree);
            shift += child.dimensions.border_box().height() - old_h;
        }
    }
    true
}

/// Lays a column item out again with a forced border-box height (or, past the depth
/// guard, just resizes its content box).
fn set_column_item_height(child: &mut LayoutBox, target: f32, container_w: f32, style_tree: &StyleTree) {
    let bb = child.dimensions.border_box();
    let depth = STRETCH_DEPTH.with(|c| c.get());
    if depth < 4 && !child.is_replaced() {
        let ml = child.dimensions.margin.left;
        let mt = child.dimensions.margin.top;
        child.forced_width = Some(bb.width());
        child.forced_height = Some(target);
        let cb = Dimensions {
            content: Rect::new(bb.x() - ml, bb.y() - mt, container_w, 0.0),
            ..Default::default()
        };
        STRETCH_DEPTH.with(|c| c.set(depth + 1));
        child.layout_block(&cb, style_tree);
        STRETCH_DEPTH.with(|c| c.set(depth));
    } else {
        let d = &mut child.dimensions;
        let chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
        d.content.size.height = (target - chrome).max(0.0);
    }
}

/// The border-box height a definite `flex-basis` gives a column item, or `None` when its
/// basis is `auto`/`content` (its laid-out height is then already its base size).
fn column_basis_height(child: &LayoutBox, container_h: f32, style_tree: &StyleTree) -> Option<f32> {
    if child.text_content.is_some() || child.is_replaced() {
        return None;
    }
    let cs = child.effective_style(style_tree)?;
    let basis = match &cs.flex_basis {
        Length::Px(p) => *p,
        Length::Percent(_) | Length::Calc(_) if container_h > 0.0 => {
            resolve_optional_length(&cs.flex_basis, container_h)?
        }
        _ => return None,
    }
    .max(0.0);
    let d = &child.dimensions;
    let chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
    let to_border = |h: f32| if cs.box_sizing_border_box { h.max(chrome) } else { h + chrome };
    let mut target = to_border(basis);
    let px = |l: &Length| match l {
        Length::Px(p) => Some(*p),
        Length::Percent(_) | Length::Calc(_) if container_h > 0.0 => resolve_optional_length(l, container_h),
        _ => None,
    };
    if let Some(mx) = px(&cs.max_height) {
        target = target.min(to_border(mx));
    } else if cs.max_height_content && cs.height == Length::Auto {
        target = target.min(d.border_box().height());
    }
    let min = match px(&cs.min_height) {
        Some(mn) => to_border(mn),
        None if cs.min_height_content => d.border_box().height(),
        // min-height: auto (§4.5): the content size, capped by a definite height, for a
        // box that does not scroll.
        None if !cs.is_scroll_container() && !cs.overflow_hidden => match px(&cs.height) {
            None => d.border_box().height(),
            Some(h) => {
                let top = d.content.y();
                let extent = child
                    .children
                    .iter()
                    .filter(|c| !c.is_out_of_flow())
                    .map(|c| c.dimensions.margin_box().bottom() - top)
                    .fold(0.0f32, f32::max);
                to_border(h).min(extent + chrome)
            }
        },
        None => 0.0,
    };
    Some(target.max(min))
}

fn grow_column_item(child: &mut LayoutBox, extra: f32, container_w: f32, style_tree: &StyleTree) {
    let bb = child.dimensions.border_box();
    let target = bb.height() + extra;
    let relayout = matches!(child.display_mode, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
        || has_percent_height_child(child, style_tree);
    let depth = STRETCH_DEPTH.with(|c| c.get());
    if relayout && depth < 4 {
        let ml = child.dimensions.margin.left;
        let mt = child.dimensions.margin.top;
        child.forced_width = Some(bb.width());
        child.forced_height = Some(target);
        let cb = Dimensions {
            content: Rect::new(bb.x() - ml, bb.y() - mt, container_w, 0.0),
            ..Default::default()
        };
        STRETCH_DEPTH.with(|c| c.set(depth + 1));
        child.layout_block(&cb, style_tree);
        STRETCH_DEPTH.with(|c| c.set(depth));
    } else {
        child.dimensions.content.size.height += extra;
    }
}

thread_local! {
    static STRETCH_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// `align-self: stretch`: the item's border box fills the line's cross size. Items whose
/// own content placement depends on their height (a flex or grid container) are laid out
/// again at the new height; others just grow, which keeps deep trees linear.
fn stretch_item(
    child: &mut LayoutBox,
    cs: &ComputedValues,
    outer_target: f32,
    container_w: f32,
    cb_h: f32,
    style_tree: &StyleTree,
) {
    let d = &child.dimensions;
    let mut bh = outer_target - d.margin.top - d.margin.bottom;
    let v_chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
    if let Some(mh) = resolve_optional_length(&cs.max_height, 0.0).filter(|_| matches!(cs.max_height, Length::Px(_))) {
        let mh_b = if cs.box_sizing_border_box { mh } else { mh + v_chrome };
        bh = bh.min(mh_b);
    }
    let cur = d.border_box().height();
    if bh <= cur + 0.5 {
        return;
    }
    let depends_on_height = (matches!(child.display_mode, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
        && (cs.flex_direction_column || cs.align_center || cs.align_end || cs.is_grid))
        // A stretched item's height is definite (CSS Flexbox §9.8), so children sized in
        // percentages of it must be laid out again against it.
        || has_percent_height_child(child, style_tree);
    let depth = STRETCH_DEPTH.with(|c| c.get());
    if depends_on_height && depth < 4 {
        let bb = child.dimensions.border_box();
        let ml = child.dimensions.margin.left;
        let mt = child.dimensions.margin.top;
        child.forced_width = Some(bb.width());
        child.forced_height = Some(bh);
        let cb = Dimensions {
            content: Rect::new(bb.x() - ml, bb.y() - mt, container_w, cb_h),
            ..Default::default()
        };
        STRETCH_DEPTH.with(|c| c.set(depth + 1));
        child.layout_block(&cb, style_tree);
        STRETCH_DEPTH.with(|c| c.set(depth));
    } else {
        child.dimensions.content.size.height = (bh - v_chrome).max(0.0);
    }
}

/// Whether an in-flow child of `b` sizes or offsets itself by a percentage of `b`'s height.
fn has_percent_height_child(b: &LayoutBox, style_tree: &StyleTree) -> bool {
    let pct = |l: &Length| match l {
        Length::Percent(_) => true,
        Length::Calc(c) => c.args.iter().any(|&(_, p)| p != 0.0),
        _ => false,
    };
    b.children.iter().filter(|c| !c.is_out_of_flow()).any(|c| {
        c.node_id().and_then(|id| style_tree.get_style(id)).is_some_and(|s| {
            pct(&s.height)
                || pct(&s.min_height)
                || pct(&s.max_height)
                || (s.position == nirvana_style::values::Position::Relative && (pct(&s.top) || pct(&s.bottom)))
        })
    })
}

thread_local! {
    /// When set, text runs are measured without the 2px safety pad, for callers (table
    /// columns) that need a line's exact width.
    pub(crate) static EXACT_TEXT_ESTIMATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// How deep `estimate_flex_item_natural_width` is in its own recursion.
    static NATURAL_WIDTH_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether a length depends on its containing block's width (a percentage, or a `calc()`
/// with one).
fn percent_dependent(len: &Length) -> bool {
    match len {
        Length::Percent(_) => true,
        Length::Calc(c) => (c.resolve(0.0) - c.resolve(1000.0)).abs() > 0.01,
        _ => false,
    }
}

pub(crate) fn estimate_flex_item_natural_width(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
    max_w: f32,
) -> f32 {
    // A box nested inside the one being measured has a percentage width that resolves
    // against the size being found, so for this measure it acts as `auto` (CSS Sizing 3
    // §5.2.1): GitHub's `width: 100%` branch button inside a content-sized flex row is as
    // wide as its label, not the whole row. The item measured itself resolves its
    // percentage against its definite container, as before.
    struct Depth;
    impl Drop for Depth {
        fn drop(&mut self) {
            NATURAL_WIDTH_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    let nested = NATURAL_WIDTH_DEPTH.with(|d| {
        let v = d.get();
        d.set(v + 1);
        v > 0
    });
    let _depth = Depth;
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
        if let Some(bw) = resolve_optional_length(&style.flex_basis, max_w)
            .filter(|&v| v > 0.5)
            .filter(|_| !(nested && percent_dependent(&style.flex_basis)))
        {
            let total = if style.box_sizing_border_box { bw + ml + mr } else { bw + h_chrome };
            return total.max(auto_min_content).min(max_w);
        }
        if let Some(ew) = resolve_optional_length(&style.width, max_w)
            .filter(|&v| v > 0.5)
            .filter(|_| !(nested && percent_dependent(&style.width)))
        {
            let total = if style.box_sizing_border_box { ew + ml + mr } else { ew + h_chrome };
            return total.max(auto_min_content).min(max_w);
        }
    }

    // Inline-size containment: the contents do not count toward the width.
    if style_opt.is_some()
        && style.inline_size_contained()
        && lbox.display_mode.takes_size_containment()
    {
        // `min-width` / `max-width` still apply to the empty-looking box.
        let mut inner = style.contain_intrinsic_width.unwrap_or(0.0);
        if let Some(lo) = resolve_optional_length(&style.min_width, max_w) {
            let lo = if style.box_sizing_border_box { lo - (h_chrome - ml - mr) } else { lo };
            inner = inner.max(lo);
        }
        if let Some(hi) = resolve_optional_length(&style.max_width, max_w) {
            let hi = if style.box_sizing_border_box { hi - (h_chrome - ml - mr) } else { hi };
            inner = inner.min(hi.max(0.0));
        }
        return (inner.max(0.0) + h_chrome).min(max_w);
    }

    // An auto-width table is as wide as its columns want (CSS 2.1 §17.5.2.2).
    if lbox.display_mode == nirvana_style::values::Display::Table && !lbox.children.is_empty() {
        let t = crate::table::table_intrinsic_width(lbox, max_w, style_tree);
        return (t.max_content + h_chrome).min(max_w);
    }

    if let Some(intr) = lbox.intrinsic_size {
        let w = if let Some(eh) = resolve_optional_length(&style.height, max_w).filter(|&h| h > 0.5)
            && let Some(r) = lbox.natural_ratio()
        {
            eh * r
        } else {
            intr.width
        };
        return (w + h_chrome).min(max_w);
    }

    if let Some(ref text) = lbox.text_content
        && lbox.children.is_empty()
    {
        let trimmed = text.trim_matches(is_css_space);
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
        ) + crate::block_flow_text::word_spacing_extra(&transformed, style.word_spacing);
        if EXACT_TEXT_ESTIMATE.with(|c| c.get()) {
            // Exact: the spaces around the run are part of the line; the caller drops the
            // ones at the very start and end of the line.
            let sp = nirvana_font::measure_run(&style.font, " ", style.font_size, style.letter_spacing);
            let edges = u8::from(text.starts_with(is_css_space)) + u8::from(text.ends_with(is_css_space));
            return (tw + sp * f32::from(edges) + h_chrome).min(max_w);
        }
        return (tw + 2.0 + h_chrome).min(max_w);
    }

    // A grid whose columns all have fixed sizes is as wide as they are, with or without
    // items (CSS Grid §12: fixed tracks don't depend on content).
    if (lbox.display_mode.is_grid() || style.is_grid)
        && style.grid_auto_fit_min <= 0.0
        && !style.grid_tracks.is_empty()
        && style.grid_tracks.iter().all(|t| matches!(t, nirvana_style::values::GridTrack::Px(_)))
    {
        let tracks: f32 = style
            .grid_tracks
            .iter()
            .map(|t| if let nirvana_style::values::GridTrack::Px(w) = t { *w } else { 0.0 })
            .sum();
        let gaps = style.column_gap.max(0.0) * (style.grid_tracks.len() - 1) as f32;
        return (tracks + gaps + h_chrome).min(max_w);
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
            let c_has_size = c.pseudo_style().or_else(|| c.node_id().and_then(|id| style_tree.get_style(id))).is_some_and(|cs| {
                !matches!(cs.width, Length::Auto)
                    || cs.padding_left != Length::Px(0.0)
                    || cs.padding_right != Length::Px(0.0)
                    || cs.border_left_width > 0.0
                    || cs.border_right_width > 0.0
            });
            if !c_has_size
                && c.children.is_empty()
                && !c.is_replaced()
                && c.text_content.as_deref().is_some_and(is_css_blank)
            {
                continue;
            }
            sum += estimate_flex_item_natural_width(c, style, style_tree, inner_max);
            count += 1;
        }
        let cg = style.column_gap;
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

    // A column flex container's items stack, even inline-level ones (they are
    // blockified as flex items), so its width is its widest item's.
    let is_flex = matches!(lbox.display_mode, Display::Flex | Display::InlineFlex);
    let all_inline = !is_flex && lbox.children_flow_inline();
    let inner_w = if all_inline {
        // Collapsible spaces at the start and end of a line, and runs of them, take no
        // room (CSS Text §4.1.2), so `<span> <b>x</b> </span>` is only as wide as `x`.
        let is_space = |c: &LayoutBox| {
            c.children.is_empty() && !c.is_replaced() && c.text_content.as_deref().is_some_and(is_css_blank)
        };
        let mut line_sum = 0.0f32;
        let mut max_line = 0.0f32;
        let mut pending_space = 0.0f32;
        let mut line_started = false;
        for c in lbox.children.iter().filter(|c| !c.is_out_of_flow()) {
            if c.is_line_break {
                max_line = max_line.max(line_sum);
                line_sum = 0.0;
                pending_space = 0.0;
                line_started = false;
                continue;
            }
            if is_space(c) {
                let preserved = matches!(
                    style.white_space,
                    nirvana_style::values::WhiteSpace::Pre | nirvana_style::values::WhiteSpace::PreWrap
                );
                if preserved {
                    line_sum += estimate_flex_item_natural_width(c, style, style_tree, inner_max);
                } else if line_started {
                    pending_space = estimate_flex_item_natural_width(c, style, style_tree, inner_max);
                }
                continue;
            }
            // A text run's own edge spaces (`<svg/> Leaflet`) take room between the items
            // of a line; the padded estimate below leaves them out, so count them here.
            let (lead_sp, trail_sp) = match &c.text_content {
                Some(t) if c.children.is_empty() && !EXACT_TEXT_ESTIMATE.with(|e| e.get()) => {
                    let cs = c.node_id().and_then(|id| style_tree.get_style(id)).unwrap_or(style);
                    let sp = nirvana_font::measure_run(&cs.font, " ", cs.font_size, cs.letter_spacing);
                    (if t.starts_with(is_css_space) { sp } else { 0.0 }, if t.ends_with(is_css_space) { sp } else { 0.0 })
                }
                _ => (0.0, 0.0),
            };
            if line_started && lead_sp > pending_space {
                pending_space = lead_sp;
            }
            line_sum += pending_space + estimate_flex_item_natural_width(c, style, style_tree, inner_max);
            pending_space = trail_sp;
            line_started = true;
        }
        max_line.max(line_sum)
    } else {
        // Max-content of a block container: each block child stands alone, but floats sit
        // beside the inline content around them, and inline runs split only by a float
        // (anonymous blocks on either side) are one line.
        let mut widest_block = 0.0f32;
        let mut line = 0.0f32;
        let mut floats = 0.0f32;
        let mut widest_line = 0.0f32;
        for c in lbox.children.iter().filter(|c| !c.is_out_of_flow()) {
            let w = estimate_flex_item_natural_width(c, style, style_tree, inner_max);
            let floated = c
                .node_id()
                .and_then(|id| style_tree.get_style(id))
                .is_some_and(|cs| cs.float_mode != nirvana_style::values::FloatMode::None);
            if floated {
                floats += w;
            } else if !is_flex && (matches!(c.box_type, crate::box_type::BoxType::AnonymousBlock) || c.is_inline_level()) {
                line += w;
            } else {
                widest_line = widest_line.max(line);
                line = 0.0;
                widest_block = widest_block.max(w);
            }
        }
        widest_line = widest_line.max(line);
        widest_block.max(widest_line + floats)
    };

    (inner_w + h_chrome).min(max_w)
}

/// Estimates the widest unbreakable word, `nowrap` run, or replaced child width inside a
/// flex item (W3C CSS Flexbox §4.5 automatic `min-width: auto` floor).
pub(crate) fn estimate_min_word_width(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
) -> f32 {
    estimate_min_word_width_inner(lbox, parent_style, style_tree, false, false)
}

pub(crate) fn estimate_grid_min_content_width(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
) -> f32 {
    estimate_min_word_width_inner(lbox, parent_style, style_tree, false, true)
}

fn estimate_min_word_width_inner(
    lbox: &LayoutBox,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
    in_nowrap: bool,
    honor_px_width: bool,
) -> f32 {
    let style = lbox
        .pseudo_style()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id)))
        .unwrap_or(parent_style);
    let nowrap = in_nowrap || style.white_space == nirvana_style::values::WhiteSpace::Nowrap;
    // CSS Sizing: a definite pixel width on a non-replaced box establishes at least that
    // intrinsic width unless clipped by `overflow: hidden`.
    let specified = match style.width {
        Length::Px(w) if w >= 0.0 => Some(w),
        _ => None,
    };
    // Inline-size containment: the min-content width ignores the contents.
    if style.inline_size_contained() && lbox.display_mode.takes_size_containment() && lbox.node_id().is_some() {
        let chrome = resolve_px_nonneg(&style.padding_left, 0.0)
            + resolve_px_nonneg(&style.padding_right, 0.0)
            + style.border_left_width.max(0.0)
            + style.border_right_width.max(0.0);
        let contained = style.contain_intrinsic_width.unwrap_or(0.0) + chrome;
        return if honor_px_width { specified.map_or(contained, |w| w.max(contained)) } else { contained };
    }
    if let Some(ref txt) = lbox.text_content
        && lbox.children.is_empty()
    {
        if is_css_blank(txt) {
            if honor_px_width || lbox.pseudo_style().is_some() {
                return specified.unwrap_or(0.0);
            }
            return 0.0;
        }
        if nowrap {
            let norm: String = txt.split(is_css_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
            let w = nirvana_font::measure_run(
                &style.font,
                &norm,
                style.font_size,
                style.letter_spacing,
            );
            return w.min(260.0);
        }
        let mut widest = 0.0f32;
        for word in txt.split(is_css_space).filter(|w| !w.is_empty()) {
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
    if style.overflow_hidden && let Some(w) = specified {
        return w;
    }
    if lbox.no_natural_width {
        return specified.unwrap_or(0.0).min(220.0);
    }
    if let Some(intr) = lbox.intrinsic_size {
        // CSS Sizing 3 §5.2.2: a replaced box sized in percentages is compressible, so it
        // adds nothing to the min-content width of the boxes around it (a `width: 100%`
        // input in a `1fr 1fr` form row must not widen its column).
        if matches!(style.width, Length::Percent(_)) || matches!(style.max_width, Length::Percent(_)) {
            return 0.0;
        }
        // A replaced element's min-content width is its used width, not its natural size:
        // a 256px icon styled `width: 18px` contributes 18px.
        let used = specified.unwrap_or(match style.height {
            Length::Px(h) if h > 0.5 && let Some(r) = lbox.natural_ratio() => h * r,
            _ => intr.width,
        });
        return used.min(220.0);
    }
    let mut best = 0.0f32;
    let mut nowrap_line = 0.0f32;
    for child in &lbox.children {
        if child.is_out_of_flow() {
            continue;
        }
        let cstyle = child
            .pseudo_style()
            .or_else(|| child.node_id().and_then(|id| style_tree.get_style(id)))
            .unwrap_or(style);
        let c_chrome = if child.text_content.is_some() && child.children.is_empty() {
            0.0
        } else {
            resolve_px_nonneg(&cstyle.padding_left, 0.0)
                + resolve_px_nonneg(&cstyle.padding_right, 0.0)
                + cstyle.border_left_width.max(0.0)
                + cstyle.border_right_width.max(0.0)
        };
        let mut cw = if cstyle.overflow_hidden && matches!(cstyle.width, Length::Px(_)) {
            if let Length::Px(w) = cstyle.width {
                if cstyle.box_sizing_border_box { w.max(c_chrome) } else { w.max(0.0) + c_chrome }
            } else {
                0.0
            }
        } else {
            let inner = estimate_min_word_width_inner(child, style, style_tree, nowrap, honor_px_width);
            let box_w = if let Length::Px(w) = cstyle.width {
                let border_w = if cstyle.box_sizing_border_box {
                    w.max(c_chrome)
                } else {
                    w.max(0.0) + c_chrome
                };
                if honor_px_width || child.pseudo_style().is_some() {
                    if cstyle.overflow_hidden { border_w } else { (inner + c_chrome).max(border_w) }
                } else {
                    (inner + c_chrome).min(border_w)
                }
            } else {
                inner + c_chrome
            };
            if let Length::Px(mw) = cstyle.min_width {
                box_w.max(if cstyle.box_sizing_border_box { mw.max(c_chrome) } else { mw.max(0.0) + c_chrome })
            } else {
                box_w
            }
        };
        if let Length::Px(mxw) = cstyle.max_width {
            cw = cw.min(mxw.max(0.0));
        }
        // A min-content contribution is the child's margin box (CSS Sizing 3 §5.1): fixed
        // margins beside a fixed-width child widen its parent's minimum too.
        // Internal table boxes have no margins (CSS 2.1 §17.2).
        if honor_px_width
            && !(child.text_content.is_some() && child.children.is_empty())
            && !matches!(child.display_mode, Display::TableRowGroup | Display::TableRow | Display::TableCell)
        {
            let m = |l: &Length| if let Length::Px(v) = l { v.max(0.0) } else { 0.0 };
            cw += m(&cstyle.margin_left) + m(&cstyle.margin_right);
        }
        if nowrap && child.is_inline_level() {
            nowrap_line += cw;
            best = best.max(nowrap_line);
        } else {
            nowrap_line = 0.0;
            if cw > best {
                best = cw;
            }
        }
    }
    match specified {
        Some(w) => {
            if honor_px_width || lbox.pseudo_style().is_some() {
                if style.overflow_hidden { w } else { best.max(w) }
            } else {
                best.min(w)
            }
        }
        None => best,
    }
}
