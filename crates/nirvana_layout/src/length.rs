//! Length resolution, safe CSS size clamping, and subtree box translation helpers.

use crate::box_type::LayoutBox;
use nirvana_style::values::Length;

pub(crate) fn translate_layout_box(box_ref: &mut LayoutBox, dx: f32, dy: f32) {
    box_ref.dimensions.content.origin.x += dx;
    box_ref.dimensions.content.origin.y += dy;
    for run in &mut box_ref.text_runs {
        run.rect.origin.x += dx;
        run.rect.origin.y += dy;
    }
    for child in &mut box_ref.children {
        // `position: fixed` descendants are anchored to the viewport initial containing block,
        // never shifted by an ancestor's flow position or offset.
        if child.position_mode != nirvana_style::values::Position::Fixed {
            translate_layout_box(child, dx, dy);
        }
    }
}

#[inline]
pub(crate) fn length_to_px_or_pct(len: &Length, container_w: f32) -> f32 {
    match len {
        Length::Px(p) => *p,
        Length::Percent(pct) => (pct / 100.0) * container_w,
        Length::Calc(c) => c.resolve(container_w),
        Length::Auto => 0.0,
    }
}

#[inline]
pub(crate) fn resolve_px_nonneg(len: &Length, container_w: f32) -> f32 {
    length_to_px_or_pct(len, container_w).max(0.0)
}

#[inline]
pub(crate) fn resolve_optional_length(len: &Length, container_w: f32) -> Option<f32> {
    match len {
        Length::Px(p) => Some(*p),
        Length::Percent(pct) => Some((pct / 100.0) * container_w),
        Length::Calc(c) => Some(c.resolve(container_w)),
        Length::Auto => None,
    }
}

/// Safely clamps a CSS size so `min_val` takes precedence over `max_val` per CSS Sizing and NaN values never panic.
#[inline]
pub(crate) fn css_clamp_size(val: f32, min_val: f32, max_val: f32) -> f32 {
    let lo = if min_val.is_finite() { min_val.max(0.0) } else { 0.0 };
    let hi = if max_val.is_finite() { max_val.max(0.0) } else { f32::MAX };
    if !val.is_finite() {
        return lo;
    }
    val.min(hi).max(lo).max(0.0)
}
