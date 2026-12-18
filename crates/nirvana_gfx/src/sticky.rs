//! `position: sticky` inside element scroll containers (CSS Positioned Layout 3 §3.4).
//!
//! A sticky box whose nearest scroll container is an element (not the viewport) only
//! moves when that element scrolls, and its scroll offset is known when the display list
//! is built, so the offset is resolved here and painted as a translation. Sticky boxes
//! that stick to the viewport keep the paint-time `StickyBegin` path, which follows the
//! page scroll without a rebuild.

use crate::builder::FormState;
use nirvana_core::geometry::Rect;
use nirvana_core::sticky::StickyBox;
use nirvana_dom::NodeId;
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
    walk(root, style_tree, &form_state.scroll_offsets, root.dimensions.content, None, &mut |b, off, _| {
        if off != (0.0, 0.0) {
            out.insert(box_key(b), off);
        }
    });
    out
}

/// Every sticky box that sticks inside an element scroller, by node: its scroller and its
/// constraint at scroll offset zero. Script geometry resolves these against the scroll
/// offsets current when it reads, so `offsetLeft` right after `scrollLeft = …` sees the
/// box where the next frame paints it.
pub fn element_sticky_boxes(root: &LayoutBox, style_tree: &StyleTree) -> HashMap<NodeId, (NodeId, StickyBox)> {
    let mut out = HashMap::new();
    walk(root, style_tree, &HashMap::new(), root.dimensions.content, None, &mut |b, _, found| {
        if let (Some(id), Some(f)) = (b.node_id(), found) {
            out.entry(id).or_insert(f);
        }
    });
    out
}

/// The sticky view: the scroller's scrollport, in unscrolled layout coordinates.
#[derive(Clone, Copy)]
struct View {
    rect: Rect,
    /// The scroll container, when it is an element.
    scroller: Option<NodeId>,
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

/// Reports `(box, offset, Some((scroller, constraint)))` for each sticky box that moves,
/// and for every sticky box in an element scroller when scroll offsets are all zero
/// (the constraint is then described at zero scroll).
type Found<'a> = &'a mut dyn FnMut(&LayoutBox, (f32, f32), Option<(NodeId, StickyBox)>);

fn walk(
    b: &LayoutBox,
    style_tree: &StyleTree,
    scroll: &HashMap<NodeId, (f32, f32)>,
    cb: Rect,
    view: Option<View>,
    out: Found<'_>,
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
            let sb = sticky_box(b, s, cb, v.rect);
            let off = sb.offset_in(v.rect);
            let found = v.scroller.map(|sc| (sc, sb));
            if off != (0.0, 0.0) || (found.is_some() && scroll.is_empty()) {
                out(b, off, found);
            }
            shift = off;
        }
        if s.is_scroll_container() {
            let pb = b.dimensions.padding_box();
            let (sx, sy) = b
                .node_id()
                .and_then(|id| scroll.get(&id).copied())
                .filter(|(x, y)| x.is_finite() && y.is_finite())
                .unwrap_or((0.0, 0.0));
            child_view = Some(View {
                rect: Rect::new(pb.x() + sx, pb.y() + sy, pb.width(), pb.height()),
                scroller: b.node_id(),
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
        walk(c, style_tree, scroll, child_cb, child_view, out);
    }
}

/// A sticky box's constraint; percentage insets resolve against the scrollport.
fn sticky_box(b: &LayoutBox, s: &ComputedValues, cb: Rect, view: Rect) -> StickyBox {
    StickyBox {
        border: b.dimensions.border_box(),
        margin: b.dimensions.margin_box(),
        containing_block: cb,
        view: Rect::new(view.x(), view.y(), view.width(), view.height()),
        insets: [
            len(&s.top, view.height()),
            len(&s.right, view.width()),
            len(&s.bottom, view.height()),
            len(&s.left, view.width()),
        ],
    }
}
