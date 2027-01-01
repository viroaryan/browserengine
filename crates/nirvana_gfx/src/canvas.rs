//! 2D software pixel framebuffer with Porter-Duff alpha blending and rasterization.

use crate::layer::round_u8;
use crate::display_list::{DisplayCommand, DisplayList};
use nirvana_core::color::Rgba;
use nirvana_core::geometry::Rect;
use nirvana_layout::dimensions::EdgeSizes;

/// A compositing layer being painted: the pixels and clips it covers up.
struct LayerFrame {
    parent_pixels: Vec<u8>,
    clips: Vec<(u32, u32, u32, u32)>,
    rounded: Vec<Option<crate::effects::RoundedClip>>,
    layer: crate::display_list::Layer,
    /// Page-to-canvas CSS offset when the layer started (parent buffer coordinates).
    off: (f32, f32),
    /// Parent buffer size, restored when the layer is finished.
    parent_size: (u32, u32),
    /// This layer's buffer: its size and where its top-left pixel sits in the parent.
    geom: crate::layer::SrcGeom,
    /// The CSS shift of the parent buffer, restored when the layer is finished.
    parent_shift: (f32, f32),
}

/// Fixed-point bilinear blend of four RGBA texels with 8-bit weights `wx` (toward the
/// right column) and `wy` (toward the lower row), rounded as `draw_image` always did.
#[inline(always)]
fn bilinear(p00: [u8; 4], p10: [u8; 4], p01: [u8; 4], p11: [u8; 4], wx: u32, wy: u32) -> [u8; 4] {
    let (inv_wx, inv_wy) = (256 - wx, 256 - wy);
    let (w00, w10, w01, w11) = (inv_wx * inv_wy, wx * inv_wy, inv_wx * wy, wx * wy);
    let ch = |i: usize| {
        ((u32::from(p00[i]) * w00 + u32::from(p10[i]) * w10 + u32::from(p01[i]) * w01 + u32::from(p11[i]) * w11 + 32768)
            >> 16) as u8
    };
    [ch(0), ch(1), ch(2), ch(3)]
}

/// The pixels `[a, b)` of row `y`, within `[x0, x1)`, inside every one of `clips` (see
/// `Canvas::rounded_clip_row_interior`). `a >= b` when no run is known.
fn rounded_row_interior<'a>(
    clips: impl Iterator<Item = &'a crate::effects::RoundedClip>,
    width: u32,
    y: u32,
    x0: u32,
    x1: u32,
) -> (u32, u32) {
    let (mut a, mut b) = (x0, x1);
    for rc in clips {
        let lo = (rc.x0.floor().max(0.0) as u32).min(width);
        let hi = (rc.x1.ceil().max(0.0) as u32).min(width);
        if lo >= hi {
            return (x0, x0);
        }
        let mid = lo + (hi - lo) / 2;
        if !rc.contains_pixel(mid, y) {
            return (x0, x0);
        }
        // Leftmost inside pixel: inside at `mid`, search [lo, mid].
        let (mut l, mut r) = (lo, mid);
        while l < r {
            let m = l + (r - l) / 2;
            if rc.contains_pixel(m, y) {
                r = m;
            } else {
                l = m + 1;
            }
        }
        let left = l;
        // One past the rightmost inside pixel: search (mid, hi].
        let (mut l, mut r) = (mid + 1, hi);
        while l < r {
            let m = l + (r - l) / 2;
            if rc.contains_pixel(m, y) {
                l = m + 1;
            } else {
                r = m;
            }
        }
        a = a.max(left);
        b = b.min(l);
    }
    (a, b)
}

/// Whether a pixel is inside a fixed set of rounded clips, answered from each row's inside
/// run (worked out the first time the row is asked about) and the exact per-pixel test
/// only beside it. For compositing a layer or a backdrop filter, which ask pixel by pixel.
struct RoundedClipRows {
    clips: Vec<crate::effects::RoundedClip>,
    width: u32,
    rows: std::cell::RefCell<Vec<Option<(u32, u32)>>>,
}

impl RoundedClipRows {
    fn new(clips: Vec<crate::effects::RoundedClip>, width: u32, height: u32) -> Self {
        let rows = if clips.is_empty() { Vec::new() } else { vec![None; height as usize] };
        Self { clips, width, rows: std::cell::RefCell::new(rows) }
    }

    fn contains(&self, x: u32, y: u32) -> bool {
        if self.clips.is_empty() {
            return true;
        }
        let run = {
            let mut rows = self.rows.borrow_mut();
            match rows.get_mut(y as usize) {
                Some(Some(run)) => Some(*run),
                Some(slot) => {
                    let run = rounded_row_interior(self.clips.iter(), self.width, y, 0, self.width);
                    *slot = Some(run);
                    Some(run)
                }
                None => None,
            }
        };
        run.is_some_and(|(a, b)| x >= a && x < b) || self.clips.iter().all(|rc| rc.contains_pixel(x, y))
    }
}

/// 32-bit RGBA software canvas/framebuffer.
/// Direct byte buffer layout: [R, G, B, A, R, G, B, A, ...] in row-major order.
#[derive(Debug, Clone)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    clip_stack: Vec<(u32, u32, u32, u32)>,
    rounded_clip_stack: Vec<Option<crate::effects::RoundedClip>>,
    /// Changes whenever the rounded clips (or the canvas size) may have changed; values
    /// come from one process-wide counter, so they are never reused.
    rounded_gen: u64,
    /// Per row: `(rounded_gen, a, b)`, the pixels `[a, b)` of the row known to be inside
    /// every rounded clip of that generation (see `rounded_clip_row_interior`), so
    /// `put_pixel` tests only the pixels near the curved corners.
    rounded_rows: Vec<(u64, u32, u32)>,
}

