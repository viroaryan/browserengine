//! Compositing layers (CSS Filter Effects 1, CSS Masking 1, CSS Transforms 2,
//! Compositing and Blending 1). A layer is painted into its own RGBA buffer, which may reach past the canvas edges
//! so blur, drop-shadow and transforms can use paint that sits just off screen;
//! on pop it is filtered, clipped by `clip-path`, then mapped through its transform and
//! blended onto the parent. Buffers hold straight (non-premultiplied) RGBA, like the
//! canvas.

use nirvana_style::effects::FilterOp;
use nirvana_style::values::MixBlendMode;

/// Size of a layer buffer and where its top-left pixel sits in the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SrcGeom {
    pub w: u32,
    pub h: u32,
    pub ox: i32,
    pub oy: i32,
}

impl SrcGeom {
    /// A source buffer with the destination's size and position.
    pub fn same(w: u32, h: u32) -> Self {
        Self { w, h, ox: 0, oy: 0 }
    }
}

/// Pixel rectangle `[x0, x1) x [y0, y1)`.
#[derive(Debug, Clone, Copy)]
pub struct PxRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl PxRect {
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
    pub fn intersect(&self, o: &PxRect) -> PxRect {
        PxRect { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
    pub fn grow(&self, d: i32) -> PxRect {
        PxRect { x0: self.x0 - d, y0: self.y0 - d, x1: self.x1 + d, y1: self.y1 + d }
    }
    /// Smallest rectangle covering both (an empty side is ignored).
    pub fn union(&self, o: &PxRect) -> PxRect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        PxRect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    /// The full `w x h` buffer.
    pub fn full(w: u32, h: u32) -> PxRect {
        PxRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 }
    }
    /// The empty rectangle.
    pub const EMPTY: PxRect = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };
}

/// How far (device px) a filter list can move paint outside the content it starts from.
pub fn filter_outset(filters: &[FilterOp], scale: f32) -> i32 {
    let mut out = 0.0f32;
    for f in filters {
        match f {
            FilterOp::Blur(r) => out += (r * scale * 3.0).ceil(),
            FilterOp::DropShadow { x, y, blur, .. } => {
                out += (x.abs().max(y.abs()) * scale + blur * scale * 3.0).ceil();
            }
            FilterOp::Svg(f) => out += (f.outset * scale).ceil(),
            _ => {}
        }
    }
    out.clamp(0.0, 4096.0) as i32
}

/// Bounding box of the non-transparent pixels, or `None` for an empty layer.
pub fn content_bounds(px: &[u8], w: u32, h: u32) -> Option<PxRect> {
    content_bounds_in(px, w, h, PxRect::full(w, h))
}

/// Like [`content_bounds`], but only looks inside `area` (pixels outside it are known to
/// be transparent). This keeps per-layer work proportional to what the layer painted.
pub fn content_bounds_in(px: &[u8], w: u32, h: u32, area: PxRect) -> Option<PxRect> {
    let area = area.intersect(&PxRect::full(w, h));
    if area.is_empty() {
        return None;
    }
    let w = w as usize;
    let mut r = PxRect { x0: i32::MAX, y0: i32::MAX, x1: i32::MIN, y1: i32::MIN };
    for y in area.y0 as usize..area.y1 as usize {
        let row = &px[y * w * 4..(y + 1) * w * 4];
        let mut first = None;
        let mut last = 0;
        for x in area.x0 as usize..area.x1 as usize {
            if row[x * 4 + 3] != 0 {
                if first.is_none() {
                    first = Some(x);
                }
                last = x;
            }
        }
        if let Some(f) = first {
            r.x0 = r.x0.min(f as i32);
            r.x1 = r.x1.max(last as i32 + 1);
            r.y0 = r.y0.min(y as i32);
            r.y1 = r.y1.max(y as i32 + 1);
        }
    }
    (!r.is_empty()).then_some(r)
}

// ------------------------------------------------------------------ filters

/// Applies a `filter` list in order. `scale` converts CSS px to device px.
pub fn apply_filters(px: &mut [u8], w: u32, h: u32, filters: &[FilterOp], scale: f32) {
    apply_filters_in(px, w, h, filters, scale, PxRect::full(w, h), (0.0, 0.0, w as f32, h as f32));
}

