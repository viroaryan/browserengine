//! CSS gradients as the CSS Images spec draws them.
//!
//! [`resolve`] turns a parsed [`Gradient`] and the box it fills into a [`Resolved`]
//! gradient: the geometry that maps a pixel to a position `u` in a colour table, and the
//! table itself. The CPU canvas and the GPU shader both use exactly this mapping, so they
//! agree pixel for pixel.
//!
//! What it covers:
//! - linear gradients at any angle, `to <side>` and box-aware `to <corner>`, with the
//!   gradient line as long as the spec says (`|W sin A| + |H cos A|`);
//! - radial gradients: circle or ellipse, the four size keywords or explicit radii, and any
//!   `at <position>`;
//! - conic gradients with `from <angle>` and `at <position>`;
//! - `repeating-*` forms, including the solid average colour when the period is zero;
//! - colour-stop fix-up (missing positions spread evenly, positions never go backwards),
//!   px/em stop positions, two-position stops and colour hints;
//! - colours mixed in premultiplied alpha, so `red` to `transparent` never turns grey.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use nirvana_core::color::Rgba;
use nirvana_core::colorspace::ColorInterp;
use nirvana_css::ast::{GradLen, Gradient, GradientKind, RadialShape, RadialSize};

/// Entries in a colour table. The GPU ramp texture rows have the same width.
pub const LUT_SIZE: usize = 1024;

/// How a pixel maps to a gradient position `t` (before stops are applied).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Geometry {
    /// `t = (x - cx) * dx + (y - cy) * dy`, where (dx, dy) is the gradient direction divided
    /// by the gradient line length, and `t = 0` at the centre.
    Linear { cx: f32, cy: f32, dx: f32, dy: f32 },
    /// `t = hypot((x - cx) * irx, (y - cy) * iry)`: 1 on the ending shape.
    Radial { cx: f32, cy: f32, irx: f32, iry: f32 },
    /// `t` = turns clockwise from `from` (0..1), measured from straight up.
    Conic { cx: f32, cy: f32, from: f32 },
}

/// A gradient ready to paint into one box.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub geometry: Geometry,
    /// `u = (t + t_off) * inv` places `t` in the colour table (0..1 over the stops).
    pub t_off: f32,
    pub inv: f32,
    pub repeating: bool,
    /// Straight-alpha colours, [`LUT_SIZE`] entries.
    pub lut: Arc<[Rgba]>,
}

impl Resolved {
    /// Gradient position `t` of a point (device px).
    #[inline]
    pub fn t_at(&self, x: f32, y: f32) -> f32 {
        match self.geometry {
            Geometry::Linear { cx, cy, dx, dy } => (x - cx) * dx + (y - cy) * dy,
            Geometry::Radial { cx, cy, irx, iry } => {
                let a = (x - cx) * irx;
                let b = (y - cy) * iry;
                (a * a + b * b).sqrt()
            }
            Geometry::Conic { cx, cy, from } => {
                let turns = (x - cx).atan2(cy - y) * (0.5 / std::f32::consts::PI) - from;
                turns - turns.floor()
            }
        }
    }

    /// Table index for a gradient position `t`.
    #[inline]
    pub fn index(&self, t: f32) -> usize {
        lut_index((t + self.t_off) * self.inv, self.repeating)
    }

    /// Colour of the pixel whose centre is at (x, y).
    #[inline]
    pub fn color_at(&self, x: f32, y: f32) -> Rgba {
        self.lut[self.index(self.t_at(x, y))]
    }
}

/// Table index for a table position `u`; `repeating` wraps it, otherwise it is clamped.
#[inline]
pub fn lut_index(u: f32, repeating: bool) -> usize {
    let u = if repeating { u - u.floor() } else { u.clamp(0.0, 1.0) };
    // NaN (degenerate geometry) lands on 0 through the saturating cast.
    ((u * (LUT_SIZE - 1) as f32 + 0.5) as usize).min(LUT_SIZE - 1)
}

/// The size a [`GradLen`] stands for, against `basis` px for 100%.
#[inline]
fn len_px(l: GradLen, basis: f32, scale: f32) -> f32 {
    // Huge and infinite lengths clamp to the largest layout length, as in Blink.
    const MAX: f32 = 33_554_428.0;
    let v = match l {
        GradLen::Percent(p) => p / 100.0 * basis,
        GradLen::PercentPlusPx(p, px) => p / 100.0 * basis + px * scale,
        GradLen::Deg(d) => d / 360.0 * basis,
        other => other.to_px(0.0) * scale,
    };
    if v.is_nan() { 0.0 } else { v.clamp(-MAX * scale, MAX * scale) }
}