static ROUNDED_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_rounded_gen() -> u64 {
    ROUNDED_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Canvas {
    /// Creates a new `Canvas` with given dimensions initialized to transparent black (0, 0, 0, 0).
    pub fn new(width: u32, height: u32) -> Self {
        let size = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .expect("Canvas dimensions overflow memory allocation limits");
        Self {
            width,
            height,
            pixels: vec![0; size],
            clip_stack: Vec::new(),
            rounded_clip_stack: Vec::new(),
            rounded_gen: next_rounded_gen(),
            rounded_rows: Vec::new(),
        }
    }

    /// Clears all pixels to transparent black and resets the clip stack without reallocating.
    pub fn clear(&mut self) {
        self.pixels.fill(0);
        self.clip_stack.clear();
        self.rounded_clip_stack.clear();
        self.rounded_gen = next_rounded_gen();
    }

    /// Clears all pixels to an RGBA color and resets the clip stack without reallocating.
    pub fn clear_with_color(&mut self, color: Rgba) {
        self.clip_stack.clear();
        self.rounded_clip_stack.clear();
        self.rounded_gen = next_rounded_gen();
        if color.r == 0 && color.g == 0 && color.b == 0 && color.a == 0 {
            self.pixels.fill(0);
            return;
        }
        let px = [color.r, color.g, color.b, color.a];
        for chunk in self.pixels.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&px);
        }
    }

    /// Clears a horizontal pixel band `y0..y1` to `color` without touching other rows.
    pub fn clear_band_with_color(&mut self, y0: u32, y1: u32, color: Rgba) {
        let y0 = y0.min(self.height);
        let y1 = y1.min(self.height);
        if y0 >= y1 || self.width == 0 {
            return;
        }
        let row_bytes = (self.width as usize) * 4;
        let start = (y0 as usize) * row_bytes;
        let end = (y1 as usize) * row_bytes;
        if color.r == 0 && color.g == 0 && color.b == 0 && color.a == 0 {
            self.pixels[start..end].fill(0);
            return;
        }
        let px = [color.r, color.g, color.b, color.a];
        for chunk in self.pixels[start..end].as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&px);
        }
    }

    /// Shifts framebuffer rows vertically by `dy_px` (`dy_px > 0` scrolls viewport downward,
    /// moving existing pixels upward) and returns the newly exposed horizontal row band `(y0, y1)`.
    pub fn shift_vertical(&mut self, dy_px: i32) -> Option<(u32, u32)> {
        if self.width == 0 || self.height == 0 || dy_px == 0 {
            return None;
        }
        let abs_dy = dy_px.unsigned_abs();
        if abs_dy >= self.height {
            return None;
        }
        let row_bytes = (self.width as usize) * 4;
        let shift_bytes = (abs_dy as usize) * row_bytes;
        let total_bytes = (self.height as usize) * row_bytes;
        if dy_px > 0 {
            self.pixels.copy_within(shift_bytes..total_bytes, 0);
            Some((self.height - abs_dy, self.height))
        } else {
            self.pixels.copy_within(0..(total_bytes - shift_bytes), shift_bytes);
            Some((0, abs_dy))
        }
    }

    #[inline]
    fn active_clip(&self) -> (u32, u32, u32, u32) {
        self.clip_stack
            .last()
            .copied()
            .unwrap_or((0, 0, self.width, self.height))
    }

    fn push_clip(&mut self, rect: Rect) {
        let x0 = (rect.x().floor() as i64).clamp(0, self.width as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(0, self.height as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(0, self.width as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(0, self.height as i64) as u32;
        let (cx0, cy0, cx1, cy1) = if let Some(&(px0, py0, px1, py1)) = self.clip_stack.last() {
            (x0.max(px0), y0.max(py0), x1.min(px1), y1.min(py1))
        } else {
            (x0, y0, x1, y1)
        };
        let clamped = if cx0 >= cx1 || cy0 >= cy1 {
            (0, 0, 0, 0)
        } else {
            (cx0, cy0, cx1, cy1)
        };
        self.clip_stack.push(clamped);
        self.rounded_clip_stack.push(None);
    }

    fn push_rounded_clip(&mut self, rect: Rect, radius: nirvana_core::Radii) {
        self.push_clip(rect);
        if let Some(slot) = self.rounded_clip_stack.last_mut() {
            *slot = Some(crate::effects::RoundedClip::new(rect, radius));
        }
        self.rounded_gen = next_rounded_gen();
    }

    fn pop_clip(&mut self) {
        self.clip_stack.pop();
        if self.rounded_clip_stack.pop().flatten().is_some() {
            self.rounded_gen = next_rounded_gen();
        }
    }

    /// Whether `(x, y)` is inside every rounded clip, using the per-row runs of
    /// [`Self::rounded_rows`] and the exact test only off the run.
    #[inline]
    fn inside_rounded_clips_cached(&mut self, x: u32, y: u32) -> bool {
        let yi = y as usize;
        if self.rounded_rows.len() != self.height as usize {
            self.rounded_rows = vec![(0, 0, 0); self.height as usize];
        }
        let Some(&(g, a, b)) = self.rounded_rows.get(yi) else {
            return self.pixel_inside_rounded_clips(x, y);
        };
        let (a, b) = if g == self.rounded_gen {
            (a, b)
        } else {
            let (a, b) = self.rounded_clip_row_interior(y, 0, self.width);
            self.rounded_rows[yi] = (self.rounded_gen, a, b);
            (a, b)
        };
        (x >= a && x < b) || self.pixel_inside_rounded_clips(x, y)
    }

    #[inline]
    fn pixel_inside_rounded_clips(&self, x: u32, y: u32) -> bool {
        for rc in self.rounded_clip_stack.iter().flatten() {
            if !rc.contains_pixel(x, y) {
                return false;
            }
        }
        true
    }

    /// The pixels `[a, b)` of row `y`, within `[x0, x1)`, that lie inside every active
    /// rounded clip, so they need no per-pixel test: a rounded rectangle (elliptical
    /// corners) is convex, so each clip's inside pixels on a row form one run, found by
    /// binary search from the clip's middle with the same test `put_pixel` uses. Pixels
    /// outside the run still get the exact per-pixel test. `a >= b` when no run is known.
    fn rounded_clip_row_interior(&self, y: u32, x0: u32, x1: u32) -> (u32, u32) {
        rounded_row_interior(self.rounded_clip_stack.iter().flatten(), self.width, y, x0, x1)
    }

    /// Fills pixels `[xa, xb)` of row `y` with `color`, blending exactly as `put_pixel`
    /// does, with no clip tests (the caller has clipped).
    fn fill_row_span(&mut self, y: u32, xa: u32, xb: u32, color: Rgba) {
        if xa >= xb {
            return;
        }
        let base = (y as usize) * (self.width as usize) * 4;
        let row = &mut self.pixels[base + xa as usize * 4..base + xb as usize * 4];
        if color.a == 255 {
            row.as_chunks_mut::<4>().0.fill([color.r, color.g, color.b, 255u8]);
            return;
        }
        let a = color.a as u32;
        let inv_a = 255 - a;
        let sr = color.r as u32 * a + 128;
        let sg = color.g as u32 * a + 128;
        let sb = color.b as u32 * a + 128;
        for chunk in row.as_chunks_mut::<4>().0 {
            if chunk[3] == 255 {
                let r = sr + chunk[0] as u32 * inv_a;
                let g = sg + chunk[1] as u32 * inv_a;
                let b = sb + chunk[2] as u32 * inv_a;
                chunk[0] = ((r + (r >> 8)) >> 8) as u8;
                chunk[1] = ((g + (g >> 8)) >> 8) as u8;
                chunk[2] = ((b + (b >> 8)) >> 8) as u8;
            } else {
                let src_a = color.a as f32 / 255.0;
                let dst_a = chunk[3] as f32 / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);
                if out_a > 0.0 {
                    let inv = 1.0 - src_a;
                    chunk[0] = round_u8((color.r as f32 * src_a + chunk[0] as f32 * dst_a * inv) / out_a);
                    chunk[1] = round_u8((color.g as f32 * src_a + chunk[1] as f32 * dst_a * inv) / out_a);
                    chunk[2] = round_u8((color.b as f32 * src_a + chunk[2] as f32 * dst_a * inv) / out_a);
                    chunk[3] = round_u8(out_a * 255.0);
                }
            }
        }
    }

    #[inline]
    fn has_active_rounded_clip(&self) -> bool {
        self.rounded_clip_stack.iter().any(|c| c.is_some())
    }

    /// Renders a CSS gradient repeated across `rect` in `tile_w x tile_h` cells.
    pub fn fill_tiled_gradient(
        &mut self,
        rect: Rect,
        tile_w: f32,
        tile_h: f32,
        gradient: &nirvana_css::ast::Gradient,
    ) {
        self.fill_tiled_gradient_scaled(rect, tile_w, tile_h, gradient, 1.0);
    }

    /// [`Self::fill_tiled_gradient`] with CSS px lengths in the gradient scaled by `scale`.
    pub fn fill_tiled_gradient_scaled(
        &mut self,
        rect: Rect,
        tile_w: f32,
        tile_h: f32,
        gradient: &nirvana_css::ast::Gradient,
        scale: f32,
    ) {
        let tw = (tile_w.round() as usize).clamp(2, 256);
        let th = (tile_h.round() as usize).clamp(2, 256);
        let (cx0, cy0, cx1, cy1) = self.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let tile = crate::gradient::tile(gradient, tw, th, scale);
        let ox = rect.x().floor() as i64;
        let oy = rect.y().floor() as i64;
        for py in y0..y1 {
            let ty = ((py as i64 - oy).rem_euclid(th as i64)) as usize;
            let row = ty * tw;
            for px in x0..x1 {
                let tx = ((px as i64 - ox).rem_euclid(tw as i64)) as usize;
                let col = tile[row + tx];
                if col.a > 0 {
                    self.put_pixel(px, py, col);
                }
            }
        }
    }

    /// Retrieves the pixel color at (x, y). Returns transparent black if out of bounds.
    pub fn pixel_at(&self, x: u32, y: u32) -> Rgba {
        if x >= self.width || y >= self.height {
            return Rgba::new(0, 0, 0, 0);
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Rgba::new(
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        )
    }

    /// Sets a pixel with Porter-Duff 'Source Over' alpha blending.
    pub fn put_pixel(&mut self, x: u32, y: u32, color: Rgba) {
        if x >= self.width || y >= self.height || color.a == 0 {
            return;
        }
        if let Some(&(cx0, cy0, cx1, cy1)) = self.clip_stack.last()
            && (x < cx0 || x >= cx1 || y < cy0 || y >= cy1)
        {
            return;
        }
        if !self.rounded_clip_stack.is_empty() && self.has_active_rounded_clip() && !self.inside_rounded_clips_cached(x, y) {
            return;
        }

        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;

        if color.a == 255 {
            // Fast-path: fully opaque overwrite
            self.pixels[idx] = color.r;
            self.pixels[idx + 1] = color.g;
            self.pixels[idx + 2] = color.b;
            self.pixels[idx + 3] = 255;
            return;
        }

        // Fast-path: opaque destination canvas (99.9% of browser pixels) -> exact integer blend
        if self.pixels[idx + 3] == 255 {
            let a = color.a as u32;
            let inv_a = 255 - a;
            let r = color.r as u32 * a + self.pixels[idx] as u32 * inv_a + 128;
            let g = color.g as u32 * a + self.pixels[idx + 1] as u32 * inv_a + 128;
            let b = color.b as u32 * a + self.pixels[idx + 2] as u32 * inv_a + 128;
            self.pixels[idx] = ((r + (r >> 8)) >> 8) as u8;
            self.pixels[idx + 1] = ((g + (g >> 8)) >> 8) as u8;
            self.pixels[idx + 2] = ((b + (b >> 8)) >> 8) as u8;
            return;
        }

        // Porter-Duff 'Source Over' blending (semi-transparent destination):
        let src_a = color.a as f32 / 255.0;
        let dst_a = self.pixels[idx + 3] as f32 / 255.0;
        let out_a = src_a + dst_a * (1.0 - src_a);

        if out_a > 0.0 {
            let inv_src_a = 1.0 - src_a;
            let src_r = color.r as f32 * src_a;
            let src_g = color.g as f32 * src_a;
            let src_b = color.b as f32 * src_a;

            let dst_r = self.pixels[idx] as f32 * dst_a;
            let dst_g = self.pixels[idx + 1] as f32 * dst_a;
            let dst_b = self.pixels[idx + 2] as f32 * dst_a;

            let out_r = round_u8((src_r + dst_r * inv_src_a) / out_a);
            let out_g = round_u8((src_g + dst_g * inv_src_a) / out_a);
            let out_b = round_u8((src_b + dst_b * inv_src_a) / out_a);

            self.pixels[idx] = out_r;
            self.pixels[idx + 1] = out_g;
            self.pixels[idx + 2] = out_b;
            self.pixels[idx + 3] = round_u8(out_a * 255.0);
        }
    }

    /// Fills a rounded axis-aligned rectangle using crisp edge antialiasing.
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: impl Into<nirvana_core::Radii>, color: Rgba) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let radii = radius.into().fit_uniform(rect.width(), rect.height());
        if radii.max_radius() <= 0.5 {
            self.fill_rect(rect, color);
            return;
        }
        let [tl, tr, br, bl] = radii.0;
        let (cx0, cy0, cx1, cy1) = self.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Rows between the corner bands are plain spans; within a band only the pixels
        // beside a corner need their coverage worked out.
        let band_top = rect.y() + tl.1.max(tr.1);
        let band_bottom = rect.y() + rect.height() - bl.1.max(br.1);
        let mid_y0 = (band_top.ceil() as i64).clamp(y0 as i64, y1 as i64) as u32;
        let mid_y1 = (band_bottom.floor() as i64).clamp(mid_y0 as i64, y1 as i64) as u32;
        if mid_y0 < mid_y1 {
            self.fill_rect(Rect::new(rect.x(), mid_y0 as f32, rect.width(), (mid_y1 - mid_y0) as f32), color);
        }
        let solid_l = rect.x() + tl.0.max(bl.0);
        let solid_r = rect.x() + rect.width() - tr.0.max(br.0);
        let il_u = (solid_l.ceil() as i64).clamp(x0 as i64, x1 as i64) as u32;
        let ir_u = (solid_r.floor() as i64).clamp(il_u as i64, x1 as i64) as u32;
        for y in (y0..mid_y0).chain(mid_y1..y1) {
            let py = y as f32 + 0.5;
            let row_cov = ((rect.y() + rect.height()).min(py + 0.5) - rect.y().max(py - 0.5)).clamp(0.0, 1.0);
            if il_u < ir_u {
                let a = round_u8(color.a as f32 * row_cov);
                if a > 0 {
                    self.fill_rect(Rect::new(il_u as f32, y as f32, (ir_u - il_u) as f32, 1.0), Rgba::new(color.r, color.g, color.b, a));
                }
            }
            // With circular corners, the pixels the box surely covers fully (most of a round
            // avatar's or a pill's row) are one run each side; only those beside the curve
            // are worked out one by one.
            let (ca, cb) = crate::shadow::full_coverage_span_circular(
                rect.x(),
                rect.y(),
                rect.x() + rect.width(),
                rect.y() + rect.height(),
                &radii,
                py,
            )
            .map_or((0, 0), |(lo, hi)| ((lo - 0.5).ceil().max(0.0) as u32, ((hi - 0.5).floor() + 1.0).max(0.0) as u32));
            if ca < cb && color.a > 0 {
                for (sa, sb) in [(ca.max(x0), cb.min(il_u)), (ca.max(ir_u), cb.min(x1))] {
                    if sa < sb {
                        self.fill_row_rounded(y, sa, sb, color);
                    }
                }
            }
            for x in (x0..il_u).chain(ir_u..x1) {
                if x >= ca && x < cb {
                    continue;
                }
                let px = x as f32 + 0.5;
                let cov = crate::shadow::rounded_rect_coverage_radii(
                    rect.x(),
                    rect.y(),
                    rect.x() + rect.width(),
                    rect.y() + rect.height(),
                    &radii,
                    px,
                    py,
                );
                if cov <= 0.0 {
                    continue;
                }
                let eff_a = round_u8((color.a as f32) * cov);
                if eff_a > 0 {
                    self.put_pixel(x, y, Rgba::new(color.r, color.g, color.b, eff_a));
                }
            }
        }
    }

    /// Paints one CSS `box-shadow` layer (all values in device pixels): a Gaussian blur
    /// of the box, cut away outside `rect` for outer shadows, kept inside it for inset ones.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_box_shadow(&mut self, rect: Rect, radius: nirvana_core::Radii, ox: f32, oy: f32, blur: f32, spread: f32, color: Rgba, inset: bool) {
        if color.a == 0 {
            return;
        }
        let Some(g) = crate::shadow::shadow_geometry(rect, radius, ox, oy, blur, spread, inset) else { return };
        let (cx0, cy0, cx1, cy1) = self.active_clip();
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let ca = color.a as f32;
        crate::shadow::paint_rows(&g, cx0 as i32, cy0 as i32, cx1 as i32, cy1 as i32, |x, y, a| {
            let eff = round_u8(ca * a);
            if eff > 0 {
                self.put_pixel(x as u32, y as u32, Rgba::new(color.r, color.g, color.b, eff));
            }
        });
    }

    /// Draws a one-colour border whose corners are rounded, each by its own radii: the
    /// area between the outer rounded edge and the inner (padding) edge, whose radii
    /// are the outer ones less the adjacent widths (CSS Backgrounds 3 §5.2).
    pub fn draw_rounded_borders(
        &mut self,
        rect: Rect,
        radius: impl Into<nirvana_core::Radii>,
        widths: EdgeSizes,
        color: Rgba,
    ) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let outer = radius.into().fit_uniform(rect.width(), rect.height());
        let stroke = widths.top.max(widths.right).max(widths.bottom).max(widths.left);
        if outer.max_radius() <= 1.0 || stroke <= 0.0 {
            self.draw_borders(rect, widths, color);
            return;
        }
        let inner_rect = Rect::new(
            rect.x() + widths.left,
            rect.y() + widths.top,
            (rect.width() - widths.left - widths.right).max(0.0),
            (rect.height() - widths.top - widths.bottom).max(0.0),
        );
        let inner = outer.inset(widths.top, widths.right, widths.bottom, widths.left);
        let has_inner = inner_rect.width() > 0.0 && inner_rect.height() > 0.0;
        let (cx0, cy0, cx1, cy1) = self.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Pixels well inside the inner edge's straight part are border-free.
        let [itl, itr, ibr, ibl] = inner.0;
        let hole = (
            inner_rect.x() + itl.0.max(ibl.0) + 1.0,
            inner_rect.y() + itl.1.max(itr.1) + 1.0,
            inner_rect.x() + inner_rect.width() - itr.0.max(ibr.0) - 1.0,
            inner_rect.y() + inner_rect.height() - ibl.1.max(ibr.1) - 1.0,
        );
        let cov_of = |r: Rect, radii: &nirvana_core::Radii, px: f32, py: f32| {
            crate::shadow::rounded_rect_coverage_radii(r.x(), r.y(), r.x() + r.width(), r.y() + r.height(), radii, px, py)
        };
        let alpha_f = color.a as f32;
        // Pixel centres `[mid.0, mid.1]` are clear of every corner arc of both edges and
        // at least half a pixel inside them horizontally, so their coverage depends on
        // the row alone: one value per row, filled as a run.
        let corner_free = |r: Rect, radii: &nirvana_core::Radii| {
            let [tl, tr, br, bl] = radii.0;
            (
                r.x() + tl.0.max(bl.0).max(0.5),
                r.x() + r.width() - tr.0.max(br.0).max(0.5),
            )
        };
        let mut mid = corner_free(rect, &outer);
        if has_inner {
            let m = corner_free(inner_rect, &inner);
            mid = (mid.0.max(m.0), mid.1.min(m.1));
        }
        // First and one-past-last pixel whose centre lies in `mid`, inside the clip.
        let mid_x0 = ((mid.0 - 0.5).ceil().max(x0 as f32) as u32).min(x1);
        let mid_x1 = (((mid.1 - 0.5).floor() + 1.0).max(mid_x0 as f32) as u32).min(x1);
        // Rows clear of every corner arc, outer and inner: there the edges are straight,
        // so every pixel whose square lies inside the inner box is covered by both edges
        // and gets nothing, whatever the inner radii (the hole above leaves them out).
        let [otl, otr, obr, obl] = outer.0;
        let straight = (
            (rect.y() + otl.1.max(otr.1)).max(inner_rect.y() + itl.1.max(itr.1)),
            (rect.y() + rect.height() - obl.1.max(obr.1)).min(inner_rect.y() + inner_rect.height() - ibl.1.max(ibr.1)),
        );
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let row_straight = has_inner && py - 0.5 >= straight.0 && py + 0.5 <= straight.1;
            let row_in_hole = has_inner && py - 0.5 >= hole.1 && py + 0.5 <= hole.3;
            // The skipped columns of this row: pixels with `px - 0.5 >= l && px + 0.5 <= r`.
            let skip = if row_straight {
                Some((inner_rect.x(), inner_rect.x() + inner_rect.width()))
            } else if row_in_hole {
                Some((hole.0, hole.2))
            } else {
                None
            };
            let row_in_hole = skip.is_some();
            // Pixels the inner edge surely covers fully get no border paint: with circular
            // inner corners (a ring round an avatar) their span is worked out per row, so
            // only the pixels on the ring itself are tested one by one.
            let covered = if has_inner && skip.is_none() {
                crate::shadow::full_coverage_span_circular(
                    inner_rect.x(),
                    inner_rect.y(),
                    inner_rect.x() + inner_rect.width(),
                    inner_rect.y() + inner_rect.height(),
                    &inner,
                    py,
                )
                .map(|(lo, hi)| (((lo - 0.5).ceil().max(0.0) as u32), (((hi - 0.5).floor() + 1.0).max(0.0) as u32)))
            } else {
                None
            };
            let mut x = x0;
            while x < x1 {
                let px = x as f32 + 0.5;
                if let Some((a, b)) = covered
                    && x >= a
                    && x < b
                {
                    x = b;
                    continue;
                }
                if !row_in_hole && x == mid_x0 && mid_x0 < mid_x1 {
                    let outer_cov = cov_of(rect, &outer, px, py);
                    let inner_cov = if has_inner { cov_of(inner_rect, &inner, px, py) } else { 0.0 };
                    let eff_a = round_u8(alpha_f * (outer_cov - inner_cov).clamp(0.0, 1.0));
                    if outer_cov > 0.0 && eff_a > 0 {
                        self.fill_row_rounded(y, mid_x0, mid_x1, Rgba::new(color.r, color.g, color.b, eff_a));
                    }
                    x = mid_x1;
                    continue;
                }
                if let Some((l, r)) = skip
                    && px - 0.5 >= l
                    && px + 0.5 <= r
                {
                    // Jump to the right edge of the hole.
                    x = (r.floor() as u32).max(x + 1);
                    continue;
                }
                let outer_cov = cov_of(rect, &outer, px, py);
                if outer_cov > 0.0 {
                    let inner_cov = if has_inner { cov_of(inner_rect, &inner, px, py) } else { 0.0 };
                    let cov = (outer_cov - inner_cov).clamp(0.0, 1.0);
                    let eff_a = round_u8(alpha_f * cov);
                    if eff_a > 0 {
                        self.put_pixel(x, y, Rgba::new(color.r, color.g, color.b, eff_a));
                    }
                }
                x += 1;
            }
        }
    }

    /// Fills an axis-aligned rectangle with a solid color, clamped to canvas boundaries.
    pub fn fill_rect(&mut self, rect: Rect, color: Rgba) {
        if color.a == 0 || !rect.width().is_finite() || !rect.height().is_finite() {
            return;
        }
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }

        let mut x0 = (rect.x().floor() as i64).max(0).min(self.width as i64) as u32;
        let mut y0 = (rect.y().floor() as i64).max(0).min(self.height as i64) as u32;
        let mut x1 = ((rect.x() + rect.width()).ceil() as i64)
            .max(0)
            .min(self.width as i64) as u32;
        let mut y1 = ((rect.y() + rect.height()).ceil() as i64)
            .max(0)
            .min(self.height as i64) as u32;

        if let Some(&(cx0, cy0, cx1, cy1)) = self.clip_stack.last() {
            x0 = x0.max(cx0);
            y0 = y0.max(cy0);
            x1 = x1.min(cx1);
            y1 = y1.min(cy1);
        }
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        if !self.has_active_rounded_clip() {
            for y in y0..y1 {
                self.fill_row_span(y, x0, x1, color);
            }
            return;
        }

        for y in y0..y1 {
            self.fill_row_rounded(y, x0, x1, color);
        }
    }

    /// Fills pixels `[x0, x1)` of row `y` (already inside the rectangular clip) through
    /// the rounded clips: only the pixels near their curved corners get the exact
    /// per-pixel test; the rest of the row is filled as a run.
    fn fill_row_rounded(&mut self, y: u32, x0: u32, x1: u32, color: Rgba) {
        if !self.has_active_rounded_clip() {
            self.fill_row_span(y, x0, x1, color);
            return;
        }
        let (a, b) = self.rounded_clip_row_interior(y, x0, x1);
        if a >= b {
            for x in x0..x1 {
                self.put_pixel(x, y, color);
            }
            return;
        }
        for x in x0..a {
            self.put_pixel(x, y, color);
        }
        self.fill_row_span(y, a, b, color);
        for x in b..x1 {
            self.put_pixel(x, y, color);
        }
    }

    /// Paints a border whose sides differ (see [`crate::border`]).
    pub fn draw_styled_border(
        &mut self,
        rect: Rect,
        radius: nirvana_core::Radii,
        widths: EdgeSizes,
        sides: &[crate::border::BorderSide; 4],
    ) {
        use crate::border;
        let g = border::Geometry::new(
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
            [widths.top, widths.right, widths.bottom, widths.left],
            radius,
        );
        let (cx0, cy0, cx1, cy1) = self.active_clip();
        for piece in border::pieces(&g, sides) {
            let (bx0, by0, bx1, by1) = border::side_bounds(&g, piece.side);
            let x0 = (bx0.floor() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
            let y0 = (by0.floor() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
            let x1 = (bx1.ceil() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
            let y1 = (by1.ceil() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let (px, py) = (x as f32, y as f32);
                    let cov = if border::full_pixel(&g, &piece, px, py) {
                        1.0
                    } else {
                        border::coverage(&g, &piece, px, py)
                    };
                    if cov <= 0.0 {
                        continue;
                    }
                    let a = (piece.color.a as f32 * cov).round() as u8;
                    self.put_pixel(x, y, Rgba::new(piece.color.r, piece.color.g, piece.color.b, a));
                }
            }
        }
    }

    /// Draws borders around a rectangle.
    pub fn draw_borders(&mut self, rect: Rect, widths: EdgeSizes, color: Rgba) {
        if color.a == 0 {
            return;
        }
        let rx = rect.x();
        let ry = rect.y();
        let rw = rect.width();
        let rh = rect.height();

        // Top border (full width across the top)
        if widths.top > 0.0 {
            self.fill_rect(Rect::new(rx, ry, rw, widths.top), color);
        }
        // Bottom border (full width across the bottom)
        if widths.bottom > 0.0 {
            self.fill_rect(
                Rect::new(rx, ry + rh - widths.bottom, rw, widths.bottom),
                color,
            );
        }
        // Left border (spans between top and bottom borders to prevent corner double-blending)
        if widths.left > 0.0 {
            let v_height = (rh - widths.top - widths.bottom).max(0.0);
            if v_height > 0.0 {
                self.fill_rect(
                    Rect::new(rx, ry + widths.top, widths.left, v_height),
                    color,
                );
            }
        }
        // Right border (spans between top and bottom borders to prevent corner double-blending)
        if widths.right > 0.0 {
            let v_height = (rh - widths.top - widths.bottom).max(0.0);
            if v_height > 0.0 {
                self.fill_rect(
                    Rect::new(rx + rw - widths.right, ry + widths.top, widths.right, v_height),
                    color,
                );
            }
        }
    }

    /// Renders anti-aliased font glyphs onto this canvas.
    /// Renders an anti-aliased text run with real face selection, glyph fallback,
    /// synthetic bold/italic, letter spacing, and optional underline.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        font: &nirvana_font::ResolvedFont,
        text: &str,
        origin_x: f32,
        origin_y: f32,
        font_size_px: f32,
        color: Rgba,
        letter_spacing: f32,
        underline: bool,
        rtl: bool,
    ) {
        if color.a == 0 || text.is_empty() || !font_size_px.is_finite() {
            return;
        }

        let face = &font.face.font;
        let baseline_y = origin_y + face.ascent(font_size_px);
        let bold_strength = if font.synthetic_bold {
            (font_size_px / 14.0).clamp(1.0, 3.0)
        } else {
            0.0
        };
        let shear = if font.synthetic_italic { 0.22 } else { 0.0 };

        let glyphs = nirvana_font::rasterize_run_directed(font, text, font_size_px, letter_spacing, rtl);
        let mut run_width = 0.0f32;
        let (clip_x0, clip_y0, clip_x1, clip_y1) = self.active_clip();
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return;
        }
        let cx0 = clip_x0 as i64;
        let cy0 = clip_y0 as i64;
        let cx1 = clip_x1 as i64;
        let cy1 = clip_y1 as i64;
        let stride = self.width as usize * 4;
        let color_a = color.a as u32;
        let color_r = color.r as u32;
        let color_g = color.g as u32;
        let color_b = color.b as u32;

        let smear_count = if bold_strength > 0.0 {
            bold_strength.round() as i64 + 1
        } else {
            1
        };

        for placed in &glyphs {
            run_width = placed.x + placed.advance;
            let glyph = &placed.bitmap;
            if glyph.width == 0 || glyph.height == 0 {
                continue;
            }

            let glyph_x0 = origin_x + placed.x + glyph.xmin as f32;
            let glyph_y0 = baseline_y - placed.y - (glyph.ymin as f32 + glyph.height as f32);
            let gx_base = glyph_x0.round() as i64;
            let gy_base = glyph_y0.round() as i64;

            if gy_base >= cy1 || gy_base + glyph.height as i64 <= cy0 {
                continue;
            }
            let gy_start = (cy0 - gy_base).max(0) as usize;
            let gy_end = (cy1 - gy_base).min(glyph.height as i64).max(0) as usize;

            // Colour glyph (emoji): its own pixels, faded by the text colour's alpha.
            if let Some(rgba) = &glyph.color {
                for gy in gy_start..gy_end {
                    let cy = gy_base + gy as i64;
                    for gx in 0..glyph.width {
                        let cx = gx_base + gx as i64;
                        if cx < cx0 || cx >= cx1 {
                            continue;
                        }
                        let i = (gy * glyph.width + gx) * 4;
                        let a = (rgba[i + 3] as u32 * color_a + 127) / 255;
                        if a > 0 {
                            self.put_pixel(cx as u32, cy as u32, Rgba::new(rgba[i], rgba[i + 1], rgba[i + 2], a as u8));
                        }
                    }
                }
                continue;
            }

            for gy in gy_start..gy_end {
                let cy = gy_base + gy as i64;
                let shear_dx = if shear > 0.0 {
                    ((baseline_y - cy as f32) * shear).round() as i64
                } else {
                    0
                };

                let row_offset = gy * glyph.width;
                let row = &glyph.alpha_mask[row_offset..row_offset + glyph.width];
                let canvas_row = (cy as usize) * stride;
                // Synthetic bold widens the glyph by `smear_count - 1` pixels: each pixel
                // takes the strongest coverage of the glyph pixels that reach it, and is
                // blended once, so antialiased edges keep their weight.
                let out_width = glyph.width + smear_count as usize - 1;
                for gx in 0..out_width {
                    let lo = gx.saturating_sub(smear_count as usize - 1);
                    let coverage = row[lo..=gx.min(glyph.width - 1)].iter().copied().max().unwrap_or(0) as u32;
                    if coverage == 0 {
                        continue;
                    }
                    let eff_a = if color_a == 255 {
                        coverage
                    } else {
                        let t = color_a * coverage + 128;
                        (t + (t >> 8)) >> 8
                    };
                    if eff_a == 0 {
                        continue;
                    }
                    let inv_a = 255 - eff_a;
                    {
                        let cx = gx_base + gx as i64 + shear_dx;
                        if cx < cx0 || cx >= cx1 {
                            continue;
                        }
                        let idx = canvas_row + (cx as usize) * 4;
                        if eff_a == 255 {
                            self.pixels[idx] = color.r;
                            self.pixels[idx + 1] = color.g;
                            self.pixels[idx + 2] = color.b;
                            self.pixels[idx + 3] = 255;
                        } else if self.pixels[idx + 3] == 255 {
                            let r = color_r * eff_a + self.pixels[idx] as u32 * inv_a + 128;
                            let g = color_g * eff_a + self.pixels[idx + 1] as u32 * inv_a + 128;
                            let b = color_b * eff_a + self.pixels[idx + 2] as u32 * inv_a + 128;
                            self.pixels[idx] = ((r + (r >> 8)) >> 8) as u8;
                            self.pixels[idx + 1] = ((g + (g >> 8)) >> 8) as u8;
                            self.pixels[idx + 2] = ((b + (b >> 8)) >> 8) as u8;
                        } else {
                            self.put_pixel(
                                cx as u32,
                                cy as u32,
                                Rgba::new(color.r, color.g, color.b, eff_a as u8),
                            );
                        }
                    }
                }
            }
        }

        if underline {
            let y = (baseline_y
                + face.descent(font_size_px).abs().max(font_size_px * 0.14) * 0.72)
                .round();
            if font_size_px < 12.0 {
                // Sub-12px scaled/unviewported text uses a single pixel-snapped hairline with
                // proportional coverage so 1px floor/ceil rounding never paints a 2px bar.
                let cov = (font_size_px / 12.0).clamp(0.38, 1.0);
                let eff_a = ((color.a as f32) * cov).round().clamp(1.0, 255.0) as u8;
                self.fill_rect(
                    Rect::new(origin_x, y, run_width.max(1.0), 1.0),
                    Rgba::new(color.r, color.g, color.b, eff_a),
                );
            } else {
                let thickness = (font_size_px / 15.0).round().clamp(1.0, 2.5);
                self.fill_rect(
                    Rect::new(origin_x, y, run_width.max(1.0), thickness),
                    color,
                );
            }
        }
    }

    /// Renders text using the registry default face (used by probes and tests).
    pub fn draw_text_simple(
        &mut self,
        text: &str,
        origin_x: f32,
        origin_y: f32,
        font_size_px: f32,
        color: Rgba,
    ) {
        let font = nirvana_font::default_resolved();
        self.draw_text(&font, text, origin_x, origin_y, font_size_px, color, 0.0, false, false);
    }

    /// Fills a rectangle with a parsed CSS gradient (linear or radial).
    pub fn fill_gradient(&mut self, rect: Rect, gradient: &nirvana_css::ast::Gradient) {
        self.fill_gradient_scaled(rect, gradient, 1.0);
    }

    /// Fills `rect` (device px) with a CSS gradient; `scale` turns the gradient's CSS px
    /// lengths (stop positions, radii, centre offsets) into device px.
    pub fn fill_gradient_scaled(&mut self, rect: Rect, gradient: &nirvana_css::ast::Gradient, scale: f32) {
        let Some(res) = crate::gradient::resolve(gradient, (rect.x(), rect.y(), rect.width(), rect.height()), scale)
        else {
            return;
        };
        let (clip_x0, clip_y0, clip_x1, clip_y1) = self.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let lut = res.lut.clone();
        if self.has_active_rounded_clip() {
            for y in y0..y1 {
                for x in x0..x1 {
                    let color = lut[res.index(res.t_at(x as f32 + 0.5, y as f32 + 0.5))];
                    if color.a > 0 {
                        self.put_pixel(x, y, color);
                    }
                }
            }
            return;
        }
        let stride = self.width as usize * 4;
        let w = (x1 - x0) as usize;
        let mut idx = vec![0u16; w];
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let px0 = x0 as f32 + 0.5;
            match res.geometry {
                crate::gradient::Geometry::Linear { dx, .. } => {
                    // t moves by the same step at every pixel of a row.
                    let t0 = res.t_at(px0, py);
                    let (ia, ib) = (res.index(t0), res.index(t0 + dx * (w - 1) as f32));
                    let no_wrap = !res.repeating || {
                        let (ua, ub) = ((t0 + res.t_off) * res.inv, (t0 + dx * (w - 1) as f32 + res.t_off) * res.inv);
                        ua.floor() == ub.floor()
                    };
                    if no_wrap && ia == ib && lut[ia].a == 255 {
                        let c = lut[ia];
                        let base = (y as usize) * stride + (x0 as usize) * 4;
                        let px = [c.r, c.g, c.b, 255];
                        for chunk in self.pixels[base..base + w * 4].as_chunks_mut::<4>().0 {
                            *chunk = px;
                        }
                        continue;
                    }
                    for (i, slot) in idx.iter_mut().enumerate() {
                        *slot = res.index(t0 + dx * i as f32) as u16;
                    }
                }
                _ => {
                    for (i, slot) in idx.iter_mut().enumerate() {
                        *slot = res.index(res.t_at(px0 + i as f32, py)) as u16;
                    }
                }
            }
            let base = (y as usize) * stride + (x0 as usize) * 4;
            let row = &mut self.pixels[base..base + w * 4];
            for (chunk, &i) in row.as_chunks_mut::<4>().0.iter_mut().zip(&idx) {
                let color = lut[i as usize];
                if color.a == 255 {
                    chunk[0] = color.r;
                    chunk[1] = color.g;
                    chunk[2] = color.b;
                    chunk[3] = 255;
                } else if color.a > 0 && chunk[3] == 255 {
                    let a = color.a as u32;
                    let inv_a = 255 - a;
                    let r = color.r as u32 * a + chunk[0] as u32 * inv_a + 128;
                    let g = color.g as u32 * a + chunk[1] as u32 * inv_a + 128;
                    let b = color.b as u32 * a + chunk[2] as u32 * inv_a + 128;
                    chunk[0] = ((r + (r >> 8)) >> 8) as u8;
                    chunk[1] = ((g + (g >> 8)) >> 8) as u8;
                    chunk[2] = ((b + (b >> 8)) >> 8) as u8;
                } else if color.a > 0 {
                    // Translucent stop over a translucent backdrop (inside an
                    // opacity/transform/filter layer): straight-alpha source-over.
                    over_straight(chunk, color);
                }
            }
        }
    }

    pub fn draw_image(&mut self, rect: Rect, image: &crate::image::DecodedImage) {
        if image.width == 0
            || image.height == 0
            || !rect.x().is_finite()
            || !rect.y().is_finite()
            || !rect.width().is_finite()
            || !rect.height().is_finite()
            || rect.width() <= 0.0
            || rect.height() <= 0.0
        {
            return;
        }

        let expected_bytes = (image.width as usize) * (image.height as usize) * 4;
        if image.rgba_pixels.len() < expected_bytes {
            return;
        }

        let (clip_x0, clip_y0, clip_x1, clip_y1) = self.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let inv_w = (image.width as f32) / rect.width();
        let inv_h = (image.height as f32) / rect.height();
        let max_sx = image.width - 1;
        let max_sy = image.height - 1;
        // Smooth fixed-point bilinear resampling for crisp photos, icons, and thumbnails
        let span_w = (x1 - x0) as usize;
        let mut sx_samples: Vec<(usize, usize, u32)> = Vec::with_capacity(span_w);
        for cx in x0..x1 {
            let fx_f = (((cx as f32 + 0.5 - rect.x()) * inv_w) - 0.5).clamp(0.0, max_sx as f32);
            let x_lo = fx_f.floor() as u32;
            let x_hi = (x_lo + 1).min(max_sx);
            let wx = ((fx_f - x_lo as f32) * 256.0).round() as u32;
            sx_samples.push((x_lo as usize, x_hi as usize, wx));
        }
        // The source row blended vertically (each channel times 256), for the columns a
        // row of output reads: each output pixel then needs only the horizontal blend.
        // `inv_wx * (a * inv_wy + c * wy) + wx * (b * inv_wy + d * wy)` is the same integer
        // as the four-tap sum, so the result is unchanged.
        let mut vrow: Vec<[u32; 4]> = Vec::new();

        // Rounded clips (`overflow: hidden` + `border-radius`, round avatars) apply to
        // images too, not only to fills.
        let has_rounded = self.rounded_clip_stack.iter().any(Option::is_some);
        let src = image.rgba_pixels[..expected_bytes].as_chunks::<4>().0;
        let src_w = image.width as usize;
        for cy in y0..y1 {
            let fy_f = (((cy as f32 + 0.5 - rect.y()) * inv_h) - 0.5).clamp(0.0, max_sy as f32);
            let y_lo = fy_f.floor() as u32;
            let y_hi = (y_lo + 1).min(max_sy);
            let wy = ((fy_f - y_lo as f32) * 256.0).round() as u32;
            let row0 = &src[y_lo as usize * src_w..(y_lo as usize + 1) * src_w];
            let row1 = &src[y_hi as usize * src_w..(y_hi as usize + 1) * src_w];
            // Row pixels `[sure_a, sure_b)` are inside every rounded clip; only the others
            // need the per-pixel test.
            let (sure_a, sure_b) = if has_rounded {
                self.rounded_clip_row_interior(cy, x0, x1)
            } else {
                (x0, x1)
            };
            let (sure_a, sure_b) = (sure_a.clamp(x0, x1), sure_b.clamp(x0, x1).max(sure_a.clamp(x0, x1)));
            for px in (x0..sure_a).chain(sure_b..x1) {
                if self.pixel_inside_rounded_clips(px, cy) {
                    let (lo, hi, wx) = sx_samples[(px - x0) as usize];
                    let c = bilinear(row0[lo], row0[hi], row1[lo], row1[hi], wx, wy);
                    self.blend_image_pixel(px, cy, c);
                }
            }
            if sure_a >= sure_b {
                continue;
            }
            // The rows inside every clip: straight over a slice, without per-pixel checks.
            let width = self.width as usize;
            let dst_row = &mut self.pixels.as_chunks_mut::<4>().0[cy as usize * width..(cy as usize + 1) * width];
            let samples = &sx_samples[(sure_a - x0) as usize..(sure_b - x0) as usize];
            let dst = &mut dst_row[sure_a as usize..sure_b as usize];
            let mut needs_full_blend = Vec::new();
            let col_lo = samples.first().map_or(0, |s| s.0);
            let col_hi = samples.last().map_or(0, |s| s.1);
            // Worth it unless the image is shrunk a lot (most source columns unread).
            let use_vrow = col_hi + 1 - col_lo <= 2 * samples.len() + 8;
            if use_vrow {
                let inv_wy = 256 - wy;
                vrow.clear();
                vrow.extend(row0[col_lo..=col_hi].iter().zip(&row1[col_lo..=col_hi]).map(|(a, b)| {
                    std::array::from_fn(|c| u32::from(a[c]) * inv_wy + u32::from(b[c]) * wy)
                }));
            }
            for (k, (d, &(lo, hi, wx))) in dst.iter_mut().zip(samples).enumerate() {
                let c = if use_vrow {
                    let (l, h) = (vrow[lo - col_lo], vrow[hi - col_lo]);
                    let inv_wx = 256 - wx;
                    std::array::from_fn(|i| ((l[i] * inv_wx + h[i] * wx + 32768) >> 16) as u8)
                } else {
                    bilinear(row0[lo], row0[hi], row1[lo], row1[hi], wx, wy)
                };
                match c[3] {
                    0 => {}
                    255 => *d = c,
                    a if d[3] == 255 => {
                        let au = u32::from(a);
                        let inv_a = 255 - au;
                        for ch in 0..3 {
                            let v = u32::from(c[ch]) * au + u32::from(d[ch]) * inv_a + 128;
                            d[ch] = ((v + (v >> 8)) >> 8) as u8;
                        }
                    }
                    _ => needs_full_blend.push((sure_a + k as u32, c)),
                }
            }
            for (px, c) in needs_full_blend {
                self.put_pixel(px, cy, Rgba::new(c[0], c[1], c[2], c[3]));
            }
        }
    }

    /// One resampled image pixel onto the canvas, as `draw_image` blends it.
    fn blend_image_pixel(&mut self, x: u32, y: u32, c: [u8; 4]) {
        let a = c[3];
        if a == 0 {
            return;
        }
        let d_idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        if a == 255 {
            self.pixels[d_idx..d_idx + 4].copy_from_slice(&c);
        } else if self.pixels[d_idx + 3] == 255 {
            let au = u32::from(a);
            let inv_a = 255 - au;
            for ch in 0..3 {
                let v = u32::from(c[ch]) * au + u32::from(self.pixels[d_idx + ch]) * inv_a + 128;
                self.pixels[d_idx + ch] = ((v + (v >> 8)) >> 8) as u8;
            }
        } else {
            self.put_pixel(x, y, Rgba::new(c[0], c[1], c[2], a));
        }
    }

    /// Executes all commands in the display list onto this canvas with a translation offset.
    pub fn render_display_list_with_offset(
        &mut self,
        list: &DisplayList,
        base_x: f32,
        base_y: f32,
    ) {
        let h = self.height;
        self.render_display_list_band_with_scale(list, base_x, base_y, 1.0, 0, h);
    }

    pub fn render_display_list(&mut self, list: &DisplayList) {
        self.render_display_list_with_offset(list, 0.0, 0.0);
    }

    /// Renders all display commands with given scroll offsets and scaling factor.
    /// Uses multi-threaded tiled parallel rasterization (`rayon`) on large frames.
    pub fn render_display_list_with_scale(
        &mut self,
        list: &DisplayList,
        base_x: f32,
        base_y: f32,
        scale: f32,
    ) {
        // Backdrop blur reads the pixels already painted under it, which may belong to a
        // neighbouring tile, so each tile then paints a margin of extra rows above and
        // below itself (and keeps only its own rows). Compositing layers need no margin:
        // a layer buffer reaches past its tile as far as its blur, shadow or transform needs.
        let s = scale.max(0.1);
        let backdrop_reach = list
            .commands
            .iter()
            .filter_map(|c| match c {
                DisplayCommand::BackdropBlur { blur_px, .. } => {
                    Some(crate::effects::backdrop_blur_reach(*blur_px * s))
                }
                // A backdrop filter reads only beneath its own box, but a tile has to
                // hold all of it to filter it whole.
                DisplayCommand::BackdropFilter { rect, .. } => Some((rect.width().max(rect.height()) * s).ceil() as u32),
                _ => None,
            })
            .max();
        let tiles = rayon::current_num_threads().clamp(2, 8);
        // Two reaches, so a backdrop blur sitting on top of another one near a tile
        // edge still sees correct pixels.
        let margin = backdrop_reach.map_or(0, |r| r.saturating_mul(2).saturating_add(2).min(512));
        let rows_per_tile = (self.height as usize).div_ceil(tiles);
        let worth_tiling = margin == 0 || rows_per_tile >= 2 * margin as usize;
        if worth_tiling && self.height >= 400 && list.commands.len() >= 80 && tiles >= 2 {
            self.render_display_list_tiled_parallel(list, base_x, base_y, scale, tiles, margin);
        } else {
            self.render_display_list_band_with_scale(list, base_x, base_y, scale, 0, self.height);
        }
    }

    /// Splits the framebuffer into horizontal tile bands and rasterizes each tile in
    /// parallel via `rayon` (100% safe Rust, zero data races). With `margin > 0` each
    /// tile also paints that many rows above and below itself, for effects that read
    /// pixels painted earlier (backdrop blur).
    fn render_display_list_tiled_parallel(
        &mut self,
        list: &DisplayList,
        base_x: f32,
        base_y: f32,
        scale: f32,
        tiles: usize,
        margin: u32,
    ) {
        use rayon::prelude::*;
        let width = self.width;
        let height = self.height;
        if width == 0 || height == 0 {
            return;
        }
        let rows_per_tile = (height as usize).div_ceil(tiles);
        let row_bytes = width as usize * 4;
        let band_bytes = rows_per_tile * row_bytes;
        if band_bytes == 0 {
            return;
        }
        // The background under the margins comes from the frame as it was before painting.
        let before = if margin > 0 { Some(self.pixels.clone()) } else { None };

        self.pixels
            .par_chunks_mut(band_bytes)
            .enumerate()
            .for_each(|(tile_idx, band_slice)| {
                let tile_y0 = (tile_idx * rows_per_tile) as u32;
                let tile_h = (band_slice.len() / row_bytes) as u32;
                if tile_h == 0 {
                    return;
                }
                let ext_y0 = tile_y0.saturating_sub(margin);
                let ext_y1 = (tile_y0 + tile_h + margin).min(height);
                let pixels = match &before {
                    Some(src) => src[ext_y0 as usize * row_bytes..ext_y1 as usize * row_bytes].to_vec(),
                    None => band_slice.to_vec(),
                };
                let mut tile_canvas = Canvas {
                    width,
                    height: ext_y1 - ext_y0,
                    pixels,
                    clip_stack: Vec::new(),
                    rounded_clip_stack: Vec::new(),
                    rounded_gen: next_rounded_gen(),
                    rounded_rows: Vec::new(),
                };
                tile_canvas.render_display_list_band_with_scale_origin(
                    list,
                    base_x,
                    base_y,
                    scale,
                    0,
                    ext_y1 - ext_y0,
                    ext_y0 as f32,
                );
                let skip = (tile_y0 - ext_y0) as usize * row_bytes;
                band_slice.copy_from_slice(&tile_canvas.pixels[skip..skip + band_slice.len()]);
            });
    }

    /// Renders only the display commands intersecting vertical pixel band `band_y0..band_y1`.
    pub fn render_display_list_band_with_scale(
        &mut self,
        list: &DisplayList,
        base_x: f32,
        base_y: f32,
        scale: f32,
        band_y0: u32,
        band_y1: u32,
    ) {
        self.render_display_list_band_with_scale_origin(
            list, base_x, base_y, scale, band_y0, band_y1, 0.0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_display_list_band_with_scale_origin(
        &mut self,
        list: &DisplayList,
        base_x: f32,
        base_y: f32,
        scale: f32,
        band_y0: u32,
        band_y1: u32,
        tile_y_origin_px: f32,
    ) {
        let band_y0 = band_y0.min(self.height);
        let band_y1 = band_y1.min(self.height);
        if band_y0 >= band_y1 || self.width == 0 {
            return;
        }
        let is_band = band_y0 > 0 || band_y1 < self.height;
        if is_band {
            self.push_clip(Rect::new(
                0.0,
                band_y0 as f32,
                self.width as f32,
                (band_y1 - band_y0) as f32,
            ));
        }

        let mut fixed_depth = 0usize;
        let mut sticky_stack: Vec<(f32, f32, f32)> = Vec::new();
        let s = scale.max(0.1);
        let cw = self.width as f32;
        let cy0_f = band_y0 as f32;
        let cy1_f = band_y1 as f32;
        let mut layers: Vec<LayerFrame> = Vec::new();
        // Per open layer: the device-px area it has painted so far (filters, clip-path and
        // compositing only touch that area), and the area of its buffer that can still
        // reach the visible band (`None` = unknown, paint everything).
        let mut dirty: Vec<crate::layer::PxRect> = Vec::new();
        let mut vis: Vec<Option<(f32, f32, f32, f32)>> = Vec::new();
        // Zeroed full-size buffers reused across layers instead of allocating per layer.
        let mut pool: Vec<Vec<u8>> = Vec::new();
        let root_region = Some((0.0f32, cy0_f, cw, cy1_f));
        let rect_visible = |r: &Rect, ox: f32, oy: f32, region: Option<(f32, f32, f32, f32)>| -> bool {
            let x = (r.x() + ox) * s;
            let y = (r.y() + oy) * s;
            let w = r.width() * s;
            let h = r.height() * s;
            if !(w > 0.0 && h > 0.0) {
                return false;
            }
            match region {
                None => true,
                Some((rx0, ry0, rx1, ry1)) => x + w >= rx0 && y + h >= ry0 && x < rx1 && y < ry1,
            }
        };
        let mut tx_stack: Vec<(f32, f32)> = Vec::new();
        let (mut tx_acc, mut ty_acc) = (0.0f32, 0.0f32);
        // CSS offset of the current buffer's top-left corner from the canvas origin
        // (non-zero while painting into a layer buffer that reaches past the canvas).
        let mut shift = (0.0f32, 0.0f32);
        let tile_y_origin_css = tile_y_origin_px / s;
        for cmd in &list.commands {
            let (raw_ox, raw_oy) = if fixed_depth > 0 {
                (0.0, -tile_y_origin_css)
            } else if let Some(&(natural_y, sticky_top, max_y)) = sticky_stack.last() {
                let scroll_y = -base_y;
                let pinned_y = (scroll_y + sticky_top).clamp(natural_y, max_y.max(natural_y));
                (base_x, base_y + (pinned_y - natural_y) - tile_y_origin_css)
            } else {
                (base_x, base_y - tile_y_origin_css)
            };
            let (off_x, off_y) = (raw_ox + tx_acc - shift.0, raw_oy + ty_acc - shift.1);
            let cur_region = match vis.last() {
                Some(r) => *r,
                None => root_region,
            };
            if !dirty.is_empty()
                && let Some(r) = cmd_device_rect(cmd, off_x, off_y, s)
            {
                let clip = self.clip_stack.last().map(|&(x0, y0, x1, y1)| crate::layer::PxRect {
                    x0: x0 as i32,
                    y0: y0 as i32,
                    x1: x1 as i32,
                    y1: y1 as i32,
                });
                let mut r = r.intersect(&crate::layer::PxRect::full(self.width, self.height));
                if let Some(c) = clip {
                    r = r.intersect(&c);
                }
                if !r.is_empty()
                    && let Some(d) = dirty.last_mut()
                {
                    *d = d.union(&r);
                }
            }
            match cmd {
                DisplayCommand::HitBox { .. } => continue,
                DisplayCommand::FixedBegin => { fixed_depth += 1; continue; }
                DisplayCommand::FixedEnd => { fixed_depth = fixed_depth.saturating_sub(1); continue; }
                DisplayCommand::StickyBegin { natural_y, sticky_top, max_y } => {
                    sticky_stack.push((*natural_y, *sticky_top, *max_y));
                    continue;
                }
                DisplayCommand::StickyEnd => { sticky_stack.pop(); continue; }
                DisplayCommand::SolidColor { rect, color } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_rect(scaled_rect, *color);
                }
                DisplayCommand::Border {
                    rect,
                    widths,
                    color,
                } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    let scaled_widths = EdgeSizes::new(
                        widths.top * s,
                        widths.right * s,
                        widths.bottom * s,
                        widths.left * s,
                    );
                    self.draw_borders(scaled_rect, scaled_widths, *color);
                }
                DisplayCommand::RoundedRect {
                    rect,
                    radius,
                    color,
                } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_rounded_rect(scaled_rect, *radius * s, *color);
                }
                DisplayCommand::StyledBorder {
                    rect,
                    radius,
                    widths,
                    sides,
                } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    let scaled_widths = EdgeSizes::new(
                        widths.top * s,
                        widths.right * s,
                        widths.bottom * s,
                        widths.left * s,
                    );
                    self.draw_styled_border(scaled_rect, *radius * s, scaled_widths, sides);
                }
                DisplayCommand::RoundedBorder {
                    rect,
                    radius,
                    widths,
                    color,
                } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    let scaled_widths = EdgeSizes::new(
                        widths.top * s,
                        widths.right * s,
                        widths.bottom * s,
                        widths.left * s,
                    );
                    self.draw_rounded_borders(scaled_rect, *radius * s, scaled_widths, *color);
                }
                DisplayCommand::Text {
                    text,
                    origin,
                    color,
                    font_size,
                    font,
                    letter_spacing,
                    underline,
                    rtl,
                } => {
                    let ox = (origin.x + off_x) * s;
                    let oy = (origin.y + off_y) * s;
                    let fs = *font_size * s;
                    if let Some((rx0, ry0, rx1, ry1)) = cur_region {
                        let est_w = text_extent_estimate(text, fs, *letter_spacing * s);
                        let (tx0, tx1) = if *rtl { (ox - est_w, ox + est_w) } else { (ox - fs, ox + est_w) };
                        if oy + fs * 1.6 < ry0 || oy - fs * 0.4 >= ry1 || tx0 >= rx1 || tx1 < rx0 {
                            continue;
                        }
                    }
                    self.draw_text(
                        font,
                        text,
                        ox,
                        oy,
                        fs,
                        *color,
                        *letter_spacing * s,
                        *underline,
                        *rtl,
                    );
                }
                DisplayCommand::Gradient { rect, gradient } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_gradient_scaled(scaled_rect, gradient, s);
                }
                DisplayCommand::DrawImage { rect, image } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.draw_image(scaled_rect, image);
                }
                DisplayCommand::Caret { rect, color } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_rect(scaled_rect, *color);
                }
                DisplayCommand::TextSelection { rect, color } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_rect(scaled_rect, *color);
                }
                DisplayCommand::PushClip { rect } => {
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.push_clip(scaled_rect);
                }
                DisplayCommand::PushRoundedClip { rect, radius } => {
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.push_rounded_clip(scaled_rect, *radius * s);
                }
                DisplayCommand::PopClip => {
                    self.pop_clip();
                }
                DisplayCommand::BackdropFilter { rect, radius, filters, opacity } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let dev = Rect::new((rect.x() + off_x) * s, (rect.y() + off_y) * s, rect.width() * s, rect.height() * s);
                    // The result stays inside the clips in force (an `overflow: hidden` ancestor's
                    // rounded corners included).
                    let rect_clip = self.clip_stack.last().copied();
                    let rounded = RoundedClipRows::new(self.rounded_clip_stack.iter().flatten().copied().collect(), self.width, self.height);
                    let visible = |x: u32, y: u32| {
                        rect_clip.is_none_or(|(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1)
                            && rounded.contains(x, y)
                    };
                    crate::effects::apply_backdrop_filters(&mut self.pixels, self.width, self.height, dev, *radius * s, filters, s, *opacity, &visible);
                }
                DisplayCommand::BackdropBlur { rect, radius, blur_px } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    crate::effects::apply_backdrop_blur(
                        &mut self.pixels,
                        self.width,
                        self.height,
                        scaled_rect,
                        *radius * s,
                        *blur_px * s,
                    );
                }
                DisplayCommand::BoxShadow { rect, radius, offset_x, offset_y, blur, spread, color, inset } => {
                    let reach = if *inset { 0.0 } else { spread.max(0.0) + blur * 2.0 + 1.0 };
                    let area = Rect::new(
                        rect.x() + offset_x.min(0.0) - reach,
                        rect.y() + offset_y.min(0.0) - reach,
                        rect.width() + offset_x.abs() + 2.0 * reach,
                        rect.height() + offset_y.abs() + 2.0 * reach,
                    );
                    if !rect_visible(&area, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.draw_box_shadow(
                        scaled_rect,
                        *radius * s,
                        *offset_x * s,
                        *offset_y * s,
                        *blur * s,
                        *spread * s,
                        *color,
                        *inset,
                    );
                }
                DisplayCommand::TiledGradient { rect, tile_w, tile_h, gradient } => {
                    if !rect_visible(rect, off_x, off_y, cur_region) {
                        continue;
                    }
                    let scaled_rect = Rect::new(
                        (rect.x() + off_x) * s,
                        (rect.y() + off_y) * s,
                        rect.width() * s,
                        rect.height() * s,
                    );
                    self.fill_tiled_gradient_scaled(scaled_rect, *tile_w * s, *tile_h * s, gradient, s);
                }
                DisplayCommand::PushTransform { tx, ty, .. } => {
                    tx_stack.push((*tx, *ty));
                    tx_acc += *tx;
                    ty_acc += *ty;
                }
                DisplayCommand::PopTransform => {
                    if let Some((tx, ty)) = tx_stack.pop() {
                        tx_acc -= tx;
                        ty_acc -= ty;
                    }
                }
                DisplayCommand::PushLayer(layer) => {
                    let outset = crate::layer::filter_outset(&layer.filters, s) as f32;
                    let fwd = layer.matrix.map(|m| layer_device_matrix(&m, (off_x, off_y), s));
                    // Which part of the layer's own buffer can still end up on screen.
                    let region = cur_region.and_then(|(x0, y0, x1, y1)| {
                        let (x0, y0, x1, y1) = (x0 - outset, y0 - outset, x1 + outset, y1 + outset);
                        match fwd {
                            None => Some((x0, y0, x1, y1)),
                            Some(m) => {
                                let inv = crate::layer::invert3(&m)?;
                                let pts: Vec<(f32, f32)> = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)]
                                    .iter()
                                    .filter_map(|&(x, y)| crate::layer::apply3(&inv, x, y))
                                    .collect();
                                if pts.len() < 4 {
                                    return None;
                                }
                                let fold = |f: fn(f32, f32) -> f32, init: f32, pick: fn(&(f32, f32)) -> f32| {
                                    pts.iter().map(pick).fold(init, f)
                                };
                                Some((
                                    fold(f32::min, f32::MAX, |p| p.0) - 1.0,
                                    fold(f32::min, f32::MAX, |p| p.1) - 1.0,
                                    fold(f32::max, f32::MIN, |p| p.0) + 1.0,
                                    fold(f32::max, f32::MIN, |p| p.1) + 1.0,
                                ))
                            }
                        }
                    });
                    let geom = layer_buffer_geom(region, &layer.bounds, (off_x, off_y), s, outset, self.width, self.height);
                    let need = geom.w as usize * geom.h as usize * 4;
                    // Pooled buffers are all zero; only their length needs fixing.
                    let mut fresh = pool.pop().unwrap_or_default();
                    if fresh.len() >= need {
                        fresh.truncate(need);
                    } else {
                        fresh.resize(need, 0);
                    }
                    dirty.push(crate::layer::PxRect::EMPTY);
                    vis.push(region.map(|(x0, y0, x1, y1)| {
                        let (ox, oy) = (geom.ox as f32, geom.oy as f32);
                        (x0 - ox, y0 - oy, x1 - ox, y1 - oy)
                    }));
                    layers.push(LayerFrame {
                        parent_pixels: std::mem::replace(&mut self.pixels, fresh),
                        clips: std::mem::take(&mut self.clip_stack),
                        rounded: {
                            self.rounded_gen = next_rounded_gen();
                            std::mem::take(&mut self.rounded_clip_stack)
                        },
                        layer: (**layer).clone(),
                        off: (off_x, off_y),
                        parent_size: (self.width, self.height),
                        geom,
                        parent_shift: shift,
                    });
                    self.width = geom.w;
                    self.height = geom.h;
                    shift = (shift.0 + geom.ox as f32 / s, shift.1 + geom.oy as f32 / s);
                }
                DisplayCommand::PopLayer => {
                    if let Some(frame) = layers.pop() {
                        let area = dirty.pop().unwrap_or(crate::layer::PxRect::full(self.width, self.height));
                        vis.pop();
                        shift = frame.parent_shift;
                        let lw = frame.geom.w;
                        let (buf, used, written) = self.finish_layer(frame, s, area);
                        if let Some(d) = dirty.last_mut() {
                            *d = d.union(&written);
                        }
                        recycle_layer_buffer(&mut pool, buf, used, lw);
                    }
                }
            }
        }
        // Unbalanced layers (should not happen): composite what was painted.
        while let Some(frame) = layers.pop() {
            let area = dirty.pop().unwrap_or(crate::layer::PxRect::full(self.width, self.height));
            vis.pop();
            let lw = frame.geom.w;
            let (buf, used, written) = self.finish_layer(frame, s, area);
            if let Some(d) = dirty.last_mut() {
                *d = d.union(&written);
            }
            recycle_layer_buffer(&mut pool, buf, used, lw);
        }
        self.clip_stack.clear();
        self.rounded_clip_stack.clear();
        self.rounded_gen = next_rounded_gen();
    }

    /// Filters, clips and composites a finished layer onto the pixels under it. `area` is
    /// where the layer painted; returns the layer buffer (for reuse), the area of it that
    /// may hold paint, and the area of the parent that was written.
    fn finish_layer(
        &mut self,
        frame: LayerFrame,
        s: f32,
        area: crate::layer::PxRect,
    ) -> (Vec<u8>, crate::layer::PxRect, crate::layer::PxRect) {
        let LayerFrame { parent_pixels, clips, rounded, layer, off, parent_size, geom, .. } = frame;
        let mut src = std::mem::replace(&mut self.pixels, parent_pixels);
        self.clip_stack = clips;
        self.rounded_clip_stack = rounded;
        (self.width, self.height) = parent_size;
        self.rounded_gen = next_rounded_gen();
        let (w, h) = (self.width, self.height);
        if area.is_empty() {
            return (src, area, crate::layer::PxRect::EMPTY);
        }
        let mut area = area;
        let (gx, gy) = (geom.ox as f32, geom.oy as f32);
        // Page CSS px -> this layer's buffer pixels.
        let to_dev = |x: f32, y: f32| ((x + off.0) * s - gx, (y + off.1) * s - gy);
        if !layer.filters.is_empty() {
            let (bx, by) = to_dev(layer.bounds.x(), layer.bounds.y());
            let bbox = (bx, by, layer.bounds.width() * s, layer.bounds.height() * s);
            area = crate::layer::apply_filters_in(&mut src, geom.w, geom.h, &layer.filters, s, area, bbox);
        }
        if let Some(poly) = &layer.clip {
            let dev: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| to_dev(x, y)).collect();
            crate::layer::apply_clip_polygon_in(&mut src, geom.w, geom.h, &dev, area);
        }
        if let Some(mask) = &layer.mask {
            apply_mask(&mut src, geom.w, geom.h, mask, (off.0 - gx / s, off.1 - gy / s), s, area);
        }
        let fwd = layer.matrix.map(|m| layer_device_matrix(&m, off, s));
        let allowed = match self.clip_stack.last() {
            Some(&(x0, y0, x1, y1)) => crate::layer::PxRect { x0: x0 as i32, y0: y0 as i32, x1: x1 as i32, y1: y1 as i32 },
            None => crate::layer::PxRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 },
        };
        let rounded = RoundedClipRows::new(self.rounded_clip_stack.iter().flatten().copied().collect(), self.width, self.height);
        let keep = |x: u32, y: u32| rounded.contains(x, y);
        let written = crate::layer::composite_in(
            &mut self.pixels,
            &src,
            w,
            h,
            fwd.as_ref(),
            layer.opacity,
            layer.blend,
            allowed,
            &keep,
            area,
            geom,
        );
        (src, area, written)
    }

    /// Encodes canvas RGBA pixels into PNG format bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>, std::io::Error> {
        if self.width == 0 || self.height == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Canvas dimensions must be non-zero",
            ));
        }

        // Convert straight RGBA to premultiplied RGBA for tiny-skia PixmapRef
        let mut premul = Vec::with_capacity(self.pixels.len());
        for chunk in self.pixels.as_chunks::<4>().0 {
            let a = chunk[3] as f32 / 255.0;
            let r = round_u8(chunk[0] as f32 * a);
            let g = round_u8(chunk[1] as f32 * a);
            let b = round_u8(chunk[2] as f32 * a);
            premul.push(r);
            premul.push(g);
            premul.push(b);
            premul.push(chunk[3]);
        }

        let pixmap = tiny_skia::PixmapRef::from_bytes(&premul, self.width, self.height)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Failed to create PixmapRef from canvas bytes",
                )
            })?;

        pixmap
            .encode_png()
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// Writes canvas pixels as a PNG file to the specified path.
    pub fn save_png<P: AsRef<std::path::Path>>(&self, path: P) -> Result<(), std::io::Error> {
        let png_bytes = self.encode_png()?;
        std::fs::write(path, png_bytes)
    }
}

