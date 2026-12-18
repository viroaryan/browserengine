//! Resolved values for `getComputedStyle` (CSSOM §9, "resolved value").
//!
//! For most properties the resolved value is the computed value, which the style tree
//! already holds. A handful of properties instead report the *used* value whenever the
//! element is rendered, so scripts reading them see pixels from layout:
//!
//! - `width` / `height` (unless the box is inline and not replaced),
//! - `margin-*` and `padding-*`,
//! - `top` / `right` / `bottom` / `left`, which follow the special rules of
//!   CSS Position §4 ("resolved value special case"): static boxes keep the computed
//!   value, sticky boxes keep `auto` but absolutize percentages, relatively positioned
//!   boxes resolve `auto` against the opposite side, and absolutely positioned boxes
//!   report where layout put them unless both sides were given.
//!
//! [`collect_used_boxes`] gathers, per element, the box geometry layout produced and the
//! containing block that the element's percentages resolve against.
//! [`resolved_value`] turns one property of one element into its resolved string, or
//! `None` when the computed value is already the answer.

use std::collections::HashMap;

use nirvana_core::geometry::Rect;
use nirvana_dom::NodeId;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::dimensions::{Dimensions, EdgeSizes};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{ComputedValues, Display, Length, Position};

/// The geometry layout gave one element's principal box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsedBox {
    /// Content box in page coordinates.
    pub content: Rect,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub margin: EdgeSizes,
    /// The rectangle the element's inset and percentage values resolve against: the
    /// padding box of the positioned ancestor for absolute and fixed boxes, and the
    /// content box of the containing block otherwise.
    pub containing_block: Rect,
    /// An inline box that is not replaced: `width` / `height` do not apply to it.
    pub inline_non_replaced: bool,
}

impl UsedBox {
    fn margin_box(&self) -> Rect {
        let d = Dimensions {
            content: self.content,
            padding: self.padding,
            border: self.border,
            margin: self.margin,
        };
        d.margin_box()
    }
}

/// Used geometry per element box, and per generated `::before` / `::after` box.
#[derive(Debug, Clone, Default)]
pub struct UsedBoxes {
    nodes: HashMap<NodeId, UsedBox>,
    pseudos: HashMap<(NodeId, bool), UsedBox>,
}

impl UsedBoxes {
    /// The box of element `id`, if layout produced one.
    pub fn get(&self, id: &NodeId) -> Option<&UsedBox> {
        self.nodes.get(id)
    }

    /// The generated `::after` (`after`) or `::before` box of `host`.
    pub fn pseudo(&self, host: NodeId, after: bool) -> Option<&UsedBox> {
        self.pseudos.get(&(host, after))
    }