/// Applies a `filter` list to the pixels inside `area` (everything outside it must be
/// transparent) and returns the area that may now hold paint (blur and drop shadows
/// spread outwards).
///
/// `bbox` is the element's border box in the buffer's device px, which SVG filters
/// measure their region against.
pub fn apply_filters_in(
    px: &mut [u8],
    w: u32,
    h: u32,
    filters: &[FilterOp],
    scale: f32,
    area: PxRect,
    bbox: (f32, f32, f32, f32),
) -> PxRect {
    let full = PxRect::full(w, h);
    let mut area = area.intersect(&full);
    let stride = w as usize;
    for f in filters {
        let Some(bounds) = content_bounds_in(px, w, h, area) else { return PxRect::EMPTY };
        area = bounds;
        match f {
            FilterOp::Svg(svg) => {
                // The filter's bounding box covers the element's descendants too (a
                // transformed child that overflows it), which is what it painted.
                let (x0, y0) = (bbox.0.min(bounds.x0 as f32), bbox.1.min(bounds.y0 as f32));
                let (x1, y1) = ((bbox.0 + bbox.2).max(bounds.x1 as f32), (bbox.1 + bbox.3).max(bounds.y1 as f32));
                area = crate::svg_filter::apply(px, w, h, svg, (x0, y0, x1 - x0, y1 - y0), scale);
            }
            // A reference paint could not resolve is dropped before it gets here.
            FilterOp::Url(_) => {}
            FilterOp::Blur(r) => {
                let sigma = r * scale;
                if sigma >= 0.5 {
                    let grown = bounds.grow((sigma * 3.0).ceil() as i32).intersect(&full);
                    gaussian_blur(px, w, grown, sigma);
                    area = grown;
                }
            }
            FilterOp::DropShadow { x, y, blur, color } => {
                area = drop_shadow(px, w, h, bounds, (x * scale, y * scale), blur * scale, *color);
            }
            FilterOp::Opacity(a) => {
                for y in area.y0 as usize..area.y1 as usize {
                    let row = &mut px[(y * stride + area.x0 as usize) * 4..(y * stride + area.x1 as usize) * 4];
                    for p in row.as_chunks_mut::<4>().0.iter_mut() {
                        p[3] = round_u8(p[3] as f32 * a);
                    }
                }
            }
            other => {
                let m = color_matrix(other);
                let (c, o) = (&m.0, &m.1);
                for y in area.y0 as usize..area.y1 as usize {
                    let row = &mut px[(y * stride + area.x0 as usize) * 4..(y * stride + area.x1 as usize) * 4];
                    for p in row.as_chunks_mut::<4>().0.iter_mut() {
                        if p[3] == 0 {
                            continue;
                        }
                        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                        p[0] = round_u8(c[0] * r + c[1] * g + c[2] * b + o[0]);
                        p[1] = round_u8(c[3] * r + c[4] * g + c[5] * b + o[1]);
                        p[2] = round_u8(c[6] * r + c[7] * g + c[8] * b + o[2]);
                    }
                }
            }
        }
    }
    area
}

/// The 3x3 colour matrix plus offset (in 0..255 units) of a colour filter, as the
/// Filter Effects spec defines them.
pub fn color_matrix(f: &FilterOp) -> ([f32; 9], [f32; 3]) {
    const ID: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    match *f {
        FilterOp::Brightness(a) => ([a, 0.0, 0.0, 0.0, a, 0.0, 0.0, 0.0, a], [0.0; 3]),
        FilterOp::Contrast(a) => {
            let o = (0.5 - 0.5 * a) * 255.0;
            ([a, 0.0, 0.0, 0.0, a, 0.0, 0.0, 0.0, a], [o; 3])
        }
        FilterOp::Invert(a) => {
            let k = 1.0 - 2.0 * a;
            ([k, 0.0, 0.0, 0.0, k, 0.0, 0.0, 0.0, k], [a * 255.0; 3])
        }
        FilterOp::Grayscale(a) => {
            let i = 1.0 - a;
            (
                [
                    0.2126 + 0.7874 * i, 0.7152 - 0.7152 * i, 0.0722 - 0.0722 * i,
                    0.2126 - 0.2126 * i, 0.7152 + 0.2848 * i, 0.0722 - 0.0722 * i,
                    0.2126 - 0.2126 * i, 0.7152 - 0.7152 * i, 0.0722 + 0.9278 * i,
                ],
                [0.0; 3],
            )
        }
        FilterOp::Sepia(a) => {
            let i = 1.0 - a;
            (
                [
                    0.393 + 0.607 * i, 0.769 - 0.769 * i, 0.189 - 0.189 * i,
                    0.349 - 0.349 * i, 0.686 + 0.314 * i, 0.168 - 0.168 * i,
                    0.272 - 0.272 * i, 0.534 - 0.534 * i, 0.131 + 0.869 * i,
                ],
                [0.0; 3],
            )
        }
        FilterOp::Saturate(s) => (
            [
                0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s,
                0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s,
                0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s,
            ],
            [0.0; 3],
        ),
        FilterOp::HueRotate(a) => {
            let (s, c) = a.sin_cos();
            (
                [
                    0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928,
                    0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283,
                    0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072,
                ],
                [0.0; 3],
            )
        }
        _ => (ID, [0.0; 3]),
    }
}

