//! CSS Inline formatting context: line-box cursor, atomic inline-block / inline-flex flow,
//! per-visual-line horizontal alignment, and visual bounding box collection.

use crate::block_flow_text::flow_text_node;
use crate::box_type::{BoxType, LayoutBox};
use crate::dimensions::{Dimensions, EdgeSizes};
use crate::flex::estimate_flex_item_natural_width;
use crate::length::{length_to_px_or_pct, resolve_optional_length, resolve_px_nonneg};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{ComputedValues, Display, Length, TextAlign};

pub(crate) struct InlineFlowCursor {
    /// Start of the current line: the container's left edge, or further right beside a
    /// left float.
    pub(crate) origin_x: f32,
    pub(crate) origin_y: f32,
    /// The container's content width (percentages resolve against it).
    pub(crate) max_width: f32,
    /// End of the current line: the container's right edge, or the edge of a right float.
    pub(crate) max_right: f32,
    pub(crate) cursor_x: f32,
    pub(crate) cursor_y: f32,
    pub(crate) line_height: f32,
    pub(crate) _text_align: TextAlign,
    /// The container's own edges, before floats.
    pub(crate) left0: f32,
    pub(crate) right0: f32,
    /// Expected height of a line, used to find the floats beside it.
    pub(crate) line_hint: f32,
    /// Lines that floats shortened: `(top, left, right)`, for `text-align`.
    pub(crate) bands: Vec<(f32, f32, f32)>,
    /// The block clips its content with `text-overflow: ellipsis` (CSS Overflow 3 §3.2):
    /// text inside nested inline boxes is cut with "…" at the line's end too.
    pub(crate) ellipsis: bool,
    /// The line (by its top) that already ends in an ellipsis; later text on it is hidden.
    pub(crate) ellipsis_line: Option<f32>,
    /// Font, size and letter spacing of the clipping block: the "…" is drawn in them.
    pub(crate) ellipsis_font: Option<(nirvana_font::ResolvedFont, f32, f32)>,
}

impl InlineFlowCursor {
    pub(crate) fn new(origin_x: f32, start_y: f32, max_width: f32, text_align: TextAlign) -> Self {
        let mut c = Self {
            origin_x,
            origin_y: start_y,
            max_width,
            max_right: origin_x + max_width,
            cursor_x: origin_x,
            cursor_y: start_y,
            line_height: 0.0,
            _text_align: text_align,
            left0: origin_x,
            right0: origin_x + max_width,
            line_hint: 16.0,
            bands: Vec::new(),
            ellipsis: false,
            ellipsis_line: None,
            ellipsis_font: None,
        };
        c.refresh_band(0.0);
        c
    }

    /// Sets the expected line height and re-reads the floats beside the first line.
    pub(crate) fn set_line_hint(&mut self, h: f32) {
        if h > 0.0 {
            self.line_hint = h;
        }
        if self.cursor_x <= self.origin_x + 0.01 && self.line_height == 0.0 {
            self.refresh_band(0.0);
        }
    }

    /// Puts the start and end of a new, empty line beside the floats around it.
    pub(crate) fn refresh_band(&mut self, min_h: f32) {
        let floats = crate::float_ctx::any();
        let (l, r) = if floats {
            crate::float_ctx::band(self.cursor_y, self.line_hint.max(min_h), self.left0, self.right0)
        } else {
            (self.left0, self.right0)
        };
        self.origin_x = l;
        self.max_right = r.max(l);
        self.cursor_x = l;
        if floats {
            self.bands.push((self.cursor_y, l, r.max(l)));
        }
    }

    /// Before the first item of a line goes in: when `w` does not fit beside the floats,
    /// the line moves down past them (CSS 2.1 §9.5: "the line box is shifted downward
    /// until it fits or there are no more floats"). `h` is the item's height.
    pub(crate) fn fit_first(&mut self, w: f32, h: f32) {
        if self.cursor_x > self.origin_x + 0.01 || !crate::float_ctx::any() {
            return;
        }
        let line_h = self.line_hint.max(h);
        for _ in 0..256 {
            let (l, r) = crate::float_ctx::band(self.cursor_y, line_h, self.left0, self.right0);
            if r - l >= w - 0.01 {
                if (l - self.origin_x).abs() > 0.01 || (r - self.max_right).abs() > 0.01 {
                    self.origin_x = l;
                    self.max_right = r;
                    self.cursor_x = l;
                    self.bands.push((self.cursor_y, l, r));
                }
                return;
            }
            match crate::float_ctx::next_bottom(self.cursor_y, line_h, self.left0, self.right0) {
                Some(b) => self.cursor_y = b,
                None => {
                    self.origin_x = l;
                    self.max_right = r.max(l);
                    self.cursor_x = l;
                    return;
                }
            }
        }
    }

    pub(crate) fn new_line(&mut self, min_h: f32) {
        let step = self.line_height.max(min_h);
        self.cursor_y += step;
        self.cursor_x = self.origin_x;
        self.line_height = 0.0;
        self.refresh_band(0.0);
    }

