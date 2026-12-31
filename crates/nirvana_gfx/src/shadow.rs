//! CSS `box-shadow` maths: Gaussian-blurred rounded rectangles (CSS Backgrounds 3 §7.1).
//!
//! The spec asks for a Gaussian blur whose standard deviation is half the blur radius.
//! A rounded rectangle blurred that way has no closed form, but it is close to one:
//! along x every row of the shape is a plain interval, whose blur is a difference of two
//! normal CDFs. Along y the shape is split into its straight middle band (integrated
//! exactly) and its two corner bands, each cut into thin slices that use the row width
//! at the slice's middle. Slices are never taller than about half a standard deviation, so
//! the steps do not show.
//!
//! The CPU canvas ([`paint_rows`]) and the GPU fragment shader (`nirvana_gpu`, kind
//! `SHADOW`) evaluate this same formula with the same slice count, so both agree.

use nirvana_core::geometry::Rect;

/// Below this standard deviation a shadow is drawn sharp: plain antialiased coverage of
/// the shape, so `box-shadow: 0 0 0 2px` rings come out as crisp as a border.
pub const MIN_SIGMA: f32 = 0.3;
/// Most slices per corner band.
pub const MAX_SLICES: u32 = 64;
/// How far (in standard deviations) a blurred edge still reaches.
pub const REACH_SIGMAS: f32 = 4.0;

/// Error function, Abramowitz & Stegun 7.1.26 (absolute error below 1.5e-7).
#[inline]
pub fn erf(x: f32) -> f32 {
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = ((((1.061_405_4 * t - 1.453_152_1) * t) + 1.421_413_8) * t - 0.284_496_74) * t + 0.254_829_6;
    let y = 1.0 - poly * t * (-ax * ax).exp();
    if x < 0.0 { -y } else { y }
}

/// Standard normal CDF.
#[inline]
pub fn phi(x: f32) -> f32 {
    0.5 + 0.5 * erf(x * std::f32::consts::FRAC_1_SQRT_2)
}

/// A rounded rectangle blurred with standard deviation `sigma`, in device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlurredRoundedRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Corner radius, at most half of each side: the largest corner's, which shapes
    /// the blurred edge.
    pub radius: f32,
    pub sigma: f32,
    /// Every corner's own radii, which shape the edge when it is not blurred.
    pub radii: nirvana_core::Radii,
}

impl BlurredRoundedRect {
    /// `rect` with corner `radius`, blurred by `sigma` (sharp below [`MIN_SIGMA`]).
    pub fn new(rect: Rect, radius: f32, sigma: f32) -> Self {
        let (w, h) = (rect.width().max(0.0), rect.height().max(0.0));
        let radius = if radius.is_finite() { radius.min(w * 0.5).min(h * 0.5).max(0.0) } else { 0.0 };
        let sigma = if sigma.is_finite() { sigma.max(0.0) } else { 0.0 };
        Self { x0: rect.x(), y0: rect.y(), x1: rect.x() + w, y1: rect.y() + h, radius, sigma, radii: nirvana_core::Radii::uniform(radius) }
    }

    /// The same shape with its own radii per corner (used where it is drawn sharp).
    pub fn with_radii(mut self, radii: nirvana_core::Radii) -> Self {
        self.radii = radii.fit_uniform(self.x1 - self.x0, self.y1 - self.y0);
        self
    }

    /// Drawn without blur.
    #[inline]
    pub fn is_sharp(&self) -> bool {
        self.sigma < MIN_SIGMA
    }

    /// Slices per corner band: enough that each is at most about half a sigma tall.
    pub fn slices(&self) -> u32 {
        if self.radius <= 0.0 || self.is_sharp() {
            return 0;
        }
        ((2.0 * self.radius / self.sigma.max(0.35)).ceil() as u32).clamp(1, MAX_SLICES)
    }

    /// How far the shape is cut in from each side at the middle of slice `k` of `n`
    /// (slice 0 is the outermost one, at the top or bottom edge).
    #[inline]
    pub fn slice_inset(&self, k: u32, n: u32) -> f32 {
        let r = self.radius;
        let h = r / n as f32;
        let d = r - (k as f32 + 0.5) * h;
        r - (r * r - d * d).max(0.0).sqrt()
    }

