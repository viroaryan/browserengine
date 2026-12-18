//! The sticky-position offset (CSS Positioned Layout 3 §3.4), shared by painting and by
//! script geometry so a stuck box is measured where it is drawn.
//!
//! A sticky box is described once per layout, with its nearest scroll container's
//! scrollport at scroll offset zero; [`StickyBox::offset`] then gives how far the box
//! moves for any scroll offset of that container, without laying out again.

use crate::geometry::Rect;

/// One sticky box and the scrollport it sticks to, in unscrolled layout coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickyBox {
    /// The box's border box.
    pub border: Rect,
    /// The box's margin box (bounds how far it may move inside its containing block).
    pub margin: Rect,
    /// The containing block's content box.
    pub containing_block: Rect,
    /// The scroll container's scrollport (padding box) at scroll offset zero.
    pub view: Rect,
    /// `top`, `right`, `bottom`, `left` in px (`None` for `auto`).
    pub insets: [Option<f32>; 4],
}

impl StickyBox {
    /// How far the box moves, `(dx, dy)`, when its scroller is scrolled by `scroll`.
    pub fn offset(&self, scroll: (f32, f32)) -> (f32, f32) {
        let v = Rect::new(self.view.x() + scroll.0, self.view.y() + scroll.1, self.view.width(), self.view.height());
        self.offset_in(v)
    }

    /// How far the box moves to stay inside `view` (the scrollport as currently scrolled),
    /// inset by its offsets, without its margin box leaving its containing block.
    pub fn offset_in(&self, view: Rect) -> (f32, f32) {
        let (bb, mb, cb) = (self.border, self.margin, self.containing_block);
        let [top, right, bottom, left] = self.insets;
        let dy = axis(top, bottom, (bb.y(), bb.bottom()), (mb.y(), mb.bottom()), (view.y(), view.bottom()), (cb.y(), cb.bottom()));
        let dx = axis(left, right, (bb.x(), bb.right()), (mb.x(), mb.right()), (view.x(), view.right()), (cb.x(), cb.right()));
        (dx, dy)
    }
}

/// One axis: `start` pushes the near edge in, `end` pulls the far edge back; `start`
/// wins when both apply. The margin box never leaves the containing block.
fn axis(start: Option<f32>, end: Option<f32>, bx: (f32, f32), m: (f32, f32), view: (f32, f32), cb: (f32, f32)) -> f32 {
    let mut d = 0.0f32;
    if let Some(e) = end {
        let need = (view.1 - e) - bx.1;
        if need < 0.0 {
            d = need.max((cb.0 - m.0).min(0.0));
        }
    }
    if let Some(st) = start {
        let need = (view.0 + st) - bx.0;
        if need > d {
            d = need.min((cb.1 - m.1).max(d)).max(d);
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left_sticky(left: f32) -> StickyBox {
        // A 100px box at x=100 in a 600px-wide containing block, inside a 350px scrollport.
        StickyBox {
            border: Rect::new(100.0, 0.0, 100.0, 85.0),
            margin: Rect::new(100.0, 0.0, 100.0, 85.0),
            containing_block: Rect::new(0.0, 0.0, 600.0, 85.0),
            view: Rect::new(0.0, 0.0, 350.0, 100.0),
            insets: [None, None, None, Some(left)],
        }
    }

    #[test]
    fn stays_put_until_the_inset_is_reached() {
        assert_eq!(left_sticky(50.0).offset((0.0, 0.0)), (0.0, 0.0));
        assert_eq!(left_sticky(50.0).offset((50.0, 0.0)), (0.0, 0.0));
    }

    #[test]
    fn follows_the_scroll_past_the_inset() {
        assert_eq!(left_sticky(50.0).offset((150.0, 0.0)), (100.0, 0.0));
        assert_eq!(left_sticky(50.0).offset((250.0, 0.0)), (200.0, 0.0));
    }

    #[test]
    fn never_leaves_its_containing_block() {
        // Margin box may move until its right edge meets the containing block's (600).
        assert_eq!(left_sticky(50.0).offset((1000.0, 0.0)), (400.0, 0.0));
    }

    #[test]
    fn bottom_inset_pulls_back() {
        let b = StickyBox {
            border: Rect::new(0.0, 300.0, 100.0, 50.0),
            margin: Rect::new(0.0, 300.0, 100.0, 50.0),
            containing_block: Rect::new(0.0, 0.0, 100.0, 400.0),
            view: Rect::new(0.0, 0.0, 100.0, 200.0),
            insets: [None, None, Some(10.0), None],
        };
        // View bottom 200, box must end at 190: moves up 160, limited by the block's top.
        assert_eq!(b.offset((0.0, 0.0)), (0.0, -160.0));
        assert_eq!(b.offset((0.0, 200.0)), (0.0, 0.0));
    }

    #[test]
    fn auto_insets_do_nothing() {
        let mut b = left_sticky(0.0);
        b.insets = [None; 4];
        assert_eq!(b.offset((500.0, 500.0)), (0.0, 0.0));
    }
}
