//! CSS Positioning (`relative`, `absolute`, `fixed`, `sticky`) containing-block layout
//! and root fixed-header clearance.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::length::{resolve_optional_length, translate_layout_box};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{AlignSelf, ComputedValues, Display, Length, Position};

fn establishes_abs_cb(lbox: &LayoutBox, style_tree: &StyleTree) -> bool {
    if !matches!(lbox.position_mode, Position::Static) {
        return true;
    }
    lbox.effective_style(style_tree)
        .is_some_and(|s| !s.transform.is_identity() || !s.transform_ops.is_empty())
}

fn establishes_fixed_cb(lbox: &LayoutBox, style_tree: &StyleTree) -> bool {
    lbox.effective_style(style_tree)
        .is_some_and(|s| !s.transform.is_identity() || !s.transform_ops.is_empty())
}

/// Resolves every out-of-flow (`position: absolute` or `fixed`) box in CSS 2.1 §10.1 order
/// against its nearest ancestor containing block (`position != static` or `transform != none`
/// for `absolute`; viewport or `transform != none` for `fixed`).
pub(crate) fn layout_all_out_of_flow(
    lbox: &mut LayoutBox,
    abs_cb: &Dimensions,
    fixed_cb: &Dimensions,
    style_tree: &StyleTree,
) {
    let next_abs = if establishes_abs_cb(lbox, style_tree) {
        Dimensions {
            content: lbox.dimensions.padding_box(),
            ..Default::default()
        }
    } else {
        *abs_cb
    };
    let next_fixed = if establishes_fixed_cb(lbox, style_tree) {
        Dimensions {
            content: lbox.dimensions.padding_box(),
            ..Default::default()
        }
    } else {
        *fixed_cb
    };
    let parent_flex: Option<(Rect, ComputedValues)> = lbox
        .effective_style(style_tree)
        .filter(|s| matches!(s.display, Display::Flex | Display::InlineFlex))
        .map(|s| (lbox.dimensions.content, s.clone()));
    // A positioned grid container is the containing block of its absolute children, and
    // for one that names grid lines it is the grid area between them.
    let grid = lbox
        .grid_tracks
        .as_deref()
        .filter(|_| establishes_abs_cb(lbox, style_tree))
        .and_then(|t| {
            let style = lbox.effective_style(style_tree)?.clone();
            Some((t.clone(), lbox.dimensions.content.origin, lbox.dimensions.padding_box(), style))
        });
    let mut children = std::mem::take(&mut lbox.children);
    for child in &mut children {
        if child.is_out_of_flow() {
            let area = match (&grid, child.position_mode) {
                (Some((tracks, origin, padding, grid_style)), Position::Absolute) => child
                    .effective_style(style_tree)
                    .and_then(|s| grid_area_rect(tracks, *origin, *padding, grid_style, s)),
                _ => None,
            };
            let area_cb;
            let cb = if let Some(rect) = area {
                child.dimensions.content.origin = Point::new(rect.x(), rect.y());
                area_cb = Dimensions { content: rect, ..Default::default() };
                &area_cb
            } else if child.position_mode == Position::Fixed {
                &next_fixed
            } else {
                &next_abs
            };
            let pf = parent_flex.as_ref().map(|(r, s)| (*r, s));
            layout_out_of_flow_child(child, cb, pf, style_tree);
            if let Some(rect) = area {
                align_in_grid_area(child, rect, style_tree);
            }
            // Recurse into the newly laid-out positioned element's own subtree.
            let child_abs = Dimensions {
                content: child.dimensions.padding_box(),
                ..Default::default()
            };
            let child_fixed = if establishes_fixed_cb(child, style_tree) {
                child_abs
            } else {
                next_fixed
            };
            layout_all_out_of_flow(child, &child_abs, &child_fixed, style_tree);
        } else {
            layout_all_out_of_flow(child, &next_abs, &next_fixed, style_tree);
        }
    }
    lbox.children = children;
}

