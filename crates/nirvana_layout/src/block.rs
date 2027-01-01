//! Normal flow block formatting context orchestrator.
//!
//! Specialized formatting contexts live in dedicated sibling modules:
//! - [`crate::inline`] — Inline line-box flow, inline-block/inline-flex, per-line alignment
//! - [`crate::flex`] — CSS Flexbox
//! - [`crate::grid`] — CSS Grid
//! - [`crate::table`] — CSS Tables
//! - [`crate::position`] — 2-pass `position: absolute` containing blocks & fixed clearance
//! - [`crate::length`] — Length & safe clamping utilities

use crate::box_type::{BoxType, LayoutBox};
use crate::dimensions::{Dimensions, EdgeSizes};
use crate::inline::{align_inline_children, flow_inline_box, InlineFlowCursor};
use crate::length::{
    css_clamp_size, length_to_px_or_pct, resolve_optional_length, resolve_px_nonneg,
};
use nirvana_core::geometry::{Point, Rect};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{ComputedValues, Display, Length};

pub use crate::position::apply_root_fixed_header_clearance;

/// Collapses two adjoining margins: the largest positive plus the most negative.
#[inline]
pub(crate) fn collapse_margins(a: f32, b: f32) -> f32 {
    a.max(0.0).max(b.max(0.0)) + a.min(0.0).min(b.min(0.0))
}

impl LayoutBox {
    /// Computes layout geometry for this box and its descendants inside a containing block.
    pub fn layout(&mut self, containing_block: &Dimensions, style_tree: &StyleTree) {
        if self.is_block_level() {
            self.layout_block(containing_block, style_tree);
        } else {
            self.layout_inline_standalone(containing_block, style_tree);
        }
    }

    pub(crate) fn layout_block(&mut self, containing_block: &Dimensions, style_tree: &StyleTree) {
        static DEFAULT_STYLE: std::sync::LazyLock<ComputedValues> =
            std::sync::LazyLock::new(ComputedValues::default);
        let default_style: &ComputedValues = &DEFAULT_STYLE;
        let pseudo = self.pseudo_style.take();
        let style = pseudo
            .as_deref()
            .or_else(|| self.node_id().and_then(|id| style_tree.get_style(id)))
            .unwrap_or(default_style);

        // 1. Resolve width, margins, padding, borders
        self.calculate_block_width(containing_block, style, style_tree);
        if let Some(bw) = self.forced_width {
            self.apply_forced_width(bw, containing_block.content.width(), style);
        } else if (self.shrink_to_fit || style.width_fit_content) && !self.is_replaced() && resolve_optional_length(&style.width, containing_block.content.width()).is_none() {
            self.shrink_width_to_content(containing_block, style, style_tree);
        } else if self.display_mode == Display::Table
            && resolve_optional_length(&style.width, containing_block.content.width()).is_none()
        {
            self.shrink_table_to_content(containing_block, style, style_tree);
        }

        // 2. Resolve top-left content origin
        self.calculate_block_position(containing_block);
        self.percent_base_height = self.definite_content_height(containing_block.content.height(), style);
        if self.list_marker.is_some() && crate::float_ctx::is_open() {
            let c = self.dimensions.content;
            let line_h = if style.line_height > 0.0 { style.line_height } else { style.font_size * 1.2 };
            let (l, r) = crate::float_ctx::band(c.y(), line_h.max(1.0), c.x(), c.x() + c.width());
            let rtl = style.direction == nirvana_style::values::Direction::Rtl;
            if let Some(m) = self.list_marker.as_mut() {
                m.float_inset = if rtl { (c.x() + c.width() - r).max(0.0) } else { (l - c.x()).max(0.0) };
            }
        }

        // 3. Pass 1: Lay out all in-flow descendants via the appropriate formatting context
        // A flex, grid or table item, and any box that starts a new block formatting
        // context, keeps the floats inside it to itself.
        let item_of_non_block = IN_NON_BLOCK_FC.with(|c| c.replace(false));
        let bfc = item_of_non_block
            || !crate::float_ctx::is_open()
            || establishes_bfc_from_style(self, style);
        self.independent_fc = establishes_bfc_from_style(self, style);
        if bfc {
            crate::float_ctx::push();
        }
        let set_items = |on: bool| IN_NON_BLOCK_FC.with(|c| c.set(on));
        let clamps = style.line_clamp > 0 || style.line_clamp_auto;
        if clamps || IN_LINE_CLAMP.with(std::cell::Cell::get) > 0 {
            self.line_ellipsis = Some(Box::new(crate::line_clamp::Ellipsis::of(style)));
        }
        if clamps {
            IN_LINE_CLAMP.with(|c| c.set(c.get() + 1));
        }
        match self.display_mode {
            Display::Table => {
                set_items(true);
                crate::table::layout_table(self, style_tree);
            }
            Display::TableRow => {
                set_items(true);
                crate::table::layout_standalone_table_row(self, style_tree);
            }
            Display::Grid | Display::InlineGrid => {
                set_items(true);
                crate::grid::layout_grid(self, style, style_tree);
            }
            Display::Flex | Display::InlineFlex => {
                set_items(true);
                if style.is_grid {
                    crate::grid::layout_grid(self, style, style_tree);
                } else {
                    crate::flex::layout_flex(self, style, style_tree);
                }
            }
            _ => self.layout_block_or_inline_children(style, style_tree),
        }
        set_items(item_of_non_block);
        if clamps {
            IN_LINE_CLAMP.with(|c| c.set(c.get().saturating_sub(1)));
        }
        // A formatting context root grows to hold its floats (CSS 2.1 §10.6.7).
        self.float_bottom = if bfc { crate::float_ctx::max_bottom() } else { None };
        if bfc {
            crate::float_ctx::pop();
        }

        // 4. Final height resolution (must precede Pass 2 so `padding_box()` has final height!)
        self.calculate_block_height_with_cb(containing_block.content.height(), style);
        if self.display_mode == Display::Table {
            crate::table::hoist_leading_captions(self, style_tree);
        }
        self.apply_line_relative_offsets(style, style_tree);

        // 5. Out-of-flow (`absolute` / `fixed`) descendants are laid out in the document-level
        // CSS 2.1 §10.1 containing-block pass (`position::layout_all_out_of_flow`).
        // 6. Apply `relative` offsets directly here.
        if !self.is_out_of_flow() {
            crate::position::apply_positioned_offsets(self, containing_block, style);
        }
        if pseudo.is_some() {
            self.pseudo_style = pseudo;
        }
    }