/// Samples a gradient stop list at normalised position `t` with straight-alpha lerp.
/// The 256-entry colour lookup table the painter samples gradients from (index =
/// `t * 255` truncated). Shared with the GPU renderer so both paint identical colours.
/// Device matrix of a layer transform: D = S·T(off)·M·T(-off)·S⁻¹.
fn layer_device_matrix(m: &[f32; 9], off: (f32, f32), s: f32) -> [f32; 9] {
    let a = [s, 0.0, s * off.0, 0.0, s, s * off.1, 0.0, 0.0, 1.0];
    let b = [1.0 / s, 0.0, -off.0, 0.0, 1.0 / s, -off.1, 0.0, 0.0, 1.0];
    crate::layer::mul3(&a, &crate::layer::mul3(m, &b))
}

/// Where a new layer's buffer goes, in the parent buffer's pixels. It covers the part
/// of the layer that can still reach the screen (`region`, already grown by the filter
/// outset and mapped back through the layer transform), so blur, drop-shadow and
/// transforms near the canvas edge can use paint that lies just off screen. Overflow
/// outside the element's own box is kept only where it is on the canvas, and the buffer
/// is capped so a perspective transform near its vanishing point cannot ask for an
/// enormous allocation.
/// Scales a layer buffer's alpha by its mask (CSS Masking 1 §7): each mask layer is
/// painted into a buffer of its own, turned into coverage (alpha, or luminance times
/// alpha), and joined to the layers below it by its `mask-composite`, bottom layer first
/// (whose own operator has nothing to join, so it is unused).
fn apply_mask(
    px: &mut [u8],
    w: u32,
    h: u32,
    mask: &crate::display_list::LayerMask,
    base: (f32, f32),
    s: f32,
    area: crate::layer::PxRect,
) {
    let (x0, y0) = (area.x0.max(0) as usize, area.y0.max(0) as usize);
    let (x1, y1) = ((area.x1.max(0) as usize).min(w as usize), (area.y1.max(0) as usize).min(h as usize));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let cov = mask_coverage(mask, w, h, base, s, (x0, y0, x1, y1));
    let stride = w as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = y * stride + x;
            let a = &mut px[i * 4 + 3];
            *a = (*a as f32 * cov[i]).round() as u8;
        }
    }
}