/// CSS Grid 1 §9.1 with Box Alignment 3 §6: an absolutely positioned grid child whose insets
/// are both `auto` in an axis is placed in its grid area by `justify-self` / `align-self`
/// (`center`, `end`; a `safe` one that doesn't fit stays at the start).
fn align_in_grid_area(child: &mut LayoutBox, area: Rect, style_tree: &StyleTree) {
    let Some(s) = child.effective_style(style_tree).cloned() else {
        return;
    };
    let bb = child.dimensions.margin_box();
    let offset = |align: AlignSelf, safe: bool, room: f32| {
        let room = if safe { room.max(0.0) } else { room };
        match align {
            AlignSelf::Center => room * 0.5,
            AlignSelf::End => room,
            _ => 0.0,
        }
    };
    let dx = if s.left == Length::Auto && s.right == Length::Auto {
        offset(s.justify_self, s.justify_self_safe, area.width() - bb.width()) + area.x() - bb.x()
    } else {
        0.0
    };
    let dy = if s.top == Length::Auto && s.bottom == Length::Auto {
        offset(s.align_self, s.align_self_safe, area.height() - bb.height()) + area.y() - bb.y()
    } else {
        0.0
    };
    if dx.abs() > 0.01 || dy.abs() > 0.01 {
        translate_layout_box(child, dx, dy);
    }
}

/// The grid area an absolutely positioned grid child names with `grid-row` and
/// `grid-column` (CSS Grid 1 §9.1): the edges of the tracks its lines bound. A line that is
/// `auto` or lies outside the grid stands for the padding edge. `None` when it names no
/// line at all, so the grid's padding box is its containing block as usual.
fn grid_area_rect(
    t: &crate::box_type::GridTracks,
    origin: Point,
    padding: Rect,
    grid: &ComputedValues,
    s: &ComputedValues,
) -> Option<Rect> {
    let (row_start, row_end, col_start, col_end) = crate::grid::item_lines(grid, s);
    if col_start.is_none() && col_end.is_none() && row_start.is_none() && row_end.is_none() {
        return None;
    }
    // Line number (1-based, negative from the explicit end) to a 0-based line index.
    let index = |line: Option<i16>, explicit: usize| -> Option<i64> {
        let l = i64::from(line?);
        match l {
            0 => None,
            l if l > 0 => Some(l - 1),
            l => Some(explicit as i64 + 1 + l),
        }
    };
    let axis = |tracks: &[(f32, f32)], explicit: usize, start: Option<i16>, end: Option<i16>, span: usize, pad0: f32, pad1: f32| {
        let n = tracks.len() as i64;
        let (mut a, mut b) = (index(start, explicit), index(end, explicit));
        let span = span.max(1) as i64;
        match (a, b) {
            (Some(x), None) if end.is_none() && start.is_some() => b = Some(x + span),
            (None, Some(y)) if start.is_none() && end.is_some() => a = Some(y - span),
            _ => {}
        }
        let edge_start = |i: Option<i64>| match i {
            Some(i) if (0..n).contains(&i) => tracks[i as usize].0,
            Some(i) if i == n && n > 0 => tracks[n as usize - 1].1,
            _ => pad0,
        };
        let edge_end = |i: Option<i64>| match i {
            Some(i) if (1..=n).contains(&i) => tracks[i as usize - 1].1,
            Some(0) if n > 0 => tracks[0].0,
            _ => pad1,
        };
        let (x0, x1) = (edge_start(a), edge_end(b));
        (x0, x1.max(x0))
    };
    let (x0, x1) = axis(&t.cols, t.explicit_cols, col_start, col_end, s.grid_col_span, padding.x() - origin.x, padding.x() + padding.width() - origin.x);
    let (y0, y1) = axis(&t.rows, t.explicit_rows, row_start, row_end, s.grid_row_span, padding.y() - origin.y, padding.y() + padding.height() - origin.y);
    Some(Rect::new(origin.x + x0, origin.y + y0, x1 - x0, y1 - y0))
}

