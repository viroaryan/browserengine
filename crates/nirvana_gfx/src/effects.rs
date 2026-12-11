//! Modular 2D paint effects: fast separable O(W*H) backdrop blur, rounded-rect clip geometry,
//! tiled background gradients, and 2D transform helpers.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_css::ast::{Gradient, GradientKind};

/// Rounded-rectangle clip region in physical framebuffer pixels.
#[derive(Debug, Clone, Copy)]
pub struct RoundedClip {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub radius: f32,
}

impl RoundedClip {
    pub fn new(rect: Rect, radius: f32) -> Self {
        let r = radius
            .min(rect.width() * 0.5)
            .min(rect.height() * 0.5)
            .max(0.0);
        Self {
            x0: rect.x(),
            y0: rect.y(),
            x1: rect.x() + rect.width(),
            y1: rect.y() + rect.height(),
            radius: r,
        }
    }

    /// Returns `true` if pixel center `(px + 0.5, py + 0.5)` lies inside the rounded rectangle.
    #[inline]
    pub fn contains_pixel(&self, px: u32, py: u32) -> bool {
        let fx = px as f32 + 0.5;
        let fy = py as f32 + 0.5;
        if fx < self.x0 || fx > self.x1 || fy < self.y0 || fy > self.y1 {
            return false;
        }
        if self.radius <= 0.5 {
            return true;
        }
        let inner_l = self.x0 + self.radius;
        let inner_r = self.x1 - self.radius;
        let inner_t = self.y0 + self.radius;
        let inner_b = self.y1 - self.radius;

        let dx = if fx < inner_l {
            inner_l - fx
        } else if fx > inner_r {
            fx - inner_r
        } else {
            return true;
        };
        let dy = if fy < inner_t {
            inner_t - fy
        } else if fy > inner_b {
            fy - inner_b
        } else {
            return true;
        };
        dx * dx + dy * dy <= self.radius * self.radius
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

pub fn apply_backdrop_blur(
    pixels: &mut [u8],
    fb_w: u32,
    fb_h: u32,
    rect: Rect,
    corner_radius: f32,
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
            if corner_radius > 0.5 && !rclip.contains_pixel(px, py) {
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

/// Evaluates a CSS `Gradient` at normalized tile coordinates `(u, v)` in `0.0..=1.0`.
pub fn sample_gradient(gradient: &Gradient, u: f32, v: f32) -> Rgba {
    if gradient.stops.is_empty() {
        return gradient.fallback;
    }
    let t = match gradient.kind {
        GradientKind::Radial => {
            let dx = (u - 0.5) * 2.0;
            let dy = (v - 0.5) * 2.0;
            (dx * dx + dy * dy).sqrt().clamp(0.0, 1.0)
        }
        GradientKind::Linear => {
            let rad = (gradient.angle_deg - 90.0).to_radians();
            let dir_x = rad.cos();
            let dir_y = rad.sin();
            (0.5 + (u - 0.5) * dir_x + (v - 0.5) * dir_y).clamp(0.0, 1.0)
        }
    };
    let stops = &gradient.stops;
    if t <= stops[0].position {
        return stops[0].color;
    }
    for pair in stops.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if t <= b.position {
            let span = (b.position - a.position).max(0.0001);
            let f = ((t - a.position) / span).clamp(0.0, 1.0);
            let lerp = |x: u8, y: u8| -> u8 {
                (x as f32 + (y as f32 - x as f32) * f).round().clamp(0.0, 255.0) as u8
            };
            return Rgba::new(
                lerp(a.color.r, b.color.r),
                lerp(a.color.g, b.color.g),
                lerp(a.color.b, b.color.b),
                lerp(a.color.a, b.color.a),
            );
        }
    }
    stops.last().map(|s| s.color).unwrap_or(gradient.fallback)
}