    /// Bounds of everything the blurred shape can touch.
    pub fn reach_bounds(&self) -> (f32, f32, f32, f32) {
        let m = if self.is_sharp() { 1.0 } else { self.sigma * REACH_SIGMAS + 1.0 };
        (self.x0 - m, self.y0 - m, self.x1 + m, self.y1 + m)
    }

    #[inline]
    fn span(&self, inset: f32, cx: f32) -> f32 {
        let inv = 1.0 / self.sigma;
        let (l, r) = (self.x0 + inset, self.x1 - inset);
        if r <= l {
            return 0.0;
        }
        phi((r - cx) * inv) - phi((l - cx) * inv)
    }

    /// Blurred coverage at the pixel centred on `(cx, cy)`: the reference formula.
    pub fn value(&self, cx: f32, cy: f32) -> f32 {
        let inv = 1.0 / self.sigma;
        let (r, y0, y1) = (self.radius, self.y0, self.y1);
        if self.x1 <= self.x0 || y1 <= y0 {
            return 0.0;
        }
        if self.is_sharp() {
            return rounded_rect_coverage_radii(self.x0, y0, self.x1, y1, &self.radii, cx, cy);
        }
        let mut v = self.span(0.0, cx) * (phi((y1 - r - cy) * inv) - phi((y0 + r - cy) * inv));
        let n = self.slices();
        if n > 0 {
            let h = r / n as f32;
            for k in 0..n {
                let (a, b) = (k as f32 * h, (k + 1) as f32 * h);
                let w_top = phi((y0 + b - cy) * inv) - phi((y0 + a - cy) * inv);
                let w_bottom = phi((y1 - a - cy) * inv) - phi((y1 - b - cy) * inv);
                let w = w_top + w_bottom;
                if w > 1e-7 {
                    v += w * self.span(self.slice_inset(k, n), cx);
                }
            }
        }
        v.clamp(0.0, 1.0)
    }
}

/// Antialiased coverage of a rounded rectangle at the pixel centred on `(cx, cy)`: the
/// pixel's overlap with the rectangle, cut by the corner arcs the way
/// `Canvas::fill_rounded_rect` does.
#[inline]
pub fn rounded_rect_coverage(x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, cx: f32, cy: f32) -> f32 {
    let cov_x = ((x1.min(cx + 0.5)) - (x0.max(cx - 0.5))).clamp(0.0, 1.0);
    let cov_y = ((y1.min(cy + 0.5)) - (y0.max(cy - 0.5))).clamp(0.0, 1.0);
    let cov = cov_x * cov_y;
    let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5);
    if cov <= 0.0 || r <= 0.5 {
        return cov;
    }
    let dx = if cx < x0 + r { x0 + r - cx } else if cx > x1 - r { cx - (x1 - r) } else { 0.0 };
    let dy = if cy < y0 + r { y0 + r - cy } else if cy > y1 - r { cy - (y1 - r) } else { 0.0 };
    if dx <= 0.0 || dy <= 0.0 {
        return cov;
    }
    cov.min((r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0))
}

/// Like [`rounded_rect_coverage`], with each corner's own (possibly elliptic) radii.
#[inline]
pub fn rounded_rect_coverage_radii(x0: f32, y0: f32, x1: f32, y1: f32, radii: &nirvana_core::Radii, cx: f32, cy: f32) -> f32 {
    let cov_x = ((x1.min(cx + 0.5)) - (x0.max(cx - 0.5))).clamp(0.0, 1.0);
    let cov_y = ((y1.min(cy + 0.5)) - (y0.max(cy - 0.5))).clamp(0.0, 1.0);
    let cov = cov_x * cov_y;
    if cov <= 0.0 || radii.max_radius() <= 0.5 {
        return cov;
    }
    let rect = Rect::new(x0, y0, x1 - x0, y1 - y0);
    cov.min(radii.coverage(rect, cx, cy))
}

