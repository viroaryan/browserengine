//! Corner radii of a rounded rectangle (CSS Backgrounds 3 §5): each corner has its own
//! horizontal and vertical radius, so a corner may be a quarter ellipse, and the box's
//! sides may be rounded differently (`border-radius: 8px 8px 0 0`).

use crate::geometry::Rect;

/// `(horizontal, vertical)` radius per corner, in the order top-left, top-right,
/// bottom-right, bottom-left (clockwise from the top-left, as in `border-radius`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Radii(pub [(f32, f32); 4]);

/// Corner indices into [`Radii`].
pub const TOP_LEFT: usize = 0;
pub const TOP_RIGHT: usize = 1;
pub const BOTTOM_RIGHT: usize = 2;
pub const BOTTOM_LEFT: usize = 3;

impl Radii {
    pub const ZERO: Radii = Radii([(0.0, 0.0); 4]);

    /// The same circular radius at every corner.
    pub fn uniform(r: f32) -> Self {
        let r = if r.is_finite() { r.max(0.0) } else { 0.0 };
        Radii([(r, r); 4])
    }

    /// Whether no corner is rounded (by at least a hundredth of a pixel).
    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|&(x, y)| x <= 0.01 || y <= 0.01)
    }

    /// The largest radius on either axis.
    #[inline]
    pub fn max_radius(&self) -> f32 {
        self.0.iter().fold(0.0f32, |m, &(x, y)| m.max(x).max(y))
    }

    /// The radius, when every corner has the same circular one.
    pub fn uniform_value(&self) -> Option<f32> {
        let (x, y) = self.0[0];
        let same = |a: f32, b: f32| (a - b).abs() < 1e-3;
        (same(x, y) && self.0.iter().all(|&(a, b)| same(a, x) && same(b, x))).then_some(x)
    }

    /// Every radius multiplied by `s` (a device scale).
    pub fn scale(self, s: f32) -> Self {
        Radii(self.0.map(|(x, y)| (x * s, y * s)))
    }

    /// Scales the radii down so that adjacent ones fit along each side of a `w`×`h` box
    /// (CSS Backgrounds 3 §5.5, "overlapping curves"). Negative and non-finite radii
    /// become zero, and a corner with a zero radius on either axis is square.
    pub fn fit(self, w: f32, h: f32) -> Self {
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let mut r = self.0.map(|(x, y)| {
            let (x, y) = (clean(x), clean(y));
            if x <= 0.0 || y <= 0.0 { (0.0, 0.0) } else { (x, y) }
        });
        let (w, h) = (clean(w), clean(h));
        let ratio = |len: f32, sum: f32| if sum > 0.0 { len / sum } else { f32::INFINITY };
        let f = ratio(w, r[TOP_LEFT].0 + r[TOP_RIGHT].0)
            .min(ratio(w, r[BOTTOM_LEFT].0 + r[BOTTOM_RIGHT].0))
            .min(ratio(h, r[TOP_LEFT].1 + r[BOTTOM_LEFT].1))
            .min(ratio(h, r[TOP_RIGHT].1 + r[BOTTOM_RIGHT].1));
        if f < 1.0 {
            for c in &mut r {
                c.0 *= f;
                c.1 *= f;
            }
        }
        Radii(r)
    }

    /// The radii of the edge `top`/`right`/`bottom`/`left` inside this one (the padding
    /// edge inside the border edge): each radius shrinks by the adjacent width, down to
    /// zero (CSS Backgrounds 3 §5.2).
    pub fn inset(self, top: f32, right: f32, bottom: f32, left: f32) -> Self {
        let [tl, tr, br, bl] = self.0;
        let sub = |r: f32, d: f32| (r - d).max(0.0);
        Radii([
            (sub(tl.0, left), sub(tl.1, top)),
            (sub(tr.0, right), sub(tr.1, top)),
            (sub(br.0, right), sub(br.1, bottom)),
            (sub(bl.0, left), sub(bl.1, bottom)),
        ])
    }

    /// The radii grown by `d` on every side (a shadow's spread): rounded corners grow,
    /// square ones stay square. A radius smaller than the spread grows by less, so that
    /// small radii do not turn into large ones (CSS Backgrounds 3 §7.1.1). A negative
    /// `d` shrinks.
    pub fn outset(self, d: f32) -> Self {
        self.outset_in(d, f32::INFINITY, f32::INFINITY)
    }

    /// [`Radii::outset`] for a `w`×`h` box: a corner rounded across half the box or more
    /// (`border-radius: 50%`) grows by the whole spread, so a round box casts a round
    /// shadow however wide the spread (CSS Working Group issue 7103).
    pub fn outset_in(self, d: f32, w: f32, h: f32) -> Self {
        let grow = |r: f32, side: f32| {
            if d <= 0.0 {
                (r + d).max(0.0)
            } else if r < d && r < side * 0.5 - 1e-3 {
                let t = r / d - 1.0;
                r + d * (1.0 + t * t * t)
            } else {
                r + d
            }
        };
        Radii(self.0.map(|(x, y)| if x <= 0.0 || y <= 0.0 { (0.0, 0.0) } else { (grow(x, w), grow(y, h)) }))
    }

    /// Signed distance from `(px, py)` to the rounded rectangle's edge, positive inside
    /// (an approximation on the elliptic corners that is exact on circles and good to a
    /// fraction of a pixel near the curve). A corner's curve applies wherever the point
    /// is within that corner's radii of it, so curves larger than the box (an inner edge
    /// derived from a large outer radius) are followed too.
    pub fn inside_distance(&self, rect: Rect, px: f32, py: f32) -> f32 {
        let (x0, y0, x1, y1) = (rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height());
        let mut d = (px - x0).min(x1 - px).min(py - y0).min(y1 - py);
        for (i, &(rx, ry)) in self.0.iter().enumerate() {
            if rx <= 0.0 || ry <= 0.0 {
                continue;
            }
            let left = i == TOP_LEFT || i == BOTTOM_LEFT;
            let top = i == TOP_LEFT || i == TOP_RIGHT;
            let cx = if left { x0 + rx } else { x1 - rx };
            let cy = if top { y0 + ry } else { y1 - ry };
            // Offset from the ellipse centre, measured outwards.
            let qx = if left { cx - px } else { px - cx };
            let qy = if top { cy - py } else { py - cy };
            if qx <= 0.0 || qy <= 0.0 {
                continue;
            }
            if (rx - ry).abs() <= 1e-4 * rx {
                // A circular corner: the distance is exact and needs one square root.
                d = d.min(rx - (qx * qx + qy * qy).sqrt());
                continue;
            }
            let (nx, ny) = (qx / rx, qy / ry);
            let k = (nx * nx + ny * ny).sqrt();
            let g = ((qx / (rx * rx)).powi(2) + (qy / (ry * ry)).powi(2)).sqrt();
            let outside = if g > 1e-9 { (k - 1.0) * k / g } else { -rx.min(ry) };
            d = d.min(-outside);
        }
        d
    }

    /// [`Radii::fit`] for radii that are the same at every corner (a radius given as one
    /// number, which is capped at half the box), and the radii as they are otherwise:
    /// unequal radii come from the style system already fitted, or are an inner edge
    /// whose curve may reach past its own box.
    pub fn fit_uniform(self, w: f32, h: f32) -> Self {
        if self.uniform_value().is_some() {
            return self.fit(w, h);
        }
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        Radii(self.0.map(|(x, y)| {
            let (x, y) = (clean(x), clean(y));
            if x <= 0.0 || y <= 0.0 { (0.0, 0.0) } else { (x, y) }
        }))
    }

    /// Anti-aliased coverage (0..=1) of the pixel whose centre is `(px, py)`.
    #[inline]
    pub fn coverage(&self, rect: Rect, px: f32, py: f32) -> f32 {
        (self.inside_distance(rect, px, py) + 0.5).clamp(0.0, 1.0)
    }

    /// Whether the point lies inside the rounded rectangle.
    #[inline]
    pub fn contains(&self, rect: Rect, px: f32, py: f32) -> bool {
        self.inside_distance(rect, px, py) >= 0.0
    }
}