/// Coverage (0..=1) of a `w`×`h` buffer under an element's mask layers (CSS Masking 1
/// §7): each layer is painted (its image, positioned and sized), turned into coverage
/// by its alpha or luminance, and joined to the layers below it by its
/// `mask-composite` operator. `base` and `s` place the page's CSS px on the buffer as
/// [`Canvas::render_display_list_with_scale`] does. Only `area` (x0, y0, x1, y1) is
/// worked out; the rest stays 0. Used by the CPU canvas and by the GPU renderer, so both
/// mask the same way.
pub fn mask_coverage(
    mask: &crate::display_list::LayerMask,
    w: u32,
    h: u32,
    base: (f32, f32),
    s: f32,
    area: (usize, usize, usize, usize),
) -> Vec<f32> {
    use nirvana_style::background::MaskComposite;
    let stride = w as usize;
    let (x0, y0) = (area.0.min(stride), area.1.min(h as usize));
    let (x1, y1) = (area.2.min(stride), area.3.min(h as usize));
    let mut cov = vec![0.0f32; stride * h as usize];
    if x1 <= x0 || y1 <= y0 {
        return cov;
    }
    for (n, paint) in mask.layers.iter().rev().enumerate() {
        let mut c = Canvas::new(w, h);
        if !paint.list.commands.is_empty() {
            c.render_display_list_band_with_scale(&paint.list, base.0, base.1, s, y0 as u32, y1 as u32);
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * stride + x;
                let p = &c.pixels[i * 4..i * 4 + 4];
                let a = p[3] as f32 / 255.0;
                let src = if paint.luminance {
                    // Rec. 709 luma of the (straight) colour, times alpha.
                    (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0 * a
                } else {
                    a
                };
                let dst = cov[i];
                // The bottom layer has nothing below it to join: its operator is unused.
                cov[i] = match if n == 0 { MaskComposite::Add } else { paint.composite } {
                    MaskComposite::Add => src + dst * (1.0 - src),
                    MaskComposite::Subtract => src * (1.0 - dst),
                    MaskComposite::Intersect => src * dst,
                    MaskComposite::Exclude => src * (1.0 - dst) + dst * (1.0 - src),
                };
            }
        }
    }
    cov
}