/// One `box-shadow` layer laid out in device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowGeometry {
    /// The blurred shape: the spread-and-offset border box (outer), or the hole of an
    /// inset shadow.
    pub shape: BlurredRoundedRect,
    /// Outer: the border box the shadow is cut away from. Inset: the padding box it is
    /// painted inside.
    pub clip: (f32, f32, f32, f32, f32),
    /// The clip box's radii per corner (`clip.4` is the largest of them).
    pub clip_radii: nirvana_core::Radii,
    pub inset: bool,
    /// The hole of an inset shadow is empty: the whole clip area is shadow.
    pub solid: bool,
    /// Area that can receive paint (before the canvas clip).
    pub bounds: (f32, f32, f32, f32),
}

/// Lays out a shadow of the box `rect` (border box for outer, padding box for inset) with
/// corner `radius`, all in device pixels.
#[allow(clippy::too_many_arguments)]
pub fn shadow_geometry(
    rect: Rect,
    radius: impl Into<nirvana_core::Radii>,
    ox: f32,
    oy: f32,
    blur: f32,
    spread: f32,
    inset: bool,
) -> Option<ShadowGeometry> {
    let radii = radius.into();
    let vals = [rect.x(), rect.y(), rect.width(), rect.height(), radii.max_radius(), ox, oy, blur, spread];
    if vals.iter().any(|v| !v.is_finite()) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    let sigma = blur.max(0.0) * 0.5;
    let clip_radii = radii.fit_uniform(rect.width(), rect.height());
    let radius = clip_radii.max_radius();
    let clip = (rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height(), radius);
    if !inset {
        let (w, h) = (rect.width() + 2.0 * spread, rect.height() + 2.0 * spread);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let grown = clip_radii.outset_in(spread, rect.width(), rect.height());
        let r = grown.max_radius();
        let shape = BlurredRoundedRect::new(Rect::new(rect.x() - spread + ox, rect.y() - spread + oy, w, h), r, sigma)
            .with_radii(grown);
        let bounds = shape.reach_bounds();
        return Some(ShadowGeometry { shape, clip, clip_radii, inset, solid: false, bounds });
    }
    let (w, h) = (rect.width() - 2.0 * spread, rect.height() - 2.0 * spread);
    let solid = w <= 0.0 || h <= 0.0;
    let shape = BlurredRoundedRect::new(
        Rect::new(rect.x() + spread + ox, rect.y() + spread + oy, w.max(0.0), h.max(0.0)),
        (radius - spread).max(0.0),
        sigma,
    )
    .with_radii(clip_radii.outset(-spread));
    Some(ShadowGeometry { shape, clip, clip_radii, inset, solid, bounds: (clip.0, clip.1, clip.2, clip.3) })
}

impl ShadowGeometry {
    /// Shadow strength (0..=1, before the colour's alpha) at the pixel centred on `(cx, cy)`.
    pub fn alpha_at(&self, cx: f32, cy: f32) -> f32 {
        let (x0, y0, x1, y1, _) = self.clip;
        let cov = rounded_rect_coverage_radii(x0, y0, x1, y1, &self.clip_radii, cx, cy);
        if self.inset {
            if self.solid { cov } else { cov * (1.0 - self.shape.value(cx, cy)) }
        } else {
            (1.0 - cov) * self.shape.value(cx, cy)
        }
    }
}