    fn layout_anonymous_block(
        &mut self,
        containing_block: &Dimensions,
        parent_style: &ComputedValues,
        style_tree: &StyleTree,
    ) {
        let anon_style = ComputedValues {
            text_align: parent_style.text_align,
            font: parent_style.font.clone(),
            font_size: parent_style.font_size,
            font_weight: parent_style.font_weight,
            line_height: parent_style.line_height,
            letter_spacing: parent_style.letter_spacing,
            white_space: parent_style.white_space,
            text_transform: parent_style.text_transform,
            direction: parent_style.direction,
            overflow_wrap: parent_style.overflow_wrap,
            word_break: parent_style.word_break,
            text_indent: parent_style.text_indent,
            text_overflow: parent_style.text_overflow,
            overflow_hidden: parent_style.overflow_hidden,
            ..Default::default()
        };
        self.calculate_block_width(containing_block, &anon_style, style_tree);
        if self.display_mode == Display::Table {
            // An anonymous table around table parts that had no table of their own.
            if !self.fills_container {
                self.shrink_table_to_content(containing_block, &anon_style, style_tree);
                // An anonymous box has no margins of its own; leave the free space empty
                // so a shrink-to-fit parent sees only the table.
                self.dimensions.margin.left = 0.0;
                self.dimensions.margin.right = 0.0;
            }
            self.calculate_block_position(containing_block);
            let outer = IN_NON_BLOCK_FC.with(|c| c.replace(true));
            crate::table::layout_table(self, style_tree);
            IN_NON_BLOCK_FC.with(|c| c.set(outer));
            self.calculate_block_height(&anon_style);
            return;
        }
        self.calculate_block_position(containing_block);
        // Percentages inside an anonymous block resolve against the real parent's height.
        let base = containing_block.content.height();
        self.percent_base_height = (base > 0.0).then_some(base);
        self.layout_block_or_inline_children(&anon_style, style_tree);
        self.calculate_block_height(&anon_style);
        self.apply_line_relative_offsets(&anon_style, style_tree);
    }

