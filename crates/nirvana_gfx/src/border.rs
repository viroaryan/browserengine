//! Borders whose sides differ: per-side colours (CSS triangles and arrows), and the
//! dashed, dotted, double, groove and ridge line styles.
//!
//! The border ring (outer rounded rect minus inner rounded rect) is split between the
//! sides by the lines that join each outer corner to its inner corner, as CSS
//! Backgrounds 3 §4.4 describes. Each side is painted as one or more [`Piece`]s, and a
//! piece's coverage of a device pixel comes from a 4x4 grid of samples. The GPU shader
//! (`STYLED_BORDER`) evaluates exactly the same function, so both painters agree.

use nirvana_core::color::Rgba;

/// Line style of one painted side. `inset` and `outset` arrive as [`BorderLine::Solid`]
/// with the side's colour already shaded by [`shade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderLine {
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
}

/// One side of a styled border.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderSide {
    pub color: Rgba,
    pub line: BorderLine,
}

/// Where the ring is, in device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Widths top, right, bottom, left.
    pub w: [f32; 4],
    /// Outer corner radius, already clamped to half the box.
    pub radius: f32,
}

impl Geometry {
    pub fn new(x: f32, y: f32, width: f32, height: f32, widths: [f32; 4], radius: f32) -> Self {
        let width = width.max(0.0);
        let height = height.max(0.0);
        let w = widths.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let radius = if radius.is_finite() { radius.max(0.0).min(width * 0.5).min(height * 0.5) } else { 0.0 };
        Self { x0: x, y0: y, x1: x + width, y1: y + height, w, radius }
    }

    /// Length of a side along its edge.
    fn side_len(&self, side: usize) -> f32 {
        if side.is_multiple_of(2) { self.x1 - self.x0 } else { self.y1 - self.y0 }
    }
}

/// How a piece is broken up along its side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pattern {
    None,
    /// On where `along mod period < dash`.
    Dash { dash: f32, period: f32 },
    /// Round dots of the side's thickness, one centred in each period.
    Dot { period: f32 },
}

/// A band of one side, between depths `d0..d1` (fractions of the side's width, 0 at the
/// outer edge), painted in one colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    pub side: usize,
    pub color: Rgba,
    pub d0: f32,
    pub d1: f32,
    pub pattern: Pattern,
}

/// Blink's `Color::Dark()` / `Color::Light()`, used for inset, outset, groove and ridge.
pub fn shade(c: Rgba, darken: bool) -> Rgba {
    let (r, g, b) = (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0);
    let v = r.max(g).max(b);
    if darken {
        if v < 0.02 {
            return c;
        }
        let m = ((v - 0.33) / v).max(0.0);
        Rgba::new((r * m * 255.0).round() as u8, (g * m * 255.0).round() as u8, (b * m * 255.0).round() as u8, c.a)
    } else {
        if r.min(g).min(b) > 0.98 {
            return c;
        }
        if v < 0.02 {
            return Rgba::new(0x54, 0x54, 0x54, c.a);
        }
        let m = (v + 0.33).min(1.0) / v;
        let f = |x: f32| (x * m * 255.0).round().clamp(0.0, 255.0) as u8;
        Rgba::new(f(r), f(g), f(b), c.a)
    }
}

/// Whether `side` is the top or the left one, which inset darkens.
fn top_or_left(side: usize) -> bool {
    side == 0 || side == 3
}

/// Dashes of three times the thickness, spread so the side starts and ends with one.
fn dash_pattern(len: f32, thick: f32) -> Pattern {
    let dash = (thick * 3.0).max(1.0);
    let n = ((len + dash) / (2.0 * dash)).round();
    if n < 2.0 || len <= 0.0 {
        return Pattern::None;
    }
    let gap = (len - n * dash) / (n - 1.0);
    if gap <= 0.0 {
        return Pattern::None;
    }
    Pattern::Dash { dash, period: dash + gap }
}

/// Dots one thickness wide, about one thickness apart, a whole number of them.
fn dot_pattern(len: f32, thick: f32) -> Pattern {
    if thick < 3.0 {
        // Thin dots are squares, as in Chromium.
        let dash = thick.max(1.0);
        let n = (len / (2.0 * dash)).round().max(1.0);
        let period = len / n;
        return Pattern::Dash { dash, period };
    }
    let n = (len / (2.0 * thick)).round().max(1.0);
    Pattern::Dot { period: len / n }
}