    pub(crate) fn finish_line(&mut self) {
        if self.line_height > 0.0 {
            self.cursor_y += self.line_height;
            self.cursor_x = self.origin_x;
            self.line_height = 0.0;
            self.refresh_band(0.0);
        }
    }
}

pub(crate) fn flow_inline_box(
    lbox: &mut LayoutBox,
    cursor: &mut InlineFlowCursor,
    parent_style: &ComputedValues,
    style_tree: &StyleTree,
) {
    let style = lbox
        .pseudo_style()
        .cloned()
        .or_else(|| lbox.node_id().and_then(|id| style_tree.get_style(id).cloned()))
        .unwrap_or_else(|| parent_style.clone());

    if lbox.is_line_break {
        // The break ends a line box at least one strut tall, so a line holding only a
        // `<br>` (e.g. `<div><br></div>`) still gives its block a height.
        let lh = crate::block_flow_text::used_line_height(&style);
        lbox.dimensions.content = Rect::new(cursor.cursor_x, cursor.cursor_y, 0.0, lh.max(0.0));
        cursor.new_line(lh);
        // `<br clear>` / `br { clear: … }`: the next line starts below the floats.
        let (cl, cr) = crate::block::clear_sides(style.clear);
        if cl || cr {
            let y = crate::float_ctx::clear_y(cl, cr, cursor.cursor_y);
            if y > cursor.cursor_y {
                cursor.cursor_y = y;
                cursor.refresh_band(0.0);
            }
        }
        return;
    }

    if lbox.is_out_of_flow() {
        lbox.dimensions.content.origin = Point::new(cursor.cursor_x, cursor.cursor_y);
        return;
    }

    if style.float_mode != nirvana_style::values::FloatMode::None {
        let left = style.float_mode == nirvana_style::values::FloatMode::Left;
        let (clear_l, clear_r) = crate::block::clear_sides(style.clear);
        let parent_w = cursor.max_width;
        let explicit_w =
            resolve_optional_length(&style.width, parent_w).filter(|&w| w > 0.5);
        let float_avail_w = explicit_w.unwrap_or_else(|| {
            crate::flex::estimate_flex_item_natural_width(
                lbox, parent_style, style_tree, parent_w,
            )
            .max(0.0)
            .min(parent_w)
        });
        let place_w = float_avail_w.min(parent_w.max(20.0));
        let cb_w = if explicit_w.is_some() { parent_w } else { place_w };
        let mut float_y = cursor.cursor_y;
        if clear_l || clear_r {
            float_y = crate::float_ctx::clear_y(clear_l, clear_r, float_y);
        }
        let float_cb = Dimensions {
            content: Rect::new(cursor.left0, float_y, cb_w, 0.0),
            ..Default::default()
        };
        let mark = crate::float_ctx::mark();
        lbox.layout_block(&float_cb, style_tree);
        let (rel_dx, rel_dy) = crate::position::relative_offset(&style, &float_cb);
        let mut mb = lbox.dimensions.margin_box();
        mb.origin.x -= rel_dx;
        mb.origin.y -= rel_dy;
        if cursor.cursor_x > cursor.origin_x + 0.01
            && mb.width() > (cursor.max_right - cursor.cursor_x) + 0.5
        {
            float_y = float_y.max(cursor.cursor_y + cursor.line_height);
        }
        let (fx, fy) = crate::float_ctx::place(
            left,
            mb.width(),
            mb.height(),
            float_y,
            cursor.left0,
            cursor.right0,
        );
        let (dx, dy) = (fx - mb.x(), fy - mb.y());
        if dx.abs() > 0.01 || dy.abs() > 0.01 {
            crate::length::translate_layout_box(lbox, dx, dy);
            crate::float_ctx::shift_since(mark, dx, dy);
        }
        crate::float_ctx::add(
            left,
            Rect::new(fx, fy, mb.width(), mb.height()),
            lbox.node_id().map(|id| id.raw() as u64),
        );
        if cursor.cursor_x <= cursor.origin_x + 0.01 {
            cursor.refresh_band(0.0);
        }
        return;
    }

    if lbox.is_block_level() {
        cursor.finish_line();
        let cb = Dimensions {
            content: Rect::new(cursor.left0, cursor.cursor_y, cursor.max_width, 0.0),
            ..Default::default()
        };
        lbox.layout_block(&cb, style_tree);
        cursor.cursor_y += lbox.dimensions.margin_box().height();
        cursor.line_height = 0.0;
        cursor.refresh_band(0.0);
        return;
    }

    // 1. Leaf Text node -> tokenize into flowing TextRuns wrapped to container edge
    if let Some(ref text) = lbox.text_content
        && lbox.children.is_empty()
        && !lbox.is_replaced()
    {
        flow_text_node(lbox, text.clone(), cursor, &style);
        return;
    }

    lbox.dimensions.padding = EdgeSizes::new(
        resolve_px_nonneg(&style.padding_top, cursor.max_width),
        resolve_px_nonneg(&style.padding_right, cursor.max_width),
        resolve_px_nonneg(&style.padding_bottom, cursor.max_width),
        resolve_px_nonneg(&style.padding_left, cursor.max_width),
    );
    lbox.dimensions.border = EdgeSizes::new(
        style.border_top_width,
        style.border_right_width,
        style.border_bottom_width,
        style.border_left_width,
    );
    lbox.dimensions.margin = EdgeSizes::new(
        length_to_px_or_pct(&style.margin_top, cursor.max_width),
        length_to_px_or_pct(&style.margin_right, cursor.max_width),
        length_to_px_or_pct(&style.margin_bottom, cursor.max_width),
        length_to_px_or_pct(&style.margin_left, cursor.max_width),
    );

    // 2. Replaced inline elements (<img>, <svg>, <input>, <button>, <textarea>, <select>, <video>)
    if let Some(intrinsic) = lbox.intrinsic_size {
        let eff_ratio = if style.aspect_ratio > 0.0 {
            Some(style.aspect_ratio)
        } else if intrinsic.width > 0.0 && intrinsic.height > 0.0 {
            Some(intrinsic.width / intrinsic.height)
        } else {
            None
        };
        // CSS 2.1 §10.3.2 / §10.6.2 with `box-sizing`: work in content-box units, then
        // apply `min-*`/`max-*` (the §10.4 table keeps the ratio when both sides are auto).
        let chrome_w = lbox.dimensions.padding.left
            + lbox.dimensions.padding.right
            + lbox.dimensions.border.left
            + lbox.dimensions.border.right;
        let chrome_h = lbox.dimensions.padding.top
            + lbox.dimensions.padding.bottom
            + lbox.dimensions.border.top
            + lbox.dimensions.border.bottom;
        let bb = style.box_sizing_border_box;
        let inner_w = |v: f32| if bb { (v - chrome_w).max(0.0) } else { v.max(0.0) };
        let inner_h = |v: f32| if bb { (v - chrome_h).max(0.0) } else { v.max(0.0) };
        let spec_w = resolve_optional_length(&style.width, cursor.max_width).map(inner_w);
        let spec_h = resolve_optional_length(&style.height, cursor.max_width).map(inner_h);
        let min_w = resolve_optional_length(&style.min_width, cursor.max_width).map_or(0.0, inner_w);
        let max_w = resolve_optional_length(&style.max_width, cursor.max_width)
            .map_or(f32::INFINITY, inner_w)
            .max(min_w);
        let min_h = resolve_optional_length(&style.min_height, cursor.max_width).map_or(0.0, inner_h);
        let max_h = resolve_optional_length(&style.max_height, cursor.max_width)
            .map_or(f32::INFINITY, inner_h)
            .max(min_h);
        let (mut width, mut height) = match (spec_w, spec_h) {
            (Some(w), Some(h)) => (w.clamp(min_w, max_w), h.clamp(min_h, max_h)),
            (Some(w), None) => {
                let w = w.clamp(min_w, max_w);
                let h = match eff_ratio {
                    Some(r) if r > 0.0 => w / r,
                    _ => intrinsic.height,
                };
                (w, h.clamp(min_h, max_h))
            }
            (None, Some(h)) => {
                let h = h.clamp(min_h, max_h);
                let w = match eff_ratio {
                    Some(r) => h * r,
                    None => intrinsic.width,
                };
                (w.clamp(min_w, max_w), h)
            }
            (None, None) => {
                let w = intrinsic.width;
                let h = if style.aspect_ratio > 0.0 && w > 0.0 { w / style.aspect_ratio } else { intrinsic.height };
                if eff_ratio.is_some() && w > 0.0 && h > 0.0 {
                    clamp_keeping_ratio(w, h, min_w, max_w, min_h, max_h)
                } else {
                    (w.clamp(min_w, max_w), h.clamp(min_h, max_h))
                }
            }
        };

        if style.width == Length::Auto
            && style.height == Length::Auto
            && width > cursor.max_width
            && cursor.max_width > 20.0
        {
            let ratio = cursor.max_width / width;
            width = cursor.max_width;
            height = (height * ratio).max(1.0);
        }

        width = width.max(0.0);
        height = height.max(0.0);

        let total_w = lbox.dimensions.margin.left
            + lbox.dimensions.border.left
            + lbox.dimensions.padding.left
            + width
            + lbox.dimensions.padding.right
            + lbox.dimensions.border.right
            + lbox.dimensions.margin.right;
        let total_h = lbox.dimensions.margin.top
            + lbox.dimensions.border.top
            + lbox.dimensions.padding.top
            + height
            + lbox.dimensions.padding.bottom
            + lbox.dimensions.border.bottom
            + lbox.dimensions.margin.bottom;

        // No soft wrap opportunity around atomic inlines inside `white-space: nowrap|pre`.
        if parent_style.white_space.wraps()
            && cursor.cursor_x > cursor.origin_x
            && cursor.cursor_x + total_w > cursor.max_right + crate::block_flow_text::FIT_EPSILON
        {
            cursor.new_line(height);
        }
        cursor.fit_first(total_w, total_h);

        let x = cursor.cursor_x
            + lbox.dimensions.margin.left
            + lbox.dimensions.border.left
            + lbox.dimensions.padding.left;
        let y = cursor.cursor_y
            + lbox.dimensions.margin.top
            + lbox.dimensions.border.top
            + lbox.dimensions.padding.top;

        lbox.dimensions.content = Rect::new(x, y, width, height);
        cursor.cursor_x += total_w;
        cursor.line_height = cursor.line_height.max(total_h);
        return;
    }

    // 3. InlineBlock / InlineFlex / InlineGrid atomic inline containers
    if matches!(
        lbox.display_mode,
        Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
    ) {
        let pad_border = lbox.dimensions.padding.left
            + lbox.dimensions.padding.right
            + lbox.dimensions.border.left
            + lbox.dimensions.border.right;
        let explicit_w = resolve_optional_length(&style.width, cursor.max_width).map(|w| {
            if style.box_sizing_border_box {
                (w - pad_border).max(0.0)
            } else {
                w.max(0.0)
            }
        });
        // CSS 2.1 §10.4: `max-width` then `min-width` limit the used content width.
        let to_inner = |w: f32| {
            if style.box_sizing_border_box {
                (w - pad_border).max(0.0)
            } else {
                w.max(0.0)
            }
        };
        let max_w_limit = resolve_optional_length(&style.max_width, cursor.max_width).map(to_inner);
        let min_w_limit = resolve_optional_length(&style.min_width, cursor.max_width).map(to_inner);
        let clamp_inner = |w: f32| {
            let w = max_w_limit.map_or(w, |m| w.min(m));
            min_w_limit.map_or(w, |m| w.max(m))
        };
        let explicit_w = explicit_w.map(clamp_inner);
        let max_inner = (cursor.max_width - pad_border).max(20.0);
        let max_inner = max_w_limit.map_or(max_inner, |m| max_inner.min(m));
        let avail_inner = if let Some(ew) = explicit_w {
            ew
        } else if matches!(lbox.display_mode, Display::InlineFlex | Display::InlineGrid) {
            let nat_total =
                estimate_flex_item_natural_width(lbox, parent_style, style_tree, cursor.max_width);
            let h_chrome =
                pad_border + lbox.dimensions.margin.left + lbox.dimensions.margin.right;
            (nat_total - h_chrome).max(1.0).min(max_inner)
        } else if lbox.display_mode == Display::InlineBlock && !lbox.children_flow_inline() {
            // CSS 2.1 §10.3.9: an auto-width inline-block is shrink-to-fit. Block children
            // would otherwise stretch to the available width and make it that wide too.
            let outer = crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.replace(true));
            let nat_total = estimate_flex_item_natural_width(lbox, parent_style, style_tree, cursor.max_width);
            crate::flex::EXACT_TEXT_ESTIMATE.with(|c| c.set(outer));
            let h_chrome = pad_border + lbox.dimensions.margin.left + lbox.dimensions.margin.right;
            clamp_inner((nat_total - h_chrome).ceil().max(0.0)).min(max_inner)
        } else {
            max_inner
        };

        lbox.dimensions.content.origin = Point::new(0.0, 0.0);
        lbox.dimensions.content.size.width = avail_inner;
        // An atomic inline starts its own formatting context: its floats stay inside it
        // and do not shorten the lines around it.
        let items_fc = matches!(lbox.display_mode, Display::InlineGrid | Display::InlineFlex);
        let ((), float_bottom) = crate::block::in_new_formatting_context(items_fc, || {
            if lbox.display_mode == Display::InlineGrid {
                crate::grid::layout_grid(lbox, &style, style_tree);
            } else if lbox.display_mode == Display::InlineFlex {
                crate::flex::layout_flex(lbox, &style, style_tree);
            } else if explicit_w.is_none() && style.text_align != TextAlign::Left {
                // Shrink-to-fit inline-block: lay out left-aligned first so `text-align: center/right`
                // does not inflate `intrinsic_child_w` with centering offsets against `avail_inner`.
                let mut left_style = style.clone();
                left_style.text_align = TextAlign::Left;
                lbox.layout_block_or_inline_children(&left_style, style_tree);
            } else {
                lbox.layout_block_or_inline_children(&style, style_tree);
            }
        });
        lbox.float_bottom = if items_fc { None } else { float_bottom };
        lbox.calculate_block_height(&style);

        if explicit_w.is_none() {
            let intrinsic_child_w = compute_children_max_right(&lbox.children, 0.0);
            // A lone anonymous table can legitimately be 0px wide (empty cells), and then
            // the inline-table shrinks to nothing as well.
            let only_table = lbox.children.len() == 1
                && lbox.children[0].box_type == BoxType::AnonymousBlock
                && lbox.children[0].display_mode == Display::Table;
            if intrinsic_child_w > 0.0 || only_table {
                lbox.dimensions.content.size.width = intrinsic_child_w.min(avail_inner);
            }
            if let Some(m) = min_w_limit {
                lbox.dimensions.content.size.width = lbox.dimensions.content.size.width.max(m);
            }
            if lbox.display_mode == Display::InlineBlock
                && style.text_align != TextAlign::Left
                && lbox.children_flow_inline()
            {
                let final_w = lbox.dimensions.content.size.width;
                align_inline_children(&mut lbox.children, 0.0, final_w, style.text_align, style_tree, &[]);
            }
        }

        let total_w = lbox.dimensions.margin_box().width();
        let total_h = lbox.dimensions.margin_box().height();
        // No soft wrap opportunity around atomic inlines inside `white-space: nowrap|pre`,
        // so horizontally scrolling tab rows stay on one line.
        if parent_style.white_space.wraps()
            && cursor.cursor_x > cursor.origin_x
            && cursor.cursor_x + total_w > cursor.max_right + crate::block_flow_text::FIT_EPSILON
        {
            cursor.new_line(total_h);
        }
        cursor.fit_first(total_w, total_h);

        let target_x = cursor.cursor_x
            + lbox.dimensions.margin.left
            + lbox.dimensions.border.left
            + lbox.dimensions.padding.left;
        let target_y = cursor.cursor_y
            + lbox.dimensions.margin.top
            + lbox.dimensions.border.top
            + lbox.dimensions.padding.top;
        lbox.shift_by(target_x, target_y);

        cursor.cursor_x += total_w;
        cursor.line_height = cursor.line_height.max(total_h);
        return;
    }

    // 4. Non-replaced Inline wrapper (<a>, <span>, <b>, <code>, etc.)
    // CSS 2.1 §8.3: top and bottom margins do not apply to non-replaced inline elements.
    lbox.dimensions.margin.top = 0.0;
    lbox.dimensions.margin.bottom = 0.0;

    let lead_x =
        lbox.dimensions.margin.left + lbox.dimensions.border.left + lbox.dimensions.padding.left;
    let trail_x = lbox.dimensions.padding.right
        + lbox.dimensions.border.right
        + lbox.dimensions.margin.right;

    if cursor.cursor_x + lead_x > cursor.max_right && cursor.cursor_x > cursor.origin_x {
        cursor.new_line(crate::block_flow_text::used_line_height(&style));
    }

    let start_y = cursor.cursor_y;
    let entry_y = cursor.cursor_y
        + lbox.dimensions.border.top
        + lbox.dimensions.padding.top;
    cursor.cursor_x += lead_x;

    let mut children = std::mem::take(&mut lbox.children);
    for child in &mut children {
        flow_inline_box(child, cursor, &style, style_tree);
    }
    cursor.cursor_x += trail_x;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for child in &children {
        flowed_visual_bounds(child, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
    }

    if min_x.is_finite() && min_y.is_finite() {
        lbox.dimensions.content =
            Rect::new(min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0));
    } else {
        // CSS 2.1 §10.3.1: `width` and `height` do not apply to non-replaced inline elements.
        lbox.dimensions.content = Rect::new(cursor.cursor_x - trail_x, entry_y, 0.0, 0.0);
    }

    lbox.children = children;
    // CSS 2.1 §10.6.1: vertical padding/border on non-replaced inlines does not expand the
    // line box, and when an inline wraps across lines we must never feed its full multi-line
    // bounding height into the final line's `cursor.line_height` (which would insert blank lines).
    if cursor.cursor_y > start_y + 0.5 {
        if max_y.is_finite() {
            let last_line_h = (max_y - cursor.cursor_y).max(0.0);
            cursor.line_height = cursor.line_height.max(last_line_h);
        }
    } else {
        cursor.line_height = cursor.line_height.max(lbox.dimensions.content.height());
    }
}

