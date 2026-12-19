//! W3C Filter Effects Level 1 RGBA8 Image Filter Pipeline & CSS `filter` Chain Parser (`#![forbid(unsafe_code)]`).
//!
//! Implements all CSS Filter Effects shorthand functions and core SVG filter primitives on RGBA8 buffers:
//! - **CSS Shorthand Filters**: `brightness()`, `contrast()`, `grayscale()`, `sepia()`, `saturate()`,
//!   `hue-rotate()`, `invert()`, `opacity()`, `blur()`, `drop-shadow()`
//! - **SVG Filter Primitives**:
//!   - `feColorMatrix` (full 5x4 color matrix, `saturate`, `hueRotate`, `luminanceToAlpha`)
//!   - `feConvolveMatrix` (arbitrary `N x M` kernel, divisor, bias, target_x/y, `Duplicate`/`Wrap`/`None` edge modes, `preserveAlpha`)
//!   - `feMorphology` (`erode` / `dilate` via O(W·H) separable monotonic-deque sliding min/max)
//!   - `feComponentTransfer` (`identity`, `table`, `discrete`, `linear`, `gamma` via precomputed 256-entry LUTs)
//! - **Color Matrix Fusion**: automatically fuses adjacent color-matrix filters (`brightness`, `contrast`,
//!   `grayscale`, `sepia`, `saturate`, `hue-rotate`, `invert`, `opacity`, `feColorMatrix`) via 5x5
//!   homogeneous matrix multiplication into a single pass!
//! - **CSS `filter` Chain Parser**: parses full CSS `filter` strings (`px`/`em`/`rem`, `%`, `deg`/`rad`/`grad`/`turn`,
//!   `#hex`/`rgb()`/`rgba()`/named colors).
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::fmt;

// ─────────────────────────────────────────────────────────────────────────────
// 1. RGBA8 Image Buffer
// ─────────────────────────────────────────────────────────────────────────────