/// Box sizes for three box blurs approximating a Gaussian of `sigma` (W3C Filter
/// Effects: d = floor(sigma * 3 * sqrt(2π) / 4 + 0.5)).
fn box_radius(sigma: f32) -> usize {
    let d = (sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor() as usize;
    (d / 2).max(1)
}

/// Gaussian blur of the straight-RGBA region `area`, done in premultiplied space.
pub fn gaussian_blur(px: &mut [u8], w: u32, area: PxRect, sigma: f32) {
    if area.is_empty() {
        return;
    }
    let (aw, ah) = ((area.x1 - area.x0) as usize, (area.y1 - area.y0) as usize);
    let stride = w as usize;
    let mut buf = vec![0f32; aw * ah * 4];
    for y in 0..ah {
        for x in 0..aw {
            let si = ((area.y0 as usize + y) * stride + area.x0 as usize + x) * 4;
            let a = px[si + 3] as f32 / 255.0;
            let di = (y * aw + x) * 4;
            buf[di] = px[si] as f32 * a;
            buf[di + 1] = px[si + 1] as f32 * a;
            buf[di + 2] = px[si + 2] as f32 * a;
            buf[di + 3] = px[si + 3] as f32;
        }
    }
    let r = box_radius(sigma);
    let mut tmp = vec![0f32; buf.len()];
    for _ in 0..3 {
        box_pass(&buf, &mut tmp, aw, ah, r, true);
        box_pass(&tmp, &mut buf, aw, ah, r, false);
    }
    for y in 0..ah {
        for x in 0..aw {
            let di = ((area.y0 as usize + y) * stride + area.x0 as usize + x) * 4;
            let si = (y * aw + x) * 4;
            let a = buf[si + 3];
            px[di + 3] = round_u8(a);
            if a > 0.01 {
                let k = 255.0 / a;
                px[di] = round_u8(buf[si] * k);
                px[di + 1] = round_u8(buf[si + 1] * k);
                px[di + 2] = round_u8(buf[si + 2] * k);
            }
        }
    }
}

/// One running-sum box blur pass (edges count as transparent).
fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool) {
    let (n, lines) = if horizontal { (w, h) } else { (h, w) };
    let idx = |line: usize, i: usize| if horizontal { (line * w + i) * 4 } else { (i * w + line) * 4 };
    let norm = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        let mut acc = [0f32; 4];
        for i in 0..=r.min(n - 1) {
            let s = idx(line, i);
            for c in 0..4 {
                acc[c] += src[s + c];
            }
        }
        for i in 0..n {
            let d = idx(line, i);
            for c in 0..4 {
                dst[d + c] = acc[c] * norm;
            }
            if i + r + 1 < n {
                let s = idx(line, i + r + 1);
                for c in 0..4 {
                    acc[c] += src[s + c];
                }
            }
            if i >= r {
                let s = idx(line, i - r);
                for c in 0..4 {
                    acc[c] -= src[s + c];
                }
            }
        }
    }
}