/// Aligns every visual line independently:
/// - Horizontally for `text-align: center` / `right`
/// - Vertically centers shorter inline items (icons, badges, text runs) within their visual line box.
///
/// `position: relative` on boxes inside a line (CSS 2.1 §9.4.3): once the lines are laid
/// out and aligned, each such box (with everything inside it) moves by its offsets. The
/// line itself keeps the space the box had, so nothing else on it moves.
pub(crate) fn apply_inline_relative_offsets(
    children: &mut [LayoutBox],
    containing_block: &crate::dimensions::Dimensions,
    style_tree: &StyleTree,
) {
    for child in children.iter_mut() {
        if child.is_out_of_flow() || child.is_block_level() {
            continue;
        }
        let style = child.node_id().and_then(|id| style_tree.get_style(id));
        if let Some(s) = style
            && s.position == nirvana_style::values::Position::Relative
        {
            let (dx, dy) = crate::position::relative_offset(s, containing_block);
            if dx != 0.0 || dy != 0.0 {
                crate::length::translate_layout_box(child, dx, dy);
            }
        }
        // Atomic inlines (inline-block, replaced) placed their own contents already.
        if matches!(child.box_type, crate::box_type::BoxType::InlineNode(_)) && child.display_mode == Display::Inline {
            apply_inline_relative_offsets(&mut child.children, containing_block, style_tree);
        }
    }
}