/// The pieces that paint `sides` on `geom`, in painting order.
pub fn pieces(geom: &Geometry, sides: &[BorderSide; 4]) -> Vec<Piece> {
    let mut out = Vec::with_capacity(4);
    for (i, s) in sides.iter().enumerate() {
        let thick = geom.w[i];
        if thick <= 0.0 || s.color.a == 0 {
            continue;
        }
        let whole = |pattern| Piece { side: i, color: s.color, d0: 0.0, d1: 1.0, pattern };
        match s.line {
            BorderLine::Solid => out.push(whole(Pattern::None)),
            BorderLine::Dashed => out.push(whole(dash_pattern(geom.side_len(i), thick))),
            BorderLine::Dotted => out.push(whole(dot_pattern(geom.side_len(i), thick))),
            BorderLine::Double => {
                if thick < 3.0 {
                    out.push(whole(Pattern::None));
                } else {
                    out.push(Piece { side: i, color: s.color, d0: 0.0, d1: 1.0 / 3.0, pattern: Pattern::None });
                    out.push(Piece { side: i, color: s.color, d0: 2.0 / 3.0, d1: 1.0, pattern: Pattern::None });
                }
            }
            BorderLine::Groove | BorderLine::Ridge => {
                // Groove: the outer half is inset, the inner half outset; ridge the reverse.
                let outer_inset = s.line == BorderLine::Groove;
                let outer_dark = top_or_left(i) == outer_inset;
                out.push(Piece { side: i, color: shade(s.color, outer_dark), d0: 0.0, d1: 0.5, pattern: Pattern::None });
                out.push(Piece { side: i, color: shade(s.color, !outer_dark), d0: 0.5, d1: 1.0, pattern: Pattern::None });
            }
        }
    }
    out
}

/// Colour for an `inset` (`outset` when `inset` is false) side.
pub fn inset_color(c: Rgba, side: usize, inset: bool) -> Rgba {
    shade(c, top_or_left(side) == inset)
}

/// Pixel box `(x0, y0, x1, y1)` that holds every pixel the side can touch.
pub fn side_bounds(geom: &Geometry, side: usize) -> (f32, f32, f32, f32) {
    let r = geom.radius;
    let [t, rw, b, l] = geom.w;
    match side {
        0 => (geom.x0, geom.y0, geom.x1, (geom.y0 + t.max(r)).min(geom.y1)),
        1 => ((geom.x1 - rw.max(r)).max(geom.x0), geom.y0, geom.x1, geom.y1),
        2 => (geom.x0, (geom.y1 - b.max(r)).max(geom.y0), geom.x1, geom.y1),
        _ => (geom.x0, geom.y0, (geom.x0 + l.max(r)).min(geom.x1), geom.y1),
    }
}

/// Whether `(x, y)` is inside the rect with elliptical corner radii `(rx, ry)` given
/// top-left, top-right, bottom-right, bottom-left.
fn in_rrect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, radii: &[(f32, f32); 4]) -> bool {
    if x < x0 || x >= x1 || y < y0 || y >= y1 {
        return false;
    }
    let corner = |cx: f32, cy: f32, rx: f32, ry: f32| {
        let dx = (x - cx) / rx;
        let dy = (y - cy) / ry;
        dx * dx + dy * dy <= 1.0
    };
    let (rx, ry) = radii[0];
    if rx > 0.0 && ry > 0.0 && x < x0 + rx && y < y0 + ry {
        return corner(x0 + rx, y0 + ry, rx, ry);
    }
    let (rx, ry) = radii[1];
    if rx > 0.0 && ry > 0.0 && x > x1 - rx && y < y0 + ry {
        return corner(x1 - rx, y0 + ry, rx, ry);
    }
    let (rx, ry) = radii[2];
    if rx > 0.0 && ry > 0.0 && x > x1 - rx && y > y1 - ry {
        return corner(x1 - rx, y1 - ry, rx, ry);
    }
    let (rx, ry) = radii[3];
    if rx > 0.0 && ry > 0.0 && x < x0 + rx && y > y1 - ry {
        return corner(x0 + rx, y1 - ry, rx, ry);
    }
    true
}

/// Which side owns a point of the ring (0 top, 1 right, 2 bottom, 3 left).
///
/// Each side owns the wedge between the two lines that join its outer corners to its
/// inner corners. Where wedges overlap (a box whose inner rect has collapsed) or none
/// holds the point, the side the point is shallowest in, relative to its width, wins.
fn side_of(g: &Geometry, x: f32, y: f32) -> usize {
    let [t, r, b, l] = g.w;
    let (dx0, dx1, dy0, dy1) = (x - g.x0, g.x1 - x, y - g.y0, g.y1 - y);
    let in_wedge = [
        dx0 * t >= dy0 * l && dx1 * t >= dy0 * r,
        dy0 * r > dx1 * t && dy1 * r > dx1 * b,
        dx0 * b >= dy1 * l && dx1 * b >= dy1 * r,
        dy0 * l > dx0 * t && dy1 * l > dx0 * b,
    ];
    let depth = [dy0, dx1, dy1, dx0];
    let mut best = 0usize;
    let mut best_key = (2u8, f32::INFINITY);
    for i in 0..4 {
        if g.w[i] <= 0.0 {
            continue;
        }
        let key = (if in_wedge[i] { 0u8 } else { 1u8 }, depth[i] / g.w[i]);
        if key.0 < best_key.0 || (key.0 == best_key.0 && key.1 < best_key.1) {
            best = i;
            best_key = key;
        }
    }
    best
}