/// Paints a drop shadow of the layer's alpha under its content and returns the area that
/// now holds paint. The shadow lives in a buffer only as large as the shadow itself.
fn drop_shadow(px: &mut [u8], w: u32, h: u32, bounds: PxRect, off: (f32, f32), blur: f32, color: nirvana_core::color::Rgba) -> PxRect {
    let full = PxRect::full(w, h);
    let (dx, dy) = (off.0.round() as i32, off.1.round() as i32);
    let moved = PxRect { x0: bounds.x0 + dx, y0: bounds.y0 + dy, x1: bounds.x1 + dx, y1: bounds.y1 + dy };
    let spread = if blur >= 0.5 { (blur * 3.0).ceil() as i32 } else { 0 };
    let sh = moved.grow(spread).intersect(&full);
    if sh.is_empty() {
        return bounds;
    }
    let (sw, shh) = ((sh.x1 - sh.x0) as usize, (sh.y1 - sh.y0) as usize);
    let mut shadow = vec![0u8; sw * shh * 4];
    let stride = w as usize;
    let ca = color.a as f32 / 255.0;
    for y in bounds.y0..bounds.y1 {
        let ty = y + dy;
        if ty < sh.y0 || ty >= sh.y1 {
            continue;
        }
        for x in bounds.x0..bounds.x1 {
            let tx = x + dx;
            if tx < sh.x0 || tx >= sh.x1 {
                continue;
            }
            let a = px[(y as usize * stride + x as usize) * 4 + 3];
            if a == 0 {
                continue;
            }
            let d = ((ty - sh.y0) as usize * sw + (tx - sh.x0) as usize) * 4;
            shadow[d] = color.r;
            shadow[d + 1] = color.g;
            shadow[d + 2] = color.b;
            shadow[d + 3] = round_u8(a as f32 * ca);
        }
    }
    if blur >= 0.5 {
        gaussian_blur(&mut shadow, sw as u32, PxRect::full(sw as u32, shh as u32), blur);
    }
    // The element is painted over its shadow.
    for y in 0..shh {
        for x in 0..sw {
            let si = (y * sw + x) * 4;
            if shadow[si + 3] == 0 {
                continue;
            }
            let di = ((sh.y0 as usize + y) * stride + sh.x0 as usize + x) * 4;
            let top = [px[di], px[di + 1], px[di + 2], px[di + 3]];
            let out = over([shadow[si], shadow[si + 1], shadow[si + 2], shadow[si + 3]], top);
            px[di..di + 4].copy_from_slice(&out);
        }
    }
    bounds.union(&sh)
}

/// `top` source-over `bottom`, straight alpha.
fn over(bottom: [u8; 4], top: [u8; 4]) -> [u8; 4] {
    let ta = top[3] as f32 / 255.0;
    let ba = bottom[3] as f32 / 255.0;
    let oa = ta + ba * (1.0 - ta);
    if oa <= 0.0 {
        return [0; 4];
    }
    let ch = |t: u8, b: u8| round_u8((t as f32 * ta + b as f32 * ba * (1.0 - ta)) / oa);
    [ch(top[0], bottom[0]), ch(top[1], bottom[1]), ch(top[2], bottom[2]), round_u8(oa * 255.0)]
}

/// Rounds a channel value to the nearest byte, halves up, saturating at 0 and 255 (NaN
/// gives 0). `f32::round` is a library call on x86 without SSE4.1, and the blending loops
/// below round several times per pixel.
#[inline(always)]
pub fn round_u8(v: f32) -> u8 {
    (v + 0.5) as u8
}

// ------------------------------------------------------------------ clip-path

/// Multiplies the layer's alpha by the coverage of `poly` (device px, non-zero rule,
/// 4x4 supersampled edges).
pub fn apply_clip_polygon(px: &mut [u8], w: u32, h: u32, poly: &[(f32, f32)]) {
    apply_clip_polygon_in(px, w, h, poly, PxRect::full(w, h));
}