pub(crate) fn align_inline_children(
    children: &mut [LayoutBox],
    origin_x: f32,
    container_w: f32,
    align: TextAlign,
    style_tree: &StyleTree,
    bands: &[(f32, f32, f32)],
) {
    if children.is_empty() {
        return;
    }

    struct VisualLine {
        y_top: f32,
        y_bottom: f32,
        min_x: f32,
        max_x: f32,
    }

    fn is_atomic_inline(b: &LayoutBox) -> bool {
        b.is_replaced()
            || matches!(
                b.display_mode,
                Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
            )
    }

    /// The visual lines found so far, plus running maxima of each line's top and bottom
    /// edge so the first line an atom belongs to is found by binary search instead of a
    /// scan over every earlier line (which made 80k-line `<pre>` blocks quadratic).
    #[derive(Default)]
    struct Lines {
        v: Vec<VisualLine>,
        /// `pb[i]` = max `y_bottom` over lines `0..=i`.
        pb: Vec<f32>,
        /// `pt[i]` = max `y_top` over lines `0..=i` (an upper bound after merges).
        pt: Vec<f32>,
    }

    impl Lines {
        fn matches(line: &VisualLine, top: f32, bottom: f32) -> bool {
            let overlaps = top < line.y_bottom - 1.0 && line.y_top < bottom - 1.0;
            let close_top = (top - line.y_top).abs() <= 4.0;
            overlaps || close_top
        }

        /// Index of the first line (in insertion order) that the atom `top..bottom` joins.
        fn find_first(&self, top: f32, bottom: f32) -> Option<usize> {
            // Lines before `start` neither overlap (their bottoms are all <= top + 1) nor
            // sit within 4px of `top` (their tops are all < top - 4).
            let a = self.pb.partition_point(|&b| b <= top + 1.0);
            let b = self.pt.partition_point(|&t| t < top - 4.0);
            let start = a.min(b);
            (start..self.v.len()).find(|&i| Self::matches(&self.v[i], top, bottom))
        }

        fn add(&mut self, top: f32, bottom: f32, left: f32, right: f32) {
            if right <= left && bottom <= top {
                return;
            }
            if let Some(i) = self.find_first(top, bottom) {
                let line = &mut self.v[i];
                line.y_top = line.y_top.min(top);
                line.y_bottom = line.y_bottom.max(bottom);
                line.min_x = line.min_x.min(left);
                line.max_x = line.max_x.max(right);
                let nb = line.y_bottom;
                // Keep the running bottom maxima exact (they only grow).
                for j in i..self.pb.len() {
                    if self.pb[j] >= nb {
                        break;
                    }
                    self.pb[j] = nb;
                }
                return;
            }
            let pb = self.pb.last().map_or(bottom, |&p| p.max(bottom));
            let pt = self.pt.last().map_or(top, |&p| p.max(top));
            self.v.push(VisualLine { y_top: top, y_bottom: bottom, min_x: left, max_x: right });
            self.pb.push(pb);
            self.pt.push(pt);
        }
    }

    fn add_atom(lines: &mut Lines, top: f32, bottom: f32, left: f32, right: f32) {
        lines.add(top, bottom, left, right);
    }

    fn is_floated(b: &LayoutBox, style_tree: &StyleTree) -> bool {
        b.pseudo_style()
            .or_else(|| b.node_id().and_then(|id| style_tree.get_style(id)))
            .is_some_and(|s| s.float_mode != nirvana_style::values::FloatMode::None)
    }

    fn collect_lines(b: &LayoutBox, lines: &mut Lines, style_tree: &StyleTree) {
        if b.is_out_of_flow() || is_floated(b, style_tree) {
            return;
        }
        if !b.text_runs.is_empty() {
            for run in &b.text_runs {
                if run.rect.width() > 0.0 || run.rect.height() > 0.0 {
                    add_atom(lines, run.rect.y(), run.rect.bottom(), run.rect.x(), run.rect.right());
                }
            }
            return;
        }
        if is_atomic_inline(b) || b.children.is_empty() {
            let mb = b.dimensions.margin_box();
            if mb.width() > 0.0 || mb.height() > 0.0 {
                add_atom(lines, mb.y(), mb.bottom(), mb.x(), mb.right());
            }
            return;
        }
        for child in &b.children {
            collect_lines(child, lines, style_tree);
        }
    }

    fn find_line_shifts(
        lines: &Lines,
        dxs: &[f32],
        top: f32,
        bottom: f32,
        valign: nirvana_style::values::VerticalAlign,
    ) -> (f32, f32) {
        use nirvana_style::values::VerticalAlign;
        if let Some(idx) = lines.find_first(top, bottom) {
            let line = &lines.v[idx];
            {
                let line_h = (line.y_bottom - line.y_top).max(0.0);
                let item_h = (bottom - top).max(0.0);
                let target_top = match valign {
                    VerticalAlign::Top | VerticalAlign::TextTop => line.y_top,
                    VerticalAlign::Bottom | VerticalAlign::TextBottom => {
                        line.y_top + (line_h - item_h).max(0.0)
                    }
                    VerticalAlign::Sub => {
                        line.y_top + ((line_h - item_h) * 0.5).max(0.0) + item_h * 0.22
                    }
                    VerticalAlign::Super => {
                        (line.y_top + ((line_h - item_h) * 0.5).max(0.0) - item_h * 0.25)
                            .max(line.y_top)
                    }
                    VerticalAlign::Px(px) => {
                        line.y_top + ((line_h - item_h) * 0.5).max(0.0) - px
                    }
                    VerticalAlign::Baseline | VerticalAlign::Middle => {
                        line.y_top + ((line_h - item_h) * 0.5).max(0.0)
                    }
                };
                let dy = target_top - top;
                return (dxs[idx], dy);
            }
        }
        (0.0, 0.0)
    }

    fn apply_line_shifts(
        b: &mut LayoutBox,
        lines: &Lines,
        dxs: &[f32],
        style_tree: &StyleTree,
        inherited_valign: nirvana_style::values::VerticalAlign,
    ) {
        if b.is_out_of_flow() {
            // Out-of-flow boxes are not laid out yet (0x0 before abspos pass), so never
            // vertically center them inside a sibling's tall line box; only mirror
            // horizontal `text-align` shift for originally inline static positions.
            let inline_origin = b
                .pseudo_style()
                .or_else(|| b.node_id().and_then(|id| style_tree.get_style(id)))
                .is_some_and(|s| s.inline_before_blockify);
            if inline_origin {
                let mb = b.dimensions.margin_box();
                let (dx, _) = find_line_shifts(
                    lines,
                    dxs,
                    mb.y(),
                    mb.bottom(),
                    nirvana_style::values::VerticalAlign::Top,
                );
                if dx.abs() > 0.25 {
                    b.shift_by(dx, 0.0);
                }
            }
            return;
        }
        if is_floated(b, style_tree) {
            return;
        }
        let valign = b
            .node_id()
            .and_then(|id| style_tree.get_style(id))
            .map(|s| s.vertical_align)
            .filter(|v| *v != nirvana_style::values::VerticalAlign::Baseline)
            .unwrap_or(inherited_valign);

        if !b.text_runs.is_empty() {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for run in &mut b.text_runs {
                let (dx, dy) = find_line_shifts(lines, dxs, run.rect.y(), run.rect.bottom(), valign);
                if dx.abs() > 0.25 {
                    run.rect.origin.x += dx;
                }
                if dy.abs() > 0.25 {
                    run.rect.origin.y += dy;
                }
                min_x = min_x.min(run.rect.x());
                min_y = min_y.min(run.rect.y());
                max_x = max_x.max(run.rect.right());
                max_y = max_y.max(run.rect.bottom());
            }
            if min_x.is_finite() {
                b.dimensions.content =
                    Rect::new(min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0));
            }
            return;
        }
        if is_atomic_inline(b) || b.children.is_empty() {
            let mb = b.dimensions.margin_box();
            let (dx, dy) = find_line_shifts(lines, dxs, mb.y(), mb.bottom(), valign);
            if dx.abs() > 0.25 || dy.abs() > 0.25 {
                b.shift_by(dx, dy);
            }
            return;
        }
        for child in &mut b.children {
            apply_line_shifts(child, lines, dxs, style_tree, valign);
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for child in &b.children {
            flowed_visual_bounds(child, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
        }
        if min_x.is_finite() && min_y.is_finite() {
            b.dimensions.content =
                Rect::new(min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0));
        }
    }

    let mut lines = Lines::default();
    for child in children.iter() {
        collect_lines(child, &mut lines, style_tree);
    }
    if lines.v.is_empty() {
        return;
    }

    let dxs: Vec<f32> = lines
        .v
        .iter()
        .map(|line| {
            // A line beside floats is aligned within the space they leave.
            let (origin_x, container_w) = bands
                .iter()
                .rev()
                .find(|b| b.0 <= line.y_top + 0.5)
                .filter(|b| line.min_x >= b.1 - 0.5 && line.max_x <= b.2 + 0.5)
                .map_or((origin_x, container_w), |b| (b.1, b.2 - b.1));
            if align == TextAlign::Left || line.max_x <= origin_x {
                return 0.0;
            }
            let line_w = (line.max_x - line.min_x).max(0.0);
            if line_w >= container_w {
                return 0.0;
            }
            let target_start = match align {
                TextAlign::Center => origin_x + ((container_w - line_w) * 0.5),
                TextAlign::Right => origin_x + (container_w - line_w),
                TextAlign::Left => origin_x,
            };
            target_start - line.min_x
        })
        .collect();

    for child in children.iter_mut() {
        apply_line_shifts(
            child,
            &lines,
            &dxs,
            style_tree,
            nirvana_style::values::VerticalAlign::Baseline,
        );
    }
}

