//! Scroll geometry of scroll containers (`overflow: auto | scroll | hidden`).
//!
//! Layout places every box at its unscrolled position; scrolling is applied at paint
//! time. This module measures how far a box's content reaches past its padding box, which
//! is what `scrollWidth`/`scrollHeight` report and how far a user (or script) can scroll.

use crate::box_type::LayoutBox;
use nirvana_core::geometry::Rect;
use nirvana_dom::NodeId;
use nirvana_style::values::Position;

/// The scroll geometry of one box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollGeometry {
    /// The padding box: the scrollport (no space is kept for scrollbars, which overlay
    /// the content on touch screens).
    pub client: Rect,
    /// Width of the scrollable overflow area, at least the client width.
    pub scroll_width: f32,
    /// Height of the scrollable overflow area, at least the client height.
    pub scroll_height: f32,
}

impl ScrollGeometry {
    /// The largest scroll offsets `(x, y)`; 0 on an axis whose content fits.
    pub fn max_scroll(&self) -> (f32, f32) {
        (
            (self.scroll_width - self.client.width()).max(0.0),
            (self.scroll_height - self.client.height()).max(0.0),
        )
    }

    /// Clamps a scroll offset into `0..=max_scroll()`.
    pub fn clamp(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let (mx, my) = self.max_scroll();
        let fix = |v: f32, m: f32| if v.is_finite() { v.clamp(0.0, m) } else { 0.0 };
        (fix(x, mx), fix(y, my))
    }
}

/// Measures `b`'s scrollable overflow. `clips(node)` says whether a descendant clips its
/// own overflow (is itself a scroll container or `overflow: clip`): its contents then
/// count only up to its border box. `position: fixed` descendants never count, since
/// their containing block is the viewport.
pub fn scroll_geometry(b: &LayoutBox, clips: &dyn Fn(NodeId) -> bool) -> ScrollGeometry {
    scroll_geometry_with(b, clips, &|_| (0.0, 0.0))
}

/// [`scroll_geometry`], with `translate(node)` giving a descendant's transform offset: a
/// transformed box counts where it is painted (CSS Overflow 3 §2.2), along with its subtree.
pub fn scroll_geometry_with(
    b: &LayoutBox,
    clips: &dyn Fn(NodeId) -> bool,
    translate: &dyn Fn(NodeId) -> (f32, f32),
) -> ScrollGeometry {
    let client = b.dimensions.padding_box();
    let pad = b.dimensions.padding;
    let (mut right, mut bottom) = (client.x(), client.y());
    let mut stack: Vec<(&LayoutBox, f32, f32)> = b.children.iter().map(|c| (c, 0.0, 0.0)).collect();
    // CSS Overflow 3 §2.2: the block-end margins of the box's in-flow and floated children
    // are part of its scrollable overflow, so a last child's `margin-bottom` can be
    // scrolled to (as in every browser), and the margin does not vanish at the end.
    for c in &b.children {
        if matches!(c.position_mode, Position::Absolute | Position::Fixed) {
            continue;
        }
        let bb = c.dimensions.border_box();
        if (bb.width() > 0.0 || bb.height() > 0.0) && c.dimensions.margin.bottom > 0.0 {
            let (_, ty) = c.node_id().map_or((0.0, 0.0), translate);
            bottom = bottom.max(c.dimensions.margin_box().bottom() + ty);
        }
    }
    // Text directly in the box (anonymous inline content).
    for r in &b.text_runs {
        right = right.max(r.rect.right());
        bottom = bottom.max(r.rect.bottom());
    }
    while let Some((c, px, py)) = stack.pop() {
        if c.position_mode == Position::Fixed {
            continue;
        }
        let (tx, ty) = c.node_id().map_or((0.0, 0.0), translate);
        let (dx, dy) = (px + tx, py + ty);
        let bb = c.dimensions.border_box();
        if bb.width() > 0.0 || bb.height() > 0.0 {
            right = right.max(bb.right() + dx);
            bottom = bottom.max(bb.bottom() + dy);
        }
        for r in &c.text_runs {
            right = right.max(r.rect.right() + dx);
            bottom = bottom.max(r.rect.bottom() + dy);
        }
        if c.node_id().is_some_and(clips) {
            continue;
        }
        stack.extend(c.children.iter().map(|k| (k, dx, dy)));
    }
    let scroll_width = if right > client.right() - pad.right {
        (right + pad.right - client.x()).max(client.width())
    } else {
        client.width()
    };
    let scroll_height = if bottom > client.bottom() - pad.bottom {
        (bottom + pad.bottom - client.y()).max(client.height())
    } else {
        client.height()
    };
    ScrollGeometry { client, scroll_width, scroll_height }
}

/// Finds the layout box generated for `id` (not a pseudo-element box).
pub fn find_box(root: &LayoutBox, id: NodeId) -> Option<&LayoutBox> {
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        if b.node_id() == Some(id) && !matches!(b.box_type, crate::box_type::BoxType::PseudoElement { .. }) {
            return Some(b);
        }
        stack.extend(b.children.iter());
    }
    None
}