/// [`apply_clip_polygon`] limited to `area` (pixels outside it must be transparent).
///
/// Coverage is 16 samples per pixel (4 rows of 4) under the non-zero rule, found per
/// sample row from the polygon edges that cross it rather than by testing every edge at
/// every sample, so a clip-path circle of a hundred edges costs the same as a triangle.
pub fn apply_clip_polygon_in(px: &mut [u8], w: u32, h: u32, poly: &[(f32, f32)], area: PxRect) {
    let area = area.intersect(&PxRect::full(w, h));
    if area.is_empty() {
        return;
    }
    let stride = w as usize;
    if poly.len() < 3 {
        for y in area.y0 as usize..area.y1 as usize {
            px[(y * stride + area.x0 as usize) * 4..(y * stride + area.x1 as usize) * 4].fill(0);
        }
        return;
    }
    let x0 = area.x0 as usize;
    let cols = (area.x1 - area.x0) as usize;
    // Sample k of the row sits at x0 + (k + 0.5) / 4; `diff` marks where runs of inside
    // samples start and stop, `count` collects the inside samples of each pixel.
    let mut diff = vec![0i32; cols * 4 + 1];
    let mut count = vec![0u8; cols];
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(poly.len());
    for y in area.y0 as usize..area.y1 as usize {
        let row = &mut px[(y * stride + x0) * 4..(y * stride + x0 + cols) * 4];
        if row.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            continue;
        }
        count.fill(0);
        for sy in 0..4 {
            let yy = y as f32 + (sy as f32 + 0.5) / 4.0;
            crossings.clear();
            for i in 0..poly.len() {
                let (ax, ay) = poly[i];
                let (bx, by) = poly[(i + 1) % poly.len()];
                // Same half-open rule as the winding-number test: an upward edge counts
                // when ay <= y < by, a downward one when by <= y < ay.
                let dir = if ay <= yy && by > yy {
                    1
                } else if by <= yy && ay > yy {
                    -1
                } else {
                    continue;
                };
                let xc = ax + (bx - ax) * (yy - ay) / (by - ay);
                crossings.push((xc, dir));
            }
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            // A point at x is inside when the directions of the crossings to its right
            // sum to non-zero; walk the crossings from the right.
            diff.fill(0);
            let mut wind = 0i32;
            for k in (0..crossings.len()).rev() {
                let right = crossings[k].0;
                wind += crossings[k].1;
                let left = if k == 0 { f32::NEG_INFINITY } else { crossings[k - 1].0 };
                if wind == 0 || left >= right {
                    continue;
                }
                // Inside on [left, right): samples s with left <= x0 + (s + 0.5) / 4 < right.
                let to_sample = |x: f32| -> usize {
                    let v = ((x - x0 as f32) * 4.0 - 0.5).ceil();
                    if v <= 0.0 { 0 } else { (v as usize).min(cols * 4) }
                };
                let (a, b) = (to_sample(left), to_sample(right));
                if a < b {
                    diff[a] += 1;
                    diff[b] -= 1;
                }
            }
            let mut run = 0i32;
            for (k, d) in diff[..cols * 4].iter().enumerate() {
                run += d;
                if run > 0 {
                    count[k / 4] += 1;
                }
            }
        }
        for (p, &n) in row.as_chunks_mut::<4>().0.iter_mut().zip(&count) {
            if n < 16 {
                p[3] = ((u32::from(p[3]) * u32::from(n) + 8) / 16) as u8;
            }
        }
    }
}

/// The previous per-pixel version of [`apply_clip_polygon_in`] (corner tests, then 16
/// point-in-polygon samples). Kept only so tests can compare the two.
#[doc(hidden)]
pub fn apply_clip_polygon_in_reference(px: &mut [u8], w: u32, h: u32, poly: &[(f32, f32)], area: PxRect) {
    let area = area.intersect(&PxRect::full(w, h));
    if area.is_empty() {
        return;
    }
    if poly.len() < 3 {
        let stride = w as usize;
        for y in area.y0 as usize..area.y1 as usize {
            px[(y * stride + area.x0 as usize) * 4..(y * stride + area.x1 as usize) * 4].fill(0);
        }
        return;
    }
    let stride = w as usize;
    let inside = |x: f32, y: f32| -> bool {
        let mut wn = 0i32;
        for i in 0..poly.len() {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % poly.len()];
            let side = (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0);
            if y0 <= y {
                if y1 > y && side > 0.0 {
                    wn += 1;
                }
            } else if y1 <= y && side < 0.0 {
                wn -= 1;
            }
        }
        wn != 0
    };
    let (mut minx, mut miny, mut maxx, mut maxy) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in poly {
        minx = minx.min(x);
        miny = miny.min(y);
        maxx = maxx.max(x);
        maxy = maxy.max(y);
    }
    for y in area.y0 as usize..area.y1 as usize {
        for x in area.x0 as usize..area.x1 as usize {
            let i = (y * stride + x) * 4;
            if px[i + 3] == 0 {
                continue;
            }
            let (fx, fy) = (x as f32, y as f32);
            if fx + 1.0 < minx || fx > maxx || fy + 1.0 < miny || fy > maxy {
                px[i + 3] = 0;
                continue;
            }
            let c = |dx: f32, dy: f32| inside(fx + dx, fy + dy);
            // Fully inside or outside (all four corners agree): no supersampling.
            let corners = [c(0.0, 0.0), c(1.0, 0.0), c(0.0, 1.0), c(1.0, 1.0)];
            let cov = if corners.iter().all(|&b| b) {
                1.0
            } else if corners.iter().all(|&b| !b) && !c(0.5, 0.5) {
                0.0
            } else {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        if inside(fx + (sx as f32 + 0.5) / 4.0, fy + (sy as f32 + 0.5) / 4.0) {
                            n += 1;
                        }
                    }
                }
                n as f32 / 16.0
            };
            px[i + 3] = round_u8(px[i + 3] as f32 * cov);
        }
    }
}

