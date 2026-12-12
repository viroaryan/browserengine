//! Float exclusions of the current block formatting context (CSS 2.1 §9.5).
//!
//! Every float placed in a block formatting context (BFC) is recorded here by its margin
//! box in page coordinates, so that later floats stack beside it, line boxes anywhere in
//! the same BFC get shorter next to it, and boxes that start a new BFC avoid it. A BFC
//! root (a float, an absolutely positioned box, an inline-block, a flex, grid or table
//! container and its items, a box with `overflow` other than `visible`, `flow-root`) opens
//! a fresh, empty context for its own content and closes it when it is done.

use nirvana_core::geometry::Rect;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatBox {
    pub left: bool,
    /// Margin box, page coordinates.
    pub rect: Rect,
    /// Node of the floated element: a relayout of the same float replaces its old entry.
    pub owner: Option<u64>,
    /// Insertion counter, used to move the floats that a box placed while it is moved.
    pub serial: u64,
}

#[derive(Default)]
struct Ctx {
    floats: Vec<FloatBox>,
    serial: u64,
}

thread_local! {
    static STACK: RefCell<Vec<Ctx>> = const { RefCell::new(Vec::new()) };
}

/// Opens a new, empty context (a BFC root starts laying out its content).
pub(crate) fn push() {
    STACK.with(|s| s.borrow_mut().push(Ctx::default()));
}

/// Closes the innermost context.
pub(crate) fn pop() {
    STACK.with(|s| {
        s.borrow_mut().pop();
    });
}

/// Whether any context is open (layout started at a root).
pub(crate) fn is_open() -> bool {
    STACK.with(|s| !s.borrow().is_empty())
}

/// The serial the next float will get. Floats with a serial at or above a value read
/// before laying out a box are the ones that box placed.
pub(crate) fn mark() -> u64 {
    STACK.with(|s| s.borrow().last().map_or(0, |c| c.serial))
}

/// Whether the current context holds any float.
pub(crate) fn any() -> bool {
    STACK.with(|s| s.borrow().last().is_some_and(|c| !c.floats.is_empty()))
}

pub(crate) fn add(left: bool, rect: Rect, owner: Option<u64>) {
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        let Some(ctx) = s.last_mut() else { return };
        if let Some(o) = owner {
            ctx.floats.retain(|f| f.owner != Some(o));
        }
        let serial = ctx.serial;
        ctx.serial += 1;
        ctx.floats.push(FloatBox { left, rect, owner, serial });
    });
}

/// Moves the floats placed since `since` (see [`mark`]) by `(dx, dy)`: the box that placed
/// them was moved after its layout (margin collapsing, alignment).
pub(crate) fn shift_since(since: u64, dx: f32, dy: f32) {
    if dx.abs() < 0.001 && dy.abs() < 0.001 {
        return;
    }
    STACK.with(|s| {
        if let Some(ctx) = s.borrow_mut().last_mut() {
            for f in ctx.floats.iter_mut().filter(|f| f.serial >= since) {
                f.rect.origin.x += dx;
                f.rect.origin.y += dy;
            }
        }
    });
}

fn with_floats<R>(f: impl FnOnce(&[FloatBox]) -> R) -> R {
    STACK.with(|s| {
        let s = s.borrow();
        f(s.last().map_or(&[][..], |c| &c.floats[..]))
    })
}

/// Whether a float's margin box intrudes into the horizontal range `l0..r0` and the vertical
/// range `y..y+h` (a zero height still counts the line at `y`).
fn intrudes(f: &FloatBox, y: f32, h: f32, l0: f32, r0: f32) -> bool {
    let bottom = y + h.max(0.01);
    f.rect.y() < bottom - 0.01
        && f.rect.bottom() > y + 0.01
        && f.rect.width() > 0.0
        && f.rect.height() > 0.0
        && if f.left { f.rect.right() > l0 + 0.01 } else { f.rect.x() < r0 - 0.01 }
}

/// The part of `l0..r0` left free by the floats beside `y..y+h`.
pub(crate) fn band(y: f32, h: f32, l0: f32, r0: f32) -> (f32, f32) {
    with_floats(|fs| {
        let (mut l, mut r) = (l0, r0);
        for f in fs.iter().filter(|f| intrudes(f, y, h, l0, r0)) {
            if f.left {
                l = l.max(f.rect.right());
            } else {
                r = r.min(f.rect.x());
            }
        }
        (l, r)
    })
}

/// The nearest float bottom below `y` among the floats beside `y..y+h` in `l0..r0`: the
/// next place where the free band can widen.
pub(crate) fn next_bottom(y: f32, h: f32, l0: f32, r0: f32) -> Option<f32> {
    with_floats(|fs| {
        fs.iter()
            .filter(|f| intrudes(f, y, h, l0, r0))
            .map(|f| f.rect.bottom())
            .filter(|&b| b > y + 0.01)
            .fold(None, |m: Option<f32>, b| Some(m.map_or(b, |m| m.min(b))))
    })
}

/// The lowest `y` that clears the floats on the given sides (`clear`).
pub(crate) fn clear_y(left: bool, right: bool, y: f32) -> f32 {
    with_floats(|fs| {
        fs.iter()
            .filter(|f| (f.left && left) || (!f.left && right))
            .filter(|f| f.rect.height() > 0.0 || f.rect.width() > 0.0)
            .map(|f| f.rect.bottom())
            .fold(y, f32::max)
    })
}

/// The first `y` at or below `y` where a box `w` wide fits in `l0..r0` beside the floats,
/// with the free band's left and right edges there.
pub(crate) fn find_fit(mut y: f32, h: f32, w: f32, l0: f32, r0: f32) -> (f32, f32, f32) {
    for _ in 0..512 {
        let (l, r) = band(y, h, l0, r0);
        if r - l >= w - 0.01 {
            return (y, l, r);
        }
        match next_bottom(y, h, l0, r0) {
            Some(b) => y = b,
            None => return (y, l, r),
        }
    }
    let (l, r) = band(y, h, l0, r0);
    (y, l, r)
}

/// Places a float's margin box (`w` by `h`) per CSS 2.1 §9.5.1: no higher than `y_min` or
/// any earlier float's top, as far to its side as the earlier floats allow, and lower
/// down where it does not fit beside them. Returns the margin box's top-left corner.
pub(crate) fn place(left: bool, w: f32, h: f32, y_min: f32, l0: f32, r0: f32) -> (f32, f32) {
    // Rule 5: not higher than the top of any earlier float.
    let y_start = with_floats(|fs| fs.iter().map(|f| f.rect.y()).fold(y_min, f32::max));
    let mut y = y_start;
    for _ in 0..512 {
        let (l, r) = band(y, h, l0, r0);
        let fits = r - l >= w - 0.01;
        if fits || !with_floats(|fs| fs.iter().any(|f| intrudes(f, y, h, l0, r0))) {
            return if left { (l, y) } else { (r - w, y) };
        }
        match next_bottom(y, h, l0, r0) {
            Some(b) => y = b,
            None => return if left { (l, y) } else { (r - w, y) },
        }
    }
    if left { (l0, y) } else { (r0 - w, y) }
}

/// The lowest float bottom in the current context (for a BFC root's auto height).
pub(crate) fn max_bottom() -> Option<f32> {
    with_floats(|fs| fs.iter().map(|f| f.rect.bottom()).fold(None, |m: Option<f32>, b| Some(m.map_or(b, |m| m.max(b)))))
}