/// Linear gradient direction (unit vector, y down) for the gradient in a `w` x `h` box.
pub fn linear_direction(g: &Gradient, w: f32, h: f32) -> (f32, f32) {
    let deg = match g.corner {
        // The line is perpendicular to the diagonal that joins the two other corners.
        Some((hx, vy)) => {
            let a = h.atan2(w).to_degrees();
            match (hx > 0, vy < 0) {
                (true, true) => a,
                (true, false) => 180.0 - a,
                (false, false) => 180.0 + a,
                (false, true) => 360.0 - a,
            }
        }
        None => g.angle_deg,
    };
    let rad = deg.to_radians();
    (rad.sin(), -rad.cos())
}

/// Radii of a radial gradient's ending shape for centre (px, py) in a `w` x `h` box.
pub fn radial_radii(g: &Gradient, w: f32, h: f32, px: f32, py: f32, scale: f32) -> (f32, f32) {
    let (dl, dr, dt, db) = (px.abs(), (w - px).abs(), py.abs(), (h - py).abs());
    let circle = g.shape == RadialShape::Circle;
    let side = |closest: bool| {
        let pick = |a: f32, b: f32| if closest { a.min(b) } else { a.max(b) };
        let (sx, sy) = (pick(dl, dr), pick(dt, db));
        if circle {
            let r = pick(sx, sy);
            (r, r)
        } else {
            (sx, sy)
        }
    };
    let corner = |closest: bool| {
        // Corner offsets from the centre; pick the nearest or farthest corner.
        let corners = [(dl, dt), (dr, dt), (dl, db), (dr, db)];
        let d = |c: &(f32, f32)| c.0 * c.0 + c.1 * c.1;
        let c = if closest {
            corners.iter().copied().min_by(|a, b| d(a).total_cmp(&d(b)))
        } else {
            corners.iter().copied().max_by(|a, b| d(a).total_cmp(&d(b)))
        }
        .unwrap_or((0.0, 0.0));
        if circle {
            let r = (c.0 * c.0 + c.1 * c.1).sqrt();
            (r, r)
        } else {
            // Same aspect ratio as the matching side size, through that corner.
            let (sx, sy) = side(closest);
            if sx <= 0.0 || sy <= 0.0 {
                return (sx * std::f32::consts::SQRT_2, sy * std::f32::consts::SQRT_2);
            }
            let k = sy / sx;
            let rx = (c.0 * c.0 + (c.1 / k) * (c.1 / k)).sqrt();
            (rx, rx * k)
        }
    };
    match g.size {
        RadialSize::ClosestSide => side(true),
        RadialSize::FarthestSide => side(false),
        RadialSize::ClosestCorner => corner(true),
        RadialSize::FarthestCorner => corner(false),
        RadialSize::Explicit(a, b) => {
            let rx = len_px(a, w, scale).max(0.0);
            if circle {
                (rx, rx)
            } else {
                (rx, len_px(b, h, scale).max(0.0))
            }
        }
    }
}

/// A colour stop after fix-up: position as a fraction of the gradient line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FixedStop {
    pub pos: f32,
    /// Premultiplied colour, 0..1.
    pub color: [f32; 4],
    /// Colour hint between the previous stop and this one (absolute position).
    pub hint: Option<f32>,
}