// ------------------------------------------------------------------ compositing

/// Inverse of a 3x3 matrix, or `None` when singular.
pub fn invert3(m: &[f32; 9]) -> Option<[f32; 9]> {
    let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6]) + m[2] * (m[3] * m[7] - m[4] * m[6]);
    if det.abs() < 1e-9 {
        return None;
    }
    let d = 1.0 / det;
    Some([
        (m[4] * m[8] - m[5] * m[7]) * d,
        (m[2] * m[7] - m[1] * m[8]) * d,
        (m[1] * m[5] - m[2] * m[4]) * d,
        (m[5] * m[6] - m[3] * m[8]) * d,
        (m[0] * m[8] - m[2] * m[6]) * d,
        (m[2] * m[3] - m[0] * m[5]) * d,
        (m[3] * m[7] - m[4] * m[6]) * d,
        (m[1] * m[6] - m[0] * m[7]) * d,
        (m[0] * m[4] - m[1] * m[3]) * d,
    ])
}

pub fn mul3(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    let mut r = [0.0; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
        }
    }
    r
}

pub fn apply3(m: &[f32; 9], x: f32, y: f32) -> Option<(f32, f32)> {
    let w = m[6] * x + m[7] * y + m[8];
    (w > 1e-6).then(|| ((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w))
}

/// Bilinear sample of a straight-RGBA buffer, returned premultiplied (0..1).
fn sample(px: &[u8], w: u32, h: u32, x: f32, y: f32) -> [f32; 4] {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor();
    let y0 = y.floor();
    let (fx, fy) = (x - x0, y - y0);
    let mut acc = [0f32; 4];
    for (dy, wy) in [(0, 1.0 - fy), (1, fy)] {
        for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
            let (sx, sy) = (x0 as i64 + dx, y0 as i64 + dy);
            if sx < 0 || sy < 0 || sx >= w as i64 || sy >= h as i64 {
                continue;
            }
            let i = (sy as usize * w as usize + sx as usize) * 4;
            let a = px[i + 3] as f32 / 255.0;
            let k = wx * wy;
            acc[0] += px[i] as f32 / 255.0 * a * k;
            acc[1] += px[i + 1] as f32 / 255.0 * a * k;
            acc[2] += px[i + 2] as f32 / 255.0 * a * k;
            acc[3] += a * k;
        }
    }
    acc
}

/// Composites `src` onto `dst` (both `w x h` straight RGBA). `inv` maps destination
/// pixel centres back into `src` (None = identity); `allowed` limits the destination
/// pixels (clip rect); `keep` rejects pixels outside rounded clips.
#[allow(clippy::too_many_arguments)]
pub fn composite(
    dst: &mut [u8],
    src: &[u8],
    w: u32,
    h: u32,
    fwd: Option<&[f32; 9]>,
    opacity: f32,
    blend: MixBlendMode,
    allowed: PxRect,
    keep: &dyn Fn(u32, u32) -> bool,
) {
    composite_in(dst, src, w, h, fwd, opacity, blend, allowed, keep, PxRect::full(w, h), SrcGeom::same(w, h));
}