/// Calls `paint(x, y, alpha)` for every pixel of `[px0, px1) x [py0, py1)` the shadow
/// reaches, with `alpha` in 0..=1. Gives the same values as [`ShadowGeometry::alpha_at`]
/// but works per row from tables, so the error function runs per row and per column,
/// not per pixel.
pub fn paint_rows(g: &ShadowGeometry, px0: i32, py0: i32, px1: i32, py1: i32, mut paint: impl FnMut(i32, i32, f32)) {
    let (bx0, by0, bx1, by1) = g.bounds;
    let px0 = px0.max(bx0.floor() as i32);
    let py0 = py0.max(by0.floor() as i32);
    let px1 = px1.min(bx1.ceil() as i32);
    let py1 = py1.min(by1.ceil() as i32);
    if px0 >= px1 || py0 >= py1 {
        return;
    }
    let cols = (px1 - px0) as usize;
    let s = &g.shape;
    let tables = !g.solid && !s.is_sharp();
    let n = if tables { s.slices() } else { 0 };
    let terms = 1 + n as usize;
    let inv = 1.0 / s.sigma;
    // hx[t * cols + i]: blurred width of row-shape t at column i. Term 0 is the straight
    // middle, term k + 1 is corner slice k.
    let mut hx = vec![0.0f32; if tables { terms * cols } else { 0 }];
    if tables {
        for t in 0..terms {
            let inset = if t == 0 { 0.0 } else { s.slice_inset(t as u32 - 1, n) };
            let row = &mut hx[t * cols..(t + 1) * cols];
            for (i, v) in row.iter_mut().enumerate() {
                *v = s.span(inset, (px0 + i as i32) as f32 + 0.5);
            }
        }
    }
    let (cx0, cy0, cx1, cy1, cr) = g.clip;
    let mut weights = vec![0.0f32; terms];
    let mut active: Vec<usize> = Vec::with_capacity(terms);
    let mut values = vec![0.0f32; cols];
    for py in py0..py1 {
        let cy = py as f32 + 0.5;
        // Outer shadows skip the part of the row the border box fully covers.
        let (mut skip0, mut skip1) = (i32::MAX, i32::MIN);
        if !g.inset && cy - 0.5 >= cy0 && cy + 0.5 <= cy1 {
            let corner_row = cy - 0.5 < cy0 + cr || cy + 0.5 > cy1 - cr;
            let (l, r) = if corner_row { (cx0 + cr, cx1 - cr) } else { (cx0, cx1) };
            // Pixels whose whole square lies inside: px >= l and px + 1 <= r.
            skip0 = l.ceil() as i32;
            skip1 = r.floor() as i32;
        }
        if g.solid || s.is_sharp() {
            for px in px0..px1 {
                if px >= skip0 && px < skip1 {
                    continue;
                }
                let a = g.alpha_at(px as f32 + 0.5, cy);
                if a > 0.0 {
                    paint(px, py, a);
                }
            }
            continue;
        }
        weights[0] = phi((s.y1 - s.radius - cy) * inv) - phi((s.y0 + s.radius - cy) * inv);
        if n > 0 {
            let h = s.radius / n as f32;
            for k in 0..n as usize {
                let (a, b) = (k as f32 * h, (k + 1) as f32 * h);
                let w_top = phi((s.y0 + b - cy) * inv) - phi((s.y0 + a - cy) * inv);
                let w_bottom = phi((s.y1 - a - cy) * inv) - phi((s.y1 - b - cy) * inv);
                weights[k + 1] = w_top + w_bottom;
            }
        }
        active.clear();
        active.extend((0..terms).filter(|&t| if t == 0 { weights[0] != 0.0 } else { weights[t] > 1e-7 }));
        if active.is_empty() && !g.inset {
            continue;
        }
        // Only the columns left and right of the covered middle are worked out: across a
        // wide box that middle is nearly the whole row.
        let (mid0, mid1) = if skip0 < skip1 {
            ((skip0.clamp(px0, px1) - px0) as usize, (skip1.clamp(px0, px1) - px0) as usize)
        } else {
            (cols, cols)
        };
        for range in [0..mid0, mid1.max(mid0)..cols] {
            if range.is_empty() {
                continue;
            }
            let values = &mut values[range.clone()];
            values.fill(0.0);
            for &t in &active {
                let w = weights[t];
                for (v, h) in values.iter_mut().zip(&hx[t * cols + range.start..t * cols + range.end]) {
                    *v += w * h;
                }
            }
            for (i, &v) in values.iter().enumerate() {
                let px = px0 + (range.start + i) as i32;
                let v = v.clamp(0.0, 1.0);
                let cov = rounded_rect_coverage_radii(cx0, cy0, cx1, cy1, &g.clip_radii, px as f32 + 0.5, cy);
                let a = if g.inset { cov * (1.0 - v) } else { (1.0 - cov) * v };
                if a > 0.0 {
                    paint(px, py, a);
                }
            }
        }
    }
}
