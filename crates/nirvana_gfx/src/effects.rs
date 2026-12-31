//! Modular 2D paint effects: fast separable O(W*H) backdrop blur, rounded-rect clip geometry,
//! tiled background gradients, and 2D transform helpers.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_css::ast::Gradient;

/// Rounded-rectangle clip region in physical framebuffer pixels, each corner with its
/// own (possibly elliptic) radii.
#[derive(Debug, Clone, Copy)]
pub struct RoundedClip {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Corner radii, already scaled down to fit the box (CSS Backgrounds 3 §5.5).
    pub radii: nirvana_core::Radii,
}

impl RoundedClip {
    pub fn new(rect: Rect, radius: impl Into<nirvana_core::Radii>) -> Self {
        Self {
            x0: rect.x(),
            y0: rect.y(),
            x1: rect.x() + rect.width(),
            y1: rect.y() + rect.height(),
            radii: radius.into().fit_uniform(rect.width(), rect.height()),
        }
    }

    /// The largest corner radius.
    pub fn max_radius(&self) -> f32 {
        self.radii.max_radius()
    }

    /// Returns `true` if pixel center `(px + 0.5, py + 0.5)` lies inside the rounded rectangle.
    #[inline]
    pub fn contains_pixel(&self, px: u32, py: u32) -> bool {
        let fx = px as f32 + 0.5;
        let fy = py as f32 + 0.5;
        if fx < self.x0 || fx > self.x1 || fy < self.y0 || fy > self.y1 {
            return false;
        }
        if self.radii.max_radius() <= 0.5 {
            return true;
        }
        let rect = Rect::new(self.x0, self.y0, self.x1 - self.x0, self.y1 - self.y0);
        self.radii.contains(rect, fx, fy)
    }
}

/// 2D transform frame pushed onto the canvas transform stack.
#[derive(Debug, Clone, Copy)]
pub struct TransformFrame {
    pub tx: f32,
    pub ty: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub origin: Point,
}

impl TransformFrame {
    #[inline]
    pub fn map_rect(&self, r: Rect) -> Rect {
        let x = self.origin.x + (r.x() - self.origin.x) * self.scale_x + self.tx;
        let y = self.origin.y + (r.y() - self.origin.y) * self.scale_y + self.ty;
        Rect::new(x, y, r.width() * self.scale_x, r.height() * self.scale_y)
    }

    #[inline]
    pub fn map_point(&self, p: Point) -> Point {
        Point::new(
            self.origin.x + (p.x - self.origin.x) * self.scale_x + self.tx,
            self.origin.y + (p.y - self.origin.y) * self.scale_y + self.ty,
        )
    }
}

/// Fast O(W*H) separable 2-pass box blur applied in-place to `rect` on an RGBA8 framebuffer.
/// Powers CSS `backdrop-filter: blur(...)` frosted-glass headers and panels.
/// How many device pixels away a backdrop blur of `blur_px` (device px) reads from:
/// two box-blur passes of the radius `apply_backdrop_blur` uses.
pub fn backdrop_blur_reach(blur_px: f32) -> u32 {
    let rad = if blur_px.is_finite() { (blur_px.round() as i32).clamp(1, 24) } else { 24 };
    2 * rad as u32 + 1
}