/// [`composite`] for a source whose paint lies inside `src_area`. Returns the destination
/// area that was written (empty when nothing was).
#[allow(clippy::too_many_arguments)]
pub fn composite_in(
    dst: &mut [u8],
    src: &[u8],
    w: u32,
    h: u32,
    fwd: Option<&[f32; 9]>,
    opacity: f32,
    blend: MixBlendMode,
    allowed: PxRect,
    keep: &dyn Fn(u32, u32) -> bool,
    src_area: PxRect,
    geom: SrcGeom,
) -> PxRect {
    let SrcGeom { w: sw, h: sh, ox, oy } = geom;
    // `src_area` and the content bounds are in source-buffer pixels; everything after
    // this is in destination pixels (source pixel (x, y) sits at (x + ox, y + oy)).
    let Some(sb) = content_bounds_in(src, sw, sh, src_area) else { return PxRect::EMPTY };
    let src_bounds = PxRect { x0: sb.x0 + ox, y0: sb.y0 + oy, x1: sb.x1 + ox, y1: sb.y1 + oy };
    let inv = fwd.and_then(invert3);
    if fwd.is_some() && inv.is_none() {
        return PxRect::EMPTY; // degenerate transform: nothing visible
    }
    // Destination area: the forward-mapped corners of the source content.
    let area = match fwd {
        None => src_bounds,
        Some(m) => {
            let corners = [
                (src_bounds.x0 as f32, src_bounds.y0 as f32),
                (src_bounds.x1 as f32, src_bounds.y0 as f32),
                (src_bounds.x0 as f32, src_bounds.y1 as f32),
                (src_bounds.x1 as f32, src_bounds.y1 as f32),
            ];
            let mapped: Vec<(f32, f32)> = corners.iter().filter_map(|&(x, y)| apply3(m, x, y)).collect();
            if mapped.len() < 4 {
                PxRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 }
            } else {
                // Far-off-screen corners saturate the `as` casts at i32::MIN / i32::MAX;
                // the one-pixel margin must not wrap past them.
                PxRect {
                    x0: (mapped.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor() as i32).saturating_sub(1),
                    y0: (mapped.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor() as i32).saturating_sub(1),
                    x1: (mapped.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as i32).saturating_add(1),
                    y1: (mapped.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as i32).saturating_add(1),
                }
            }
        }
    };
    let area = area.intersect(&allowed).intersect(&PxRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 });
    if area.is_empty() {
        return PxRect::EMPTY;
    }
    let stride = w as usize;
    for y in area.y0..area.y1 {
        if inv.is_none() {
            // No transform: source row y - oy maps straight onto destination row y.
            let sy = y - oy;
            if sy < 0 || sy >= sh as i32 {
                continue;
            }
            let lo = area.x0.max(ox);
            let hi = area.x1.min(ox + sw as i32);
            for x in lo..hi {
                let si = (sy as usize * sw as usize + (x - ox) as usize) * 4;
                let src_a = src[si + 3];
                if src_a == 0 || !keep(x as u32, y as u32) {
                    continue;
                }
                let di = (y as usize * stride + x as usize) * 4;
                let px = [src[si], src[si + 1], src[si + 2], src_a];
                composite_pixel(&mut dst[di..di + 4], px, opacity, blend);
            }
            continue;
        }
        for x in area.x0..area.x1 {
            if !keep(x as u32, y as u32) {
                continue;
            }
            let s = match &inv {
                Some(m) => match apply3(m, x as f32 + 0.5, y as f32 + 0.5) {
                    Some((sx, sy)) => sample(src, sw, sh, sx - ox as f32, sy - oy as f32),
                    None => continue,
                },
                None => continue,
            };
            let di = (y as usize * stride + x as usize) * 4;
            composite_premul(&mut dst[di..di + 4], s, opacity, blend);
        }
    }
    area
}

