//! `position: sticky` inside element scroll containers (CSS Positioned Layout 3 §3.4).
//!
//! A sticky box whose nearest scroll container is an element (not the viewport) only
//! moves when that element scrolls, and its scroll offset is known when the display list
//! is built, so the offset is resolved here and painted as a translation. Sticky boxes
//! that stick to the viewport keep the paint-time `StickyBegin` path, which follows the
//! page scroll without a rebuild.

use crate::builder::FormState;
use nirvana_core::geometry::Rect;
use nirvana_layout::box_type::LayoutBox;
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{ComputedValues, Length, Position};
use std::collections::HashMap;

/// Key for a layout box during one display-list build (boxes do not move meanwhile).
pub(crate) fn box_key(b: &LayoutBox) -> usize {
    b as *const LayoutBox as usize
}

/// Offsets for every sticky box that sticks inside an element scroller.
pub(crate) fn element_sticky_offsets(
    root: &LayoutBox,
    style_tree: &StyleTree,
    form_state: &FormState,
) -> HashMap<usize, (f32, f32)> {
    let mut out = HashMap::new();
    walk(root, style_tree, form_state, root.dimensions.content, None, &mut out);
    out
}

/// The sticky view: the scroller's scrollport, in unscrolled layout coordinates.
#[derive(Clone, Copy)]
struct View {
    rect: Rect,
    /// Whether an absolutely positioned box below this point still scrolls with the
    /// scroller: true once a positioned (or transformed) box sits between them.
    holds_abs: bool,
}

fn len(l: &Length, basis: f32) -> Option<f32> {
    match l {
        Length::Auto => None,
        Length::Px(v) => Some(*v),
        Length::Percent(p) => Some(basis * p / 100.0),
        Length::Calc(c) => Some(c.resolve(basis)),
    }
}

fn walk(
    b: &LayoutBox,
    style_tree: &StyleTree,
    form_state: &FormState,
    cb: Rect,
    view: Option<View>,
    out: &mut HashMap<usize, (f32, f32)>,
) {
    let style = b.node_id().and_then(|id| style_tree.get_style(id));
    let mut child_view = view;
    let mut shift = (0.0, 0.0);
    if let Some(s) = style {
        if s.position == Position::Fixed {
            // A fixed box does not scroll with any element: nothing inside it sticks to one.
            child_view = None;
        } else if s.position == Position::Absolute && view.is_some_and(|v| !v.holds_abs) {
            // Its containing block is outside the scroller, so it does not scroll with it.
            child_view = None;
        }
        let positioned = s.position != Position::Static || !s.transform.is_identity() || !s.transform_ops.is_empty();
        if positioned && let Some(v) = child_view.as_mut() {
            v.holds_abs = true;
        }
        if s.position == Position::Sticky
            && let Some(v) = view
        {
            let off = sticky_offset(b, s, cb, v.rect);
            if off != (0.0, 0.0) {
                out.insert(box_key(b), off);
                shift = off;
            }
        }
        if s.is_scroll_container() {
            let pb = b.dimensions.padding_box();
            let (sx, sy) = b
                .node_id()
                .and_then(|id| form_state.scroll_offsets.get(&id).copied())
                .filter(|(x, y)| x.is_finite() && y.is_finite())
                .unwrap_or((0.0, 0.0));
            child_view = Some(View {
                rect: Rect::new(pb.x() + sx, pb.y() + sy, pb.width(), pb.height()),
                holds_abs: positioned,
            });
        }
    }
    // Descendants of a stuck box move with it, so their own views are seen from there.
    if let Some(v) = child_view.as_mut()
        && shift != (0.0, 0.0)
    {
        v.rect = Rect::new(v.rect.x() - shift.0, v.rect.y() - shift.1, v.rect.width(), v.rect.height());
    }
    let child_cb = if b.node_id().is_some() { b.dimensions.content } else { cb };
    for c in &b.children {
        walk(c, style_tree, form_state, child_cb, child_view, out);
    }
}

/// How far a sticky box moves so that it stays inside `view` inset by its offsets,
/// without its margin box leaving its containing block `cb`.
fn sticky_offset(b: &LayoutBox, s: &ComputedValues, cb: Rect, view: Rect) -> (f32, f32) {
    let bb = b.dimensions.border_box();
    let mb = b.dimensions.margin_box();
    let axis = |start: Option<f32>,
                end: Option<f32>,
                box_lo: f32,
                box_hi: f32,
                m_lo: f32,
                m_hi: f32,
                view_lo: f32,
                view_hi: f32,
                cb_lo: f32,
                cb_hi: f32|
     -> f32 {
        let mut d = 0.0f32;
        if let Some(e) = end {
            // Pull back so the far edge stays `end` inside the view, but never above the
            // containing block's start.
            let need = (view_hi - e) - box_hi;
            if need < 0.0 {
                d = need.max((cb_lo - m_lo).min(0.0));
            }
        }
        if let Some(st) = start {
            // Push forward so the near edge stays `start` inside the view, but never past
            // the containing block's end. `start` wins over `end` when both apply.
            let need = (view_lo + st) - box_lo;
            if need > d {
                d = need.min((cb_hi - m_hi).max(d)).max(d);
            }
        }
        d
    };
    let dy = axis(
        len(&s.top, view.height()),
        len(&s.bottom, view.height()),
        bb.y(),
        bb.bottom(),
        mb.y(),
        mb.bottom(),
        view.y(),
        view.bottom(),
        cb.y(),
        cb.bottom(),
    );
    let dx = axis(
        len(&s.left, view.width()),
        len(&s.right, view.width()),
        bb.x(),
        bb.right(),
        mb.x(),
        mb.right(),
        view.x(),
        view.right(),
        cb.x(),
        cb.right(),
    );
    (dx, dy)
}