/// Whether the sample `(x, y)` is painted by `piece`.
pub fn sample(g: &Geometry, piece: &Piece, x: f32, y: f32) -> bool {
    let r = g.radius;
    let outer = [(r, r); 4];
    if !in_rrect(x, y, g.x0, g.y0, g.x1, g.y1, &outer) {
        return false;
    }
    let [t, rw, b, l] = g.w;
    let inner = [
        ((r - l).max(0.0), (r - t).max(0.0)),
        ((r - rw).max(0.0), (r - t).max(0.0)),
        ((r - rw).max(0.0), (r - b).max(0.0)),
        ((r - l).max(0.0), (r - b).max(0.0)),
    ];
    if in_rrect(x, y, g.x0 + l, g.y0 + t, g.x1 - rw, g.y1 - b, &inner) {
        return false;
    }
    if side_of(g, x, y) != piece.side {
        return false;
    }
    let thick = g.w[piece.side];
    let (along, depth) = match piece.side {
        0 => (x - g.x0, y - g.y0),
        1 => (y - g.y0, g.x1 - x),
        2 => (x - g.x0, g.y1 - y),
        _ => (y - g.y0, x - g.x0),
    };
    let d = depth / thick;
    if d < piece.d0 || d >= piece.d1 {
        // The last band keeps samples just past the inner edge on curves.
        if !(piece.d1 >= 1.0 && d >= piece.d0) {
            return false;
        }
    }
    match piece.pattern {
        Pattern::None => true,
        Pattern::Dash { dash, period } => along.rem_euclid(period) < dash,
        Pattern::Dot { period } => {
            let c = ((along / period).floor() + 0.5) * period;
            let h = thick * 0.5;
            let (dx, dy) = (along - c, depth - h);
            dx * dx + dy * dy <= h * h
        }
    }
}

/// Fraction of the device pixel whose top-left corner is `(px, py)` that `piece` covers.
pub fn coverage(g: &Geometry, piece: &Piece, px: f32, py: f32) -> f32 {
    let mut n = 0u32;
    for j in 0..4 {
        let y = py + (j as f32 + 0.5) * 0.25;
        for i in 0..4 {
            let x = px + (i as f32 + 0.5) * 0.25;
            if sample(g, piece, x, y) {
                n += 1;
            }
        }
    }
    n as f32 / 16.0
}