/// Lays out an out-of-flow (`position: absolute` or `fixed`) child against the parent's
/// final containing block (its resolved `padding_box()`), supporting `inset: 0` / `left+right`
/// and `top+bottom` stretching as well as `right`/`bottom` edge anchoring.
pub(crate) fn layout_out_of_flow_child(
    child: &mut LayoutBox,
    containing_block: &Dimensions,
    parent_flex: Option<(Rect, &ComputedValues)>,
    style_tree: &StyleTree,
) {
    let cb_rect = containing_block.content;
    let cb_w = cb_rect.width().max(0.0);
    let cb_h = cb_rect.height().max(0.0);

    let child_style = child
        .effective_style(style_tree)
        .cloned()
        .unwrap_or_default();

    // If both `left` and `right` are specified and `width: auto`, compute stretched width per CSS 2.1 §10.3.7
    let left_opt = resolve_optional_length(&child_style.left, cb_w);
    let right_opt = resolve_optional_length(&child_style.right, cb_w);
    let top_opt = resolve_optional_length(&child_style.top, cb_h);
    let bottom_opt = resolve_optional_length(&child_style.bottom, cb_h);

    let avail_w = if child_style.width == Length::Auto {
        if let (Some(l), Some(r)) = (left_opt, right_opt) {
            (cb_w - l - r).max(0.0)
        } else {
            // CSS 2.1 §10.3.7 shrink-to-fit width when at most one horizontal inset is definite.
            let used_inset = left_opt.filter(|&x| x > 0.0).unwrap_or(0.0)
                + right_opt.filter(|&x| x > 0.0).unwrap_or(0.0);
            let max_avail = if cb_w - used_inset > 24.0 { cb_w - used_inset } else { cb_w };
            let pref_w = crate::flex::estimate_flex_item_natural_width(
                child,
                &child_style,
                style_tree,
                max_avail,
            );
            let min_w = resolve_optional_length(&child_style.min_width, cb_w).unwrap_or(0.0);
            let max_w = resolve_optional_length(&child_style.max_width, cb_w).unwrap_or(f32::INFINITY);
            // Shrink-to-fit never goes below the min-content width, even when the containing
            // block is narrower (Leaflet's popups sit in a 0-wide map pane: they were 0 wide,
            // so their text wrapped a word to a line and the bubble vanished).
            let px = |l: &Length| match l {
                Length::Auto => 0.0,
                l => resolve_optional_length(l, cb_w).unwrap_or(0.0).max(0.0),
            };
            let chrome = px(&child_style.padding_left)
                + px(&child_style.padding_right)
                + child_style.border_left_width.max(0.0)
                + child_style.border_right_width.max(0.0)
                + px(&child_style.margin_left)
                + px(&child_style.margin_right);
            // Only when the preferred width was cut to the space: otherwise it already fits.
            let fit = if pref_w + 0.5 < max_avail {
                pref_w
            } else {
                let min_content = crate::flex::estimate_grid_min_content_width(child, &child_style, style_tree) + chrome;
                pref_w.max(min_content.min(max_w.max(min_w)))
            };
            fit.clamp(min_w, max_w.max(min_w))
        }
    } else {
        cb_w
    };

    let static_origin = child.dimensions.content.origin;
    let child_cb = Dimensions {
        content: Rect::new(cb_rect.x(), cb_rect.y(), avail_w, cb_h),
        ..Default::default()
    };
    // CSS 2.1 §10.6.4: with `height: auto` and both `top` and `bottom` set, the height is
    // what the insets leave, and it is definite, so percentage heights inside resolve
    // against it (app shells: `position:absolute; inset:0; display:flex`).
    let inset_height = (child_style.height == Length::Auto
        && cb_h > 0.0
        && child.forced_height.is_none()
        && !child.is_replaced())
    .then_some(())
    .and(top_opt.zip(bottom_opt))
    .map(|(t, b)| {
        let m = |l: &Length| match l {
            Length::Auto => 0.0,
            l => resolve_optional_length(l, cb_w).unwrap_or(0.0),
        };
        let mut h = (cb_h - t - b - m(&child_style.margin_top) - m(&child_style.margin_bottom)).max(0.0);
        if let Some(mx) = resolve_optional_length(&child_style.max_height, cb_h) {
            h = h.min(mx);
        }
        if let Some(mn) = resolve_optional_length(&child_style.min_height, cb_h) {
            h = h.max(mn);
        }
        h
    });
    if let Some(h) = inset_height {
        child.forced_height = Some(h);
    }
    child.layout_block(&child_cb, style_tree);
    if inset_height.is_some() {
        child.forced_height = None;
    }
    zero_unresolved_auto_margins(child, &child_style, left_opt, right_opt, top_opt, bottom_opt);

    // An absolutely positioned box always has a definite containing block, so a
    // percentage height resolves against it, even when that height is 0.
    if let Length::Percent(p) = child_style.height {
        let mut h = cb_h * p / 100.0;
        if child_style.box_sizing_border_box {
            h -= child.dimensions.padding.top
                + child.dimensions.padding.bottom
                + child.dimensions.border.top
                + child.dimensions.border.bottom;
        }
        child.dimensions.content.size.height = h.max(0.0);
    }

    // If both `top` and `bottom` are specified and `height: auto`, stretch height to span between them
    if child_style.height == Length::Auto
        && cb_h > 0.0
        && let (Some(t), Some(b)) = (top_opt, bottom_opt)
    {
        let v_chrome = child.dimensions.padding.top
            + child.dimensions.padding.bottom
            + child.dimensions.border.top
            + child.dimensions.border.bottom
            + child.dimensions.margin.top
            + child.dimensions.margin.bottom;
        let stretched_h = (cb_h - t - b - v_chrome).max(0.0);
        if stretched_h > child.dimensions.content.size.height {
            child.dimensions.content.size.height = stretched_h;
        }
    }

    // Apply `top`/`right`/`bottom`/`left` against the true containing block using the child's
    // final resolved width and height (after shrink-to-fit / percentage / top+bottom sizing).
    // CSS Flexbox §4.1: an absolutely-positioned flex child's static position is aligned as
    // if it were the sole item in its flex parent container.
    let mut effective_static = static_origin;
    if let Some((parent_rect, p_style)) = parent_flex {
        let pw = parent_rect.width().max(0.0);
        let ph = parent_rect.height().max(0.0);
        let box_w = child.dimensions.margin_box().width();
        let box_h = child.dimensions.margin_box().height();
        // `safe` alignment keeps a box that is bigger than the container at the start.
        let cross_safe = if child_style.align_self == AlignSelf::Auto {
            p_style.align_items_safe
        } else {
            child_style.align_self_safe
        };
        let main_safe = p_style.justify_content_safe;
        let cross_room = |r: f32| if cross_safe { r.max(0.0) } else { r };
        let main_room = |r: f32| if main_safe { r.max(0.0) } else { r };
        let align_c = match child_style.align_self {
            AlignSelf::Center => (true, false),
            AlignSelf::End => (false, true),
            AlignSelf::Start | AlignSelf::Stretch => (false, false),
            AlignSelf::Auto => (p_style.align_center, p_style.align_end),
        };
        let (sx, sy) = if p_style.flex_direction_column {
            let x = if align_c.0 {
                parent_rect.x() + cross_room(pw - box_w) * 0.5
            } else if align_c.1 {
                parent_rect.x() + cross_room(pw - box_w)
            } else {
                parent_rect.x()
            };
            let y = if p_style.justify_center {
                parent_rect.y() + main_room(ph - box_h) * 0.5
            } else if p_style.justify_end {
                parent_rect.y() + main_room(ph - box_h)
            } else {
                parent_rect.y()
            };
            (x, y)
        } else {
            let x = if p_style.justify_center {
                parent_rect.x() + main_room(pw - box_w) * 0.5
            } else if p_style.justify_end {
                parent_rect.x() + main_room(pw - box_w)
            } else {
                parent_rect.x()
            };
            let y = if align_c.0 {
                parent_rect.y() + cross_room(ph - box_h) * 0.5
            } else if align_c.1 {
                parent_rect.y() + cross_room(ph - box_h)
            } else {
                parent_rect.y()
            };
            (x, y)
        };
        effective_static = Point::new(sx, sy);
    }
    apply_positioned_offsets_inner(child, containing_block, &child_style, Some(effective_static));
}