/// Owned straight-alpha RGBA8 pixel buffer (`width * height * 4` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaBuffer {
    /// Creates a zeroed RGBA8 buffer of `width x height`.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; (width as usize).saturating_mul(height as usize).saturating_mul(4)],
        }
    }

    /// Creates a solid-color RGBA8 buffer.
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut pixels = Vec::with_capacity(count * 4);
        for _ in 0..count {
            pixels.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Wraps an existing RGBA8 byte buffer (truncates or pads with zeros if mismatched).
    pub fn from_vec(width: u32, height: u32, mut pixels: Vec<u8>) -> Self {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        pixels.resize(expected, 0);
        Self {
            width,
            height,
            pixels,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.pixels.is_empty()
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[off],
            self.pixels[off + 1],
            self.pixels[off + 2],
            self.pixels[off + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        let off = ((y * self.width + x) * 4) as usize;
        self.pixels[off..off + 4].copy_from_slice(&rgba);
    }

    #[inline]
    fn get_pixel_clamped(&self, x: i32, y: i32) -> [u8; 4] {
        let cx = x.clamp(0, self.width as i32 - 1) as u32;
        let cy = y.clamp(0, self.height as i32 - 1) as u32;
        self.get_pixel(cx, cy)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. 5x4 Color Matrix (`feColorMatrix` & Fused CSS Color Shorthands)
// ─────────────────────────────────────────────────────────────────────────────

/// Row-major 5x4 W3C SVG/CSS color transformation matrix:
/// ```text
/// | R' |   | m[0]  m[1]  m[2]  m[3]  m[4]  |   | R |
/// | G' |   | m[5]  m[6]  m[7]  m[8]  m[9]  |   | G |
/// | B' | = | m[10] m[11] m[12] m[13] m[14] | * | B |
/// | A' |   | m[15] m[16] m[17] m[18] m[19] |   | A |
/// | 1  |   |  0     0     0     0     1    |   | 1 |
/// ```
/// where R, G, B, A are normalized in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix5x4 {
    pub m: [f32; 20],
}

impl ColorMatrix5x4 {
    pub const fn identity() -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, 0.0, // R
                0.0, 1.0, 0.0, 0.0, 0.0, // G
                0.0, 0.0, 1.0, 0.0, 0.0, // B
                0.0, 0.0, 0.0, 1.0, 0.0, // A
            ],
        }
    }

    /// CSS `brightness(amount)` (W3C Filter Effects §10.1): linear RGB scale by `amount >= 0`.
    pub fn brightness(amount: f32) -> Self {
        let s = amount.max(0.0);
        Self {
            m: [
                s, 0.0, 0.0, 0.0, 0.0,
                0.0, s, 0.0, 0.0, 0.0,
                0.0, 0.0, s, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `contrast(amount)` (W3C Filter Effects §10.2): `c' = amount * c + 0.5 * (1 - amount)`.
    pub fn contrast(amount: f32) -> Self {
        let c = amount.max(0.0);
        let t = 0.5 * (1.0 - c);
        Self {
            m: [
                c, 0.0, 0.0, 0.0, t,
                0.0, c, 0.0, 0.0, t,
                0.0, 0.0, c, 0.0, t,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `grayscale(amount)` (W3C Filter Effects §10.4, BT.709 luminance weights).
    pub fn grayscale(amount: f32) -> Self {
        let a = amount.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        Self {
            m: [
                0.2126 + 0.7874 * inv, 0.7152 - 0.7152 * inv, 0.0722 - 0.0722 * inv, 0.0, 0.0,
                0.2126 - 0.2126 * inv, 0.7152 + 0.2848 * inv, 0.0722 - 0.0722 * inv, 0.0, 0.0,
                0.2126 - 0.2126 * inv, 0.7152 - 0.7152 * inv, 0.0722 + 0.9278 * inv, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `sepia(amount)` (W3C Filter Effects §10.9 exact matrix).
    pub fn sepia(amount: f32) -> Self {
        let a = amount.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        Self {
            m: [
                0.393 + 0.607 * inv, 0.769 - 0.769 * inv, 0.189 - 0.189 * inv, 0.0, 0.0,
                0.349 - 0.349 * inv, 0.686 + 0.314 * inv, 0.168 - 0.168 * inv, 0.0, 0.0,
                0.272 - 0.272 * inv, 0.534 - 0.534 * inv, 0.131 + 0.869 * inv, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `saturate(amount)` / SVG `feColorMatrix type="saturate"` (W3C Filter Effects §10.8).
    pub fn saturate(amount: f32) -> Self {
        let s = amount.max(0.0);
        Self {
            m: [
                0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `hue-rotate(angle_deg)` / SVG `feColorMatrix type="hueRotate"` (W3C Filter Effects §10.5).
    pub fn hue_rotate(angle_deg: f32) -> Self {
        let rad = angle_deg * (PI / 180.0);
        let cos = rad.cos();
        let sin = rad.sin();
        Self {
            m: [
                0.213 + cos * 0.787 - sin * 0.213,
                0.715 - cos * 0.715 - sin * 0.715,
                0.072 - cos * 0.072 + sin * 0.928,
                0.0,
                0.0,
                0.213 - cos * 0.213 + sin * 0.143,
                0.715 + cos * 0.285 + sin * 0.140,
                0.072 - cos * 0.072 - sin * 0.283,
                0.0,
                0.0,
                0.213 - cos * 0.213 - sin * 0.787,
                0.715 - cos * 0.715 + sin * 0.715,
                0.072 + cos * 0.928 + sin * 0.072,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// CSS `invert(amount)` (W3C Filter Effects §10.6): linear interpolation between `c` and `1 - c`.
    pub fn invert(amount: f32) -> Self {
        let a = amount.clamp(0.0, 1.0);
        let s = 1.0 - 2.0 * a;
        Self {
            m: [
                s, 0.0, 0.0, 0.0, a,
                0.0, s, 0.0, 0.0, a,
                0.0, 0.0, s, 0.0, a,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// CSS `opacity(amount)` (W3C Filter Effects §10.7): scales alpha channel by `amount in [0, 1]`.
    pub fn opacity(amount: f32) -> Self {
        let a = amount.clamp(0.0, 1.0);
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 0.0, a, 0.0,
            ],
        }
    }

    /// SVG `feColorMatrix type="luminanceToAlpha"`.
    pub const fn luminance_to_alpha() -> Self {
        Self {
            m: [
                0.0, 0.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 0.0, 0.0,
                0.2125, 0.7154, 0.0721, 0.0, 0.0,
            ],
        }
    }

    /// Composes two 5x4 color matrices: applying `self` first, then `next` (`next * self` in 5x5 homogeneous space).
    pub fn then(&self, next: &Self) -> Self {
        let mut out = [0.0f32; 20];
        for row in 0..4 {
            let nr = row * 5;
            for col in 0..4 {
                out[nr + col] = next.m[nr] * self.m[col]
                    + next.m[nr + 1] * self.m[5 + col]
                    + next.m[nr + 2] * self.m[10 + col]
                    + next.m[nr + 3] * self.m[15 + col];
            }
            out[nr + 4] = next.m[nr] * self.m[4]
                + next.m[nr + 1] * self.m[9]
                + next.m[nr + 2] * self.m[14]
                + next.m[nr + 3] * self.m[19]
                + next.m[nr + 4];
        }
        Self { m: out }
    }

    /// Applies this 5x4 color matrix to an `RgbaBuffer` in-place.
    pub fn apply(&self, buf: &mut RgbaBuffer) {
        let m = &self.m;
        const INV255: f32 = 1.0 / 255.0;
        for px in buf.pixels.as_chunks_mut::<4>().0.iter_mut() {
            let r = px[0] as f32 * INV255;
            let g = px[1] as f32 * INV255;
            let b = px[2] as f32 * INV255;
            let a = px[3] as f32 * INV255;

            let nr = m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4];
            let ng = m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9];
            let nb = m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14];
            let na = m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19];

            px[0] = (nr.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            px[1] = (ng.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            px[2] = (nb.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            px[3] = (na.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

/// SVG `feColorMatrix` primitive configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FeColorMatrix {
    Matrix([f32; 20]),
    Saturate(f32),
    HueRotate(f32),
    LuminanceToAlpha,
}

impl FeColorMatrix {
    pub fn to_matrix(&self) -> ColorMatrix5x4 {
        match *self {
            Self::Matrix(m) => ColorMatrix5x4 { m },
            Self::Saturate(s) => ColorMatrix5x4::saturate(s),
            Self::HueRotate(deg) => ColorMatrix5x4::hue_rotate(deg),
            Self::LuminanceToAlpha => ColorMatrix5x4::luminance_to_alpha(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Separable Gaussian Blur & Drop-Shadow
// ─────────────────────────────────────────────────────────────────────────────

/// Builds a normalized 1D discrete Gaussian kernel for standard deviation `sigma`.
pub fn build_gaussian_kernel_1d(sigma: f32) -> Vec<f32> {
    if sigma <= 0.05 || !sigma.is_finite() {
        return vec![1.0];
    }
    let radius = (sigma * 3.0).ceil().clamp(1.0, 128.0) as i32;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut weights = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut sum = 0.0f32;
    for i in -radius..=radius {
        let w = (-(i * i) as f32 * inv_2s2).exp();
        weights.push(w);
        sum += w;
    }
    let inv_sum = 1.0 / sum;
    for w in &mut weights {
        *w *= inv_sum;
    }
    weights
}

/// Applies a true separable 2-pass premultiplied-alpha Gaussian blur (`blur(sigma_x, sigma_y)`)
/// in-place on `buf`. Premultiplying RGB by alpha before blurring prevents dark fringing around
/// transparent edges per W3C Filter Effects Level 1.
pub fn apply_gaussian_blur(buf: &mut RgbaBuffer, sigma_x: f32, sigma_y: f32) {
    if buf.is_empty() || (sigma_x <= 0.05 && sigma_y <= 0.05) {
        return;
    }
    let w = buf.width as usize;
    let h = buf.height as usize;

    // Convert to premultiplied f32 RGBA
    let mut cur = vec![0.0f32; w * h * 4];
    for i in 0..(w * h) {
        let s = i * 4;
        let a = buf.pixels[s + 3] as f32 / 255.0;
        cur[s] = (buf.pixels[s] as f32 / 255.0) * a;
        cur[s + 1] = (buf.pixels[s + 1] as f32 / 255.0) * a;
        cur[s + 2] = (buf.pixels[s + 2] as f32 / 255.0) * a;
        cur[s + 3] = a;
    }

    let mut tmp = vec![0.0f32; w * h * 4];

    // Horizontal pass
    if sigma_x > 0.05 {
        let kx = build_gaussian_kernel_1d(sigma_x);
        let rad = (kx.len() / 2) as i32;
        for y in 0..h {
            let row = y * w * 4;
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for (ki, &kw) in kx.iter().enumerate() {
                    let sx = (x as i32 + ki as i32 - rad).clamp(0, w as i32 - 1) as usize;
                    let off = row + sx * 4;
                    acc[0] += cur[off] * kw;
                    acc[1] += cur[off + 1] * kw;
                    acc[2] += cur[off + 2] * kw;
                    acc[3] += cur[off + 3] * kw;
                }
                let dst = row + x * 4;
                tmp[dst..dst + 4].copy_from_slice(&acc);
            }
        }
        std::mem::swap(&mut cur, &mut tmp);
    }

    // Vertical pass
    if sigma_y > 0.05 {
        let ky = build_gaussian_kernel_1d(sigma_y);
        let rad = (ky.len() / 2) as i32;
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for (ki, &kw) in ky.iter().enumerate() {
                    let sy = (y as i32 + ki as i32 - rad).clamp(0, h as i32 - 1) as usize;
                    let off = (sy * w + x) * 4;
                    acc[0] += cur[off] * kw;
                    acc[1] += cur[off + 1] * kw;
                    acc[2] += cur[off + 2] * kw;
                    acc[3] += cur[off + 3] * kw;
                }
                let dst = (y * w + x) * 4;
                tmp[dst..dst + 4].copy_from_slice(&acc);
            }
        }
        std::mem::swap(&mut cur, &mut tmp);
    }

    // Un-premultiply back to straight RGBA8
    for i in 0..(w * h) {
        let d = i * 4;
        let a = cur[d + 3].clamp(0.0, 1.0);
        let (r, g, b) = if a > 1e-6 {
            (
                (cur[d] / a).clamp(0.0, 1.0),
                (cur[d + 1] / a).clamp(0.0, 1.0),
                (cur[d + 2] / a).clamp(0.0, 1.0),
            )
        } else {
            (0.0, 0.0, 0.0)
        };
        buf.pixels[d] = (r * 255.0 + 0.5) as u8;
        buf.pixels[d + 1] = (g * 255.0 + 0.5) as u8;
        buf.pixels[d + 2] = (b * 255.0 + 0.5) as u8;
        buf.pixels[d + 3] = (a * 255.0 + 0.5) as u8;
    }
}

/// Applies CSS `drop-shadow(offset_x, offset_y, blur_radius, color)` to `buf` in-place:
/// 1. Extracts the source alpha mask and shifts it by `(offset_x, offset_y)`.
/// 2. Blurs the shadow mask with Gaussian `sigma = blur_radius`.
/// 3. Tints the blurred mask with `color`.
/// 4. Composites the original `buf` over the shadow (`source-over`).
pub fn apply_drop_shadow(
    buf: &mut RgbaBuffer,
    offset_x: f32,
    offset_y: f32,
    blur_radius: f32,
    color: [u8; 4],
) {
    if buf.is_empty() {
        return;
    }
    let w = buf.width;
    let h = buf.height;
    let ox = offset_x.round() as i32;
    let oy = offset_y.round() as i32;

    // 1. Build shifted shadow alpha buffer (stored in alpha channel, color RGB pre-filled).
    let mut shadow = RgbaBuffer::new(w, h);
    let col_a = color[3] as f32 / 255.0;
    for y in 0..h {
        let src_y = y as i32 - oy;
        if src_y < 0 || src_y >= h as i32 {
            continue;
        }
        for x in 0..w {
            let src_x = x as i32 - ox;
            if src_x < 0 || src_x >= w as i32 {
                continue;
            }
            let src_a = buf.get_pixel(src_x as u32, src_y as u32)[3] as f32 / 255.0;
            let sh_a = (src_a * col_a * 255.0 + 0.5) as u8;
            shadow.set_pixel(x, y, [color[0], color[1], color[2], sh_a]);
        }
    }

    // 2. Blur shadow buffer
    if blur_radius > 0.05 {
        apply_gaussian_blur(&mut shadow, blur_radius, blur_radius);
    }

    // 3. Composite original `buf` OVER `shadow` (Porter-Duff source-over in straight alpha).
    for i in 0..((w * h) as usize) {
        let off = i * 4;
        let sa = buf.pixels[off + 3] as f32 / 255.0;
        let da = shadow.pixels[off + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 1e-6 {
            buf.pixels[off..off + 4].copy_from_slice(&[0, 0, 0, 0]);
        } else {
            let inv_oa = 1.0 / out_a;
            for c in 0..3 {
                let sc = buf.pixels[off + c] as f32 / 255.0;
                let dc = shadow.pixels[off + c] as f32 / 255.0;
                let oc = (sc * sa + dc * da * (1.0 - sa)) * inv_oa;
                buf.pixels[off + c] = (oc.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            buf.pixels[off + 3] = (out_a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. SVG `feConvolveMatrix` (Arbitrary N x M Kernel)
// ─────────────────────────────────────────────────────────────────────────────

/// Boundary handling mode for `feConvolveMatrix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeMode {
    /// Clamp out-of-bounds coordinates to the nearest edge pixel.
    Duplicate,
    /// Wrap coordinates modulo image width/height.
    Wrap,
    /// Treat out-of-bounds pixels as transparent black `(0, 0, 0, 0)`.
    None,
}

/// SVG `feConvolveMatrix` configuration (W3C Filter Effects §9.10).
#[derive(Debug, Clone, PartialEq)]
pub struct FeConvolveMatrix {
    pub order_x: u32,
    pub order_y: u32,
    /// Row-major `order_x * order_y` kernel weights.
    pub kernel: Vec<f32>,
    /// Optional divisor (defaults to sum of kernel weights, or 1.0 if sum == 0).
    pub divisor: Option<f32>,
    /// Bias added after division (normalized `[0, 1]` range).
    pub bias: f32,
    /// Kernel anchor X (defaults to `order_x / 2`).
    pub target_x: Option<u32>,
    /// Kernel anchor Y (defaults to `order_y / 2`).
    pub target_y: Option<u32>,
    pub edge_mode: EdgeMode,
    /// If `true`, alpha channel is copied unchanged from source; otherwise convolved too.
    pub preserve_alpha: bool,
}

impl FeConvolveMatrix {
    /// Applies this `N x M` convolution kernel to `buf` in-place.
    pub fn apply(&self, buf: &mut RgbaBuffer) {
        if buf.is_empty()
            || self.order_x == 0
            || self.order_y == 0
            || self.kernel.len() < (self.order_x * self.order_y) as usize
        {
            return;
        }
        let w = buf.width as i32;
        let h = buf.height as i32;
        let ox = self.order_x as i32;
        let oy = self.order_y as i32;
        let tx = self.target_x.unwrap_or(self.order_x / 2).min(self.order_x - 1) as i32;
        let ty = self.target_y.unwrap_or(self.order_y / 2).min(self.order_y - 1) as i32;

        let div = match self.divisor {
            Some(d) if d.abs() > 1e-7 => d,
            _ => {
                let s: f32 = self.kernel[..(self.order_x * self.order_y) as usize]
                    .iter()
                    .sum();
                if s.abs() > 1e-7 { s } else { 1.0 }
            }
        };
        let inv_div = 1.0 / div;
        let src = buf.clone();

        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for ky in 0..oy {
                    let sy = y + ky - ty;
                    for kx in 0..ox {
                        let sx = x + kx - tx;
                        let kw = self.kernel[(ky * ox + kx) as usize];
                        let px = match self.edge_mode {
                            EdgeMode::Duplicate => src.get_pixel_clamped(sx, sy),
                            EdgeMode::Wrap => {
                                let wx = sx.rem_euclid(w) as u32;
                                let wy = sy.rem_euclid(h) as u32;
                                src.get_pixel(wx, wy)
                            }
                            EdgeMode::None => {
                                if sx < 0 || sx >= w || sy < 0 || sy >= h {
                                    [0, 0, 0, 0]
                                } else {
                                    src.get_pixel(sx as u32, sy as u32)
                                }
                            }
                        };
                        acc[0] += (px[0] as f32 / 255.0) * kw;
                        acc[1] += (px[1] as f32 / 255.0) * kw;
                        acc[2] += (px[2] as f32 / 255.0) * kw;
                        if !self.preserve_alpha {
                            acc[3] += (px[3] as f32 / 255.0) * kw;
                        }
                    }
                }
                let r = ((acc[0] * inv_div + self.bias).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let g = ((acc[1] * inv_div + self.bias).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let b = ((acc[2] * inv_div + self.bias).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let a = if self.preserve_alpha {
                    src.get_pixel(x as u32, y as u32)[3]
                } else {
                    ((acc[3] * inv_div + self.bias).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                };
                buf.set_pixel(x as u32, y as u32, [r, g, b, a]);
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. SVG `feMorphology` (Erode / Dilate via Separable Monotonic Deque O(W·H))
// ─────────────────────────────────────────────────────────────────────────────

/// Morphological operator for `feMorphology`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MorphologyOp {
    /// Minimum over the `(2*rx+1) x (2*ry+1)` neighborhood.
    Erode,
    /// Maximum over the `(2*rx+1) x (2*ry+1)` neighborhood.
    Dilate,
}

/// SVG `feMorphology` primitive (W3C Filter Effects §9.19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeMorphology {
    pub op: MorphologyOp,
    pub radius_x: u32,
    pub radius_y: u32,
}

impl FeMorphology {
    /// Applies morphological erosion or dilation in O(W·H) time using a separable
    /// 2-pass monotonic deque sliding-window min/max algorithm.
    pub fn apply(&self, buf: &mut RgbaBuffer) {
        if buf.is_empty() || (self.radius_x == 0 && self.radius_y == 0) {
            return;
        }
        let w = buf.width as usize;
        let h = buf.height as usize;
        let is_dilate = self.op == MorphologyOp::Dilate;

        // Horizontal pass
        if self.radius_x > 0 {
            let rx = self.radius_x as usize;
            let src = buf.pixels.clone();
            let mut deq: VecDeque<(usize, u8)> = VecDeque::with_capacity(rx * 2 + 2);

            for c in 0..4 {
                for y in 0..h {
                    let row_off = y * w * 4;
                    deq.clear();
                    // Seed initial window [0 ..= min(rx, w-1)]
                    let init_end = rx.min(w - 1);
                    for x in 0..=init_end {
                        let v = src[row_off + x * 4 + c];
                        push_monotonic(&mut deq, x, v, is_dilate);
                    }
                    for x in 0..w {
                        if x + rx < w && x + rx > init_end {
                            let nx = x + rx;
                            let v = src[row_off + nx * 4 + c];
                            push_monotonic(&mut deq, nx, v, is_dilate);
                        }
                        while let Some(&(idx, _)) = deq.front() {
                            if idx + rx < x {
                                deq.pop_front();
                            } else {
                                break;
                            }
                        }
                        buf.pixels[row_off + x * 4 + c] = deq.front().unwrap().1;
                    }
                }
            }
        }

        // Vertical pass
        if self.radius_y > 0 {
            let ry = self.radius_y as usize;
            let src = buf.pixels.clone();
            let mut deq: VecDeque<(usize, u8)> = VecDeque::with_capacity(ry * 2 + 2);

            for c in 0..4 {
                for x in 0..w {
                    deq.clear();
                    let init_end = ry.min(h - 1);
                    for y in 0..=init_end {
                        let v = src[(y * w + x) * 4 + c];
                        push_monotonic(&mut deq, y, v, is_dilate);
                    }
                    for y in 0..h {
                        if y + ry < h && y + ry > init_end {
                            let ny = y + ry;
                            let v = src[(ny * w + x) * 4 + c];
                            push_monotonic(&mut deq, ny, v, is_dilate);
                        }
                        while let Some(&(idx, _)) = deq.front() {
                            if idx + ry < y {
                                deq.pop_front();
                            } else {
                                break;
                            }
                        }
                        buf.pixels[(y * w + x) * 4 + c] = deq.front().unwrap().1;
                    }
                }
            }
        }
    }
}

#[inline]
fn push_monotonic(deq: &mut VecDeque<(usize, u8)>, idx: usize, val: u8, is_max: bool) {
    while let Some(&(_, back_v)) = deq.back() {
        let drop = if is_max { back_v <= val } else { back_v >= val };
        if drop {
            deq.pop_back();
        } else {
            break;
        }
    }
    deq.push_back((idx, val));
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. SVG `feComponentTransfer` (Identity / Table / Discrete / Linear / Gamma)
// ─────────────────────────────────────────────────────────────────────────────

/// Per-channel transfer function for `feComponentTransfer` (W3C Filter Effects §9.8).
#[derive(Debug, Clone, PartialEq)]
pub enum TransferFunc {
    Identity,
    /// Piecewise linear interpolation over `values` (`N >= 2`).
    Table(Vec<f32>),
    /// Step function over `values` (`N >= 1`).
    Discrete(Vec<f32>),
    /// `C' = slope * C + intercept`.
    Linear { slope: f32, intercept: f32 },
    /// `C' = amplitude * C^exponent + offset`.
    Gamma {
        amplitude: f32,
        exponent: f32,
        offset: f32,
    },
}

impl TransferFunc {
    /// Evaluates this transfer function at normalized `c in [0.0, 1.0]`.
    pub fn eval(&self, c: f32) -> f32 {
        let x = c.clamp(0.0, 1.0);
        let out = match self {
            Self::Identity => x,
            Self::Table(vals) => {
                if vals.is_empty() {
                    x
                } else if vals.len() == 1 {
                    vals[0]
                } else if x >= 1.0 {
                    *vals.last().unwrap()
                } else {
                    let n = (vals.len() - 1) as f32;
                    let scaled = x * n;
                    let k = (scaled.floor() as usize).min(vals.len() - 2);
                    let frac = scaled - k as f32;
                    vals[k] + frac * (vals[k + 1] - vals[k])
                }
            }
            Self::Discrete(vals) => {
                if vals.is_empty() {
                    x
                } else if x >= 1.0 {
                    *vals.last().unwrap()
                } else {
                    let k = ((x * vals.len() as f32).floor() as usize).min(vals.len() - 1);
                    vals[k]
                }
            }
            Self::Linear { slope, intercept } => slope * x + intercept,
            Self::Gamma {
                amplitude,
                exponent,
                offset,
            } => amplitude * x.powf(*exponent) + offset,
        };
        out.clamp(0.0, 1.0)
    }

    /// Precomputes a 256-entry `u8 -> u8` lookup table.
    pub fn build_lut(&self) -> [u8; 256] {
        let mut lut = [0u8; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            let y = self.eval(i as f32 / 255.0);
            *slot = (y * 255.0 + 0.5) as u8;
        }
        lut
    }
}

/// SVG `feComponentTransfer` primitive with independent R, G, B, A transfer functions.
#[derive(Debug, Clone, PartialEq)]
pub struct FeComponentTransfer {
    pub r: TransferFunc,
    pub g: TransferFunc,
    pub b: TransferFunc,
    pub a: TransferFunc,
}

impl Default for FeComponentTransfer {
    fn default() -> Self {
        Self {
            r: TransferFunc::Identity,
            g: TransferFunc::Identity,
            b: TransferFunc::Identity,
            a: TransferFunc::Identity,
        }
    }
}

impl FeComponentTransfer {
    /// Applies all four channel transfer LUTs to `buf` in-place.
    pub fn apply(&self, buf: &mut RgbaBuffer) {
        let lr = self.r.build_lut();
        let lg = self.g.build_lut();
        let lb = self.b.build_lut();
        let la = self.a.build_lut();
        for px in buf.pixels.as_chunks_mut::<4>().0.iter_mut() {
            px[0] = lr[px[0] as usize];
            px[1] = lg[px[1] as usize];
            px[2] = lb[px[2] as usize];
            px[3] = la[px[3] as usize];
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. Unified Filter Operation Enum & Fused Pipeline Executor
// ─────────────────────────────────────────────────────────────────────────────

/// A single filter operation in a W3C Filter Effects chain.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterOp {
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    Sepia(f32),
    Saturate(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Blur(f32),
    DropShadow {
        offset_x: f32,
        offset_y: f32,
        blur_radius: f32,
        color: [u8; 4],
    },
    ColorMatrix(FeColorMatrix),
    ConvolveMatrix(FeConvolveMatrix),
    Morphology(FeMorphology),
    ComponentTransfer(FeComponentTransfer),
}

impl FilterOp {
    /// If this filter can be represented as an exact 5x4 color matrix, returns it.
    pub fn as_color_matrix(&self) -> Option<ColorMatrix5x4> {
        match self {
            Self::Brightness(v) => Some(ColorMatrix5x4::brightness(*v)),
            Self::Contrast(v) => Some(ColorMatrix5x4::contrast(*v)),
            Self::Grayscale(v) => Some(ColorMatrix5x4::grayscale(*v)),
            Self::Sepia(v) => Some(ColorMatrix5x4::sepia(*v)),
            Self::Saturate(v) => Some(ColorMatrix5x4::saturate(*v)),
            Self::HueRotate(deg) => Some(ColorMatrix5x4::hue_rotate(*deg)),
            Self::Invert(v) => Some(ColorMatrix5x4::invert(*v)),
            Self::Opacity(v) => Some(ColorMatrix5x4::opacity(*v)),
            Self::ColorMatrix(cm) => Some(cm.to_matrix()),
            _ => None,
        }
    }
}

/// Executes a sequence of `FilterOp`s on `buf` in-place.
///
/// Adjacent color-matrix-representable operations are automatically fused into a single
/// 5x4 matrix multiplication pass (unless an intermediate clamping boundary is required;
/// note that for standard chained filters this dramatically reduces memory bandwidth).
pub fn apply_filter_chain(buf: &mut RgbaBuffer, ops: &[FilterOp]) {
    if buf.is_empty() || ops.is_empty() {
        return;
    }
    let mut pending_matrix: Option<ColorMatrix5x4> = None;

    for op in ops {
        if let Some(mat) = op.as_color_matrix() {
            pending_matrix = Some(match pending_matrix {
                Some(acc) => acc.then(&mat),
                None => mat,
            });
            continue;
        }
        // Flush any accumulated color matrix before spatial / non-matrix filter.
        if let Some(mat) = pending_matrix.take() {
            mat.apply(buf);
        }
        match op {
            FilterOp::Blur(radius) => apply_gaussian_blur(buf, *radius, *radius),
            FilterOp::DropShadow {
                offset_x,
                offset_y,
                blur_radius,
                color,
            } => apply_drop_shadow(buf, *offset_x, *offset_y, *blur_radius, *color),
            FilterOp::ConvolveMatrix(conv) => conv.apply(buf),
            FilterOp::Morphology(morph) => morph.apply(buf),
            FilterOp::ComponentTransfer(ct) => ct.apply(buf),
            _ => unreachable!(),
        }
    }
    if let Some(mat) = pending_matrix.take() {
        mat.apply(buf);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 8. CSS `filter` Property Chain String Parser
// ─────────────────────────────────────────────────────────────────────────────

/// Error returned when parsing a CSS `filter` property string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterParseError {
    pub message: String,
}

impl FilterParseError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for FilterParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FilterParseError {}

/// Parses a CSS `filter` property value (e.g. `"brightness(120%) contrast(1.1) blur(4px) drop-shadow(2px 4px 6px rgba(0, 0, 0, 0.5))"`)
/// into a `Vec<FilterOp>`. Returns an empty `Vec` for `"none"`.
pub fn parse_filter_chain(input: &str) -> Result<Vec<FilterOp>, FilterParseError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }

    let mut ops = Vec::new();
    let bytes = trimmed.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        // Skip whitespace
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }

        // Read function name up to '('
        let name_start = pos;
        while pos < bytes.len() && bytes[pos] != b'(' && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let name = trimmed[name_start..pos].to_ascii_lowercase();
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'(' {
            return Err(FilterParseError::new(format!(
                "expected '(' after filter function `{name}`"
            )));
        }
        pos += 1; // skip '('

        // Match balanced parentheses so nested `rgb(...)` / `rgba(...)` inside `drop-shadow(...)` works.
        let arg_start = pos;
        let mut depth = 1usize;
        while pos < bytes.len() && depth > 0 {
            match bytes[pos] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            if depth > 0 {
                pos += 1;
            }
        }
        if depth != 0 {
            return Err(FilterParseError::new(format!(
                "unclosed '(' in `{name}`"
            )));
        }
        let arg_str = trimmed[arg_start..pos].trim();
        pos += 1; // skip closing ')'

        let op = match name.as_str() {
            "brightness" => FilterOp::Brightness(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "contrast" => FilterOp::Contrast(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "grayscale" => FilterOp::Grayscale(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "sepia" => FilterOp::Sepia(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "saturate" => FilterOp::Saturate(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "invert" => FilterOp::Invert(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "opacity" => FilterOp::Opacity(if arg_str.is_empty() {
                1.0
            } else {
                parse_number_or_percent(arg_str)?
            }),
            "hue-rotate" => FilterOp::HueRotate(if arg_str.is_empty() {
                0.0
            } else {
                parse_angle_deg(arg_str)?
            }),
            "blur" => FilterOp::Blur(if arg_str.is_empty() {
                0.0
            } else {
                parse_length_px(arg_str)?.max(0.0)
            }),
            "drop-shadow" => parse_drop_shadow_args(arg_str)?,
            other => {
                return Err(FilterParseError::new(format!(
                    "unknown CSS filter function `{other}`"
                )))
            }
        };
        ops.push(op);
    }

    Ok(ops)
}

/// Convenience helper: parses a CSS `filter` string and executes it on `buf` in-place.
pub fn apply_css_filter_string(buf: &mut RgbaBuffer, css_filter: &str) -> Result<(), FilterParseError> {
    let ops = parse_filter_chain(css_filter)?;
    apply_filter_chain(buf, &ops);
    Ok(())
}

fn parse_number_or_percent(s: &str) -> Result<f32, FilterParseError> {
    let t = s.trim();
    if let Some(num) = t.strip_suffix('%') {
        let v: f32 = num
            .trim()
            .parse()
            .map_err(|_| FilterParseError::new(format!("invalid percentage `{t}`")))?;
        Ok(v / 100.0)
    } else {
        t.parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid number `{t}`")))
    }
}

fn parse_angle_deg(s: &str) -> Result<f32, FilterParseError> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Ok(0.0);
    }
    if let Some(v) = t.strip_suffix("deg") {
        v.trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid deg angle `{t}`")))
    } else if let Some(v) = t.strip_suffix("grad") {
        let g = v
            .trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid grad angle `{t}`")))?;
        Ok(g * 0.9)
    } else if let Some(v) = t.strip_suffix("rad") {
        let r = v
            .trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid rad angle `{t}`")))?;
        Ok(r * (180.0 / PI))
    } else if let Some(v) = t.strip_suffix("turn") {
        let turns = v
            .trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid turn angle `{t}`")))?;
        Ok(turns * 360.0)
    } else {
        Err(FilterParseError::new(format!(
            "missing angle unit in `{t}`"
        )))
    }
}

fn parse_length_px(s: &str) -> Result<f32, FilterParseError> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Ok(0.0);
    }
    if let Some(v) = t.strip_suffix("px") {
        v.trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid px length `{t}`")))
    } else if let Some(v) = t.strip_suffix("rem") {
        let n = v
            .trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid rem length `{t}`")))?;
        Ok(n * 16.0)
    } else if let Some(v) = t.strip_suffix("em") {
        let n = v
            .trim()
            .parse::<f32>()
            .map_err(|_| FilterParseError::new(format!("invalid em length `{t}`")))?;
        Ok(n * 16.0)
    } else {
        Err(FilterParseError::new(format!(
            "missing length unit in `{t}`"
        )))
    }
}

fn parse_drop_shadow_args(arg_str: &str) -> Result<FilterOp, FilterParseError> {
    // Split top-level whitespace tokens without breaking `rgb(1, 2, 3)` or `rgba(...)`.
    let mut tokens = Vec::new();
    let bytes = arg_str.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let start = pos;
        let mut depth = 0usize;
        while pos < bytes.len() {
            match bytes[pos] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b if b.is_ascii_whitespace() && depth == 0 => break,
                _ => {}
            }
            pos += 1;
        }
        tokens.push(&arg_str[start..pos]);
    }

    let mut lengths = Vec::new();
    let mut color = [0u8, 0, 0, 255]; // default opaque black
    for tok in tokens {
        if let Ok(len) = parse_length_px(tok) {
            lengths.push(len);
        } else if let Some(c) = parse_css_color(tok) {
            color = c;
        } else {
            return Err(FilterParseError::new(format!(
                "invalid drop-shadow token `{tok}`"
            )));
        }
    }
    if lengths.len() < 2 || lengths.len() > 3 {
        return Err(FilterParseError::new(
            "drop-shadow requires 2 or 3 length arguments",
        ));
    }
    Ok(FilterOp::DropShadow {
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur_radius: lengths.get(2).copied().unwrap_or(0.0).max(0.0),
        color,
    })
}

fn parse_css_color(s: &str) -> Option<[u8; 4]> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some([r, g, b, 255])
            }
            4 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                Some([r, g, b, a])
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some([r, g, b, 255])
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some([r, g, b, a])
            }
            _ => None,
        };
    }

    let lower = t.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() == 3 || parts.len() == 4 {
            let r = parts[0].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let g = parts[1].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let b = parts[2].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let a = if parts.len() == 4 {
                let af = parse_number_or_percent(parts[3]).ok()?.clamp(0.0, 1.0);
                (af * 255.0 + 0.5) as u8
            } else {
                255
            };
            return Some([r, g, b, a]);
        }
    }

    match lower.as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([255, 0, 0, 255]),
        "green" => Some([0, 128, 0, 255]),
        "lime" => Some([0, 255, 0, 255]),
        "blue" => Some([0, 0, 255, 255]),
        "yellow" => Some([255, 255, 0, 255]),
        "cyan" | "aqua" => Some([0, 255, 255, 255]),
        "magenta" | "fuchsia" => Some([255, 0, 255, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        "transparent" => Some([0, 0, 0, 0]),
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 9. Fast O(W·H) 3-Pass Box-Blur Approximation (Kovesi Variance-Matched)
// ─────────────────────────────────────────────────────────────────────────────

/// Computes three box-filter radii `(r0, r1, r2)` whose iterated convolution matches
/// a Gaussian with standard deviation `sigma` (Peter Kovesi, 2010).
pub fn boxes_for_gauss(sigma: f32) -> [usize; 3] {
    if sigma <= 0.05 || !sigma.is_finite() {
        return [0, 0, 0];
    }
    let n = 3.0f32;
    let w_ideal = ((12.0 * sigma * sigma / n) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal =
        (12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n)
            / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round().clamp(0.0, n) as usize;
    let mut radii = [0usize; 3];
    for (i, r) in radii.iter_mut().enumerate() {
        let width = if i < m { wl } else { wu };
        *r = ((width - 1) / 2).max(0) as usize;
    }
    radii
}

/// Fast O(W·H) 3-pass separable sliding-window box blur approximating a Gaussian of `sigma`.
pub fn apply_box_blur_3pass(buf: &mut RgbaBuffer, sigma: f32) {
    if buf.is_empty() || sigma <= 0.05 {
        return;
    }
    let w = buf.width as usize;
    let h = buf.height as usize;
    let radii = boxes_for_gauss(sigma);
    let mut cur = vec![0.0f32; w * h * 4];
    for i in 0..(w * h) {
        let s = i * 4;
        let a = buf.pixels[s + 3] as f32 / 255.0;
        cur[s] = (buf.pixels[s] as f32 / 255.0) * a;
        cur[s + 1] = (buf.pixels[s + 1] as f32 / 255.0) * a;
        cur[s + 2] = (buf.pixels[s + 2] as f32 / 255.0) * a;
        cur[s + 3] = a;
    }
    let mut tmp = vec![0.0f32; w * h * 4];

    for rad in radii {
        if rad == 0 {
            continue;
        }
        let inv = 1.0 / (2 * rad + 1) as f32;
        // Horizontal sliding sum
        for y in 0..h {
            let row = y * w * 4;
            let mut acc = [0.0f32; 4];
            for c in 0..4 {
                acc[c] = cur[row + c] * (rad + 1) as f32;
            }
            for x in 1..=rad {
                let sx = x.min(w - 1);
                for c in 0..4 {
                    acc[c] += cur[row + sx * 4 + c];
                }
            }
            for x in 0..w {
                let dst = row + x * 4;
                for c in 0..4 {
                    tmp[dst + c] = acc[c] * inv;
                }
                let add_x = (x + rad + 1).min(w - 1);
                let sub_x = x.saturating_sub(rad);
                for c in 0..4 {
                    acc[c] += cur[row + add_x * 4 + c] - cur[row + sub_x * 4 + c];
                }
            }
        }
        // Vertical sliding sum
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for c in 0..4 {
                acc[c] = tmp[x * 4 + c] * (rad + 1) as f32;
            }
            for y in 1..=rad {
                let sy = y.min(h - 1);
                for c in 0..4 {
                    acc[c] += tmp[(sy * w + x) * 4 + c];
                }
            }
            for y in 0..h {
                let dst = (y * w + x) * 4;
                for c in 0..4 {
                    cur[dst + c] = acc[c] * inv;
                }
                let add_y = (y + rad + 1).min(h - 1);
                let sub_y = y.saturating_sub(rad);
                for c in 0..4 {
                    acc[c] += tmp[(add_y * w + x) * 4 + c] - tmp[(sub_y * w + x) * 4 + c];
                }
            }
        }
    }

    for i in 0..(w * h) {
        let d = i * 4;
        let a = cur[d + 3].clamp(0.0, 1.0);
        let (r, g, b) = if a > 1e-6 {
            (
                (cur[d] / a).clamp(0.0, 1.0),
                (cur[d + 1] / a).clamp(0.0, 1.0),
                (cur[d + 2] / a).clamp(0.0, 1.0),
            )
        } else {
            (0.0, 0.0, 0.0)
        };
        buf.pixels[d] = (r * 255.0 + 0.5) as u8;
        buf.pixels[d + 1] = (g * 255.0 + 0.5) as u8;
        buf.pixels[d + 2] = (b * 255.0 + 0.5) as u8;
        buf.pixels[d + 3] = (a * 255.0 + 0.5) as u8;
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 10. Common Convolution Kernel Presets (`FeConvolveMatrix`)
// ─────────────────────────────────────────────────────────────────────────────

impl FeConvolveMatrix {
    /// 3x3 unsharp / sharpen kernel.
    pub fn sharpen() -> Self {
        Self {
            order_x: 3,
            order_y: 3,
            kernel: vec![0.0, -1.0, 0.0, -1.0, 5.0, -1.0, 0.0, -1.0, 0.0],
            divisor: Some(1.0),
            bias: 0.0,
            target_x: None,
            target_y: None,
            edge_mode: EdgeMode::Duplicate,
            preserve_alpha: true,
        }
    }

    /// 3x3 Laplacian edge-detection kernel.
    pub fn edge_detect() -> Self {
        Self {
            order_x: 3,
            order_y: 3,
            kernel: vec![-1.0, -1.0, -1.0, -1.0, 8.0, -1.0, -1.0, -1.0, -1.0],
            divisor: Some(1.0),
            bias: 0.0,
            target_x: None,
            target_y: None,
            edge_mode: EdgeMode::Duplicate,
            preserve_alpha: true,
        }
    }

    /// 3x3 emboss kernel with 0.5 mid-gray bias.
    pub fn emboss() -> Self {
        Self {
            order_x: 3,
            order_y: 3,
            kernel: vec![-2.0, -1.0, 0.0, -1.0, 1.0, 1.0, 0.0, 1.0, 2.0],
            divisor: Some(1.0),
            bias: 0.5,
            target_x: None,
            target_y: None,
            edge_mode: EdgeMode::Duplicate,
            preserve_alpha: true,
        }
    }

    /// 3x3 uniform box blur kernel.
    pub fn box_blur_3x3() -> Self {
        Self {
            order_x: 3,
            order_y: 3,
            kernel: vec![1.0; 9],
            divisor: Some(9.0),
            bias: 0.0,
            target_x: None,
            target_y: None,
            edge_mode: EdgeMode::Duplicate,
            preserve_alpha: false,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 11. SVG `feBlend` & `feComposite` (Porter-Duff + W3C Blend Modes)
// ─────────────────────────────────────────────────────────────────────────────

/// W3C Compositing & Blending Level 1 separable blend modes for `feBlend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

#[inline]
fn blend_channel(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
    }
}

/// Blends `src` over `dst` in-place using `feBlend` with the given `BlendMode`.
pub fn fe_blend(dst: &mut RgbaBuffer, src: &RgbaBuffer, mode: BlendMode) {
    let w = dst.width.min(src.width) as usize;
    let h = dst.height.min(src.height) as usize;
    for y in 0..h {
        for x in 0..w {
            let dp = (y * dst.width as usize + x) * 4;
            let sp = (y * src.width as usize + x) * 4;
            let ab = dst.pixels[dp + 3] as f32 / 255.0;
            let as_ = src.pixels[sp + 3] as f32 / 255.0;
            let ao = as_ + ab * (1.0 - as_);
            if ao <= 1e-6 {
                dst.pixels[dp..dp + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            for c in 0..3 {
                let cb = dst.pixels[dp + c] as f32 / 255.0;
                let cs = src.pixels[sp + c] as f32 / 255.0;
                let blended = blend_channel(mode, cb, cs);
                let premul = (1.0 - as_) * ab * cb + (1.0 - ab) * as_ * cs + ab * as_ * blended;
                dst.pixels[dp + c] = ((premul / ao).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            dst.pixels[dp + 3] = (ao.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

/// Porter-Duff and SVG `feComposite` operators.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompositeOp {
    Over,
    In,
    Out,
    Atop,
    Xor,
    Lighter,
    Arithmetic { k1: f32, k2: f32, k3: f32, k4: f32 },
}

/// Composites `src` (`in`) with `dst` (`in2`) in-place on `dst` per W3C Filter Effects `feComposite`.
pub fn fe_composite(dst: &mut RgbaBuffer, src: &RgbaBuffer, op: CompositeOp) {
    let w = dst.width.min(src.width) as usize;
    let h = dst.height.min(src.height) as usize;
    for y in 0..h {
        for x in 0..w {
            let dp = (y * dst.width as usize + x) * 4;
            let sp = (y * src.width as usize + x) * 4;
            let da = dst.pixels[dp + 3] as f32 / 255.0;
            let sa = src.pixels[sp + 3] as f32 / 255.0;

            if let CompositeOp::Arithmetic { k1, k2, k3, k4 } = op {
                // The formula works on premultiplied values (Filter Effects 1 §9.9), and
                // no colour may exceed the alpha it comes out with.
                let f = |i1: f32, i2: f32| (k1 * i1 * i2 + k2 * i1 + k3 * i2 + k4).clamp(0.0, 1.0);
                let out_a = f(sa, da);
                if out_a <= 1e-6 {
                    dst.pixels[dp..dp + 4].copy_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                for c in 0..3 {
                    let i1 = src.pixels[sp + c] as f32 / 255.0 * sa;
                    let i2 = dst.pixels[dp + c] as f32 / 255.0 * da;
                    let out = f(i1, i2).min(out_a) / out_a;
                    dst.pixels[dp + c] = (out * 255.0 + 0.5) as u8;
                }
                dst.pixels[dp + 3] = (out_a * 255.0 + 0.5) as u8;
                continue;
            }

            let (fa, fb) = match op {
                CompositeOp::Over => (1.0, 1.0 - sa),
                CompositeOp::In => (da, 0.0),
                CompositeOp::Out => (1.0 - da, 0.0),
                CompositeOp::Atop => (da, 1.0 - sa),
                CompositeOp::Xor => (1.0 - da, 1.0 - sa),
                CompositeOp::Lighter => (1.0, 1.0),
                CompositeOp::Arithmetic { .. } => unreachable!(),
            };
            let out_a = (sa * fa + da * fb).clamp(0.0, 1.0);
            if out_a <= 1e-6 {
                dst.pixels[dp..dp + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            for c in 0..3 {
                let sc = (src.pixels[sp + c] as f32 / 255.0) * sa;
                let dc = (dst.pixels[dp + c] as f32 / 255.0) * da;
                let oc = ((sc * fa + dc * fb) / out_a).clamp(0.0, 1.0);
                dst.pixels[dp + c] = (oc * 255.0 + 0.5) as u8;
            }
            dst.pixels[dp + 3] = (out_a * 255.0 + 0.5) as u8;
        }
    }
}