/// CSS colour-stop fix-up. `line_px` is the gradient line (or ray) length in device px;
/// conic positions are fractions of a turn.
pub fn fix_stops(g: &Gradient, line_px: f32, scale: f32) -> Vec<FixedStop> {
    let line = line_px.max(1e-6);
    let frac = |l: GradLen| -> f32 {
        match (g.kind, l) {
            (GradientKind::Conic, GradLen::Deg(d)) => d / 360.0,
            (GradientKind::Conic, GradLen::Percent(p)) => p / 100.0,
            (GradientKind::Conic, _) => 0.0,
            (_, l) => len_px(l, line, scale) / line,
        }
    };
    let n = g.stops.len();
    let mut pos: Vec<Option<f32>> = g.stops.iter().map(|s| s.position.map(frac).filter(|v| v.is_finite())).collect();
    // 1. Missing first / last colour stop positions are 0% / 100%.
    if let Some(first) = g.stops.iter().position(|s| !s.hint)
        && pos[first].is_none()
    {
        pos[first] = Some(0.0);
    }
    if let Some(last) = g.stops.iter().rposition(|s| !s.hint)
        && pos[last].is_none()
    {
        pos[last] = Some(1.0);
    }
    // 2. A position never goes back past an earlier one.
    let mut max_so_far = f32::NEG_INFINITY;
    for p in pos.iter_mut().flatten() {
        if *p < max_so_far {
            *p = max_so_far;
        }
        max_so_far = *p;
    }
    // 3. Runs of colour stops without a position are spread evenly.
    let mut i = 0;
    while i < n {
        if pos[i].is_some() {
            i += 1;
            continue;
        }
        let start = i - 1; // the first colour stop always has a position by now
        let mut end = i;
        while pos[end].is_none() {
            end += 1;
        }
        let (a, b) = (pos[start].unwrap_or(0.0), pos[end].unwrap_or(1.0));
        let count = (end - start) as f32;
        for (k, slot) in pos.iter_mut().enumerate().take(end).skip(i) {
            *slot = Some(a + (b - a) * (k - start) as f32 / count);
        }
        i = end;
    }
    let mut out: Vec<FixedStop> = Vec::with_capacity(n);
    let mut pending_hint = None;
    for (s, p) in g.stops.iter().zip(&pos) {
        let p = p.unwrap_or(0.0);
        if s.hint {
            pending_hint = Some(p);
            continue;
        }
        let a = s.color.a as f32 / 255.0;
        out.push(FixedStop {
            pos: p,
            color: [s.color.r as f32 / 255.0 * a, s.color.g as f32 / 255.0 * a, s.color.b as f32 / 255.0 * a, a],
            hint: pending_hint.take(),
        });
    }
    out
}

/// Straight-alpha colour of a premultiplied one.
fn straight(c: [f32; 4]) -> [f32; 4] {
    let a = c[3];
    if a <= 0.0 { [0.0; 4] } else { [c[0] / a, c[1] / a, c[2] / a, a] }
}

/// Blends two premultiplied sRGB stop colours at `f` in `interp`.
fn blend(interp: ColorInterp, a: [f32; 4], b: [f32; 4], f: f32) -> [f32; 4] {
    if interp == ColorInterp::SRGB {
        let mut c = [0.0; 4];
        for k in 0..4 {
            c[k] = a[k] + (b[k] - a[k]) * f;
        }
        return c;
    }
    let m = nirvana_core::colorspace::mix(interp, straight(a), straight(b), f);
    [m[0] * m[3], m[1] * m[3], m[2] * m[3], m[3]]
}

/// Premultiplied colour of the fixed stops at `t` (non-repeating).
fn sample(stops: &[FixedStop], t: f32, interp: ColorInterp) -> [f32; 4] {
    let first = &stops[0];
    let last = &stops[stops.len() - 1];
    if t <= first.pos {
        return first.color;
    }
    if t >= last.pos {
        return last.color;
    }
    for pair in stops.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if t < b.pos || (t == b.pos && b.pos > a.pos) {
            if t < a.pos {
                continue;
            }
            let span = b.pos - a.pos;
            if span <= 0.0 {
                return b.color;
            }
            let mut f = (t - a.pos) / span;
            if let Some(h) = b.hint {
                let hf = (h - a.pos) / span;
                f = if hf <= 0.0 {
                    1.0
                } else if hf >= 1.0 {
                    if f >= 1.0 { 1.0 } else { 0.0 }
                } else {
                    f.powf(0.5f32.ln() / hf.ln())
                };
            }
            return blend(interp, a.color, b.color, f);
        }
    }
    last.color
}