/// CSS 2.1 §10.3.7 / §10.6.4: unless both opposite insets are set, an absolutely positioned
/// box's `auto` margins are 0. Block layout gave them the leftover width (pushing a
/// `margin-left: auto` box to the far right), so take that back here.
fn zero_unresolved_auto_margins(
    child: &mut LayoutBox,
    style: &ComputedValues,
    left: Option<f32>,
    right: Option<f32>,
    top: Option<f32>,
    bottom: Option<f32>,
) {
    if left.is_none() || right.is_none() {
        let mut dx = 0.0;
        if style.margin_left == Length::Auto {
            dx = -child.dimensions.margin.left;
            child.dimensions.margin.left = 0.0;
        }
        if style.margin_right == Length::Auto {
            child.dimensions.margin.right = 0.0;
        }
        if dx.abs() > 0.01 {
            translate_layout_box(child, dx, 0.0);
        }
    }
    if top.is_none() || bottom.is_none() {
        let mut dy = 0.0;
        if style.margin_top == Length::Auto {
            dy = -child.dimensions.margin.top;
            child.dimensions.margin.top = 0.0;
        }
        if style.margin_bottom == Length::Auto {
            child.dimensions.margin.bottom = 0.0;
        }
        if dy.abs() > 0.01 {
            translate_layout_box(child, 0.0, dy);
        }
    }
}