/// One straight-alpha source pixel over `d`, as [`composite_premul`] would, with the
/// two common cases done without its divisions: an opaque source with full opacity
/// replaces the pixel, and a normal blend over a transparent pixel copies the colour.
#[inline]
fn composite_pixel(d: &mut [u8], s: [u8; 4], opacity: f32, blend: MixBlendMode) {
    if s[3] == 255 && opacity >= 1.0 && (blend == MixBlendMode::Normal || d[3] == 0) {
        d.copy_from_slice(&s);
        return;
    }
    let sa = s[3] as f32 / 255.0 * opacity;
    if sa <= 0.0005 {
        return;
    }
    if d[3] == 0 {
        d[..3].copy_from_slice(&s[..3]);
        d[3] = round_u8(sa * 255.0);
        return;
    }
    let a = s[3] as f32 / 255.0;
    let p = [s[0] as f32 / 255.0 * a, s[1] as f32 / 255.0 * a, s[2] as f32 / 255.0 * a, a];
    composite_premul(d, p, opacity, blend);
}

/// Composites one premultiplied source sample `s` (alpha `s[3]`) over the straight-alpha
/// pixel `d` with `opacity` and `blend`.
#[inline]
fn composite_premul(d: &mut [u8], s: [f32; 4], opacity: f32, blend: MixBlendMode) {
    let sa = s[3] * opacity;
    if sa <= 0.0005 {
        return;
    }
    let ba = d[3] as f32 / 255.0;
    // Unpremultiplied source and backdrop colours.
    let cs = [s[0] / s[3], s[1] / s[3], s[2] / s[3]];
    let cb = [d[0] as f32 / 255.0, d[1] as f32 / 255.0, d[2] as f32 / 255.0];
    let mixed = if blend == MixBlendMode::Normal || ba <= 0.0 { cs } else { blend_colors(blend, cb, cs) };
    // Compositing and Blending §5.8: Cs' = (1 - ab)·Cs + ab·B(Cb, Cs), then source-over.
    let oa = sa + ba * (1.0 - sa);
    for c in 0..3 {
        let csp = (1.0 - ba) * cs[c] + ba * mixed[c];
        let v = (csp * sa + cb[c] * ba * (1.0 - sa)) / oa;
        d[c] = round_u8(v * 255.0);
    }
    d[3] = round_u8(oa * 255.0);
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut c = c;
    if n < 0.0 {
        for v in &mut c {
            *v = l + (*v - l) * l / (l - n);
        }
    }
    if x > 1.0 {
        for v in &mut c {
            *v = l + (*v - l) * (1.0 - l) / (x - l);
        }
    }
    c
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    if mx - mn <= 1e-6 {
        return [0.0; 3];
    }
    c.map(|v| (v - mn) * s / (mx - mn))
}

/// The blend function B(Cb, Cs) of Compositing and Blending Level 1.
pub fn blend_colors(mode: MixBlendMode, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    let sep = |f: &dyn Fn(f32, f32) -> f32| [f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2])];
    let hard = |b: f32, s: f32| if s <= 0.5 { b * 2.0 * s } else { let s2 = 2.0 * s - 1.0; b + s2 - b * s2 };
    match mode {
        MixBlendMode::Normal => cs,
        MixBlendMode::Multiply => sep(&|b, s| b * s),
        MixBlendMode::Screen => sep(&|b, s| b + s - b * s),
        MixBlendMode::Overlay => sep(&|b, s| hard(s, b)),
        MixBlendMode::Darken => sep(&|b, s| b.min(s)),
        MixBlendMode::Lighten => sep(&|b, s| b.max(s)),
        MixBlendMode::ColorDodge => sep(&|b, s| if b <= 0.0 { 0.0 } else if s >= 1.0 { 1.0 } else { (b / (1.0 - s)).min(1.0) }),
        MixBlendMode::ColorBurn => sep(&|b, s| if b >= 1.0 { 1.0 } else if s <= 0.0 { 0.0 } else { 1.0 - ((1.0 - b) / s).min(1.0) }),
        MixBlendMode::HardLight => sep(&|b, s| hard(b, s)),
        MixBlendMode::SoftLight => sep(&|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        MixBlendMode::Difference => sep(&|b, s| (b - s).abs()),
        MixBlendMode::Exclusion => sep(&|b, s| b + s - 2.0 * b * s),
        MixBlendMode::PlusLighter => sep(&|b, s| (b + s).min(1.0)),
        MixBlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        MixBlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        MixBlendMode::Color => set_lum(cs, lum(cb)),
        MixBlendMode::Luminosity => set_lum(cb, lum(cs)),
    }
}