    /// How many element boxes were collected.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether no element box was collected.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[derive(Clone, Copy)]
struct Containers {
    /// Content box of the nearest block container (in-flow and sticky boxes).
    flow: Rect,
    /// Padding box of the nearest positioned (or transformed) ancestor.
    absolute: Rect,
    /// Padding box of the nearest transformed ancestor, else the viewport.
    fixed: Rect,
}

/// Collects the used geometry of every element box under `root`. `viewport` is the
/// initial containing block.
pub fn collect_used_boxes(root: &LayoutBox, st: &StyleTree, viewport: (f32, f32)) -> UsedBoxes {
    let icb = Rect::new(0.0, 0.0, viewport.0.max(0.0), viewport.1.max(0.0));
    let mut out = UsedBoxes::default();
    let start = Containers { flow: icb, absolute: icb, fixed: icb };
    walk(root, st, start, &mut out, 0);
    out
}

/// Deep trees are cut off rather than risking the stack; boxes past the limit simply
/// report computed values.
const MAX_DEPTH: usize = 2048;

fn walk(b: &LayoutBox, st: &StyleTree, cbs: Containers, out: &mut UsedBoxes, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    let element = match b.box_type {
        BoxType::BlockNode(id) | BoxType::InlineNode(id) => Some(id),
        _ => None,
    };
    let style = element.and_then(|id| st.get_style(id));
    let pseudo_key = match b.box_type {
        // An inside list marker is a `::marker`, not the item's `::before`.
        BoxType::PseudoElement { host, after } if !b.is_list_marker => Some((host, after)),
        _ => None,
    };
    let fresh = match (element, pseudo_key) {
        (Some(id), _) => !out.nodes.contains_key(&id),
        (None, Some(k)) => !out.pseudos.contains_key(&k),
        _ => false,
    };
    if fresh {
        let own_style = style.or(b.pseudo_style.as_deref());
        let position = own_style.map(|s| s.position).unwrap_or(b.position_mode);
        let containing_block = match position {
            Position::Absolute => cbs.absolute,
            Position::Fixed => cbs.fixed,
            _ => cbs.flow,
        };
        let display = own_style.map(|s| s.display).unwrap_or(b.display_mode);
        let inline_non_replaced = match b.box_type {
            BoxType::InlineNode(_) => display == Display::Inline && b.intrinsic_size.is_none(),
            BoxType::PseudoElement { .. } => display == Display::Inline,
            _ => false,
        };
        let used = UsedBox {
            content: b.dimensions.content,
            padding: b.dimensions.padding,
            border: b.dimensions.border,
            margin: b.dimensions.margin,
            containing_block,
            inline_non_replaced,
        };
        match (element, pseudo_key) {
            (Some(id), _) => {
                out.nodes.insert(id, used);
            }
            (None, Some(k)) => {
                out.pseudos.insert(k, used);
            }
            _ => {}
        }
    }
    let mut next = cbs;
    let block_container = match b.box_type {
        BoxType::BlockNode(_) | BoxType::AnonymousBlock => true,
        BoxType::PseudoElement { .. } => b.display_mode != Display::Inline,
        _ => false,
    };
    if block_container {
        next.flow = b.dimensions.content;
    }
    if let Some(s) = style {
        let transformed = !s.transform_ops.is_empty() || !s.transform.is_identity() || !s.filters.is_empty();
        if s.position != Position::Static || transformed {
            next.absolute = b.dimensions.padding_box();
        }
        if transformed {
            next.fixed = b.dimensions.padding_box();
        }
    }
    for c in &b.children {
        walk(c, st, next, out, depth + 1);
    }
}

/// Formats a used length in CSS pixels the way browsers serialize them: no trailing
/// zeros, no negative zero, and layout noise below 1/1000 px dropped.
pub fn fmt_px(v: f32) -> String {
    if !v.is_finite() {
        return "0px".to_string();
    }
    let r = ((v as f64) * 1000.0).round() / 1000.0;
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r}px")
}

/// Resolves a computed length against `basis` (for percentages), or `None` for `auto`.
fn absolutize(l: &Length, basis: f32) -> Option<f32> {
    match l {
        Length::Auto => None,
        Length::Px(p) => Some(*p),
        Length::Percent(p) => Some(p / 100.0 * basis),
        Length::Calc(c) => Some(c.resolve(basis)),
    }
}

/// `computed` when it is a fixed length, else the used value from layout.
fn fixed_or(computed: &Length, used: f32) -> f32 {
    match computed {
        Length::Px(p) => *p,
        _ => used,
    }
}

/// The properties whose resolved value can come from layout.
pub fn is_layout_dependent(prop: &str) -> bool {
    matches!(
        prop,
        "width"
            | "height"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "top"
            | "right"
            | "bottom"
            | "left"
    )
}

/// The resolved value of `prop` for an element with computed style `s` and used box
/// `used`, or `None` when it is the computed value.
pub fn resolved_value(s: &ComputedValues, used: Option<&UsedBox>, prop: &str) -> Option<String> {
    let u = used?;
    if matches!(s.display, Display::None | Display::Contents) {
        return None;
    }
    let v = match prop {
        "width" => {
            if u.inline_non_replaced {
                return None;
            }
            let mut w = u.content.width();
            if s.box_sizing_border_box {
                w += u.padding.left + u.padding.right + u.border.left + u.border.right;
            }
            w
        }
        "height" => {
            if u.inline_non_replaced {
                return None;
            }
            let mut h = u.content.height();
            if s.box_sizing_border_box {
                h += u.padding.top + u.padding.bottom + u.border.top + u.border.bottom;
            }
            h
        }
        // A fixed length is its own used value. Layout's edges can differ from it
        // (collapsed or over-constrained margins), but scripts read the property.
        "margin-top" => fixed_or(&s.margin_top, u.margin.top),
        "margin-right" => fixed_or(&s.margin_right, u.margin.right),
        "margin-bottom" => fixed_or(&s.margin_bottom, u.margin.bottom),
        "margin-left" => fixed_or(&s.margin_left, u.margin.left),
        "padding-top" => fixed_or(&s.padding_top, u.padding.top),
        "padding-right" => fixed_or(&s.padding_right, u.padding.right),
        "padding-bottom" => fixed_or(&s.padding_bottom, u.padding.bottom),
        "padding-left" => fixed_or(&s.padding_left, u.padding.left),
        "top" | "right" | "bottom" | "left" => return resolved_inset(s, u, prop),
        _ => return None,
    };
    Some(fmt_px(v))
}