impl std::ops::Mul<f32> for Radii {
    type Output = Radii;
    fn mul(self, s: f32) -> Radii {
        self.scale(s)
    }
}

impl From<f32> for Radii {
    fn from(r: f32) -> Self {
        Radii::uniform(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_scales_overlapping_curves_down_together() {
        // 100x50 box, every radius 50: the vertical sides need 100 but have 50.
        let r = Radii::uniform(50.0).fit(100.0, 50.0);
        assert!(r.0.iter().all(|&(x, y)| (x - 25.0).abs() < 1e-4 && (y - 25.0).abs() < 1e-4), "{r:?}");
        // A radius that fits is left alone.
        assert_eq!(Radii::uniform(10.0).fit(100.0, 50.0), Radii::uniform(10.0));
    }

    #[test]
    fn a_zero_axis_makes_a_square_corner() {
        let r = Radii([(10.0, 0.0), (5.0, 5.0), (0.0, 0.0), (0.0, 0.0)]).fit(100.0, 100.0);
        assert_eq!(r.0[TOP_LEFT], (0.0, 0.0));
        assert_eq!(r.0[TOP_RIGHT], (5.0, 5.0));
    }

    #[test]
    fn coverage_follows_each_corner() {
        let rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        // Only the top-left corner is rounded.
        let r = Radii([(20.0, 20.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(r.coverage(rect, 1.0, 1.0), 0.0);
        assert_eq!(r.coverage(rect, 99.5, 0.5), 1.0);
        assert_eq!(r.coverage(rect, 50.0, 50.0), 1.0);
        assert_eq!(r.coverage(rect, 0.5, 99.5), 1.0);
    }

    #[test]
    fn elliptic_corner_distance_is_close_to_exact() {
        let rect = Rect::new(0.0, 0.0, 200.0, 100.0);
        let r = Radii::uniform(0.0).outset(0.0);
        assert!(r.is_zero());
        let e = Radii([(100.0, 50.0); 4]);
        // The ellipse x²/100² + y²/50² = 1 around (100, 50): its top is at (100, 0).
        assert!(e.inside_distance(rect, 100.0, 0.0).abs() < 1e-3);
        // A point on the ellipse at 45° of the parameter.
        let (px, py) = (100.0 - 100.0 * 0.70710677, 50.0 - 50.0 * 0.70710677);
        assert!(e.inside_distance(rect, px, py).abs() < 0.05);
        assert!(!e.contains(rect, 2.0, 2.0));
        assert!(e.contains(rect, 100.0, 50.0));
    }

    #[test]
    fn inset_and_outset() {
        let r = Radii([(10.0, 10.0), (4.0, 8.0), (0.0, 0.0), (6.0, 6.0)]);
        let i = r.inset(5.0, 5.0, 5.0, 2.0);
        assert_eq!(i.0, [(8.0, 5.0), (0.0, 3.0), (0.0, 0.0), (4.0, 1.0)]);
        let o = r.outset(3.0);
        assert_eq!(o.0, [(13.0, 13.0), (7.0, 11.0), (0.0, 0.0), (9.0, 9.0)]);
        // A 1px radius with a 4px spread grows by 4 * (1 + (1/4 - 1)^3).
        let small = Radii::uniform(1.0).outset(4.0).0[0].0;
        assert!((small - (1.0 + 4.0 * (1.0 - 0.421875))).abs() < 1e-4, "{small}");
        assert_eq!(Radii::uniform(7.0).uniform_value(), Some(7.0));
        assert_eq!(r.uniform_value(), None);
        assert_eq!(r.max_radius(), 10.0);
        // Unequal radii are kept even past the box; equal ones are capped.
        let big = Radii([(80.0, 80.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(big.fit_uniform(60.0, 60.0), big);
        assert_eq!(Radii::uniform(80.0).fit_uniform(60.0, 60.0), Radii::uniform(30.0));
    }
}