fn layer_buffer_geom(
    region: Option<(f32, f32, f32, f32)>,
    bounds: &Rect,
    off: (f32, f32),
    s: f32,
    outset: f32,
    cw: u32,
    ch: u32,
) -> crate::layer::SrcGeom {
    let canvas = crate::layer::SrcGeom::same(cw, ch);
    let Some((rx0, ry0, rx1, ry1)) = region else { return canvas };
    let finite = |v: f32| v.is_finite() && v.abs() < 1.0e7;
    let pad = outset + 2.0;
    let bx0 = (bounds.x() + off.0) * s - pad;
    let by0 = (bounds.y() + off.1) * s - pad;
    let bx1 = (bounds.x() + bounds.width() + off.0) * s + pad;
    let by1 = (bounds.y() + bounds.height() + off.1) * s + pad;
    if ![rx0, ry0, rx1, ry1, bx0, by0, bx1, by1].into_iter().all(finite) {
        return canvas;
    }
    // Paint can come from the canvas area or the element's own (filter-grown) box.
    let ax0 = bx0.min(0.0);
    let ay0 = by0.min(0.0);
    let ax1 = bx1.max(cw as f32);
    let ay1 = by1.max(ch as f32);
    let x0 = rx0.max(ax0).floor();
    let y0 = ry0.max(ay0).floor();
    let x1 = rx1.min(ax1).ceil();
    let y1 = ry1.min(ay1).ceil();
    if !(x1 > x0 && y1 > y0) {
        // Nothing of this layer can be seen; a tiny buffer keeps painting cheap.
        return crate::layer::SrcGeom { w: 1, h: 1, ox: 0, oy: 0 };
    }
    let (w, h) = ((x1 - x0) as u64, (y1 - y0) as u64);
    let cap = (cw as u64 * ch as u64).max(1) * 2;
    if w * h > cap || w > 4 * cw as u64 + 64 || h > 4 * ch as u64 + 64 {
        return canvas;
    }
    crate::layer::SrcGeom { w: w as u32, h: h as u32, ox: x0 as i32, oy: y0 as i32 }
}