    /// Moves relatively positioned boxes inside this block's lines, after the block's
    /// height is known (the moved boxes take no extra room).
    fn apply_line_relative_offsets(&mut self, style: &ComputedValues, style_tree: &StyleTree) {
        let flow_inline = !matches!(style.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
            && !self.children.is_empty()
            && self.children_flow_inline();
        if flow_inline {
            let dims = self.dimensions;
            crate::inline::apply_inline_relative_offsets(&mut self.children, &dims, style_tree);
        }
    }

    fn apply_box_edges(&mut self, style: &ComputedValues, container_w: f32) {
        self.dimensions.padding = EdgeSizes::new(
            resolve_px_nonneg(&style.padding_top, container_w),
            resolve_px_nonneg(&style.padding_right, container_w),
            resolve_px_nonneg(&style.padding_bottom, container_w),
            resolve_px_nonneg(&style.padding_left, container_w),
        );
        self.dimensions.border = EdgeSizes::new(
            style.border_top_width,
            style.border_right_width,
            style.border_bottom_width,
            style.border_left_width,
        );
    }

    fn calculate_block_width(
        &mut self,
        containing_block: &Dimensions,
        style: &ComputedValues,
        style_tree: &StyleTree,
    ) {
        let container_width = containing_block.content.width();
        self.apply_box_edges(style, container_width);

        let m_top = length_to_px_or_pct(&style.margin_top, container_width);
        let m_bottom = length_to_px_or_pct(&style.margin_bottom, container_width);
        let mut min_w = resolve_optional_length(&style.min_width, container_width).unwrap_or(0.0);
        if style.min_width_fit_content {
            let chrome = self.dimensions.padding.left
                + self.dimensions.padding.right
                + self.dimensions.border.left
                + self.dimensions.border.right;
            // A table is never narrower than its columns' minimum (CSS 2.1 §17.5.2.2).
            let fit_border = if self.display_mode == Display::Table {
                crate::table::table_intrinsic_width(self, container_width, style_tree).min_content + chrome
            } else {
                crate::flex::estimate_flex_item_natural_width(self, style, style_tree, container_width)
            };
            let fit_content = (fit_border - chrome).max(0.0);
            min_w = min_w.max(fit_content);
        }
        let max_w =
            resolve_optional_length(&style.max_width, container_width).unwrap_or(f32::INFINITY);
        let resolved_w = resolve_optional_length(&style.width, container_width);

        match resolved_w {
            Some(mut w) => {
                if style.box_sizing_border_box {
                    let h_chrome = self.dimensions.padding.left
                        + self.dimensions.padding.right
                        + self.dimensions.border.left
                        + self.dimensions.border.right;
                    w = (w - h_chrome).max(0.0);
                }
                w = css_clamp_size(w, min_w, max_w);
                self.solve_horizontal_margins(w, m_top, m_bottom, container_width, style);
                self.dimensions.content.size.width = w;
            }
            None => {
                if let Some(intrinsic) = self.intrinsic_size {
                    let h_basis = containing_block.content.height();
                    let mut w = if !matches!(style.height, Length::Percent(_)) || h_basis > 0.0 {
                        if let Some(h) = resolve_optional_length(&style.height, h_basis) {
                            match self.natural_ratio() {
                                Some(r) => h * r,
                                None => intrinsic.width,
                            }
                        } else {
                            intrinsic.width
                        }
                    } else {
                        intrinsic.width
                    };
                    if container_width > 40.0 && w > container_width {
                        w = container_width;
                    }
                    w = css_clamp_size(w, min_w, max_w);
                    self.solve_horizontal_margins(w, m_top, m_bottom, container_width, style);
                    self.dimensions.content.size.width = w;
                } else {
                    let ml = length_to_px_or_pct(&style.margin_left, container_width);
                    let mr = length_to_px_or_pct(&style.margin_right, container_width);
                    self.dimensions.margin = EdgeSizes::new(m_top, mr, m_bottom, ml);

                    let total_non_content = self.dimensions.padding.left
                        + self.dimensions.padding.right
                        + self.dimensions.border.left
                        + self.dimensions.border.right
                        + ml
                        + mr;

                    let auto_w = css_clamp_size(container_width - total_non_content, min_w, max_w);
                    if auto_w < (container_width - total_non_content).max(0.0)
                        && matches!(style.margin_left, Length::Auto)
                        && matches!(style.margin_right, Length::Auto)
                    {
                        self.solve_horizontal_margins(auto_w, m_top, m_bottom, container_width, style);
                    }
                    self.dimensions.content.size.width = auto_w;
                }
            }
        }
        // CSS 2.1 §17.5: margins do not apply to table cells (e.g. `p { display: table-cell }`
        // keeps no default 1em paragraph margins).
        if self.display_mode == Display::TableCell {
            if resolved_w.is_none() {
                self.dimensions.content.size.width =
                    (self.dimensions.content.width() + self.dimensions.margin.left + self.dimensions.margin.right).max(0.0);
            }
            self.dimensions.margin = EdgeSizes::default();
        }
    }

    /// Takes the border-box width a flex container chose; margins keep their CSS values
    /// (`auto` resolves to 0 here: the flex container distributes free space itself).
    fn apply_forced_width(&mut self, border_w: f32, container_width: f32, style: &ComputedValues) {
        let d = &mut self.dimensions;
        d.margin.left = match style.margin_left {
            Length::Auto => 0.0,
            ref m => length_to_px_or_pct(m, container_width),
        };
        d.margin.right = match style.margin_right {
            Length::Auto => 0.0,
            ref m => length_to_px_or_pct(m, container_width),
        };
        let chrome = d.padding.left + d.padding.right + d.border.left + d.border.right;
        d.content.size.width = (border_w - chrome).max(0.0);
    }

    /// Narrows an auto-width block box to its shrink-to-fit width (CSS 2.1 §10.3.5) and
    /// re-solves its horizontal margins, so `margin: auto` centres it.
    fn shrink_width_to_content(&mut self, containing_block: &Dimensions, style: &ComputedValues, style_tree: &StyleTree) {
        let container_width = containing_block.content.width();
        let natural = crate::flex::estimate_flex_item_natural_width(self, style, style_tree, container_width);
        let ml = length_to_px_or_pct(&style.margin_left, container_width).max(0.0);
        let mr = length_to_px_or_pct(&style.margin_right, container_width).max(0.0);
        let chrome = self.dimensions.padding.left
            + self.dimensions.padding.right
            + self.dimensions.border.left
            + self.dimensions.border.right;
        let fit = (natural - ml - mr - chrome).ceil().max(0.0);
        if fit + 0.5 < self.dimensions.content.width() {
            let min_w = resolve_optional_length(&style.min_width, container_width).unwrap_or(0.0);
            let max_w = resolve_optional_length(&style.max_width, container_width).unwrap_or(f32::INFINITY);
            let w = css_clamp_size(fit, min_w, max_w);
            let (mt, mb) = (self.dimensions.margin.top, self.dimensions.margin.bottom);
            self.solve_horizontal_margins(w, mt, mb, container_width, style);
            self.dimensions.content.size.width = w;
        }
    }

    /// An `auto`-width table is as wide as its columns want, but no wider than the space it
    /// has, and never narrower than its columns' minimum, even when that overflows the
    /// space (CSS 2.1 §17.5.2.2).
    fn shrink_table_to_content(&mut self, containing_block: &Dimensions, style: &ComputedValues, style_tree: &StyleTree) {
        let avail = self.dimensions.content.width();
        if avail <= 0.0 {
            return;
        }
        let intr = if self.children.is_empty() {
            crate::table::IntrinsicWidth::default()
        } else {
            crate::table::table_intrinsic_width(self, avail, style_tree)
        };
        // Columns that cannot get narrower (unbreakable or `nowrap` content) make the
        // table wider than its container, which it then overflows.
        let used = intr.max_content.min(avail).max(intr.min_content);
        if (used - avail).abs() <= 0.5 {
            return;
        }
        let container_width = containing_block.content.width();
        let min_w = resolve_optional_length(&style.min_width, container_width).unwrap_or(0.0);
        let max_w = resolve_optional_length(&style.max_width, container_width).unwrap_or(f32::INFINITY);
        let w = css_clamp_size(used, min_w, max_w).min(avail.max(intr.min_content));
        let (mt, mb) = (self.dimensions.margin.top, self.dimensions.margin.bottom);
        self.solve_horizontal_margins(w, mt, mb, container_width, style);
        self.dimensions.content.size.width = w;
    }

    fn solve_horizontal_margins(
        &mut self,
        w: f32,
        m_top: f32,
        m_bottom: f32,
        container_width: f32,
        style: &ComputedValues,
    ) {
        let total_fixed = w
            + self.dimensions.padding.left
            + self.dimensions.padding.right
            + self.dimensions.border.left
            + self.dimensions.border.right;
        let underflow = container_width - total_fixed;

        // CSS 2.1 §10.3.5: a float's margins are used as specified (`auto` is 0). Solving
        // them against the line would make a `width:20px; margin-right:10px` float's
        // margin negative and pack the next float on top of it.
        if style.float_mode != nirvana_style::values::FloatMode::None {
            let side = |l: &Length| match l {
                Length::Auto => 0.0,
                other => length_to_px_or_pct(other, container_width),
            };
            self.dimensions.margin = EdgeSizes::new(
                m_top,
                side(&style.margin_right),
                m_bottom,
                side(&style.margin_left),
            );
            return;
        }

        match (style.margin_left, style.margin_right) {
            (Length::Auto, Length::Auto) => {
                let half = (underflow / 2.0).max(0.0);
                self.dimensions.margin = EdgeSizes::new(m_top, half, m_bottom, half);
            }
            (Length::Auto, mr_len) => {
                let mr = length_to_px_or_pct(&mr_len, container_width);
                let ml = underflow - mr;
                self.dimensions.margin = EdgeSizes::new(m_top, mr, m_bottom, ml);
            }
            (ml_len, Length::Auto) => {
                let ml = length_to_px_or_pct(&ml_len, container_width);
                let mr = underflow - ml;
                self.dimensions.margin = EdgeSizes::new(m_top, mr, m_bottom, ml);
            }
            (ml_len, mr_len) => {
                let ml = length_to_px_or_pct(&ml_len, container_width);
                let mr = if matches!(
                    style.position,
                    nirvana_style::values::Position::Absolute
                        | nirvana_style::values::Position::Fixed
                ) {
                    length_to_px_or_pct(&mr_len, container_width)
                } else {
                    underflow - ml
                };
                self.dimensions.margin = EdgeSizes::new(m_top, mr, m_bottom, ml);
            }
        }
    }

    fn calculate_block_position(&mut self, containing_block: &Dimensions) {
        let x = containing_block.content.x()
            + self.dimensions.margin.left
            + self.dimensions.border.left
            + self.dimensions.padding.left;
        let y = containing_block.content.y()
            + self.dimensions.margin.top
            + self.dimensions.border.top
            + self.dimensions.padding.top;
        self.dimensions.content.origin = Point::new(x, y);
    }

    pub(crate) fn layout_block_or_inline_children(
        &mut self,
        style: &ComputedValues,
        style_tree: &StyleTree,
    ) {
        if self.children.is_empty() {
            return;
        }

        let all_inline = self.children_flow_inline();
        if all_inline {
            let raw_w = self.dimensions.content.width();
            let max_w = if raw_w > 1.0 { raw_w.max(12.0) } else { 40.0 };
            let origin_x = self.dimensions.content.x();
            let start_y = self.dimensions.content.y();
            let mut cursor = InlineFlowCursor::new(origin_x, start_y, max_w, style.text_align);
            cursor.set_line_hint(crate::block_flow_text::used_line_height(style));
            cursor.strut_h = crate::block_flow_text::used_line_height(style);
            cursor.ellipsis = style.overflow_hidden
                && style.text_overflow == nirvana_style::values::TextOverflow::Ellipsis;
            if cursor.ellipsis {
                cursor.ellipsis_font = Some((style.font.clone(), style.font_size, style.letter_spacing));
            }

            let mut children = std::mem::take(&mut self.children);
            for child in &mut children {
                if child.is_out_of_flow() {
                    // CSS 2.1 §10.3.7 static position: an originally inline box sits where it
                    // would on the line; a block-level one starts a line of its own, below
                    // any content already on the current line.
                    let inline_origin = child
                        .pseudo_style()
                        .or_else(|| child.node_id().and_then(|id| style_tree.get_style(id)))
                        .is_some_and(|s| s.inline_before_blockify);
                    let rtl = style.direction == nirvana_style::values::Direction::Rtl;
                    let start_x = if rtl { cursor.right0 } else { cursor.left0 };
                    let at = if inline_origin || child.is_inline_level() {
                        Point::new(cursor.cursor_x, cursor.cursor_y)
                    } else if cursor.cursor_x > cursor.origin_x + 0.01 {
                        child.static_from_right = rtl;
                        Point::new(start_x, cursor.cursor_y + cursor.line_height)
                    } else {
                        child.static_from_right = rtl;
                        Point::new(start_x, cursor.cursor_y)
                    };
                    child.dimensions.content.origin = at;
                    continue;
                }
                flow_inline_box(child, &mut cursor, style, style_tree);
            }
            cursor.finish_line();
            let eff_align = if style.direction == nirvana_style::values::Direction::Rtl
                && style.text_align == nirvana_style::values::TextAlign::Left
            {
                nirvana_style::values::TextAlign::Right
            } else {
                style.text_align
            };
            self.inline_bottom = align_inline_children(&mut children, origin_x, max_w, eff_align, style_tree, &cursor.bands, Some(style));
            self.children = children;
            return;
        }

        // CSS 2.1 §9.5: floats live in the block formatting context (`float_ctx`). Floats
        // stack beside earlier ones, line boxes anywhere in the context get shorter next to
        // them, boxes that start a new context avoid them, and `clear` moves below them.
        let origin_x = self.dimensions.content.x();
        let parent_w = self.dimensions.content.width();
        let right_x = origin_x + parent_w;
        let mut cursor_y = self.dimensions.content.y();
        // Bottom margin of the previous in-flow block sibling, not yet resolved against
        // the next sibling's top margin.
        let mut pending: Option<f32> = None;

        let rtl = style.direction == nirvana_style::values::Direction::Rtl;
        for child in &mut self.children {
            if child.is_out_of_flow() {
                // CSS 2.1 §10.3.7 / §10.6.4 static position. A box that was block-level
                // starts at the container's start edge; one that was inline sits where an
                // empty line would put it: beside the floats there, moved by `text-align`.
                let inline_origin = child
                    .pseudo_style()
                    .or_else(|| child.node_id().and_then(|id| style_tree.get_style(id)))
                    .is_some_and(|s| s.inline_before_blockify);
                let y = cursor_y;
                let x = if inline_origin {
                    let line_h = crate::block_flow_text::used_line_height(style).max(1.0);
                    let (l, r) = crate::float_ctx::band(y, line_h, origin_x, right_x);
                    let align = match style.text_align {
                        nirvana_style::values::TextAlign::Left if rtl => nirvana_style::values::TextAlign::Right,
                        a => a,
                    };
                    match align {
                        nirvana_style::values::TextAlign::Left => l,
                        nirvana_style::values::TextAlign::Center => (l + r) * 0.5,
                        nirvana_style::values::TextAlign::Right => r,
                    }
                } else if rtl {
                    right_x
                } else {
                    origin_x
                };
                child.static_from_right = rtl;
                child.dimensions.content.origin = Point::new(x, y);
                continue;
            }
            let child_style = child
                .pseudo_style()
                .cloned()
                .or_else(|| child.node_id().and_then(|id| style_tree.get_style(id).cloned()))
                .unwrap_or_default();

            // Apply `clear: left | right | both` before placing this child
            let (clear_l, clear_r) = clear_sides(child_style.clear);
            let is_float = child_style.float_mode != nirvana_style::values::FloatMode::None;
            // On a float, `clear` only moves the float itself (below).
            if (clear_l || clear_r) && !is_float {
                // Clearance puts the border edge below the floats; it separates this box's
                // margin from the one above it.
                // CSS 2.1 §9.5.2: clearance is needed only when the border edge, placed as if
                // `clear` were not set (own top margin collapsed in), is above the floats;
                // it then puts that edge exactly at the floats' bottom.
                let mt = length_to_px_or_pct(&child_style.margin_top, parent_w);
                let hypothetical = cursor_y + pending.map_or(mt, |p| collapse_margins(p, mt));
                let cleared = crate::float_ctx::clear_y(clear_l, clear_r, f32::NEG_INFINITY);
                if cleared > hypothetical + 0.01 {
                    cursor_y = cleared - mt;
                    pending = None;
                }
            }

            if is_float {
                let left = child_style.float_mode == nirvana_style::values::FloatMode::Left;
                // Lay out floated box in its shrink-to-fit or explicit width
                let explicit_w =
                    resolve_optional_length(&child_style.width, parent_w).filter(|&w| w > 0.5);
                let float_avail_w = explicit_w.unwrap_or_else(|| {
                    crate::flex::estimate_flex_item_natural_width(
                        child, style, style_tree, parent_w,
                    )
                    .max(0.0)
                    .min(parent_w)
                });
                // A float's top is not above the previous block's bottom margin.
                let mut float_y = cursor_y + pending.unwrap_or(0.0).max(0.0);
                if clear_l || clear_r {
                    float_y = crate::float_ctx::clear_y(clear_l, clear_r, float_y);
                }
                let place_w = float_avail_w.min(parent_w.max(20.0));
                // CSS 2.1 §10.3.5: when a float has an explicit width (e.g. `width: 38%`),
                // its containing block width is the parent's content width so percentages
                // resolve once instead of being squared against `place_w`.
                let cb_w = if explicit_w.is_some() { parent_w } else { place_w };
                let float_cb = Dimensions {
                    content: Rect::new(origin_x, float_y, cb_w, 0.0),
                    ..Default::default()
                };
                let mark = crate::float_ctx::mark();
                child.layout_block(&float_cb, style_tree);
                // A relative offset moves the float's painting, not its place among floats.
                let (rel_dx, rel_dy) = crate::position::relative_offset(&child_style, &float_cb);
                let mut mb = child.dimensions.margin_box();
                mb.origin.x -= rel_dx;
                mb.origin.y -= rel_dy;
                let (fx, fy) =
                    crate::float_ctx::place(left, mb.width(), mb.height(), float_y, origin_x, right_x);
                let (dx, dy) = (fx - mb.x(), fy - mb.y());
                if dx.abs() > 0.01 || dy.abs() > 0.01 {
                    crate::length::translate_layout_box(child, dx, dy);
                    crate::float_ctx::shift_since(mark, dx, dy);
                }
                crate::float_ctx::add(
                    left,
                    Rect::new(fx, fy, mb.width(), mb.height()),
                    child.node_id().map(|id| id.raw() as u64),
                );
                continue;
            }

            let is_anon = child.box_type == BoxType::AnonymousBlock;
            // Where the border edge lands once margins collapse, if this box's own top
            // margin does not merge with its first child's.
            let mt_style = if is_anon {
                0.0
            } else {
                length_to_px_or_pct(&child_style.margin_top, parent_w)
            };
            let gap_guess = match pending {
                Some(prev) => collapse_margins(prev, mt_style),
                None => mt_style,
            };
            let border_y = cursor_y + gap_guess;

            // A box that starts a new formatting context goes beside the floats, or below
            // them when it does not fit (CSS 2.1 §9.5); any other box spans the whole
            // width and only its line boxes get shorter.
            let (child_x, child_w) = if !is_anon
                && crate::float_ctx::any()
                && establishes_bfc_from_style(child, &child_style)
            {
                let ml = length_to_px_or_pct(&child_style.margin_left, parent_w);
                let mr = length_to_px_or_pct(&child_style.margin_right, parent_w);
                // Its border box must fit beside the floats; margins may run under them.
                let need = resolve_optional_length(&child_style.width, parent_w)
                    .map(|w| {
                        let chrome = if child_style.box_sizing_border_box {
                            0.0
                        } else {
                            resolve_px_nonneg(&child_style.padding_left, parent_w)
                                + resolve_px_nonneg(&child_style.padding_right, parent_w)
                                + child_style.border_left_width
                                + child_style.border_right_width
                        };
                        w + chrome
                    })
                    // Auto width: it fits where its min-content width fits (Blink, Gecko).
                    .unwrap_or_else(|| {
                        crate::table::measure_subtree_intrinsic(child, style_tree, 0)
                            .min_content
                            .min(parent_w)
                    });
                let (mut y, mut l, mut r) = crate::float_ctx::find_fit(border_y, 1.0, need, origin_x, right_x);
                // Negative margins widen an auto-width box (CSS 2.1 §10.3.3); once they
                // are wider than the space beside the floats, the box goes below them
                // (what Blink and Gecko do; see floats-wrap-bfc-with-margin-*).
                let neg = -(ml.min(0.0) + mr.min(0.0));
                if matches!(child_style.width, Length::Auto) && neg > (r - l) + 0.5 && (r - l) < parent_w - 0.5 {
                    (y, l, r) = crate::float_ctx::find_fit(border_y, 1.0, parent_w + neg, origin_x, right_x);
                }
                if y > border_y + 0.01 {
                    // Moved below floats: clearance-like, the margin above no longer adjoins.
                    cursor_y = y - mt_style;
                    pending = None;
                }
                // Margins measure from the container's edges and may run under the floats:
                // the border box starts at the container edge plus the margin or at the
                // float's edge, whichever is further in.
                let x0 = (l - ml.max(0.0)).max(origin_x);
                let x1 = (r + mr.max(0.0)).min(right_x);
                if (x1 - x0) < parent_w - 0.5 { (x0, (x1 - x0).max(0.0)) } else { (origin_x, parent_w) }
            } else {
                (origin_x, parent_w)
            };

            // Height 0 stands for "indefinite": percentages then behave as `auto`.
            let lay_y = if is_anon { cursor_y + pending.map_or(0.0, |p| collapse_margins(p, 0.0)) } else {
                match pending {
                    Some(prev) => cursor_y + collapse_margins(prev, mt_style) - mt_style,
                    None => cursor_y,
                }
            };
            let child_cb = Dimensions {
                content: Rect::new(child_x, lay_y, child_w, self.percent_base_height.unwrap_or(0.0)),
                ..Default::default()
            };
            let mark = crate::float_ctx::mark();
            if is_anon {
                child.layout_anonymous_block(&child_cb, style, style_tree);
            } else {
                child.layout(&child_cb, style_tree);
                if child.is_block_level() {
                    child.collapse_margins_with_children(&child_style, style_tree);
                }
            }

            // CSS 2.1 §8.3.1: adjoining vertical margins of in-flow block siblings
            // collapse into one. `cursor_y` is the previous sibling's border-box bottom and
            // `pending` the margin still hanging below it.
            let (mt, mb) = (child.dimensions.margin.top, child.dimensions.margin.bottom);
            let gap = match pending {
                Some(prev) => collapse_margins(prev, mt),
                None => mt,
            };
            // The flow places the box where it would be without its relative offset, keeps
            // that offset on top, and continues below the unmoved box.
            let rel_dy = if is_anon {
                0.0
            } else {
                crate::position::relative_offset(&child_style, &child_cb).1
            };
            let border_top = child.dimensions.border_box().y() - rel_dy;
            let dy = cursor_y + gap - border_top;
            if dy.abs() > 0.01 {
                crate::length::translate_layout_box(child, 0.0, dy);
                crate::float_ctx::shift_since(mark, 0.0, dy);
            }
            if child.collapses_through() {
                // An empty block lets the margins above and below it meet.
                pending = Some(collapse_margins(gap, mb));
            } else {
                cursor_y = child.dimensions.border_box().bottom() - rel_dy;
                pending = Some(mb);
            }
            // `<br style="clear:both">` / `<br clear="all">` in a run of inline content:
            // what follows starts below the floats it clears.
            if is_anon {
                let (l, r) = inline_break_clearance(child, style_tree);
                if l || r {
                    let cleared = crate::float_ctx::clear_y(l, r, cursor_y);
                    if cleared > cursor_y + 0.01 {
                        cursor_y = cleared;
                        pending = None;
                    }
                }
            }
        }
    }

    /// Merges this block's top/bottom margins with those of its first/last in-flow child
    /// when nothing separates them (CSS 2.1 §8.3.1): no border, padding, clearance or
    /// new formatting context in between. Called by the parent's block flow, after this
    /// box is laid out and before it is placed.
    pub(crate) fn collapse_margins_with_children(&mut self, style: &ComputedValues, style_tree: &StyleTree) {
        let normal_flow = matches!(self.display_mode, Display::Block | Display::ListItem)
            && matches!(self.box_type, BoxType::BlockNode(_))
            && !style.overflow_hidden
            && style.float_mode == nirvana_style::values::FloatMode::None
            && !self.is_out_of_flow()
            && self.intrinsic_size.is_none();
        if !normal_flow {
            return;
        }
        let in_flow = |c: &LayoutBox| {
            !c.is_out_of_flow()
                && c.is_block_level()
                && c.pseudo_style()
                    .or_else(|| c.node_id().and_then(|id| style_tree.get_style(id)))
                    .is_none_or(|s| s.float_mode == nirvana_style::values::FloatMode::None)
        };
        let mut changed = false;

        // Top: the first child's margin escapes through this box's top edge.
        if self.dimensions.border.top == 0.0 && self.dimensions.padding.top == 0.0 {
            let content_top = self.dimensions.content.y();
            if let Some(first) = self.children.iter_mut().find(|c| in_flow(c)) {
                let m = first.dimensions.margin.top;
                let rel_dy = first
                    .node_id()
                    .and_then(|id| style_tree.get_style(id))
                    .map_or(0.0, |s| crate::position::relative_offset(s, &self.dimensions).1);
                let sits_at_top =
                    (first.dimensions.border_box().y() - rel_dy - (content_top + m)).abs() < 0.5;
                if m != 0.0 && sits_at_top {
                    let old = self.dimensions.margin.top;
                    let merged = collapse_margins(old, m);
                    first.dimensions.margin.top = 0.0;
                    let delta = merged - old;
                    self.dimensions.margin.top = merged;
                    self.dimensions.content.origin.y += delta;
                    for run in &mut self.text_runs {
                        run.rect.origin.y += delta;
                    }
                    for child in &mut self.children {
                        // Flow content moves up into the space the margin left; boxes
                        // positioned against this box move with it.
                        let dy = if child.is_out_of_flow() { delta } else { delta - m };
                        crate::length::translate_layout_box(child, 0.0, dy);
                    }
                    changed = true;
                }
            }
        }

        // Bottom: the last child's margin escapes through an auto-height bottom edge.
        let auto_height = matches!(style.height, Length::Auto)
            && matches!(style.min_height, Length::Auto | Length::Px(0.0));
        if auto_height && self.dimensions.border.bottom == 0.0 && self.dimensions.padding.bottom == 0.0
            && let Some(last) = self.children.iter_mut().rev().find(|c| in_flow(c)) {
                let m = last.dimensions.margin.bottom;
                if m != 0.0 {
                    last.dimensions.margin.bottom = 0.0;
                    self.own_margin_bottom.get_or_insert(self.dimensions.margin.bottom);
                    self.dimensions.margin.bottom = collapse_margins(self.dimensions.margin.bottom, m);
                    changed = true;
                }
            }
        if changed {
            self.calculate_block_height(style);
        }
    }

    /// True for an in-flow block with no height, border, padding or content: its own top
    /// and bottom margins collapse together (CSS 2.1 §8.3.1).
    fn collapses_through(&self) -> bool {
        let d = &self.dimensions;
        self.is_block_level()
            && self.intrinsic_size.is_none()
            && d.content.height() < 0.01
            && d.border.top == 0.0
            && d.border.bottom == 0.0
            && d.padding.top == 0.0
            && d.padding.bottom == 0.0
            && matches!(self.display_mode, Display::Block | Display::ListItem)
    }


    pub(crate) fn calculate_block_height(&mut self, style: &ComputedValues) {
        self.calculate_block_height_with_cb(0.0, style);
    }

    /// The content height this box will have regardless of its content, when its
    /// `height` is definite: fixed, a percentage of a definite `cb_h`, or decided by a
    /// flex container. Clamped by `min-height` / `max-height` like the final height.
    pub(crate) fn definite_content_height(&self, cb_h: f32, style: &ComputedValues) -> Option<f32> {
        if self.display_mode == Display::TableCell {
            return None;
        }
        let v_chrome = self.dimensions.padding.top
            + self.dimensions.padding.bottom
            + self.dimensions.border.top
            + self.dimensions.border.bottom;
        if let Some(bh) = self.forced_height {
            return Some((bh - v_chrome).max(0.0));
        }
        let resolve = |len: &Length| -> Option<f32> {
            match len {
                Length::Px(h) => Some(*h),
                Length::Percent(_) | Length::Calc(_) if cb_h > 0.0 => resolve_optional_length(len, cb_h),
                _ => None,
            }
        };
        let to_content = |h: f32| if style.box_sizing_border_box { (h - v_chrome).max(0.0) } else { h.max(0.0) };
        let h = to_content(resolve(&style.height)?);
        let min_h = resolve(&style.min_height).map_or(0.0, to_content);
        let max_h = resolve(&style.max_height).map_or(f32::INFINITY, to_content);
        let h = h.min(max_h).max(min_h);
        h.is_finite().then_some(h)
    }

    pub(crate) fn calculate_block_height_with_cb(&mut self, cb_h: f32, style: &ComputedValues) {
        let cb_h = cb_h.max(0.0);
        let resolve_h = |len: &Length| -> Option<f32> {
            match len {
                Length::Px(h) => Some(*h),
                Length::Percent(_) | Length::Calc(_) if cb_h > 0.0 => {
                    resolve_optional_length(len, cb_h)
                }
                _ => None,
            }
        };
        let v_chrome = self.dimensions.padding.top
            + self.dimensions.padding.bottom
            + self.dimensions.border.top
            + self.dimensions.border.bottom;
        // Under `box-sizing: border-box`, `min-height` (like `height` and `max-height`)
        // sizes the border box: `min-height: 100vh; padding: 40px` fills the screen once.
        let min_h = resolve_h(&style.min_height).map_or(0.0, |h| {
            if style.box_sizing_border_box {
                (h - v_chrome).max(0.0)
            } else {
                h.max(0.0)
            }
        });
        let max_h = resolve_h(&style.max_height).map(|h| {
            if style.box_sizing_border_box {
                (h - v_chrome).max(0.0)
            } else {
                h.max(0.0)
            }
        });
        let origin_y = self.dimensions.content.y();
        // `line-clamp`: cut the text after N lines; the block ends at the last kept line.
        let clamp_bottom = if style.line_clamp > 0 || style.line_clamp_auto {
            let right = self.dimensions.content.x() + self.dimensions.content.width();
            let limit = if style.line_clamp > 0 {
                crate::line_clamp::ClampLimit::Lines(style.line_clamp)
            } else if let Some(h) = max_h.or_else(|| {
                // `line-clamp: auto` clamps to the block size the box may take: its
                // `max-height`, or else its `height`, and never under its `min-height`.
                resolve_h(&style.height).map(|h| if style.box_sizing_border_box { (h - v_chrome).max(0.0) } else { h.max(0.0) })
            }) {
                crate::line_clamp::ClampLimit::Bottom(origin_y + h.max(min_h))
            } else {
                crate::line_clamp::ClampLimit::Lines(0)
            };
            {
                let ell = self.line_ellipsis.take().map_or_else(|| crate::line_clamp::Ellipsis::of(style), |e| *e);
                let bottom = crate::line_clamp::apply_line_clamp(self, limit, right, &ell);
                self.line_ellipsis = Some(Box::new(ell));
                bottom
            }
        } else {
            None
        };
        // Floats count only toward a formatting context root's height (`float_bottom`);
        // a plain block lets them hang out below it. (In a flex or grid container,
        // `float` does nothing and the child is an ordinary item.)
        let block_flow = matches!(
            self.display_mode,
            Display::Block | Display::ListItem | Display::InlineBlock | Display::TableCell
        ) || self.box_type == BoxType::AnonymousBlock;
        let children_h = self
            .children
            .iter()
            .filter(|c| !c.is_out_of_flow() && !(c.is_float && block_flow))
            .map(|c| {
                // A plain inline box's vertical padding, border and margin do not take
                // room in its line (CSS 2.1 §10.6.1): only its content does.
                if c.display_mode == Display::Inline && !c.is_replaced() && !c.is_float {
                    let content = c.dimensions.content;
                    return content.y() + content.height();
                }
                let mb = c.dimensions.margin_box();
                mb.y() + mb.height()
            })
            .chain(self.float_bottom)
            .chain(self.table_bottom)
            .chain(self.inline_bottom)
            // A grid is as tall as its rows, even where its items are shorter than them
            // (`align-items: start`) or it has none.
            .chain(
                self.grid_tracks
                    .as_ref()
                    .filter(|_| self.display_mode.is_grid() || style.is_grid)
                    .and_then(|t| t.rows.last())
                    .map(|r| origin_y + r.1),
            )
            .fold(origin_y, f32::max)
            - origin_y;

        let mut final_h = match resolve_h(&style.height) {
            Some(h) => {
                let adj_h = if style.box_sizing_border_box {
                    (h - v_chrome).max(0.0)
                } else {
                    h
                };
                let target_h = if self.display_mode == Display::TableCell {
                    adj_h.max(children_h)
                } else {
                    adj_h
                };
                target_h.max(min_h).max(0.0)
            }
            None => {
                if let Some(intrinsic) = self.intrinsic_size {
                    let eff_ratio = if style.aspect_ratio > 0.0 {
                        Some(style.aspect_ratio)
                    } else {
                        self.natural_ratio()
                    };
                    // The used width is already resolved; re-resolving a percentage against
                    // it would apply it twice (`width: 80%` gave 64%-tall images).
                    let w_used = self.dimensions.content.size.width;
                    let h = if let Some(ratio) = eff_ratio && w_used > 0.0 {
                        (w_used / ratio).max(0.0)
                    } else {
                        intrinsic.height
                    };
                    h.max(min_h)
                } else {
                    // Size containment: the box is as tall as if it were empty (or its
                    // `contain-intrinsic-height`); the contents overflow it.
                    let size_contained =
                        style.block_size_contained()
                            && style.display.takes_size_containment()
                            && self.display_mode.takes_size_containment();
                    let content_h = match clamp_bottom {
                        _ if size_contained => style.contain_intrinsic_height.unwrap_or(0.0),
                        Some(bottom) => (bottom - origin_y).max(0.0),
                        None => children_h,
                    };
                    let mut auto_h = content_h.max(min_h).max(0.0);
                    if let Some(ratio_h) =
                        self.aspect_ratio_content_height(style.aspect_ratio, style.box_sizing_border_box)
                    {
                        auto_h = auto_h.max(ratio_h);
                    }
                    auto_h
                }
            }
        };
        if let Some(mh) = max_h {
            final_h = final_h.min(mh).max(min_h);
        }
        if let Some(bh) = self.forced_height {
            // The flex container already applied min/max to this size.
            final_h = (bh - v_chrome).max(0.0);
        }
        self.dimensions.content.size.height = final_h;
    }

    fn layout_inline_standalone(&mut self, containing_block: &Dimensions, style_tree: &StyleTree) {
        let style = self
            .node_id()
            .and_then(|id| style_tree.get_style(id).cloned())
            .unwrap_or_default();
        let available_w = containing_block.content.width().max(40.0);
        let mut cursor = InlineFlowCursor::new(
            containing_block.content.x(),
            containing_block.content.y(),
            available_w,
            style.text_align,
        );
        flow_inline_box(self, &mut cursor, &style, style_tree);
    }
}

/// Whether an anonymous block's inline content holds a line break that clears left and/or
/// right floats (`br { clear: ... }`).
fn inline_break_clearance(anon: &LayoutBox, style_tree: &StyleTree) -> (bool, bool) {
    use nirvana_style::values::ClearMode;
    let (mut l, mut r) = (false, false);
    for c in &anon.children {
        if c.is_out_of_flow() || c.is_block_level() {
            continue;
        }
        if let Some(s) = c.node_id().and_then(|id| style_tree.get_style(id)) {
            match s.clear {
                ClearMode::Left => l = true,
                ClearMode::Right => r = true,
                ClearMode::Both => {
                    l = true;
                    r = true;
                }
                ClearMode::None => {}
            }
        }
        let (cl, cr) = inline_break_clearance(c, style_tree);
        l |= cl;
        r |= cr;
    }
    (l, r)
}

pub(crate) fn clear_sides(c: nirvana_style::values::ClearMode) -> (bool, bool) {
    use nirvana_style::values::ClearMode;
    match c {
        ClearMode::Left => (true, false),
        ClearMode::Right => (false, true),
        ClearMode::Both => (true, true),
        ClearMode::None => (false, false),
    }
}

/// Whether a box starts a new block formatting context (CSS 2.1 §9.4.1, CSS Display 3):
/// its content keeps its own floats, and it avoids the floats around it.
pub(crate) fn establishes_bfc_from_style(b: &LayoutBox, style: &ComputedValues) -> bool {
    use nirvana_style::values::{FloatMode, Overflow, Position};
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    style.float_mode != FloatMode::None
        || matches!(style.position, Position::Absolute | Position::Fixed)
        || matches!(
            b.display_mode,
            Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::Flex
                | Display::Grid
                | Display::Table
                | Display::TableCell
                | Display::TableRow
                | Display::TableRowGroup
        )
        || style.flow_root
        // A line-clamp container is an independent formatting context (CSS Overflow 4).
        || style.line_clamp > 0
        || style.line_clamp_auto
        || scrolls(style.overflow_x)
        || scrolls(style.overflow_y)
        || b.is_replaced()
}

/// Runs `f` as the layout of a box that starts its own formatting context (an atomic
/// inline): its floats stay inside it. `items_fc` marks a flex or grid container, whose
/// children each start their own context too. Returns `f`'s result and the bottom of the
/// lowest float inside, which the box grows to hold (CSS 2.1 §10.6.7).
pub(crate) fn in_new_formatting_context<R>(items_fc: bool, f: impl FnOnce() -> R) -> (R, Option<f32>) {
    let prev = IN_NON_BLOCK_FC.with(|c| c.replace(items_fc));
    crate::float_ctx::push();
    let r = f();
    let bottom = crate::float_ctx::max_bottom();
    crate::float_ctx::pop();
    IN_NON_BLOCK_FC.with(|c| c.set(prev));
    (r, bottom)
}

thread_local! {
    /// Set while a flex, grid or table container lays out its children: each of them
    /// starts its own block formatting context.
    static IN_NON_BLOCK_FC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many `line-clamp` containers enclose the box being laid out: their nested
    /// blocks keep the style their last line's ellipsis is drawn in.
    static IN_LINE_CLAMP: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