/// Whether every sample of the pixel lies in the straight, unpatterned middle of a
/// full-depth solid piece, where the coverage is exactly 1.
pub fn full_pixel(g: &Geometry, piece: &Piece, px: f32, py: f32) -> bool {
    if piece.pattern != Pattern::None || piece.d0 > 0.0 || piece.d1 < 1.0 {
        return false;
    }
    let r = g.radius;
    let [t, rw, b, l] = g.w;
    let (lo, hi) = match piece.side {
        0 | 2 => (g.x0 + l.max(r), g.x1 - rw.max(r)),
        _ => (g.y0 + t.max(r), g.y1 - b.max(r)),
    };
    let (a0, a1, d0, d1) = match piece.side {
        0 => (px, px + 1.0, py, py + 1.0),
        2 => (px, px + 1.0, g.y1 - py - 1.0, g.y1 - py),
        1 => (py, py + 1.0, g.x1 - px - 1.0, g.x1 - px),
        _ => (py, py + 1.0, px - g.x0, px - g.x0 + 1.0),
    };
    let depth0 = match piece.side {
        0 => d0 - g.y0,
        _ => d0,
    };
    let depth1 = match piece.side {
        0 => d1 - g.y0,
        _ => d1,
    };
    let thick = g.w[piece.side];
    // The opposite side must not reach this pixel (a collapsed inner rect).
    let opposite = g.w[(piece.side + 2) % 4];
    let span = if piece.side.is_multiple_of(2) { g.y1 - g.y0 } else { g.x1 - g.x0 };
    a0 >= lo && a1 <= hi && depth0 >= 0.0 && depth1 <= thick && span - depth1 >= opposite
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(c: Rgba) -> BorderSide {
        BorderSide { color: c, line: BorderLine::Solid }
    }

    #[test]
    fn triangle_splits_on_the_diagonals() {
        // `width:0;height:0;border:100px solid; border-color: red green blue yellow`
        let g = Geometry::new(0.0, 0.0, 200.0, 200.0, [100.0; 4], 0.0);
        let red = Rgba::new(255, 0, 0, 255);
        let green = Rgba::new(0, 255, 0, 255);
        let blue = Rgba::new(0, 0, 255, 255);
        let yellow = Rgba::new(255, 255, 0, 255);
        let ps = pieces(&g, &[solid(red), solid(green), solid(blue), solid(yellow)]);
        assert_eq!(ps.len(), 4);
        let owner = |x: f32, y: f32| ps.iter().position(|p| sample(&g, p, x, y));
        assert_eq!(owner(100.0, 10.0), Some(0));
        assert_eq!(owner(190.0, 100.0), Some(1));
        assert_eq!(owner(100.0, 190.0), Some(2));
        assert_eq!(owner(10.0, 100.0), Some(3));
        assert_eq!(owner(30.0, 10.0), Some(0));
        assert_eq!(owner(10.0, 30.0), Some(3));
    }

    #[test]
    fn zero_width_side_gives_its_corner_away() {
        // Arrow: only left and top set.
        let g = Geometry::new(0.0, 0.0, 20.0, 10.0, [10.0, 0.0, 0.0, 10.0], 0.0);
        let ps = pieces(&g, &[solid(Rgba::new(255, 0, 0, 255)), solid(Rgba::new(0, 0, 0, 0)), solid(Rgba::new(0, 0, 0, 0)), solid(Rgba::new(0, 0, 255, 255))]);
        assert_eq!(ps.len(), 2);
        // Right half of the top band belongs to the top: no right border takes it.
        assert!(sample(&g, &ps[0], 19.5, 5.0));
    }

    #[test]
    fn dashes_start_and_end_on_a_dash() {
        let g = Geometry::new(0.0, 0.0, 100.0, 10.0, [2.0, 0.0, 0.0, 0.0], 0.0);
        let p = &pieces(&g, &[BorderSide { color: Rgba::new(0, 0, 0, 255), line: BorderLine::Dashed }, solid(Rgba::new(0, 0, 0, 0)), solid(Rgba::new(0, 0, 0, 0)), solid(Rgba::new(0, 0, 0, 0))])[0];
        assert!(matches!(p.pattern, Pattern::Dash { .. }));
        assert_eq!(coverage(&g, p, 0.0, 0.0), 1.0);
        assert_eq!(coverage(&g, p, 99.0, 0.0), 1.0);
        let painted = (0..100).filter(|&x| coverage(&g, p, x as f32, 0.0) > 0.5).count();
        assert!((40..=65).contains(&painted), "{painted}");
    }

    #[test]
    fn double_leaves_a_middle_gap() {
        let g = Geometry::new(0.0, 0.0, 50.0, 50.0, [9.0; 4], 0.0);
        let c = Rgba::new(0, 0, 0, 255);
        let side = BorderSide { color: c, line: BorderLine::Double };
        let ps = pieces(&g, &[side; 4]);
        assert_eq!(ps.len(), 8);
        let any = |x: f32, y: f32| ps.iter().any(|p| sample(&g, p, x, y));
        assert!(any(25.0, 1.0));
        assert!(!any(25.0, 4.5));
        assert!(any(25.0, 8.0));
    }

    #[test]
    fn full_pixel_agrees_with_coverage() {
        for g in [
            Geometry::new(3.0, 4.0, 60.0, 40.0, [3.0, 5.0, 7.0, 2.0], 6.0),
            Geometry::new(0.0, 0.0, 40.0, 10.0, [8.0, 1.0, 8.0, 2.0], 0.0),
            Geometry::new(0.0, 0.0, 10.0, 40.0, [1.0, 7.0, 2.0, 6.0], 3.0),
        ] {
        let c = Rgba::new(10, 20, 30, 255);
        let ps = pieces(&g, &[solid(c); 4]);
        for p in &ps {
            for y in 0..50 {
                for x in 0..70 {
                    if full_pixel(&g, p, x as f32, y as f32) {
                        assert_eq!(coverage(&g, p, x as f32, y as f32), 1.0, "side {} at {x},{y}", p.side);
                    }
                }
            }
        }
        }
    }

    #[test]
    fn shade_matches_blink() {
        assert_eq!(shade(Rgba::new(0, 0, 0, 255), false), Rgba::new(0x54, 0x54, 0x54, 255));
        assert_eq!(shade(Rgba::new(0, 0, 0, 255), true), Rgba::new(0, 0, 0, 255));
        let d = shade(Rgba::new(255, 0, 0, 255), true);
        assert!(d.r < 200 && d.r > 150, "{d:?}");
    }
}