/// Applies `top`/`right`/`bottom`/`left` offsets after box geometry is computed.
pub(crate) fn apply_positioned_offsets(
    lbox: &mut LayoutBox,
    containing_block: &Dimensions,
    style: &ComputedValues,
) {
    apply_positioned_offsets_inner(lbox, containing_block, style, None);
}

/// How far `position: relative` moves a box from its place in the flow (CSS 2.1 §9.4.3):
/// `left` wins over `right`, `top` over `bottom`. `(0, 0)` for any other position. The flow
/// itself is laid out as if the box had not moved, so siblings must not see this offset.
pub(crate) fn relative_offset(style: &ComputedValues, containing_block: &Dimensions) -> (f32, f32) {
    if style.position != Position::Relative {
        return (0.0, 0.0);
    }
    let cb_w = containing_block.content.width();
    let cb_h = containing_block.content.height();
    let dx = resolve_optional_length(&style.left, cb_w)
        .or_else(|| resolve_optional_length(&style.right, cb_w).map(|r| -r))
        .unwrap_or(0.0);
    // Against an indefinite height (`cb_h` 0) a percentage inset is `auto` (CSS Position 3).
    let vertical = |len: &Length| -> Option<f32> {
        let has_pct = match len {
            Length::Percent(_) => true,
            Length::Calc(c) => c.args.iter().any(|&(_, pct)| pct != 0.0),
            _ => false,
        };
        if has_pct && cb_h <= 0.0 {
            return None;
        }
        resolve_optional_length(len, cb_h)
    };
    let dy = vertical(&style.top)
        .or_else(|| vertical(&style.bottom).map(|b| -b))
        .unwrap_or(0.0);
    (dx, dy)
}

fn apply_positioned_offsets_inner(
    lbox: &mut LayoutBox,
    containing_block: &Dimensions,
    style: &ComputedValues,
    static_origin: Option<Point>,
) {
    let cb_w = containing_block.content.width();
    let cb_h = containing_block.content.height();
    let (dx, dy) = match style.position {
        Position::Relative => relative_offset(style, containing_block),
        Position::Absolute | Position::Fixed => {
            let box_w = lbox.dimensions.margin_box().width();
            let box_h = lbox.dimensions.margin_box().height();
            let left_opt = resolve_optional_length(&style.left, cb_w);
            let right_opt = resolve_optional_length(&style.right, cb_w);
            let top_opt = resolve_optional_length(&style.top, cb_h);
            let bottom_opt = resolve_optional_length(&style.bottom, cb_h);

            // CSS 2.1 §10.3.7 / §10.6.4: when both opposite insets and auto margins are set
            // (including symmetric `top:-9999px; bottom:-9999px; margin:auto` image centering),
            // auto margins split the remaining space evenly so the box centers inside its CB.
            let dx = match (left_opt, right_opt) {
                (Some(l), Some(r))
                    if matches!(style.margin_left, Length::Auto)
                        && matches!(style.margin_right, Length::Auto) =>
                {
                    l + (cb_w - l - r - box_w) * 0.5
                }
                (Some(l), _) => l,
                (None, Some(r)) => cb_w - box_w - r,
                (None, None) => static_origin
                    .map(|p| {
                        let x = p.x - containing_block.content.x();
                        if lbox.static_from_right { x - box_w } else { x }
                    })
                    .unwrap_or(0.0),
            };
            let dy = match (top_opt, bottom_opt) {
                (Some(t), Some(b))
                    if cb_h > 0.0
                        && matches!(style.margin_top, Length::Auto)
                        && matches!(style.margin_bottom, Length::Auto) =>
                {
                    t + (cb_h - t - b - box_h) * 0.5
                }
                (Some(t), _) => t,
                (None, Some(b)) if cb_h > 0.0 => cb_h - box_h - b,
                (None, None) => static_origin
                    .map(|p| p.y - containing_block.content.y())
                    .unwrap_or(0.0),
                _ => 0.0,
            };
            (dx, dy)
        }
        Position::Static | Position::Sticky => (0.0, 0.0),
    };
    if dx.abs() > 0.1 || dy.abs() > 0.1 {
        translate_layout_box(lbox, dx, dy);
    }
}