/// [`collect_visual_bounds`] of a box that inline layout has just placed. A plain inline
/// wrapper (`<span>`, `<b>`, an anonymous inline) has its content box set to exactly the
/// visual bounds of its children by that layout, so it answers in O(1) instead of walking its
/// subtree again at every nesting level (quadratic on deeply nested inline markup).
fn flowed_visual_bounds(lbox: &LayoutBox, min_x: &mut f32, min_y: &mut f32, max_x: &mut f32, max_y: &mut f32) {
    let plain_wrapper = lbox.text_runs.is_empty()
        && !lbox.children.is_empty()
        && !lbox.is_line_break
        && !lbox.is_replaced()
        && lbox.display_mode == Display::Inline;
    if !plain_wrapper {
        collect_visual_bounds(lbox, min_x, min_y, max_x, max_y);
        return;
    }
    let c = lbox.dimensions.content;
    #[cfg(debug_assertions)]
    {
        let (mut a, mut b, mut cc, mut d) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        collect_visual_bounds(lbox, &mut a, &mut b, &mut cc, &mut d);
        if a.is_finite() {
            debug_assert!(
                (a - c.x()).abs() < 0.01 && (b - c.y()).abs() < 0.01 && (cc - c.right()).abs() < 0.01 && (d - c.bottom()).abs() < 0.01,
                "inline wrapper content {c:?} differs from its children's bounds ({a}, {b}, {cc}, {d})"
            );
        } else {
            debug_assert!(c.width() <= 0.0 && c.height() <= 0.0, "empty inline wrapper has content {c:?}");
        }
    }
    if c.width() > 0.0 || c.height() > 0.0 {
        *min_x = (*min_x).min(c.x());
        *min_y = (*min_y).min(c.y());
        *max_x = (*max_x).max(c.right());
        *max_y = (*max_y).max(c.bottom());
    }
}