/// A generous width estimate for a text run (device px), used only for culling and for
/// bounding what a layer painted, never for layout.
fn text_extent_estimate(text: &str, fs: f32, letter_spacing: f32) -> f32 {
    let n = text.chars().count() as f32;
    n * (fs * 1.3 + letter_spacing.abs()) + fs * 2.0
}

/// The device-px rows that viewport-fixed and `position: sticky` content covers when the
/// page is scrolled to (`scroll_x`, `scroll_y`) (CSS px) and drawn at `scale` on a canvas
/// `width_px` wide, merged and in order. Paint that is off the canvas sideways or clipped
/// away (a closed slide-out menu) does not count.
///
/// A scroll can then move the rest of the frame with a pixel shift and repaint only these
/// rows plus the newly exposed strip. Offsets follow the band renderer exactly; layers
/// inside a region count with their transform and filter spread. `None` when the shortcut
/// would be unsafe: backdrop blur anywhere (it samples what lies beneath), a fixed or
/// sticky region inside a filtered or transformed layer, or a perspective transform that
/// cannot be bounded.
pub fn overlay_bands(
    list: &DisplayList,
    scroll_x: f32,
    scroll_y: f32,
    scale: f32,
    width_px: u32,
) -> Option<Vec<(i64, i64)>> {
    use crate::layer::PxRect;
    let s = scale.max(0.1);
    let mut bands: Vec<(i64, i64)> = Vec::new();
    let mut fixed_depth = 0usize;
    let mut sticky_stack: Vec<(f32, f32, f32)> = Vec::new();
    let mut tx_stack: Vec<(f32, f32)> = Vec::new();
    let (mut tx_acc, mut ty_acc) = (0.0f32, 0.0f32);
    // Open layers, innermost last: `None` for one opened outside every region (only its
    // effect on regions inside it matters), else the device area its children painted
    // and what it does to that area when it is composited.
    struct Open {
        area: Option<PxRect>,
        matrix: Option<[f32; 9]>,
        outset: i32,
    }
    let mut layers: Vec<Option<Open>> = Vec::new();
    // Clips opened inside regions, as device rects, each already cut by the one before
    // (a rounded clip counts as its rectangle: the corners only ever cut more).
    let mut clips: Vec<PxRect> = Vec::new();
    let mut clip_marks: Vec<bool> = Vec::new();
    // Paint inside a region-local layer goes to that layer (and reaches the page when it
    // is popped); anything else is a band of its own.
    fn add_area(layers: &mut [Option<Open>], bands: &mut Vec<(i64, i64)>, r: PxRect) {
        match layers.iter_mut().rev().find_map(|l| l.as_mut()) {
            Some(open) => {
                open.area = Some(match open.area {
                    Some(a) => a.union(&r),
                    None => r,
                });
            }
            None => bands.push((r.y0 as i64, r.y1 as i64)),
        }
    }
    // Layers opened outside every region that move or spread their pixels.
    let mut spreading_outer = 0usize;
    let mut outer_kinds: Vec<bool> = Vec::new();
    for cmd in &list.commands {
        let in_overlay = fixed_depth > 0 || !sticky_stack.is_empty();
        // The band renderer's offsets for this command.
        let (off_x, off_y) = if fixed_depth > 0 {
            (tx_acc, ty_acc)
        } else if let Some(&(natural_y, sticky_top, max_y)) = sticky_stack.last() {
            let pinned_y = (scroll_y + sticky_top).clamp(natural_y, max_y.max(natural_y));
            (-scroll_x + tx_acc, -scroll_y + (pinned_y - natural_y) + ty_acc)
        } else {
            (-scroll_x + tx_acc, -scroll_y + ty_acc)
        };
        match cmd {
            DisplayCommand::BackdropBlur { .. } | DisplayCommand::BackdropFilter { .. } => return None,
            DisplayCommand::FixedBegin | DisplayCommand::StickyBegin { .. } if spreading_outer > 0 => {
                return None;
            }
            DisplayCommand::FixedBegin => fixed_depth += 1,
            DisplayCommand::FixedEnd => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayCommand::StickyBegin { natural_y, sticky_top, max_y } => {
                sticky_stack.push((*natural_y, *sticky_top, *max_y));
            }
            DisplayCommand::StickyEnd => {
                sticky_stack.pop();
            }
            DisplayCommand::PushTransform { tx, ty, .. } => {
                tx_stack.push((*tx, *ty));
                tx_acc += *tx;
                ty_acc += *ty;
            }
            DisplayCommand::PopTransform => {
                if let Some((tx, ty)) = tx_stack.pop() {
                    tx_acc -= tx;
                    ty_acc -= ty;
                }
            }
            DisplayCommand::PushLayer(layer) => {
                let moves = !layer.filters.is_empty() || layer.matrix.is_some();
                if in_overlay {
                    let matrix = layer.matrix.map(|m| layer_device_matrix(&m, (off_x, off_y), s));
                    let outset = crate::layer::filter_outset(&layer.filters, s);
                    layers.push(Some(Open { area: None, matrix, outset }));
                } else {
                    layers.push(None);
                    outer_kinds.push(moves);
                    if moves {
                        spreading_outer += 1;
                    }
                }
            }
            DisplayCommand::PopLayer => match layers.pop() {
                Some(Some(open)) => {
                    let Some(area) = open.area else { continue };
                    let mut r = match open.matrix {
                        Some(d) => {
                            let corners = [
                                (area.x0 as f32, area.y0 as f32),
                                (area.x1 as f32, area.y0 as f32),
                                (area.x0 as f32, area.y1 as f32),
                                (area.x1 as f32, area.y1 as f32),
                            ];
                            let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
                            for (x, y) in corners {
                                let w = d[6] * x + d[7] * y + d[8];
                                if w.is_nan() || w <= 1e-4 {
                                    return None;
                                }
                                let py = (d[3] * x + d[4] * y + d[5]) / w;
                                y0 = y0.min(py);
                                y1 = y1.max(py);
                            }
                            if !(y0.is_finite() && y1.is_finite()) {
                                return None;
                            }
                            // Huge transforms project far off screen; `as` saturates and the
                            // margin must not wrap past i32::MIN / i32::MAX.
                            PxRect {
                                x0: area.x0,
                                y0: (y0.floor() as i32).saturating_sub(2),
                                x1: area.x1,
                                y1: (y1.ceil() as i32).saturating_add(2),
                            }
                        }
                        None => area,
                    };
                    r.y0 = r.y0.saturating_sub(open.outset);
                    r.y1 = r.y1.saturating_add(open.outset);
                    add_area(&mut layers, &mut bands, r);
                }
                // `pop` must run for every closed outer layer, so it can't move into a guard.
                #[allow(clippy::collapsible_match)]
                Some(None) => {
                    if outer_kinds.pop() == Some(true) {
                        spreading_outer = spreading_outer.saturating_sub(1);
                    }
                }
                None => {}
            },
            DisplayCommand::PushClip { rect } | DisplayCommand::PushRoundedClip { rect, .. } => {
                // Only clips inside a region-local layer-free stretch can be applied
                // directly; inside a transformed layer the clip is in pre-transform space.
                let local = in_overlay && !layers.iter().any(|l| l.as_ref().is_some_and(|o| o.matrix.is_some()));
                if local {
                    let r = cmd_device_rect(&DisplayCommand::SolidColor { rect: *rect, color: Rgba::TRANSPARENT }, off_x, off_y, s)
                        .unwrap_or(PxRect { x0: i32::MIN / 4, y0: i32::MIN / 4, x1: i32::MAX / 4, y1: i32::MAX / 4 });
                    let r = match clips.last() {
                        Some(c) => r.intersect(c),
                        None => r,
                    };
                    clips.push(r);
                }
                clip_marks.push(local);
            }
            DisplayCommand::PopClip => {
                if clip_marks.pop() == Some(true) {
                    clips.pop();
                }
            }
            _ if in_overlay => {
                if let Some(mut r) = cmd_device_rect(cmd, off_x, off_y, s) {
                    let direct = !layers.iter().any(|l| l.is_some());
                    if direct {
                        if let Some(c) = clips.last() {
                            r = r.intersect(c);
                        }
                        // Entirely beside the canvas: never visible.
                        if r.x1 <= 0 || r.x0 >= width_px as i32 {
                            continue;
                        }
                    }
                    if r.y1 > r.y0 && r.x1 > r.x0 {
                        add_area(&mut layers, &mut bands, r);
                    }
                }
            }
            _ => {}
        }
    }
    bands.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(bands.len());
    for (y0, y1) in bands {
        match merged.last_mut() {
            Some(last) if y0 <= last.1 => last.1 = last.1.max(y1),
            _ => merged.push((y0, y1)),
        }
    }
    Some(merged)
}