fn unpremultiply(c: [f32; 4]) -> Rgba {
    let a = c[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return Rgba::new(0, 0, 0, 0);
    }
    let ch = |v: f32| ((v / a).clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgba::new(ch(c[0]), ch(c[1]), ch(c[2]), (a * 255.0).round() as u8)
}

/// Builds the colour table for fixed stops. Entry `i` is the colour at
/// `first + (last - first) * i / (LUT_SIZE - 1)`.
fn build_lut(stops: &[FixedStop], repeating: bool, interp: ColorInterp) -> Vec<Rgba> {
    let first = stops[0].pos;
    let span = stops[stops.len() - 1].pos - first;
    if span <= 1e-6 {
        if repeating {
            // Zero period: the solid average of the same stops spread evenly.
            let n = stops.len();
            let spread: Vec<FixedStop> = stops
                .iter()
                .enumerate()
                .map(|(i, s)| FixedStop { pos: i as f32 / (n - 1).max(1) as f32, hint: None, ..*s })
                .collect();
            let mut sum = [0.0f32; 4];
            for i in 0..LUT_SIZE {
                let c = sample(&spread, i as f32 / (LUT_SIZE - 1) as f32, interp);
                for k in 0..4 {
                    sum[k] += c[k];
                }
            }
            let avg = unpremultiply(sum.map(|v| v / LUT_SIZE as f32));
            return vec![avg; LUT_SIZE];
        }
        // Everything jumps at one point: first colour before it, last colour after.
        let (lo, hi) = (unpremultiply(stops[0].color), unpremultiply(stops[stops.len() - 1].color));
        return (0..LUT_SIZE).map(|i| if i < LUT_SIZE / 2 { lo } else { hi }).collect();
    }
    (0..LUT_SIZE)
        .map(|i| unpremultiply(sample(stops, first + span * i as f32 / (LUT_SIZE - 1) as f32, interp)))
        .collect()
}

thread_local! {
    /// Recent colour tables by their exact stops, so painting a gradient band by band does
    /// not rebuild the same table.
    static LUT_CACHE: RefCell<HashMap<Vec<u32>, Arc<[Rgba]>>> = RefCell::new(HashMap::new());
}

fn cached_lut(stops: &[FixedStop], repeating: bool, interp: ColorInterp) -> Arc<[Rgba]> {
    let mut key = Vec::with_capacity(stops.len() * 6 + 3);
    key.push(repeating as u32);
    key.push(interp.space as u32);
    key.push(interp.hue as u32);
    for s in stops {
        key.push(s.pos.to_bits());
        key.push(s.hint.map_or(u32::MAX, f32::to_bits));
        key.extend(s.color.iter().map(|v| v.to_bits()));
    }
    LUT_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(lut) = cache.get(&key) {
            return lut.clone();
        }
        if cache.len() >= 256 {
            cache.clear();
        }
        let lut: Arc<[Rgba]> = build_lut(stops, repeating, interp).into();
        cache.insert(key, lut.clone());
        lut
    })
}

/// Resolves `g` for the box `rect` (x, y, w, h in device px). `scale` turns CSS px
/// lengths in the gradient into device px.
pub fn resolve(g: &Gradient, rect: (f32, f32, f32, f32), scale: f32) -> Option<Resolved> {
    let (x, y, w, h) = rect;
    if g.stops.iter().filter(|s| !s.hint).count() < 2 || !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let center = || (x + len_px(g.position.0, w, scale), y + len_px(g.position.1, h, scale));
    let (geometry, line, t_center) = match g.kind {
        GradientKind::Linear => {
            let (dx, dy) = linear_direction(g, w, h);
            let line = (w * dx).abs() + (h * dy).abs();
            let line = line.max(1e-3);
            (Geometry::Linear { cx: x + w / 2.0, cy: y + h / 2.0, dx: dx / line, dy: dy / line }, line, 0.5)
        }
        GradientKind::Radial => {
            let (cx, cy) = center();
            let (rx, ry) = radial_radii(g, w, h, cx - x, cy - y, scale);
            // A zero-size shape paints the last colour everywhere (t is huge).
            let (rx, ry) = (rx.max(1e-4), ry.max(1e-4));
            (Geometry::Radial { cx, cy, irx: 1.0 / rx, iry: 1.0 / ry }, rx, 0.0)
        }
        GradientKind::Conic => {
            let (cx, cy) = center();
            let from = g.angle_deg / 360.0;
            (Geometry::Conic { cx, cy, from: from - from.floor() }, 1.0, 0.0)
        }
    };
    let stops = fix_stops(g, line, scale);
    let first = stops[0].pos;
    let span = stops[stops.len() - 1].pos - first;
    let inv = if span > 1e-6 { 1.0 / span } else { 1e6 };
    // Linear t is 0 at the box centre; stop positions count from the line's start.
    let t_off = t_center - first;
    let lut = cached_lut(&stops, g.repeating, g.interpolation);
    Some(Resolved { geometry, t_off, inv, repeating: g.repeating && span > 1e-6, lut })
}

/// Colours of a `tw` x `th` tile filled with `g` (pixel centres), row by row.
pub fn tile(g: &Gradient, tw: usize, th: usize, scale: f32) -> Vec<Rgba> {
    let Some(r) = resolve(g, (0.0, 0.0, tw as f32, th as f32), scale) else {
        return vec![Rgba::new(0, 0, 0, 0); tw * th];
    };
    let mut out = Vec::with_capacity(tw * th);
    for ty in 0..th {
        for tx in 0..tw {
            out.push(r.color_at(tx as f32 + 0.5, ty as f32 + 0.5));
        }
    }
    out
}