/// Runs a `backdrop-filter` list on the framebuffer under `rect` (device px, rounded by
/// `corner_radius`) and puts the result back inside the rounded box (Filter Effects 2
/// §3). Filters that reach outside the box (blur, drop shadows) read the backdrop's
/// edge pixels mirrored, so the edge stays as bright as the middle.
#[allow(clippy::too_many_arguments)]
pub fn apply_backdrop_filters(
    pixels: &mut [u8],
    fb_w: u32,
    fb_h: u32,
    rect: Rect,
    corner_radius: nirvana_core::Radii,
    filters: &[nirvana_style::effects::FilterOp],
    scale: f32,
    opacity: f32,
    visible: &dyn Fn(u32, u32) -> bool,
) {
    let x0 = (rect.x().round() as i64).clamp(0, fb_w as i64) as usize;
    let y0 = (rect.y().round() as i64).clamp(0, fb_h as i64) as usize;
    let x1 = ((rect.x() + rect.width()).round() as i64).clamp(0, fb_w as i64) as usize;
    let y1 = ((rect.y() + rect.height()).round() as i64).clamp(0, fb_h as i64) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (rw, rh) = (x1 - x0, y1 - y0);
    // The backdrop beyond the box is the box mirrored, so it repeats every two box widths.
    // A blur much wider than that period only leaves the box's average: past 1.5 box sizes
    // what is left of the slowest wave is under 2e-5 of its contrast. So a leading blur that
    // wide becomes the average itself, and a later one is blurred at 1.5 box sizes. Before,
    // `blur(100000px)` filled and blurred a 1024x1024 buffer per box (and left it transparent).
    let sigma_cap = 1.5 * rw.max(rh) as f32 / scale.max(f32::MIN_POSITIVE);
    use nirvana_style::effects::FilterOp;
    let too_wide = |f: &FilterOp| matches!(f, FilterOp::Blur(r) if *r > sigma_cap);
    let stride = fb_w as usize;
    let average = filters.first().is_some_and(too_wide).then(|| {
        // Premultiplied, as the blur itself averages.
        let mut sum = [0f64; 4];
        for y in y0..y1 {
            for p in pixels[(y * stride + x0) * 4..(y * stride + x1) * 4].as_chunks::<4>().0 {
                let a = p[3] as f64;
                sum[0] += p[0] as f64 * a;
                sum[1] += p[1] as f64 * a;
                sum[2] += p[2] as f64 * a;
                sum[3] += a;
            }
        }
        let n = (rw * rh) as f64;
        let a = sum[3] / n;
        let c = |v: f64| if a > 0.0 { (v / n / a).round().clamp(0.0, 255.0) as u8 } else { 0 };
        [c(sum[0]), c(sum[1]), c(sum[2]), a.round().clamp(0.0, 255.0) as u8]
    });
    let rest = if average.is_some() { &filters[1..] } else { filters };
    let capped: std::borrow::Cow<'_, [FilterOp]> = if rest.iter().any(too_wide) {
        rest.iter().map(|f| if too_wide(f) { FilterOp::Blur(sigma_cap) } else { f.clone() }).collect()
    } else {
        std::borrow::Cow::Borrowed(rest)
    };
    let filters = &capped[..];
    let reach = (crate::layer::filter_outset(filters, scale).max(0) as usize).min(512);
    let (bw, bh) = (rw + 2 * reach, rh + 2 * reach);
    // Mirrors an index into 0..n (`n` > 0).
    let mirror = |i: i64, n: i64| -> usize {
        let period = 2 * n;
        let m = i.rem_euclid(period);
        (if m < n { m } else { period - 1 - m }) as usize
    };
    let mut buf = vec![0u8; bw * bh * 4];
    if let Some(avg) = average {
        for p in buf.as_chunks_mut::<4>().0 {
            *p = avg;
        }
    } else {
        for by in 0..bh {
            let sy = y0 + mirror(by as i64 - reach as i64, rh as i64);
            for bx in 0..bw {
                let sx = x0 + mirror(bx as i64 - reach as i64, rw as i64);
                let si = (sy * stride + sx) * 4;
                let di = (by * bw + bx) * 4;
                buf[di..di + 4].copy_from_slice(&pixels[si..si + 4]);
            }
        }
    }
    let full = crate::layer::PxRect::full(bw as u32, bh as u32);
    let bbox = (reach as f32, reach as f32, rw as f32, rh as f32);
    crate::layer::apply_filters_in(&mut buf, bw as u32, bh as u32, filters, scale, full, bbox);
    let rclip = RoundedClip::new(rect, corner_radius);
    for y in y0..y1 {
        for x in x0..x1 {
            if !rclip.contains_pixel(x as u32, y as u32) || !visible(x as u32, y as u32) {
                continue;
            }
            let si = ((y - y0 + reach) * bw + (x - x0 + reach)) * 4;
            let di = (y * stride + x) * 4;
            if opacity >= 0.999 {
                pixels[di..di + 4].copy_from_slice(&buf[si..si + 4]);
            } else {
                // Premultiplied source-over of the filtered backdrop at `opacity`.
                for c in 0..4 {
                    let (src, dst) = (buf[si + c] as f32, pixels[di + c] as f32);
                    pixels[di + c] = (src * opacity + dst * (1.0 - opacity)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

pub fn apply_backdrop_blur(
    pixels: &mut [u8],
    fb_w: u32,
    fb_h: u32,
    rect: Rect,
    corner_radius: nirvana_core::Radii,
    blur_px: f32,
) {
    let rad = (blur_px.round() as i32).clamp(1, 24) as usize;
    let x0 = (rect.x().floor() as i64).clamp(0, fb_w as i64) as usize;
    let y0 = (rect.y().floor() as i64).clamp(0, fb_h as i64) as usize;
    let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(0, fb_w as i64) as usize;
    let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(0, fb_h as i64) as usize;
    if x1 <= x0 + 1 || y1 <= y0 + 1 {
        return;
    }

    let rw = x1 - x0;
    let rh = y1 - y0;
    let stride = fb_w as usize;
    let rclip = RoundedClip::new(rect, corner_radius);

    // Extract region into tightly packed RGB scratch buffer (2 passes)
    let mut src = vec![0u8; rw * rh * 3];
    for y in 0..rh {
        let fb_row = (y0 + y) * stride;
        let dst_row = y * rw;
        for x in 0..rw {
            let si = (fb_row + x0 + x) * 4;
            let di = (dst_row + x) * 3;
            src[di] = pixels[si];
            src[di + 1] = pixels[si + 1];
            src[di + 2] = pixels[si + 2];
        }
    }

    let mut tmp = vec![0u8; rw * rh * 3];
    for _pass in 0..2 {
        // Horizontal running-sum pass
        for y in 0..rh {
            let row = y * rw;
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let mut count = 0u32;
            for kx in 0..=rad.min(rw - 1) {
                let i = (row + kx) * 3;
                r_sum += src[i] as u32;
                g_sum += src[i + 1] as u32;
                b_sum += src[i + 2] as u32;
                count += 1;
            }
            for x in 0..rw {
                let di = (row + x) * 3;
                tmp[di] = (r_sum / count) as u8;
                tmp[di + 1] = (g_sum / count) as u8;
                tmp[di + 2] = (b_sum / count) as u8;

                if x + rad + 1 < rw {
                    let add = (row + x + rad + 1) * 3;
                    r_sum += src[add] as u32;
                    g_sum += src[add + 1] as u32;
                    b_sum += src[add + 2] as u32;
                    count += 1;
                }
                if x >= rad {
                    let sub = (row + x - rad) * 3;
                    r_sum -= src[sub] as u32;
                    g_sum -= src[sub + 1] as u32;
                    b_sum -= src[sub + 2] as u32;
                    count -= 1;
                }
            }
        }

        // Vertical running-sum pass
        for x in 0..rw {
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let mut count = 0u32;
            for ky in 0..=rad.min(rh - 1) {
                let i = (ky * rw + x) * 3;
                r_sum += tmp[i] as u32;
                g_sum += tmp[i + 1] as u32;
                b_sum += tmp[i + 2] as u32;
                count += 1;
            }
            for y in 0..rh {
                let di = (y * rw + x) * 3;
                src[di] = (r_sum / count) as u8;
                src[di + 1] = (g_sum / count) as u8;
                src[di + 2] = (b_sum / count) as u8;

                if y + rad + 1 < rh {
                    let add = ((y + rad + 1) * rw + x) * 3;
                    r_sum += tmp[add] as u32;
                    g_sum += tmp[add + 1] as u32;
                    b_sum += tmp[add + 2] as u32;
                    count += 1;
                }
                if y >= rad {
                    let sub = ((y - rad) * rw + x) * 3;
                    r_sum -= tmp[sub] as u32;
                    g_sum -= tmp[sub + 1] as u32;
                    b_sum -= tmp[sub + 2] as u32;
                    count -= 1;
                }
            }
        }
    }

    // Write back inside rounded-rect mask
    for y in 0..rh {
        let py = (y0 + y) as u32;
        let fb_row = (y0 + y) * stride;
        let src_row = y * rw;
        for x in 0..rw {
            let px = (x0 + x) as u32;
            if corner_radius.max_radius() > 0.5 && !rclip.contains_pixel(px, py) {
                continue;
            }
            let si = (src_row + x) * 3;
            let di = (fb_row + x0 + x) * 4;
            pixels[di] = src[si];
            pixels[di + 1] = src[si + 1];
            pixels[di + 2] = src[si + 2];
        }
    }
}

/// Evaluates a CSS `Gradient` at normalized coordinates `(u, v)` in `0.0..=1.0` of a
/// 100 x 100 px box. Painting code uses [`crate::gradient`] with the real box instead.
pub fn sample_gradient(gradient: &Gradient, u: f32, v: f32) -> Rgba {
    match crate::gradient::resolve(gradient, (0.0, 0.0, 100.0, 100.0), 1.0) {
        Some(r) => r.color_at(u * 100.0, v * 100.0),
        None => gradient.fallback,
    }
}