/// The device-px area a drawing command can touch (anti-aliasing included), or `None`
/// for commands that draw nothing themselves.
fn cmd_device_rect(cmd: &DisplayCommand, ox: f32, oy: f32, s: f32) -> Option<crate::layer::PxRect> {
    let from_rect = |r: &Rect, pad: f32| {
        let x0 = ((r.x() + ox) * s - pad).floor();
        let y0 = ((r.y() + oy) * s - pad).floor();
        let x1 = ((r.x() + r.width() + ox) * s + pad).ceil();
        let y1 = ((r.y() + r.height() + oy) * s + pad).ceil();
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return crate::layer::PxRect { x0: i32::MIN / 4, y0: i32::MIN / 4, x1: i32::MAX / 4, y1: i32::MAX / 4 };
        }
        let c = |v: f32| v.clamp(i32::MIN as f32 / 4.0, i32::MAX as f32 / 4.0) as i32;
        crate::layer::PxRect { x0: c(x0), y0: c(y0), x1: c(x1), y1: c(y1) }
    };
    match cmd {
        DisplayCommand::SolidColor { rect, .. }
        | DisplayCommand::Border { rect, .. }
        | DisplayCommand::RoundedRect { rect, .. }
        | DisplayCommand::RoundedBorder { rect, .. }
        | DisplayCommand::StyledBorder { rect, .. }
        | DisplayCommand::Gradient { rect, .. }
        | DisplayCommand::DrawImage { rect, .. }
        | DisplayCommand::Caret { rect, .. }
        | DisplayCommand::TextSelection { rect, .. }
        | DisplayCommand::BackdropBlur { rect, .. }
        | DisplayCommand::BackdropFilter { rect, .. }
        | DisplayCommand::TiledGradient { rect, .. } => Some(from_rect(rect, 2.0)),
        DisplayCommand::BoxShadow { rect, offset_x, offset_y, blur, spread, inset, .. } => {
            if *inset {
                return Some(from_rect(rect, 2.0));
            }
            let reach = spread.max(0.0) + blur * 2.0 + 1.0;
            let area = Rect::new(
                rect.x() + offset_x.min(0.0) - reach,
                rect.y() + offset_y.min(0.0) - reach,
                rect.width() + offset_x.abs() + 2.0 * reach,
                rect.height() + offset_y.abs() + 2.0 * reach,
            );
            Some(from_rect(&area, 2.0))
        }
        DisplayCommand::Text { text, origin, font_size, letter_spacing, rtl, .. } => {
            let fs = font_size * s;
            let est = text_extent_estimate(text, fs, letter_spacing * s) / s;
            let x0 = if *rtl { origin.x - est } else { origin.x - font_size };
            let r = Rect::new(x0, origin.y - font_size * 0.5, est + (origin.x - x0), font_size * 2.2);
            Some(from_rect(&r, 2.0))
        }
        _ => None,
    }
}

/// Clears the painted part of a finished layer buffer and keeps it for the next layer.
fn recycle_layer_buffer(pool: &mut Vec<Vec<u8>>, mut buf: Vec<u8>, used: crate::layer::PxRect, width: u32) {
    let h = buf.len() / (width as usize * 4).max(1);
    let used = used.intersect(&crate::layer::PxRect::full(width, h as u32));
    let stride = width as usize;
    if !used.is_empty() {
        for y in used.y0 as usize..used.y1 as usize {
            buf[(y * stride + used.x0 as usize) * 4..(y * stride + used.x1 as usize) * 4].fill(0);
        }
    }
    if pool.len() < 8 {
        pool.push(buf);
    }
}

/// Straight-alpha source-over of `color` onto one RGBA pixel.
#[inline]
fn over_straight(chunk: &mut [u8; 4], color: Rgba) {
    let src_a = color.a as f32 / 255.0;
    let dst_a = chunk[3] as f32 / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return;
    }
    let inv = 1.0 - src_a;
    chunk[0] = round_u8((color.r as f32 * src_a + chunk[0] as f32 * dst_a * inv) / out_a);
    chunk[1] = round_u8((color.g as f32 * src_a + chunk[1] as f32 * dst_a * inv) / out_a);
    chunk[2] = round_u8((color.b as f32 * src_a + chunk[2] as f32 * dst_a * inv) / out_a);
    chunk[3] = round_u8(out_a * 255.0);
}