/// Post-layout pass: if the document has a top-pinned `position: fixed` header bar
/// and normal-flow text starts underneath it, push non-fixed flow content down cleanly below the header.
pub fn apply_root_fixed_header_clearance(root: &mut LayoutBox, style_tree: &StyleTree, viewport_w: f32) {
    fn has_visible_content_or_bg(b: &LayoutBox, style_tree: &StyleTree) -> bool {
        if let Some(s) = b.node_id().and_then(|id| style_tree.get_style(id)) {
            if s.opacity <= 0.05 || s.visibility_hidden || s.offscreen_hidden {
                return false;
            }
            if s.background_color.a > 0 {
                return true;
            }
        }
        if b.intrinsic_size.is_some() {
            return true;
        }
        if b.text_runs.iter().any(|r| !r.text.trim().is_empty() && r.rect.height() > 0.0) {
            return true;
        }
        b.children.iter().any(|c| has_visible_content_or_bg(c, style_tree))
    }

    fn find_top_fixed_header_bottom(
        b: &LayoutBox,
        style_tree: &StyleTree,
        viewport_w: f32,
        max_bottom: &mut f32,
    ) {
        if b.position_mode == Position::Fixed {
            if let Some(s) = b.node_id().and_then(|id| style_tree.get_style(id))
                && (s.opacity <= 0.05 || s.visibility_hidden || s.offscreen_hidden)
            {
                return;
            }
            let bb = b.dimensions.border_box();
            if bb.y() <= 8.0
                && bb.width() >= viewport_w * 0.55
                && bb.height() >= 22.0
                && bb.height() <= 96.0
                && has_visible_content_or_bg(b, style_tree)
            {
                *max_bottom = max_bottom.max(bb.y().max(0.0) + bb.height());
            }
            return;
        }
        for c in &b.children {
            find_top_fixed_header_bottom(c, style_tree, viewport_w, max_bottom);
        }
    }

    fn find_min_non_fixed_text_y(b: &LayoutBox, min_y: &mut f32) {
        if b.position_mode == Position::Fixed {
            return;
        }
        for run in &b.text_runs {
            if !run.text.trim().is_empty() && run.rect.height() > 0.0 {
                *min_y = min_y.min(run.rect.y());
            }
        }
        for c in &b.children {
            find_min_non_fixed_text_y(c, min_y);
        }
    }

    fn contains_fixed(b: &LayoutBox) -> bool {
        if b.position_mode == Position::Fixed {
            return true;
        }
        b.children.iter().any(contains_fixed)
    }

    fn shift_non_fixed_subtrees(b: &mut LayoutBox, dy: f32) {
        if b.position_mode == Position::Fixed {
            return;
        }
        for run in &mut b.text_runs {
            run.rect.origin.y += dy;
        }
        if b.children.is_empty() {
            b.dimensions.content.origin.y += dy;
            return;
        }
        if !contains_fixed(b) {
            translate_layout_box(b, 0.0, dy);
        } else {
            b.dimensions.content.origin.y += dy;
            for c in &mut b.children {
                shift_non_fixed_subtrees(c, dy);
            }
        }
    }

    let mut header_bottom = 0.0f32;
    find_top_fixed_header_bottom(root, style_tree, viewport_w, &mut header_bottom);
    if header_bottom <= 0.0 {
        return;
    }
    let mut min_text_y = f32::INFINITY;
    find_min_non_fixed_text_y(root, &mut min_text_y);
    if min_text_y.is_finite() && min_text_y < header_bottom * 0.7 {
        let shift = (header_bottom + 8.0 - min_text_y).max(0.0);
        if shift > 2.0 {
            shift_non_fixed_subtrees(root, shift);
        }
    }
}