pub(crate) fn collect_visual_bounds(
    lbox: &LayoutBox,
    min_x: &mut f32,
    min_y: &mut f32,
    max_x: &mut f32,
    max_y: &mut f32,
) {
    if !lbox.text_runs.is_empty() {
        for run in &lbox.text_runs {
            if run.rect.width() > 0.0 || run.rect.height() > 0.0 {
                *min_x = (*min_x).min(run.rect.x());
                *min_y = (*min_y).min(run.rect.y());
                *max_x = (*max_x).max(run.rect.right());
                *max_y = (*max_y).max(run.rect.bottom());
            }
        }
        return;
    }
    if lbox.children.is_empty() {
        let bb = lbox.dimensions.border_box();
        if bb.width() > 0.0 || bb.height() > 0.0 {
            *min_x = (*min_x).min(bb.x());
            *min_y = (*min_y).min(bb.y());
            *max_x = (*max_x).max(bb.right());
            *max_y = (*max_y).max(bb.bottom());
        }
        return;
    }
    for child in &lbox.children {
        collect_visual_bounds(child, min_x, min_y, max_x, max_y);
    }
}

pub(crate) fn compute_children_max_right(children: &[LayoutBox], origin_x: f32) -> f32 {
    children
        .iter()
        .filter(|c| !c.is_out_of_flow())
        .map(|c| (c.dimensions.margin_box().right() - origin_x).max(0.0))
        .fold(0.0, f32::max)
}

/// CSS 2.1 §10.4's table for a replaced box whose width and height are both `auto`: the
/// `min-`/`max-` limits scale it while keeping its aspect ratio where they can.
fn clamp_keeping_ratio(w: f32, h: f32, min_w: f32, max_w: f32, min_h: f32, max_h: f32) -> (f32, f32) {
    if w > max_w && h > max_h {
        if max_w / w <= max_h / h {
            (max_w, (max_w * h / w).max(min_h))
        } else {
            ((max_h * w / h).max(min_w), max_h)
        }
    } else if w < min_w && h < min_h {
        if min_w / w <= min_h / h {
            ((min_h * w / h).min(max_w), min_h)
        } else {
            (min_w, (min_w * h / w).min(max_h))
        }
    } else if w < min_w && h > max_h {
        (min_w, max_h)
    } else if w > max_w && h < min_h {
        (max_w, min_h)
    } else if w > max_w {
        (max_w, (max_w * h / w).max(min_h))
    } else if w < min_w {
        (min_w, (min_w * h / w).min(max_h))
    } else if h > max_h {
        ((max_h * w / h).max(min_w), max_h)
    } else if h < min_h {
        ((min_h * w / h).min(max_w), min_h)
    } else {
        (w, h)
    }
}