/// CSS Position §4 resolved values of the inset properties.
fn resolved_inset(s: &ComputedValues, u: &UsedBox, prop: &str) -> Option<String> {
    let cb = u.containing_block;
    let vertical = matches!(prop, "top" | "bottom");
    let basis = if vertical { cb.height() } else { cb.width() };
    let (this, other) = match prop {
        "top" => (&s.top, &s.bottom),
        "bottom" => (&s.bottom, &s.top),
        "left" => (&s.left, &s.right),
        _ => (&s.right, &s.left),
    };
    let this_v = absolutize(this, basis);
    let other_v = absolutize(other, basis);
    match s.position {
        Position::Static => None,
        // Sticky keeps `auto`, but percentages become pixels.
        Position::Sticky => this_v.map(fmt_px),
        // Relative: `auto` mirrors the opposite side, both `auto` is 0.
        Position::Relative => Some(fmt_px(match (this_v, other_v) {
            (Some(v), _) => v,
            (None, Some(o)) => -o,
            (None, None) => 0.0,
        })),
        Position::Absolute | Position::Fixed => {
            if let (Some(v), Some(_)) = (this_v, other_v) {
                // Both sides given: the computed value, absolutized, even when the
                // box is over-constrained.
                return Some(fmt_px(v));
            }
            if let Some(v) = this_v {
                return Some(fmt_px(v));
            }
            // This side is `auto`: where layout put the margin box.
            let mb = u.margin_box();
            let v = match prop {
                "top" => mb.y() - cb.y(),
                "left" => mb.x() - cb.x(),
                "bottom" => (cb.y() + cb.height()) - (mb.y() + mb.height()),
                _ => (cb.x() + cb.width()) - (mb.x() + mb.width()),
            };
            Some(fmt_px(v))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirvana_style::values::CalcLength;

    fn edges(t: f32, r: f32, b: f32, l: f32) -> EdgeSizes {
        EdgeSizes { top: t, right: r, bottom: b, left: l }
    }

    fn used(content: Rect, cb: Rect) -> UsedBox {
        UsedBox {
            content,
            padding: edges(1.0, 2.0, 3.0, 4.0),
            border: edges(1.0, 1.0, 1.0, 1.0),
            margin: edges(5.0, 6.0, 7.0, 8.0),
            containing_block: cb,
            inline_non_replaced: false,
        }
    }

    fn style(position: Position) -> ComputedValues {
        // Edges layout decides, so the used values in the tests show through.
        ComputedValues {
            display: Display::Block,
            position,
            margin_top: Length::Auto,
            margin_right: Length::Auto,
            margin_bottom: Length::Auto,
            margin_left: Length::Auto,
            padding_right: Length::Percent(1.0),
            ..Default::default()
        }
    }

    #[test]
    fn px_formatting() {
        assert_eq!(fmt_px(200.0), "200px");
        assert_eq!(fmt_px(19.5), "19.5px");
        assert_eq!(fmt_px(-0.0), "0px");
        assert_eq!(fmt_px(0.1 + 0.2), "0.3px");
        assert_eq!(fmt_px(f32::NAN), "0px");
    }

    #[test]
    fn box_sizes_and_edges() {
        let u = used(Rect::new(10.0, 20.0, 100.0, 50.0), Rect::new(0.0, 0.0, 400.0, 300.0));
        let mut s = style(Position::Static);
        assert_eq!(resolved_value(&s, Some(&u), "width").as_deref(), Some("100px"));
        assert_eq!(resolved_value(&s, Some(&u), "height").as_deref(), Some("50px"));
        s.box_sizing_border_box = true;
        assert_eq!(resolved_value(&s, Some(&u), "width").as_deref(), Some("108px"));
        assert_eq!(resolved_value(&s, Some(&u), "height").as_deref(), Some("56px"));
        assert_eq!(resolved_value(&s, Some(&u), "margin-left").as_deref(), Some("8px"));
        // A fixed margin reads as given even where layout collapsed it.
        s.margin_bottom = Length::Px(20.5);
        assert_eq!(resolved_value(&s, Some(&u), "margin-bottom").as_deref(), Some("20.5px"));
        assert_eq!(resolved_value(&s, Some(&u), "padding-right").as_deref(), Some("2px"));
        // Not rendered or not laid out: the computed value stands.
        assert_eq!(resolved_value(&s, None, "width"), None);
        s.display = Display::None;
        assert_eq!(resolved_value(&s, Some(&u), "width"), None);
        let mut inline = u;
        inline.inline_non_replaced = true;
        assert_eq!(resolved_value(&style(Position::Static), Some(&inline), "width"), None);
        assert_eq!(resolved_value(&style(Position::Static), Some(&inline), "margin-top").as_deref(), Some("5px"));
    }

    #[test]
    fn static_and_sticky_insets() {
        let u = used(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(0.0, 0.0, 200.0, 100.0));
        let mut s = style(Position::Static);
        s.top = Length::Percent(10.0);
        assert_eq!(resolved_value(&s, Some(&u), "top"), None);
        s.position = Position::Sticky;
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("10px"));
        assert_eq!(resolved_value(&s, Some(&u), "bottom"), None);
    }

    #[test]
    fn relative_insets_mirror_the_opposite_side() {
        let u = used(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(0.0, 0.0, 200.0, 100.0));
        let mut s = style(Position::Relative);
        s.bottom = Length::Px(3.0);
        s.right = Length::Px(4.0);
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("-3px"));
        assert_eq!(resolved_value(&s, Some(&u), "left").as_deref(), Some("-4px"));
        assert_eq!(resolved_value(&s, Some(&u), "bottom").as_deref(), Some("3px"));
        s.bottom = Length::Auto;
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("0px"));
        s.top = Length::Percent(10.0);
        s.left = Length::Calc(CalcLength::linear(-2.0, 25.0));
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("10px"));
        assert_eq!(resolved_value(&s, Some(&u), "left").as_deref(), Some("48px"));
        assert_eq!(resolved_value(&s, Some(&u), "bottom").as_deref(), Some("-10px"));
    }

    #[test]
    fn absolute_insets_come_from_layout_when_auto() {
        // Containing block padding box at (100, 50), 400 x 200. The box's margin box
        // spans (100+20, 50+10) to (100+20+30, 50+10+40).
        let cb = Rect::new(100.0, 50.0, 400.0, 200.0);
        let mut u = used(Rect::new(0.0, 0.0, 0.0, 0.0), cb);
        u.padding = edges(0.0, 0.0, 0.0, 0.0);
        u.border = edges(0.0, 0.0, 0.0, 0.0);
        u.margin = edges(0.0, 0.0, 0.0, 0.0);
        u.content = Rect::new(120.0, 60.0, 30.0, 40.0);
        let mut s = style(Position::Absolute);
        s.top = Length::Px(10.0);
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("10px"));
        assert_eq!(resolved_value(&s, Some(&u), "bottom").as_deref(), Some("150px"));
        assert_eq!(resolved_value(&s, Some(&u), "left").as_deref(), Some("20px"));
        assert_eq!(resolved_value(&s, Some(&u), "right").as_deref(), Some("350px"));
        // Over-constrained: both sides keep their absolutized computed values.
        s.top = Length::Percent(100.0);
        s.bottom = Length::Percent(100.0);
        assert_eq!(resolved_value(&s, Some(&u), "top").as_deref(), Some("200px"));
        assert_eq!(resolved_value(&s, Some(&u), "bottom").as_deref(), Some("200px"));
    }

    #[test]
    fn layout_dependent_property_names() {
        assert!(is_layout_dependent("width"));
        assert!(is_layout_dependent("margin-left"));
        assert!(is_layout_dependent("top"));
        assert!(!is_layout_dependent("color"));
        assert!(!is_layout_dependent("border-top-width"));
    }
}
