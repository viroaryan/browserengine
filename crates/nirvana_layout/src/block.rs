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
        } else if self.shrink_to_fit && !self.is_replaced() && resolve_optional_length(&style.width, containing_block.content.width()).is_none() {
            self.shrink_width_to_content(containing_block, style, style_tree);
        }

        // 2. Resolve top-left content origin
        self.calculate_block_position(containing_block);
        self.percent_base_height = self.definite_content_height(containing_block.content.height(), style);

        // 3. Pass 1: Lay out all in-flow descendants via the appropriate formatting context
        match self.display_mode {
            Display::Table => crate::table::layout_table(self, style_tree),
            Display::TableRow => crate::table::layout_standalone_table_row(self, style_tree),
            Display::Grid | Display::InlineGrid => {
                crate::grid::layout_grid(self, style, style_tree);
            }
            Display::Flex | Display::InlineFlex => {
                if style.is_grid {
                    crate::grid::layout_grid(self, style, style_tree);
                } else {
                    crate::flex::layout_flex(self, style, style_tree);
                }
            }
            _ => self.layout_block_or_inline_children(style, style_tree),
        }

        // 4. Final height resolution (must precede Pass 2 so `padding_box()` has final height!)
        self.calculate_block_height_with_cb(containing_block.content.height(), style);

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
        let mut anon_style = ComputedValues::default();
        anon_style.text_align = parent_style.text_align;
        anon_style.font = parent_style.font.clone();
        anon_style.font_size = parent_style.font_size;
        anon_style.font_weight = parent_style.font_weight;
        anon_style.line_height = parent_style.line_height;
        anon_style.letter_spacing = parent_style.letter_spacing;
        anon_style.white_space = parent_style.white_space;
        anon_style.text_transform = parent_style.text_transform;
        anon_style.direction = parent_style.direction;
        anon_style.overflow_wrap = parent_style.overflow_wrap;
        anon_style.word_break = parent_style.word_break;
        anon_style.text_indent = parent_style.text_indent;
        anon_style.text_overflow = parent_style.text_overflow;
        anon_style.overflow_hidden = parent_style.overflow_hidden;
        self.calculate_block_width(containing_block, &anon_style, style_tree);
        self.calculate_block_position(containing_block);
        // Percentages inside an anonymous block resolve against the real parent's height.
        let base = containing_block.content.height();
        self.percent_base_height = (base > 0.0).then_some(base);
        self.layout_block_or_inline_children(&anon_style, style_tree);
        self.calculate_block_height(&anon_style);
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
            let fit_border = crate::flex::estimate_flex_item_natural_width(
                self,
                style,
                style_tree,
                container_width,
            );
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
                            if intrinsic.height > 0.0 {
                                h * (intrinsic.width / intrinsic.height)
                            } else {
                                intrinsic.width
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

        let all_inline = self.children.iter().all(|c| c.is_inline_level());
        if all_inline {
            let raw_w = self.dimensions.content.width();
            let max_w = if raw_w > 1.0 { raw_w.max(12.0) } else { 40.0 };
            let origin_x = self.dimensions.content.x();
            let start_y = self.dimensions.content.y();
            let mut cursor = InlineFlowCursor::new(origin_x, start_y, max_w, style.text_align);

            let mut children = std::mem::take(&mut self.children);
            for child in &mut children {
                if child.is_out_of_flow() {
                    child.dimensions.content.origin = Point::new(cursor.cursor_x, cursor.cursor_y);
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
            align_inline_children(&mut children, origin_x, max_w, eff_align, style_tree);
            self.children = children;
            return;
        }

        // CSS 2.1 §9.5 Real Float Exclusion Context + `clear: left | right | both`
        let origin_x = self.dimensions.content.x();
        let parent_w = self.dimensions.content.width();
        let mut cursor_y = self.dimensions.content.y();
        // Bottom margin of the previous in-flow block sibling, not yet resolved against
        // the next sibling's top margin.
        let mut pending: Option<f32> = None;
        let mut left_floats: Vec<(f32, f32)> = Vec::new();  // (right_x, bottom_y)
        let mut right_floats: Vec<(f32, f32)> = Vec::new(); // (left_x, bottom_y)

        let active_band = |y: f32, lf: &[(f32, f32)], rf: &[(f32, f32)]| -> (f32, f32) {
            let mut l = origin_x;
            for &(rx, by) in lf {
                if by > y + 0.5 {
                    l = l.max(rx);
                }
            }
            let mut r = origin_x + parent_w;
            for &(lx, by) in rf {
                if by > y + 0.5 {
                    r = r.min(lx);
                }
            }
            (l, (r - l).max(0.0))
        };

        for child in &mut self.children {
            if child.is_out_of_flow() {
                child.dimensions.content.origin = Point::new(origin_x, cursor_y);
                continue;
            }
            let child_style = child
                .node_id()
                .and_then(|id| style_tree.get_style(id).cloned())
                .unwrap_or_default();

            // Apply `clear: left | right | both` before placing this child
            let before_clear = cursor_y;
            match child_style.clear {
                nirvana_style::values::ClearMode::Left => {
                    for &(_, by) in &left_floats {
                        cursor_y = cursor_y.max(by);
                    }
                }
                nirvana_style::values::ClearMode::Right => {
                    for &(_, by) in &right_floats {
                        cursor_y = cursor_y.max(by);
                    }
                }
                nirvana_style::values::ClearMode::Both => {
                    for &(_, by) in left_floats.iter().chain(right_floats.iter()) {
                        cursor_y = cursor_y.max(by);
                    }
                }
                nirvana_style::values::ClearMode::None => {}
            }
            if cursor_y > before_clear + 0.01 {
                // Clearance separates this box's margin from the one above it.
                pending = None;
            }

            if child_style.float_mode != nirvana_style::values::FloatMode::None {
                // Lay out floated box in its shrink-to-fit or explicit width
                let explicit_w =
                    resolve_optional_length(&child_style.width, parent_w).filter(|&w| w > 0.5);
                let float_avail_w = explicit_w.unwrap_or_else(|| {
                    crate::flex::estimate_flex_item_natural_width(
                        child, style, style_tree, parent_w,
                    )
                    .max(20.0)
                    .min(parent_w)
                });
                let mut float_y = cursor_y + pending.unwrap_or(0.0).max(0.0);
                let (mut band_l, mut band_w) = active_band(float_y, &left_floats, &right_floats);
                if band_w < float_avail_w - 0.5
                    && (!left_floats.is_empty() || !right_floats.is_empty())
                {
                    let next_y = left_floats
                        .iter()
                        .chain(right_floats.iter())
                        .filter(|&&(_, by)| by > float_y + 0.5)
                        .map(|&(_, by)| by)
                        .fold(f32::INFINITY, f32::min);
                    if next_y.is_finite() {
                        float_y = next_y;
                        (band_l, band_w) = active_band(float_y, &left_floats, &right_floats);
                    }
                }
                let place_w = float_avail_w.min(parent_w.max(20.0));
                let place_x = match child_style.float_mode {
                    nirvana_style::values::FloatMode::Left => band_l,
                    nirvana_style::values::FloatMode::Right => {
                        (band_l + band_w - place_w).max(origin_x)
                    }
                    nirvana_style::values::FloatMode::None => band_l,
                };
                let float_cb = Dimensions {
                    content: Rect::new(place_x, float_y, place_w, 0.0),
                    ..Default::default()
                };
                child.layout_block(&float_cb, style_tree);
                // A relative offset moves the float's painting, not its place among floats.
                let (rel_dx, rel_dy) = crate::position::relative_offset(&child_style, &float_cb);
                let mut mb = child.dimensions.margin_box();
                mb.origin.x -= rel_dx;
                mb.origin.y -= rel_dy;
                let target_x = match child_style.float_mode {
                    nirvana_style::values::FloatMode::Left => band_l,
                    nirvana_style::values::FloatMode::Right => {
                        (band_l + band_w - mb.width()).max(origin_x)
                    }
                    nirvana_style::values::FloatMode::None => band_l,
                };
                let dx = target_x - mb.x();
                if dx.abs() > 0.25 {
                    crate::length::translate_layout_box(child, dx, 0.0);
                }
                let mut final_mb = child.dimensions.margin_box();
                final_mb.origin.x -= rel_dx;
                final_mb.origin.y -= rel_dy;
                match child_style.float_mode {
                    nirvana_style::values::FloatMode::Left => {
                        left_floats.push((final_mb.right(), final_mb.bottom()));
                    }
                    nirvana_style::values::FloatMode::Right => {
                        right_floats.push((final_mb.x(), final_mb.bottom()));
                    }
                    nirvana_style::values::FloatMode::None => {}
                }
                continue;
            }

            let (band_l, band_w) = active_band(cursor_y, &left_floats, &right_floats);
            let (child_x, child_w) = if band_w >= 48.0 && band_w < parent_w - 1.0 {
                (band_l, band_w)
            } else if band_w < 48.0 && (!left_floats.is_empty() || !right_floats.is_empty()) {
                for &(_, by) in left_floats.iter().chain(right_floats.iter()) {
                    cursor_y = cursor_y.max(by);
                }
                (origin_x, parent_w)
            } else {
                (origin_x, parent_w)
            };

            // Height 0 stands for "indefinite": percentages then behave as `auto`.
            let child_cb = Dimensions {
                content: Rect::new(child_x, cursor_y, child_w, self.percent_base_height.unwrap_or(0.0)),
                ..Default::default()
            };
            if child.box_type == BoxType::AnonymousBlock {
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
            let rel_dy = if child.box_type == BoxType::AnonymousBlock {
                0.0
            } else {
                crate::position::relative_offset(&child_style, &child_cb).1
            };
            let border_top = child.dimensions.border_box().y() - rel_dy;
            let dy = cursor_y + gap - border_top;
            if dy.abs() > 0.01 {
                crate::length::translate_layout_box(child, 0.0, dy);
            }
            if child.collapses_through() {
                // An empty block lets the margins above and below it meet.
                pending = Some(collapse_margins(gap, mb));
            } else {
                cursor_y = child.dimensions.border_box().bottom() - rel_dy;
                pending = Some(mb);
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
                && c.node_id()
                    .and_then(|id| style_tree.get_style(id))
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
        if auto_height && self.dimensions.border.bottom == 0.0 && self.dimensions.padding.bottom == 0.0 {
            if let Some(last) = self.children.iter_mut().rev().find(|c| in_flow(c)) {
                let m = last.dimensions.margin.bottom;
                if m != 0.0 {
                    last.dimensions.margin.bottom = 0.0;
                    self.dimensions.margin.bottom = collapse_margins(self.dimensions.margin.bottom, m);
                    changed = true;
                }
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
        let min_h = resolve_h(&style.min_height).unwrap_or(0.0).max(0.0);
        let v_chrome = self.dimensions.padding.top
            + self.dimensions.padding.bottom
            + self.dimensions.border.top
            + self.dimensions.border.bottom;
        let max_h = resolve_h(&style.max_height).map(|h| {
            if style.box_sizing_border_box {
                (h - v_chrome).max(0.0)
            } else {
                h.max(0.0)
            }
        });
        let origin_y = self.dimensions.content.y();
        // `line-clamp`: cut the text after N lines; the block ends at the last kept line.
        let clamp_bottom = if style.line_clamp > 0 {
            let right = self.dimensions.content.x() + self.dimensions.content.width();
            crate::line_clamp::apply_line_clamp(self, style.line_clamp, right)
        } else {
            None
        };
        let children_h = self
            .children
            .iter()
            .filter(|c| !c.is_out_of_flow())
            .map(|c| {
                let mb = c.dimensions.margin_box();
                mb.y() + mb.height()
            })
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
                    } else if intrinsic.width > 0.0 && intrinsic.height > 0.0 {
                        Some(intrinsic.width / intrinsic.height)
                    } else {
                        None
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
                    let content_h = match clamp_bottom {
                        Some(bottom) => (bottom - origin_y).max(0.0),
                        None => children_h,
                    };
                    let mut auto_h = content_h.max(min_h).max(0.0);
                    if style.aspect_ratio > 0.0 && self.dimensions.content.size.width > 0.0 {
                        let ratio_h = self.dimensions.content.size.width / style.aspect_ratio;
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