#[cfg(test)]
mod rounded_run_tests {
    //! The run-based fills inside rounded clips must paint exactly what the per-pixel
    //! path (`put_pixel` on every pixel) paints.
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn f(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (self.next() % 10_000) as f32 / 10_000.0 * (hi - lo)
        }
    }

    fn random_radii(rng: &mut Rng, w: f32, h: f32) -> nirvana_core::Radii {
        let mut r = [(0.0, 0.0); 4];
        let uniform = rng.next().is_multiple_of(3);
        let u = rng.f(0.0, w.min(h));
        for c in &mut r {
            *c = if uniform {
                (u, u)
            } else if rng.next().is_multiple_of(4) {
                (0.0, 0.0)
            } else {
                // Unequal and sometimes oversized radii (inner edges are not fitted).
                (rng.f(0.0, w * 0.8), rng.f(0.0, h * 0.8))
            };
        }
        nirvana_core::Radii(r)
    }

    fn setup(rng: &mut Rng, a: &mut Canvas, b: &mut Canvas) {
        let bg = Rgba::new(rng.next() as u8, rng.next() as u8, rng.next() as u8, if rng.next().is_multiple_of(3) { 120 } else { 255 });
        for c in [&mut *a, &mut *b] {
            for px in c.pixels.chunks_mut(4) {
                px.copy_from_slice(&[bg.r, bg.g, bg.b, bg.a]);
            }
        }
        for _ in 0..1 + rng.next() % 2 {
            let (x, y) = (rng.f(-20.0, 150.0), rng.f(-20.0, 110.0));
            let (w, h) = (rng.f(1.0, 140.0), rng.f(1.0, 100.0));
            let rect = Rect::new(x, y, w, h);
            let radii = random_radii(rng, w, h);
            a.push_rounded_clip(rect, radii);
            b.push_rounded_clip(rect, radii);
        }
    }

    #[test]
    fn fill_rect_in_rounded_clips_matches_per_pixel_fill() {
        let mut rng = Rng(0x5eed_1234_abcd_0001);
        for case in 0..400 {
            let mut a = Canvas::new(160, 120);
            let mut b = Canvas::new(160, 120);
            setup(&mut rng, &mut a, &mut b);
            let rect = Rect::new(rng.f(-30.0, 150.0), rng.f(-30.0, 110.0), rng.f(0.5, 170.0), rng.f(0.5, 130.0));
            let alpha = [255u8, 255, 200, 64, 1][(rng.next() % 5) as usize];
            let color = Rgba::new(rng.next() as u8, rng.next() as u8, rng.next() as u8, alpha);
            a.fill_rect(rect, color);
            // Reference: every pixel through `put_pixel`, as before.
            let x0 = (rect.x().floor() as i64).clamp(0, 160) as u32;
            let y0 = (rect.y().floor() as i64).clamp(0, 120) as u32;
            let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(0, 160) as u32;
            let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(0, 120) as u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    b.put_pixel(x, y, color);
                }
            }
            assert!(a.pixels == b.pixels, "case {case}: fill differs");
        }
    }

    #[test]
    fn cached_row_runs_match_the_exact_rounded_test() {
        let mut rng = Rng(0x5eed_1234_abcd_0003);
        let mut c = Canvas::new(160, 120);
        for step in 0..300 {
            match rng.next() % 4 {
                0 | 1 => {
                    let (x, y) = (rng.f(-20.0, 150.0), rng.f(-20.0, 110.0));
                    let (w, h) = (rng.f(1.0, 140.0), rng.f(1.0, 100.0));
                    let radii = random_radii(&mut rng, w, h);
                    c.push_rounded_clip(Rect::new(x, y, w, h), radii);
                }
                2 => c.push_clip(Rect::new(rng.f(0.0, 80.0), rng.f(0.0, 60.0), rng.f(10.0, 160.0), rng.f(10.0, 120.0))),
                _ => c.pop_clip(),
            }
            for _ in 0..200 {
                let (x, y) = ((rng.next() % 160) as u32, (rng.next() % 120) as u32);
                assert_eq!(
                    c.inside_rounded_clips_cached(x, y),
                    c.pixel_inside_rounded_clips(x, y),
                    "step {step} at ({x}, {y})"
                );
            }
        }
    }

    /// The rounded-border loop as it was before the straight middle of each row was
    /// filled as a run: every pixel's coverage worked out on its own.
    fn reference_rounded_borders(c: &mut Canvas, rect: Rect, radius: nirvana_core::Radii, widths: EdgeSizes, color: Rgba) {
        let outer = radius.fit_uniform(rect.width(), rect.height());
        let inner_rect = Rect::new(
            rect.x() + widths.left,
            rect.y() + widths.top,
            (rect.width() - widths.left - widths.right).max(0.0),
            (rect.height() - widths.top - widths.bottom).max(0.0),
        );
        let inner = outer.inset(widths.top, widths.right, widths.bottom, widths.left);
        let has_inner = inner_rect.width() > 0.0 && inner_rect.height() > 0.0;
        let (cx0, cy0, cx1, cy1) = c.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(cx0 as i64, cx1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(cy0 as i64, cy1 as i64) as u32;
        let cov_of = |r: Rect, radii: &nirvana_core::Radii, px: f32, py: f32| {
            crate::shadow::rounded_rect_coverage_radii(r.x(), r.y(), r.x() + r.width(), r.y() + r.height(), radii, px, py)
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let outer_cov = cov_of(rect, &outer, px, py);
                if outer_cov > 0.0 {
                    let inner_cov = if has_inner { cov_of(inner_rect, &inner, px, py) } else { 0.0 };
                    let eff_a = round_u8(color.a as f32 * (outer_cov - inner_cov).clamp(0.0, 1.0));
                    if eff_a > 0 {
                        c.put_pixel(x, y, Rgba::new(color.r, color.g, color.b, eff_a));
                    }
                }
            }
        }
    }

    #[test]
    fn rounded_borders_match_per_pixel_coverage() {
        let mut rng = Rng(0x5eed_1234_abcd_0004);
        for case in 0..400 {
            let mut a = Canvas::new(160, 120);
            let mut b = Canvas::new(160, 120);
            if rng.next().is_multiple_of(2) {
                setup(&mut rng, &mut a, &mut b);
            }
            let (w, h) = (rng.f(2.0, 170.0), rng.f(2.0, 130.0));
            let rect = Rect::new(rng.f(-30.0, 150.0), rng.f(-30.0, 110.0), w, h);
            let radii = random_radii(&mut rng, w, h);
            let side = |rng: &mut Rng| if rng.next().is_multiple_of(5) { 0.0 } else { rng.f(0.3, 12.0) };
            let widths = EdgeSizes { top: side(&mut rng), right: side(&mut rng), bottom: side(&mut rng), left: side(&mut rng) };
            let alpha = [255u8, 255, 180, 40][(rng.next() % 4) as usize];
            let color = Rgba::new(rng.next() as u8, rng.next() as u8, rng.next() as u8, alpha);
            a.draw_rounded_borders(rect, radii, widths, color);
            if radii.fit_uniform(w, h).max_radius() <= 1.0 {
                continue;
            }
            reference_rounded_borders(&mut b, rect, radii, widths, color);
            assert!(a.pixels == b.pixels, "case {case}: border differs");
        }
    }

    /// `draw_image` as it was before its row loop worked over slices (round 8).
    fn reference_draw_image(c: &mut Canvas, rect: Rect, image: &crate::image::DecodedImage) {
        if image.width == 0
            || image.height == 0
            || !rect.x().is_finite()
            || !rect.y().is_finite()
            || !rect.width().is_finite()
            || !rect.height().is_finite()
            || rect.width() <= 0.0
            || rect.height() <= 0.0
        {
            return;
        }

        let expected_bytes = (image.width as usize) * (image.height as usize) * 4;
        if image.rgba_pixels.len() < expected_bytes {
            return;
        }

        let (clip_x0, clip_y0, clip_x1, clip_y1) = c.active_clip();
        let x0 = (rect.x().floor() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y0 = (rect.y().floor() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(clip_x0 as i64, clip_x1 as i64) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(clip_y0 as i64, clip_y1 as i64) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let inv_w = (image.width as f32) / rect.width();
        let inv_h = (image.height as f32) / rect.height();
        let max_sx = image.width - 1;
        let max_sy = image.height - 1;
        let dst_stride = c.width as usize * 4;
        let src_stride = image.width as usize * 4;

        // Smooth fixed-point bilinear resampling for crisp photos, icons, and thumbnails
        let span_w = (x1 - x0) as usize;
        let mut sx_samples: Vec<(usize, usize, u32)> = Vec::with_capacity(span_w);
        for cx in x0..x1 {
            let fx_f = (((cx as f32 + 0.5 - rect.x()) * inv_w) - 0.5).clamp(0.0, max_sx as f32);
            let x_lo = fx_f.floor() as u32;
            let x_hi = (x_lo + 1).min(max_sx);
            let wx = ((fx_f - x_lo as f32) * 256.0).round() as u32;
            sx_samples.push(((x_lo as usize) * 4, (x_hi as usize) * 4, wx));
        }

        // Rounded clips (`overflow: hidden` + `border-radius`, round avatars) apply to
        // images too, not only to fills.
        let has_rounded = c.rounded_clip_stack.iter().any(Option::is_some);
        let src = &image.rgba_pixels;
        for cy in y0..y1 {
            let fy_f = (((cy as f32 + 0.5 - rect.y()) * inv_h) - 0.5).clamp(0.0, max_sy as f32);
            let y_lo = fy_f.floor() as u32;
            let y_hi = (y_lo + 1).min(max_sy);
            let wy = ((fy_f - y_lo as f32) * 256.0).round() as u32;
            let inv_wy = 256 - wy;
            let row0 = (y_lo as usize) * src_stride;
            let row1 = (y_hi as usize) * src_stride;
            let dst_row = (cy as usize) * dst_stride + (x0 as usize) * 4;
            // Row pixels `[sure_a, sure_b)` are inside every rounded clip; only the others
            // need the per-pixel test.
            let (sure_a, sure_b) = if has_rounded {
                c.rounded_clip_row_interior(cy, x0, x1)
            } else {
                (x0, x1)
            };

            for (i, &(x0_off, x1_off, wx)) in sx_samples.iter().enumerate() {
                let px = x0 + i as u32;
                if has_rounded
                    && (px < sure_a || px >= sure_b)
                    && !c.pixel_inside_rounded_clips(px, cy)
                {
                    continue;
                }
                let inv_wx = 256 - wx;
                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;
                let i00 = row0 + x0_off;
                let i10 = row0 + x1_off;
                let i01 = row1 + x0_off;
                let i11 = row1 + x1_off;
                let a = ((src[i00 + 3] as u32 * w00 + src[i10 + 3] as u32 * w10 + src[i01 + 3] as u32 * w01 + src[i11 + 3] as u32 * w11 + 32768) >> 16) as u8;
                if a == 0 { continue; }
                let r = ((src[i00] as u32 * w00 + src[i10] as u32 * w10 + src[i01] as u32 * w01 + src[i11] as u32 * w11 + 32768) >> 16) as u8;
                let g = ((src[i00 + 1] as u32 * w00 + src[i10 + 1] as u32 * w10 + src[i01 + 1] as u32 * w01 + src[i11 + 1] as u32 * w11 + 32768) >> 16) as u8;
                let b = ((src[i00 + 2] as u32 * w00 + src[i10 + 2] as u32 * w10 + src[i01 + 2] as u32 * w01 + src[i11 + 2] as u32 * w11 + 32768) >> 16) as u8;
                let d_idx = dst_row + i * 4;
                if a == 255 {
                    c.pixels[d_idx] = r;
                    c.pixels[d_idx + 1] = g;
                    c.pixels[d_idx + 2] = b;
                    c.pixels[d_idx + 3] = 255;
                } else if c.pixels[d_idx + 3] == 255 {
                    let au = a as u32;
                    let inv_a = 255 - au;
                    let br = r as u32 * au + c.pixels[d_idx] as u32 * inv_a + 128;
                    let bg = g as u32 * au + c.pixels[d_idx + 1] as u32 * inv_a + 128;
                    let bb = b as u32 * au + c.pixels[d_idx + 2] as u32 * inv_a + 128;
                    c.pixels[d_idx] = ((br + (br >> 8)) >> 8) as u8;
                    c.pixels[d_idx + 1] = ((bg + (bg >> 8)) >> 8) as u8;
                    c.pixels[d_idx + 2] = ((bb + (bb >> 8)) >> 8) as u8;
                } else {
                    c.put_pixel(x0 + i as u32, cy, Rgba::new(r, g, b, a));
                }
            }
        }
    }

    #[test]
    fn draw_image_matches_the_per_pixel_reference() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..300 {
            let (iw, ih) = (1 + (rng.next() % 40) as u32, 1 + (rng.next() % 40) as u32);
            let translucent = case % 3 == 0;
            let px: Vec<u8> = (0..iw * ih * 4)
                .map(|k| if k % 4 == 3 && !translucent { 255 } else { (rng.next() % 256) as u8 })
                .collect();
            let img = crate::image::DecodedImage::new(iw, ih, px);
            let mut a = Canvas::new(90, 70);
            let mut b = Canvas::new(90, 70);
            // Opaque, nearly opaque, translucent and transparent canvases (the last three
            // take the full source-over blend).
            let bg_alpha = [255, 255, 252, 120, 0][case % 5];
            a.clear_with_color(Rgba::new(20, 40, 60, bg_alpha));
            b.clear_with_color(Rgba::new(20, 40, 60, bg_alpha));
            if case % 2 == 0 {
                setup(&mut rng, &mut a, &mut b);
            }
            if case % 7 == 0 {
                let clip = Rect::new(rng.f(0.0, 40.0), rng.f(0.0, 30.0), rng.f(5.0, 60.0), rng.f(5.0, 50.0));
                a.push_clip(clip);
                b.push_clip(clip);
            }
            let rect = Rect::new(rng.f(-20.0, 70.0), rng.f(-20.0, 50.0), rng.f(0.5, 90.0), rng.f(0.5, 70.0));
            a.draw_image(rect, &img);
            reference_draw_image(&mut b, rect, &img);
            assert!(a.pixels == b.pixels, "case {case}: {rect:?} over a {iw}x{ih} image");
        }
    }

    #[test]
    fn draw_image_in_rounded_clips_matches_per_pixel_test() {
        let mut rng = Rng(0x5eed_1234_abcd_0002);
        for case in 0..200 {
            let mut a = Canvas::new(160, 120);
            let mut b = Canvas::new(160, 120);
            setup(&mut rng, &mut a, &mut b);
            let (iw, ih) = (1 + (rng.next() % 40) as u32, 1 + (rng.next() % 30) as u32);
            let mut px = Vec::with_capacity((iw * ih * 4) as usize);
            for _ in 0..iw * ih {
                let a8 = [255u8, 255, 128, 0][(rng.next() % 4) as usize];
                px.extend_from_slice(&[rng.next() as u8, rng.next() as u8, rng.next() as u8, a8]);
            }
            let img = crate::image::DecodedImage::new(iw, ih, px);
            let rect = Rect::new(rng.f(-30.0, 150.0), rng.f(-30.0, 110.0), rng.f(1.0, 170.0), rng.f(1.0, 130.0));
            a.draw_image(rect, &img);
            // Reference: the same image drawn with the rounded test on every pixel, by
            // drawing into an unclipped canvas and copying the pixels the clips keep.
            let mut plain = Canvas::new(160, 120);
            plain.pixels.copy_from_slice(&b.pixels);
            plain.draw_image(rect, &img);
            for y in 0..120u32 {
                for x in 0..160u32 {
                    let inside_rect = b.clip_stack.last().is_none_or(|&(cx0, cy0, cx1, cy1)| x >= cx0 && x < cx1 && y >= cy0 && y < cy1);
                    if inside_rect && b.pixel_inside_rounded_clips(x, y) {
                        let i = ((y * 160 + x) * 4) as usize;
                        b.pixels[i..i + 4].copy_from_slice(&plain.pixels[i..i + 4]);
                    }
                }
            }
            assert!(a.pixels == b.pixels, "case {case}: image differs");
        }
    }
}
