//! W3C CSS Anchor Positioning Level 1 (`anchor-name`, `position-anchor`, `anchor()`,
//! `anchor-size()`, `position-area`, and `position-try-fallbacks: flip-block | flip-inline | flip-start`).
#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::writing_mode::PhysicalRect;

/// Edge keyword inside `anchor(<name>? <side>, <fallback>?)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    Top,
    Bottom,
    Left,
    Right,
    Center,
    /// Percentage `[0.0, 1.0]` along the axis.
    Percent(f32),
}

/// Dimension keyword inside `anchor-size(<name>? <dim>, <fallback>?)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorDimension {
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

/// W3C `position-try-fallbacks` tactic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryTactic {
    FlipBlock,
    FlipInline,
    FlipStart,
}

/// Simplified `position-area` grid placement relative to an anchor box (3x3 grid around anchor).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionAreaAxis {
    Start,
    Center,
    End,
    SpanStart,
    SpanEnd,
    SpanAll,
}

/// Resolved anchor registry collected during layout (`anchor-name: --my-btn`).
#[derive(Debug, Clone, Default)]
pub struct AnchorRegistry {
    anchors: HashMap<String, PhysicalRect>,
}

impl AnchorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, name: impl Into<String>, rect: PhysicalRect) {
        self.anchors.insert(name.into(), rect);
    }

    pub fn get(&self, name: &str) -> Option<PhysicalRect> {
        self.anchors.get(name).copied()
    }

    /// Evaluates `anchor(<name> <side>)` along the horizontal (`is_horizontal = true`) or vertical axis.
    pub fn eval_anchor(&self, name: &str, side: AnchorSide, is_horizontal: bool) -> Option<f32> {
        let r = self.anchors.get(name)?;
        match (side, is_horizontal) {
            (AnchorSide::Left, true) => Some(r.x),
            (AnchorSide::Right, true) => Some(r.x + r.width),
            (AnchorSide::Center, true) => Some(r.x + r.width * 0.5),
            (AnchorSide::Percent(p), true) => Some(r.x + r.width * p),
            (AnchorSide::Top, false) => Some(r.y),
            (AnchorSide::Bottom, false) => Some(r.y + r.height),
            (AnchorSide::Center, false) => Some(r.y + r.height * 0.5),
            (AnchorSide::Percent(p), false) => Some(r.y + r.height * p),
            _ => None,
        }
    }

    /// Evaluates `anchor-size(<name> <dimension>)`.
    pub fn eval_anchor_size(&self, name: &str, dim: AnchorDimension) -> Option<f32> {
        let r = self.anchors.get(name)?;
        match dim {
            AnchorDimension::Width | AnchorDimension::Inline | AnchorDimension::SelfInline => Some(r.width),
            AnchorDimension::Height | AnchorDimension::Block | AnchorDimension::SelfBlock => Some(r.height),
        }
    }
}

/// Placement specification for an anchor-positioned popover/tooltip box.
#[derive(Debug, Clone)]
pub struct AnchorPlacementSpec {
    pub anchor_name: String,
    pub area_block: PositionAreaAxis,
    pub area_inline: PositionAreaAxis,
    pub box_width: f32,
    pub box_height: f32,
    pub gap: f32,
    pub fallbacks: Vec<TryTactic>,
}

/// Resolves an anchor-positioned box with `position-try-fallbacks` overflow avoidance
/// against `viewport` (CSS Anchor Positioning Level 1 §5).
pub fn resolve_anchor_box(
    registry: &AnchorRegistry,
    spec: &AnchorPlacementSpec,
    viewport: PhysicalRect,
) -> Option<PhysicalRect> {
    let anchor = registry.get(&spec.anchor_name)?;
    let initial = compute_area_rect(anchor, spec.area_block, spec.area_inline, spec.box_width, spec.box_height, spec.gap);
    if fits_in_viewport(initial, viewport) {
        return Some(initial);
    }

    for &tactic in &spec.fallbacks {
        let (nb, ni) = apply_tactic(spec.area_block, spec.area_inline, tactic);
        let candidate = compute_area_rect(anchor, nb, ni, spec.box_width, spec.box_height, spec.gap);
        if fits_in_viewport(candidate, viewport) {
            return Some(candidate);
        }
    }

    // Also try combined flip-block + flip-inline if both were listed.
    if spec.fallbacks.contains(&TryTactic::FlipBlock) && spec.fallbacks.contains(&TryTactic::FlipInline) {
        let (nb, ni) = (flip_axis(spec.area_block), flip_axis(spec.area_inline));
        let candidate = compute_area_rect(anchor, nb, ni, spec.box_width, spec.box_height, spec.gap);
        if fits_in_viewport(candidate, viewport) {
            return Some(candidate);
        }
    }

    Some(initial)
}

fn flip_axis(a: PositionAreaAxis) -> PositionAreaAxis {
    match a {
        PositionAreaAxis::Start => PositionAreaAxis::End,
        PositionAreaAxis::End => PositionAreaAxis::Start,
        PositionAreaAxis::SpanStart => PositionAreaAxis::SpanEnd,
        PositionAreaAxis::SpanEnd => PositionAreaAxis::SpanStart,
        other => other,
    }
}

fn apply_tactic(b: PositionAreaAxis, i: PositionAreaAxis, t: TryTactic) -> (PositionAreaAxis, PositionAreaAxis) {
    match t {
        TryTactic::FlipBlock => (flip_axis(b), i),
        TryTactic::FlipInline => (b, flip_axis(i)),
        TryTactic::FlipStart => (i, b),
    }
}

fn compute_area_rect(
    anchor: PhysicalRect,
    block: PositionAreaAxis,
    inline: PositionAreaAxis,
    w: f32,
    h: f32,
    gap: f32,
) -> PhysicalRect {
    let y = match block {
        PositionAreaAxis::Start => anchor.y - h - gap,
        PositionAreaAxis::Center | PositionAreaAxis::SpanAll => anchor.y + (anchor.height - h) * 0.5,
        PositionAreaAxis::End => anchor.y + anchor.height + gap,
        PositionAreaAxis::SpanStart => anchor.y + anchor.height - h,
        PositionAreaAxis::SpanEnd => anchor.y,
    };
    let x = match inline {
        PositionAreaAxis::Start => anchor.x - w - gap,
        PositionAreaAxis::Center | PositionAreaAxis::SpanAll => anchor.x + (anchor.width - w) * 0.5,
        PositionAreaAxis::End => anchor.x + anchor.width + gap,
        PositionAreaAxis::SpanStart => anchor.x + anchor.width - w,
        PositionAreaAxis::SpanEnd => anchor.x,
    };
    PhysicalRect { x, y, width: w, height: h }
}

fn fits_in_viewport(r: PhysicalRect, vp: PhysicalRect) -> bool {
    r.x >= vp.x - 0.5
        && r.y >= vp.y - 0.5
        && r.x + r.width <= vp.x + vp.width + 0.5
        && r.y + r.height <= vp.y + vp.height + 0.5
}
