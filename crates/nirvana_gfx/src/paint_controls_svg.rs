//! Phase 8/10 Part B (`D-13..D-24`) — Chrome Android Native Form Controls,
//! CSS `clip-path` Engine, SVG `<use>`/`<foreignObject>` Painter,
//! Focus/Selection Rings & Banding-Free Dithered Gradients.
//!
//! All rasterization in this module is pure, deterministic, safe Rust
//! (`#![forbid(unsafe_code)]`) operating directly on RGBA8 pixel surfaces and
//! 8-bit coverage masks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::fmt;

// ============================================================================
// Section 0: Color Math, Geometry, Transforms, Surfaces & AA Primitives
// ============================================================================

/// Straight (non-premultiplied) 8-bit sRGB + alpha color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::new(0, 0, 0, 255);
    pub const WHITE: Self = Self::new(255, 255, 255, 255);

    #[inline]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Construct from a `0xRRGGBB` hex literal with full opacity.
    #[inline]
    pub const fn from_hex_rgb(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 255,
        }
    }

    /// Construct from a `0xRRGGBBAA` hex literal.
    #[inline]
    pub const fn from_hex_rgba(hex: u32) -> Self {
        Self {
            r: ((hex >> 24) & 0xFF) as u8,
            g: ((hex >> 16) & 0xFF) as u8,
            b: ((hex >> 8) & 0xFF) as u8,
            a: (hex & 0xFF) as u8,
        }
    }

    /// Multiply this color's alpha channel by a normalized factor in `[0.0, 1.0]`.
    #[inline]
    pub fn with_alpha_scale(self, factor: f32) -> Self {
        let f = factor.clamp(0.0, 1.0);
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: float_to_u8((self.a as f32 / 255.0) * f),
        }
    }

    /// Replace alpha with an explicit 0..=255 value.
    #[inline]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a,
        }
    }

    /// Convert to normalized sRGB floats `[0.0, 1.0]`.
    #[inline]
    pub fn to_srgb_f32(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        ]
    }

    /// Construct from normalized sRGB floats `[0.0, 1.0]`.
    #[inline]
    pub fn from_srgb_f32(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: float_to_u8(r),
            g: float_to_u8(g),
            b: float_to_u8(b),
            a: float_to_u8(a),
        }
    }

    /// Convert to linear-light RGBA.
    #[inline]
    pub fn to_linear(self) -> LinearRgba {
        LinearRgba {
            r: srgb_u8_to_linear(self.r),
            g: srgb_u8_to_linear(self.g),
            b: srgb_u8_to_linear(self.b),
            a: self.a as f32 / 255.0,
        }
    }

    /// Convert to OKLab color space (Björn Ottosson).
    #[inline]
    pub fn to_oklab(self) -> OklabColor {
        self.to_linear().to_oklab()
    }

    /// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    #[inline]
    pub fn relative_luminance(self) -> f32 {
        let lin = self.to_linear();
        0.2126 * lin.r + 0.7152 * lin.g + 0.0722 * lin.b
    }

    /// WCAG 2.1 contrast ratio against another opaque color (`1.0..=21.0`).
    #[inline]
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Linearly blend two colors in sRGB space by `t` in `[0.0, 1.0]`.
    #[inline]
    pub fn mix_srgb(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Self {
            r: float_to_u8((self.r as f32 * inv + other.r as f32 * t) / 255.0),
            g: float_to_u8((self.g as f32 * inv + other.g as f32 * t) / 255.0),
            b: float_to_u8((self.b as f32 * inv + other.b as f32 * t) / 255.0),
            a: float_to_u8((self.a as f32 * inv + other.a as f32 * t) / 255.0),
        }
    }

    /// Porter-Duff `src-over` compositing of `self` over `dst`.
    #[inline]
    pub fn over(self, dst: Self) -> Self {
        if self.a == 255 {
            return self;
        }
        if self.a == 0 {
            return dst;
        }
        let sa = self.a as f32 / 255.0;
        let da = dst.a as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 1e-6 {
            return Self::TRANSPARENT;
        }
        let inv_out = 1.0 / out_a;
        let r = ((self.r as f32 * sa) + (dst.r as f32 * da * (1.0 - sa))) * inv_out;
        let g = ((self.g as f32 * sa) + (dst.g as f32 * da * (1.0 - sa))) * inv_out;
        let b = ((self.b as f32 * sa) + (dst.b as f32 * da * (1.0 - sa))) * inv_out;
        Self {
            r: r.round().clamp(0.0, 255.0) as u8,
            g: g.round().clamp(0.0, 255.0) as u8,
            b: b.round().clamp(0.0, 255.0) as u8,
            a: float_to_u8(out_a),
        }
    }

    /// Parse a CSS color token (`#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`,
    /// `rgb(...)`, `rgba(...)`, `hsl(...)`, `hsla(...)`, or common CSS named colors).
    pub fn parse_css(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(hex) = trimmed.strip_prefix('#') {
            return parse_hex_color(hex);
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(inner) = lower
            .strip_prefix("rgb(")
            .and_then(|s| s.strip_suffix(')'))
        {
            return parse_rgb_fn(inner);
        }
        if let Some(inner) = lower
            .strip_prefix("rgba(")
            .and_then(|s| s.strip_suffix(')'))
        {
            return parse_rgb_fn(inner);
        }
        if let Some(inner) = lower
            .strip_prefix("hsl(")
            .and_then(|s| s.strip_suffix(')'))
        {
            return parse_hsl_fn(inner);
        }
        if let Some(inner) = lower
            .strip_prefix("hsla(")
            .and_then(|s| s.strip_suffix(')'))
        {
            return parse_hsl_fn(inner);
        }
        parse_named_css_color(&lower)
    }
}

/// Linear-light floating-point RGBA color (`0.0..=1.0` for in-gamut sRGB).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LinearRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl LinearRgba {
    #[inline]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Convert to 8-bit sRGB with standard IEC 61966-2-1 transfer function.
    #[inline]
    pub fn to_rgba8(self) -> Rgba8 {
        Rgba8 {
            r: linear_to_srgb_u8(self.r),
            g: linear_to_srgb_u8(self.g),
            b: linear_to_srgb_u8(self.b),
            a: float_to_u8(self.a),
        }
    }

    /// Convert to floating-point sRGB `[r, g, b, a]` in `[0.0, 1.0]`.
    #[inline]
    pub fn to_srgb_f32(self) -> [f32; 4] {
        [
            linear_to_srgb_f32(self.r),
            linear_to_srgb_f32(self.g),
            linear_to_srgb_f32(self.b),
            self.a.clamp(0.0, 1.0),
        ]
    }

    /// Convert linear sRGB to OKLab (Björn Ottosson 2020 matrices).
    #[inline]
    pub fn to_oklab(self) -> OklabColor {
        let l = 0.4122214708 * self.r + 0.5363325363 * self.g + 0.0514459929 * self.b;
        let m = 0.2119034982 * self.r + 0.6806995451 * self.g + 0.1073969566 * self.b;
        let s = 0.0883024619 * self.r + 0.2817188376 * self.g + 0.6299787005 * self.b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        OklabColor {
            l: 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
            a: 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
            b: 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
            alpha: self.a.clamp(0.0, 1.0),
        }
    }
}

/// Perceptually uniform OKLab color (`l` in `[0, 1]`, `a`/`b` chromaticity, `alpha` in `[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OklabColor {
    pub l: f32,
    pub a: f32,
    pub b: f32,
    pub alpha: f32,
}

impl OklabColor {
    #[inline]
    pub const fn new(l: f32, a: f32, b: f32, alpha: f32) -> Self {
        Self { l, a, b, alpha }
    }

    /// Convert OKLab back to linear sRGB (may slightly exceed `[0, 1]` before gamut mapping).
    #[inline]
    pub fn to_linear_unclamped(self) -> LinearRgba {
        let l_ = self.l + 0.3963377774 * self.a + 0.2158037573 * self.b;
        let m_ = self.l - 0.1055613458 * self.a - 0.0638541728 * self.b;
        let s_ = self.l - 0.0894841775 * self.a - 1.2914855480 * self.b;

        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;

        LinearRgba {
            r: 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
            g: -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
            b: -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
            a: self.alpha.clamp(0.0, 1.0),
        }
    }

    /// Convert OKLab to in-gamut linear sRGB using chroma-preserving binary search
    /// when outside the sRGB cube.
    pub fn to_linear_gamut_mapped(self) -> LinearRgba {
        let direct = self.to_linear_unclamped();
        if in_srgb_gamut(direct) {
            return direct;
        }
        if self.l <= 0.0 {
            return LinearRgba::new(0.0, 0.0, 0.0, self.alpha.clamp(0.0, 1.0));
        }
        if self.l >= 1.0 {
            return LinearRgba::new(1.0, 1.0, 1.0, self.alpha.clamp(0.0, 1.0));
        }
        let mut lo = 0.0_f32;
        let mut hi = 1.0_f32;
        for _ in 0..10 {
            let mid = 0.5 * (lo + hi);
            let probe = Self {
                l: self.l,
                a: self.a * mid,
                b: self.b * mid,
                alpha: self.alpha,
            }
            .to_linear_unclamped();
            if in_srgb_gamut(probe) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let mapped = Self {
            l: self.l,
            a: self.a * lo,
            b: self.b * lo,
            alpha: self.alpha,
        }
        .to_linear_unclamped();
        LinearRgba {
            r: mapped.r.clamp(0.0, 1.0),
            g: mapped.g.clamp(0.0, 1.0),
            b: mapped.b.clamp(0.0, 1.0),
            a: self.alpha.clamp(0.0, 1.0),
        }
    }

    /// Convert to cylindrical OKLCH representation (hue in radians `[0, TAU)`).
    #[inline]
    pub fn to_oklch(self) -> OklchColor {
        let c = (self.a * self.a + self.b * self.b).sqrt();
        let mut h = self.b.atan2(self.a);
        if h < 0.0 {
            h += TAU;
        }
        OklchColor {
            l: self.l,
            c,
            h,
            alpha: self.alpha,
        }
    }
}

/// Cylindrical OKLCH color (`l`, chroma `c`, hue `h` in radians, `alpha`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OklchColor {
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub alpha: f32,
}

impl OklchColor {
    #[inline]
    pub fn to_oklab(self) -> OklabColor {
        OklabColor {
            l: self.l,
            a: self.c * self.h.cos(),
            b: self.c * self.h.sin(),
            alpha: self.alpha,
        }
    }
}

#[inline]
fn in_srgb_gamut(c: LinearRgba) -> bool {
    c.r >= -1e-4 && c.r <= 1.0001 && c.g >= -1e-4 && c.g <= 1.0001 && c.b >= -1e-4 && c.b <= 1.0001
}

#[inline]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

/// Convert an 8-bit sRGB channel value to linear light in `[0.0, 1.0]`.
#[inline]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    srgb_f32_to_linear(v as f32 / 255.0)
}

/// Convert a normalized sRGB channel value to linear light.
#[inline]
pub fn srgb_f32_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a linear-light channel value to normalized sRGB `[0.0, 1.0]`.
#[inline]
pub fn linear_to_srgb_f32(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Convert a linear-light channel value to 8-bit sRGB.
#[inline]
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    float_to_u8(linear_to_srgb_f32(c))
}

fn parse_hex_color(hex: &str) -> Option<Rgba8> {
    let bytes = hex.as_bytes();
    let hex_digit = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let pair = |hi: u8, lo: u8| -> Option<u8> { Some((hex_digit(hi)? << 4) | hex_digit(lo)?) };
    match bytes.len() {
        3 => {
            let r = hex_digit(bytes[0])?;
            let g = hex_digit(bytes[1])?;
            let b = hex_digit(bytes[2])?;
            Some(Rgba8::new(r * 17, g * 17, b * 17, 255))
        }
        4 => {
            let r = hex_digit(bytes[0])?;
            let g = hex_digit(bytes[1])?;
            let b = hex_digit(bytes[2])?;
            let a = hex_digit(bytes[3])?;
            Some(Rgba8::new(r * 17, g * 17, b * 17, a * 17))
        }
        6 => Some(Rgba8::new(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
            255,
        )),
        8 => Some(Rgba8::new(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
            pair(bytes[6], bytes[7])?,
        )),
        _ => None,
    }
}

fn parse_rgb_fn(inner: &str) -> Option<Rgba8> {
    let normalized = inner.replace('/', " ");
    let parts: Vec<&str> = if normalized.contains(',') {
        normalized
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        normalized.split_whitespace().collect()
    };
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let parse_channel = |s: &str| -> Option<u8> {
        if let Some(pct) = s.strip_suffix('%') {
            let v: f32 = pct.trim().parse().ok()?;
            Some(float_to_u8(v / 100.0))
        } else {
            let v: f32 = s.parse().ok()?;
            Some(v.round().clamp(0.0, 255.0) as u8)
        }
    };
    let r = parse_channel(parts[0])?;
    let g = parse_channel(parts[1])?;
    let b = parse_channel(parts[2])?;
    let a = if parts.len() == 4 {
        if let Some(pct) = parts[3].strip_suffix('%') {
            let v: f32 = pct.trim().parse().ok()?;
            float_to_u8(v / 100.0)
        } else {
            let v: f32 = parts[3].parse().ok()?;
            float_to_u8(v)
        }
    } else {
        255
    };
    Some(Rgba8::new(r, g, b, a))
}

fn parse_hsl_fn(inner: &str) -> Option<Rgba8> {
    let normalized = inner.replace('/', " ");
    let parts: Vec<&str> = if normalized.contains(',') {
        normalized
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        normalized.split_whitespace().collect()
    };
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let h_str = parts[0].strip_suffix("deg").unwrap_or(parts[0]);
    let h: f32 = h_str.trim().parse().ok()?;
    let s: f32 = parts[1].strip_suffix('%')?.trim().parse().ok()?;
    let l: f32 = parts[2].strip_suffix('%')?.trim().parse().ok()?;
    let a = if parts.len() == 4 {
        if let Some(pct) = parts[3].strip_suffix('%') {
            let v: f32 = pct.trim().parse().ok()?;
            (v / 100.0).clamp(0.0, 1.0)
        } else {
            let v: f32 = parts[3].parse().ok()?;
            v.clamp(0.0, 1.0)
        }
    } else {
        1.0
    };
    let h = ((h % 360.0) + 360.0) % 360.0;
    let s = (s / 100.0).clamp(0.0, 1.0);
    let l = (l / 100.0).clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Some(Rgba8::from_srgb_f32(r1 + m, g1 + m, b1 + m, a))
}

fn parse_named_css_color(name: &str) -> Option<Rgba8> {
    match name {
        "transparent" => Some(Rgba8::TRANSPARENT),
        "black" => Some(Rgba8::rgb(0, 0, 0)),
        "white" => Some(Rgba8::rgb(255, 255, 255)),
        "red" => Some(Rgba8::rgb(255, 0, 0)),
        "green" => Some(Rgba8::rgb(0, 128, 0)),
        "lime" => Some(Rgba8::rgb(0, 255, 0)),
        "blue" => Some(Rgba8::rgb(0, 0, 255)),
        "yellow" => Some(Rgba8::rgb(255, 255, 0)),
        "cyan" | "aqua" => Some(Rgba8::rgb(0, 255, 255)),
        "magenta" | "fuchsia" => Some(Rgba8::rgb(255, 0, 255)),
        "gray" | "grey" => Some(Rgba8::rgb(128, 128, 128)),
        "silver" => Some(Rgba8::rgb(192, 192, 192)),
        "maroon" => Some(Rgba8::rgb(128, 0, 0)),
        "olive" => Some(Rgba8::rgb(128, 128, 0)),
        "purple" => Some(Rgba8::rgb(128, 0, 128)),
        "teal" => Some(Rgba8::rgb(0, 128, 128)),
        "navy" => Some(Rgba8::rgb(0, 0, 128)),
        "orange" => Some(Rgba8::rgb(255, 165, 0)),
        "coral" => Some(Rgba8::rgb(255, 127, 80)),
        "crimson" => Some(Rgba8::rgb(220, 20, 60)),
        "gold" => Some(Rgba8::rgb(255, 215, 0)),
        "indigo" => Some(Rgba8::rgb(75, 0, 130)),
        "rebeccapurple" => Some(Rgba8::rgb(102, 51, 153)),
        "royalblue" => Some(Rgba8::rgb(65, 105, 225)),
        "steelblue" => Some(Rgba8::rgb(70, 130, 180)),
        "slategray" | "slategrey" => Some(Rgba8::rgb(112, 128, 144)),
        _ => None,
    }
}

/// 2D point in CSS/device pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point2D {
    pub x: f32,
    pub y: f32,
}

impl Point2D {
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn distance_to(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
}

/// Axis-aligned rectangle in floating-point coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect2D {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect2D {
    #[inline]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    #[inline]
    pub fn center_x(self) -> f32 {
        self.x + self.width * 0.5
    }

    #[inline]
    pub fn center_y(self) -> f32 {
        self.y + self.height * 0.5
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    #[inline]
    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: (self.width - 2.0 * dx).max(0.0),
            height: (self.height - 2.0 * dy).max(0.0),
        }
    }

    #[inline]
    pub fn outset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x - dx,
            y: self.y - dy,
            width: (self.width + 2.0 * dx).max(0.0),
            height: (self.height + 2.0 * dy).max(0.0),
        }
    }

    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Self::new(x0, y0, 0.0, 0.0)
        } else {
            Self::new(x0, y0, x1 - x0, y1 - y0)
        }
    }

    #[inline]
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

/// Elliptical border radii for a rounded rectangle (top-left, top-right, bottom-right, bottom-left).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Radii2D {
    pub tl: (f32, f32),
    pub tr: (f32, f32),
    pub br: (f32, f32),
    pub bl: (f32, f32),
}

impl Radii2D {
    #[inline]
    pub const fn uniform(r: f32) -> Self {
        Self {
            tl: (r, r),
            tr: (r, r),
            br: (r, r),
            bl: (r, r),
        }
    }

    #[inline]
    pub const fn new(tl: (f32, f32), tr: (f32, f32), br: (f32, f32), bl: (f32, f32)) -> Self {
        Self { tl, tr, br, bl }
    }

    /// Normalize corner radii according to CSS Backgrounds & Borders Level 3 §5.5
    /// so opposing corners never overlap.
    pub fn normalized_for(self, width: f32, height: f32) -> Self {
        let w = width.max(0.0);
        let h = height.max(0.0);
        if w <= 0.0 || h <= 0.0 {
            return Self::uniform(0.0);
        }
        let tl = (self.tl.0.max(0.0), self.tl.1.max(0.0));
        let tr = (self.tr.0.max(0.0), self.tr.1.max(0.0));
        let br = (self.br.0.max(0.0), self.br.1.max(0.0));
        let bl = (self.bl.0.max(0.0), self.bl.1.max(0.0));

        let mut f = 1.0_f32;
        let top_sum = tl.0 + tr.0;
        if top_sum > w {
            f = f.min(w / top_sum);
        }
        let bottom_sum = bl.0 + br.0;
        if bottom_sum > w {
            f = f.min(w / bottom_sum);
        }
        let left_sum = tl.1 + bl.1;
        if left_sum > h {
            f = f.min(h / left_sum);
        }
        let right_sum = tr.1 + br.1;
        if right_sum > h {
            f = f.min(h / right_sum);
        }
        Self {
            tl: (tl.0 * f, tl.1 * f),
            tr: (tr.0 * f, tr.1 * f),
            br: (br.0 * f, br.1 * f),
            bl: (bl.0 * f, bl.1 * f),
        }
    }

    /// Expand or shrink all corner radii by `delta`, clamped at `0.0`.
    #[inline]
    pub fn offset(self, delta: f32) -> Self {
        let adj = |(rx, ry): (f32, f32)| -> (f32, f32) {
            if rx <= 0.0 && ry <= 0.0 && delta > 0.0 {
                (delta, delta)
            } else {
                ((rx + delta).max(0.0), (ry + delta).max(0.0))
            }
        };
        Self {
            tl: adj(self.tl),
            tr: adj(self.tr),
            br: adj(self.br),
            bl: adj(self.bl),
        }
    }
}

/// 2D affine transform matrix `[a c e; b d f; 0 0 1]` matching SVG/CSS `matrix(a,b,c,d,e,f)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[inline]
    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    #[inline]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    #[inline]
    pub fn rotate_rad(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    #[inline]
    pub fn rotate_deg(degrees: f32) -> Self {
        Self::rotate_rad(degrees.to_radians())
    }

    #[inline]
    pub fn rotate_deg_around(degrees: f32, cx: f32, cy: f32) -> Self {
        Self::translate(cx, cy)
            .then(&Self::rotate_deg(degrees))
            .then(&Self::translate(-cx, -cy))
    }

    #[inline]
    pub fn skew_x_deg(degrees: f32) -> Self {
        Self::new(1.0, 0.0, degrees.to_radians().tan(), 1.0, 0.0, 0.0)
    }

    #[inline]
    pub fn skew_y_deg(degrees: f32) -> Self {
        Self::new(1.0, degrees.to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
    }

    /// Multiply `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn then(&self, rhs: &Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    #[inline]
    pub fn transform_point(&self, p: Point2D) -> Point2D {
        Point2D {
            x: self.a * p.x + self.c * p.y + self.e,
            y: self.b * p.x + self.d * p.y + self.f,
        }
    }

    #[inline]
    pub fn determinant(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    /// Invert this affine transform if non-singular.
    pub fn invert(&self) -> Option<Self> {
        let det = self.determinant();
        if det.abs() < 1e-10 {
            return None;
        }
        let inv = 1.0 / det;
        Some(Self {
            a: self.d * inv,
            b: -self.b * inv,
            c: -self.c * inv,
            d: self.a * inv,
            e: (self.c * self.f - self.d * self.e) * inv,
            f: (self.b * self.e - self.a * self.f) * inv,
        })
    }

    /// Approximate average linear scale factor (used for stroke width scaling).
    #[inline]
    pub fn average_scale(&self) -> f32 {
        let sx = (self.a * self.a + self.b * self.b).sqrt();
        let sy = (self.c * self.c + self.d * self.d).sqrt();
        0.5 * (sx + sy)
    }

    /// Compute the axis-aligned bounding box of a transformed rectangle.
    pub fn transform_rect_bounds(&self, rect: Rect2D) -> Rect2D {
        let corners = [
            self.transform_point(Point2D::new(rect.x, rect.y)),
            self.transform_point(Point2D::new(rect.right(), rect.y)),
            self.transform_point(Point2D::new(rect.right(), rect.bottom())),
            self.transform_point(Point2D::new(rect.x, rect.bottom())),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for pt in corners {
            min_x = min_x.min(pt.x);
            min_y = min_y.min(pt.y);
            max_x = max_x.max(pt.x);
            max_y = max_y.max(pt.y);
        }
        Rect2D::new(min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
    }

    /// Parse an SVG `transform="..."` attribute list (`translate`, `scale`, `rotate`,
    /// `skewX`, `skewY`, `matrix`).
    pub fn parse_svg_transform(input: &str) -> Result<Self, ClipPathParseError> {
        let mut result = Self::IDENTITY;
        let bytes = input.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            while pos < bytes.len()
                && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b',')
            {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            let name_start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
                pos += 1;
            }
            let name = &input[name_start..pos];
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() || bytes[pos] != b'(' {
                return Err(ClipPathParseError::new(format!(
                    "expected '(' after transform function '{name}'"
                )));
            }
            pos += 1;
            let args_start = pos;
            while pos < bytes.len() && bytes[pos] != b')' {
                pos += 1;
            }
            if pos >= bytes.len() {
                return Err(ClipPathParseError::new(format!(
                    "unterminated '(' in transform function '{name}'"
                )));
            }
            let args_str = &input[args_start..pos];
            pos += 1;
            let nums = parse_number_list(args_str)?;
            let step = match name.to_ascii_lowercase().as_str() {
                "matrix" if nums.len() == 6 => {
                    Self::new(nums[0], nums[1], nums[2], nums[3], nums[4], nums[5])
                }
                "translate" if nums.len() == 1 => Self::translate(nums[0], 0.0),
                "translate" if nums.len() == 2 => Self::translate(nums[0], nums[1]),
                "scale" if nums.len() == 1 => Self::scale(nums[0], nums[0]),
                "scale" if nums.len() == 2 => Self::scale(nums[0], nums[1]),
                "rotate" if nums.len() == 1 => Self::rotate_deg(nums[0]),
                "rotate" if nums.len() == 3 => Self::rotate_deg_around(nums[0], nums[1], nums[2]),
                "skewx" if nums.len() == 1 => Self::skew_x_deg(nums[0]),
                "skewy" if nums.len() == 1 => Self::skew_y_deg(nums[0]),
                _ => {
                    return Err(ClipPathParseError::new(format!(
                        "invalid SVG transform '{name}' with {} args",
                        nums.len()
                    )));
                }
            };
            result = result.then(&step);
        }
        Ok(result)
    }
}

/// 8-bit single-channel anti-aliased alpha coverage mask (`0` = outside, `255` = full coverage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlphaMask {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl AlphaMask {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            data: vec![0; len],
        }
    }

    pub fn filled(width: u32, height: u32, value: u8) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            data: vec![value; len],
        }
    }

    #[inline]
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.data[(y as usize) * (self.width as usize) + (x as usize)]
    }

    #[inline]
    pub fn set_coverage(&mut self, x: u32, y: u32, cov: u8) {
        if x < self.width && y < self.height {
            self.data[(y as usize) * (self.width as usize) + (x as usize)] = cov;
        }
    }

    /// Count how many pixels have non-zero coverage.
    pub fn non_zero_count(&self) -> usize {
        self.data.iter().filter(|&&c| c > 0).count()
    }

    /// Count how many pixels have partial anti-aliased coverage (`1..=254`).
    pub fn antialiased_edge_count(&self) -> usize {
        self.data.iter().filter(|&&c| c > 0 && c < 255).count()
    }

    /// Intersect this mask in-place with `other` (multiplicative coverage).
    pub fn intersect_in_place(&mut self, other: &Self) {
        let w = self.width.min(other.width);
        let h = self.height.min(other.height);
        for y in 0..self.height {
            for x in 0..self.width {
                let idx = (y as usize) * (self.width as usize) + (x as usize);
                if x < w && y < h {
                    let b = other.coverage_at(x, y) as u16;
                    let a = self.data[idx] as u16;
                    self.data[idx] = ((a * b + 127) / 255) as u8;
                } else {
                    self.data[idx] = 0;
                }
            }
        }
    }

    /// Compute the tight integer bounding box of all non-zero pixels.
    pub fn non_zero_bounds(&self) -> Option<Rect2D> {
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0_u32;
        let mut max_y = 0_u32;
        let mut found = false;
        for y in 0..self.height {
            let row = (y as usize) * (self.width as usize);
            for x in 0..self.width {
                if self.data[row + x as usize] > 0 {
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        if !found {
            None
        } else {
            Some(Rect2D::new(
                min_x as f32,
                min_y as f32,
                (max_x - min_x + 1) as f32,
                (max_y - min_y + 1) as f32,
            ))
        }
    }
}

/// RGBA8 software paint surface used by form controls, clip-paths, SVG embedding,
/// and dithered gradient painters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaintSurface {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl PaintSurface {
    pub fn new(width: u32, height: u32) -> Self {
        let byte_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            pixels: vec![0; byte_len],
        }
    }

    pub fn filled(width: u32, height: u32, color: Rgba8) -> Self {
        let mut surface = Self::new(width, height);
        surface.fill(color);
        surface
    }

    pub fn fill(&mut self, color: Rgba8) {
        for chunk in self.pixels.chunks_exact_mut(4) {
            chunk[0] = color.r;
            chunk[1] = color.g;
            chunk[2] = color.b;
            chunk[3] = color.a;
        }
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> Rgba8 {
        if x >= self.width || y >= self.height {
            return Rgba8::TRANSPARENT;
        }
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Rgba8::new(
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        )
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, color: Rgba8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.pixels[i] = color.r;
        self.pixels[i + 1] = color.g;
        self.pixels[i + 2] = color.b;
        self.pixels[i + 3] = color.a;
    }

    /// Alpha-composite `color` scaled by `coverage` (`0.0..=1.0`) over `(x, y)`.
    #[inline]
    pub fn blend_pixel_cov(&mut self, x: u32, y: u32, color: Rgba8, coverage: f32) -> bool {
        if x >= self.width || y >= self.height || coverage <= 1e-4 || color.a == 0 {
            return false;
        }
        let src = if coverage >= 0.9999 {
            color
        } else {
            color.with_alpha_scale(coverage)
        };
        if src.a == 0 {
            return false;
        }
        let dst = self.pixel(x, y);
        self.set_pixel(x, y, src.over(dst));
        true
    }

    /// Multiply every pixel's alpha channel by the corresponding mask coverage.
    pub fn apply_alpha_mask(&mut self, mask: &AlphaMask) {
        let w = self.width.min(mask.width);
        let h = self.height.min(mask.height);
        for y in 0..self.height {
            for x in 0..self.width {
                let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
                if x < w && y < h {
                    let m = mask.coverage_at(x, y) as u16;
                    let a = self.pixels[i + 3] as u16;
                    let out_a = ((a * m + 127) / 255) as u8;
                    self.pixels[i + 3] = out_a;
                    if out_a == 0 {
                        self.pixels[i] = 0;
                        self.pixels[i + 1] = 0;
                        self.pixels[i + 2] = 0;
                    }
                } else {
                    self.pixels[i] = 0;
                    self.pixels[i + 1] = 0;
                    self.pixels[i + 2] = 0;
                    self.pixels[i + 3] = 0;
                }
            }
        }
    }

    /// Count pixels whose color differs from `bg`.
    pub fn count_pixels_differing_from(&self, bg: Rgba8) -> usize {
        let mut count = 0;
        for chunk in self.pixels.chunks_exact(4) {
            if chunk[0] != bg.r || chunk[1] != bg.g || chunk[2] != bg.b || chunk[3] != bg.a {
                count += 1;
            }
        }
        count
    }

    /// Fill an axis-aligned rectangle with sub-pixel edge anti-aliasing.
    pub fn fill_rect_aa(&mut self, rect: Rect2D, color: Rgba8) -> usize {
        if rect.is_empty() || color.a == 0 {
            return 0;
        }
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(rect, 1.0);
        let mut touched = 0;
        for py in y0..y1 {
            let cy0 = py as f32;
            let cy1 = cy0 + 1.0;
            let cov_y = (cy1.min(rect.bottom()) - cy0.max(rect.y)).clamp(0.0, 1.0);
            if cov_y <= 0.0 {
                continue;
            }
            for px in x0..x1 {
                let cx0 = px as f32;
                let cx1 = cx0 + 1.0;
                let cov_x = (cx1.min(rect.right()) - cx0.max(rect.x)).clamp(0.0, 1.0);
                let cov = cov_x * cov_y;
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Fill a rounded rectangle using an analytic per-corner elliptical SDF.
    pub fn fill_rounded_rect_aa(&mut self, rect: Rect2D, radii: Radii2D, color: Rgba8) -> usize {
        if rect.is_empty() || color.a == 0 {
            return 0;
        }
        let norm = radii.normalized_for(rect.width, rect.height);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(rect, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let sd = sdf_rounded_rect(x, y, rect, norm);
                let cov = sdf_to_coverage(sd);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Stroke a rounded rectangle (centered on the rectangle perimeter, or inset via `inset_stroke`).
    pub fn stroke_rounded_rect_aa(
        &mut self,
        rect: Rect2D,
        radii: Radii2D,
        stroke_width: f32,
        color: Rgba8,
    ) -> usize {
        if rect.is_empty() || stroke_width <= 0.0 || color.a == 0 {
            return 0;
        }
        let half = stroke_width * 0.5;
        let outer = rect.outset(half, half);
        let norm = radii.normalized_for(rect.width, rect.height);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(outer, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let sd = sdf_rounded_rect(x, y, rect, norm).abs() - half;
                let cov = sdf_to_coverage(sd);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Fill an anti-aliased circle.
    pub fn fill_circle_aa(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba8) -> usize {
        if radius <= 0.0 || color.a == 0 {
            return 0;
        }
        let bounds = Rect2D::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(bounds, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - cy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - cx;
                let sd = (dx * dx + dy * dy).sqrt() - radius;
                let cov = sdf_to_coverage(sd);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Stroke an anti-aliased circle perimeter.
    pub fn stroke_circle_aa(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        color: Rgba8,
    ) -> usize {
        if radius <= 0.0 || stroke_width <= 0.0 || color.a == 0 {
            return 0;
        }
        let half = stroke_width * 0.5;
        let outer_r = radius + half;
        let bounds = Rect2D::new(cx - outer_r, cy - outer_r, outer_r * 2.0, outer_r * 2.0);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(bounds, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - cy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - cx;
                let sd = ((dx * dx + dy * dy).sqrt() - radius).abs() - half;
                let cov = sdf_to_coverage(sd);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Fill an anti-aliased capsule (line segment with round end-caps).
    pub fn fill_capsule_aa(
        &mut self,
        p0: Point2D,
        p1: Point2D,
        radius: f32,
        color: Rgba8,
    ) -> usize {
        if radius <= 0.0 || color.a == 0 {
            return 0;
        }
        let min_x = p0.x.min(p1.x) - radius;
        let min_y = p0.y.min(p1.y) - radius;
        let max_x = p0.x.max(p1.x) + radius;
        let max_y = p0.y.max(p1.y) + radius;
        let bounds = Rect2D::new(min_x, min_y, max_x - min_x, max_y - min_y);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(bounds, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let sd = sdf_segment(x, y, p0, p1) - radius;
                let cov = sdf_to_coverage(sd);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Stroke a multi-segment polyline with round caps and joins via minimum-distance capsule union.
    pub fn stroke_polyline_round_aa(
        &mut self,
        points: &[Point2D],
        stroke_width: f32,
        color: Rgba8,
    ) -> usize {
        if points.len() < 2 || stroke_width <= 0.0 || color.a == 0 {
            return 0;
        }
        let radius = stroke_width * 0.5;
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let bounds = Rect2D::new(
            min_x - radius,
            min_y - radius,
            (max_x - min_x) + radius * 2.0,
            (max_y - min_y) + radius * 2.0,
        );
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(bounds, 1.5);
        let mut touched = 0;
        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let mut min_d = f32::INFINITY;
                for win in points.windows(2) {
                    let d = sdf_segment(x, y, win[0], win[1]);
                    if d < min_d {
                        min_d = d;
                    }
                }
                let cov = sdf_to_coverage(min_d - radius);
                if self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Paint a soft Gaussian-approximated drop shadow under a circle (used for Material slider thumbs
    /// and Android selection handles).
    pub fn fill_circle_shadow_aa(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        blur: f32,
        color: Rgba8,
    ) -> usize {
        if radius <= 0.0 || blur <= 0.0 || color.a == 0 {
            return 0;
        }
        let extent = radius + blur * 2.0;
        let bounds = Rect2D::new(cx - extent, cy - extent, extent * 2.0, extent * 2.0);
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(bounds, 1.0);
        let mut touched = 0;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - cy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                let cov = if d <= 0.0 {
                    1.0
                } else {
                    let t = d / (blur * 1.5);
                    (-t * t * 2.2).exp()
                };
                if cov > 0.004 && self.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Blit another `PaintSurface` onto `self` through an affine transform, optional viewport
    /// clip rectangle, optional alpha mask, and global opacity.
    pub fn blit_transformed(
        &mut self,
        src: &PaintSurface,
        transform: &Transform2D,
        clip_rect: Option<Rect2D>,
        clip_mask: Option<&AlphaMask>,
        opacity: f32,
    ) -> usize {
        if src.width == 0 || src.height == 0 || opacity <= 1e-4 {
            return 0;
        }
        let Some(inv) = transform.invert() else {
            return 0;
        };
        let src_rect = Rect2D::new(0.0, 0.0, src.width as f32, src.height as f32);
        let mut dst_bounds = transform.transform_rect_bounds(src_rect);
        if let Some(cr) = clip_rect {
            dst_bounds = dst_bounds.intersect(cr);
        }
        if dst_bounds.is_empty() {
            return 0;
        }
        let (x0, y0, x1, y1) = self.clamped_pixel_bounds(dst_bounds, 1.0);
        let mut touched = 0;
        for py in y0..y1 {
            let dy = py as f32 + 0.5;
            for px in x0..x1 {
                let dx = px as f32 + 0.5;
                if let Some(cr) = clip_rect {
                    if !cr.contains(dx, dy) {
                        continue;
                    }
                }
                let mask_cov = match clip_mask {
                    Some(m) => m.coverage_at(px, py) as f32 / 255.0,
                    None => 1.0,
                };
                if mask_cov <= 1e-4 {
                    continue;
                }
                let sp = inv.transform_point(Point2D::new(dx, dy));
                if sp.x < 0.0 || sp.y < 0.0 || sp.x >= src.width as f32 || sp.y >= src.height as f32
                {
                    continue;
                }
                let sampled = sample_surface_bilinear(src, sp.x - 0.5, sp.y - 0.5);
                if self.blend_pixel_cov(px, py, sampled, opacity * mask_cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    #[inline]
    fn clamped_pixel_bounds(&self, rect: Rect2D, pad: f32) -> (u32, u32, u32, u32) {
        let x0 = (rect.x - pad).floor().max(0.0).min(self.width as f32) as u32;
        let y0 = (rect.y - pad).floor().max(0.0).min(self.height as f32) as u32;
        let x1 = (rect.right() + pad)
            .ceil()
            .max(0.0)
            .min(self.width as f32) as u32;
        let y1 = (rect.bottom() + pad)
            .ceil()
            .max(0.0)
            .min(self.height as f32) as u32;
        (x0, y0, x1, y1)
    }
}

/// Bilinear RGBA8 sampling with clamped edge coordinates.
fn sample_surface_bilinear(src: &PaintSurface, x: f32, y: f32) -> Rgba8 {
    let max_x = (src.width.saturating_sub(1)) as f32;
    let max_y = (src.height.saturating_sub(1)) as f32;
    let cx = x.clamp(0.0, max_x);
    let cy = y.clamp(0.0, max_y);
    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(src.width.saturating_sub(1));
    let y1 = (y0 + 1).min(src.height.saturating_sub(1));
    let fx = cx - x0 as f32;
    let fy = cy - y0 as f32;

    let c00 = src.pixel(x0, y0);
    let c10 = src.pixel(x1, y0);
    let c01 = src.pixel(x0, y1);
    let c11 = src.pixel(x1, y1);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let a = c00.a as f32 * w00 + c10.a as f32 * w10 + c01.a as f32 * w01 + c11.a as f32 * w11;
    if a <= 1e-4 {
        return Rgba8::TRANSPARENT;
    }
    let r = (c00.r as f32 * c00.a as f32 * w00
        + c10.r as f32 * c10.a as f32 * w10
        + c01.r as f32 * c01.a as f32 * w01
        + c11.r as f32 * c11.a as f32 * w11)
        / a;
    let g = (c00.g as f32 * c00.a as f32 * w00
        + c10.g as f32 * c10.a as f32 * w10
        + c01.g as f32 * c01.a as f32 * w01
        + c11.g as f32 * c11.a as f32 * w11)
        / a;
    let b = (c00.b as f32 * c00.a as f32 * w00
        + c10.b as f32 * c10.a as f32 * w10
        + c01.b as f32 * c01.a as f32 * w01
        + c11.b as f32 * c11.a as f32 * w11)
        / a;
    Rgba8::new(
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
        a.round().clamp(0.0, 255.0) as u8,
    )
}

/// Convert signed distance (`< 0` inside, `> 0` outside) to smooth anti-aliased coverage `[0, 1]`.
#[inline]
fn sdf_to_coverage(sd: f32) -> f32 {
    (0.5 - sd).clamp(0.0, 1.0)
}

/// Analytic signed distance to a rounded rectangle with per-corner elliptical radii.
fn sdf_rounded_rect(x: f32, y: f32, rect: Rect2D, radii: Radii2D) -> f32 {
    let cx = rect.center_x();
    let cy = rect.center_y();
    let hx = rect.width * 0.5;
    let hy = rect.height * 0.5;
    let px = x - cx;
    let py = y - cy;

    let (rx, ry) = if px < 0.0 {
        if py < 0.0 {
            radii.tl
        } else {
            radii.bl
        }
    } else if py < 0.0 {
        radii.tr
    } else {
        radii.br
    };

    let ax = px.abs();
    let ay = py.abs();
    if rx <= 1e-4 || ry <= 1e-4 {
        let qx = ax - hx;
        let qy = ay - hy;
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        let inside = qx.max(qy).min(0.0);
        return outside + inside;
    }

    let ix = hx - rx;
    let iy = hy - ry;
    if ax <= ix || ay <= iy {
        let qx = ax - hx;
        let qy = ay - hy;
        return qx.max(qy);
    }

    let dx = ax - ix;
    let dy = ay - iy;
    if (rx - ry).abs() < 1e-4 {
        (dx * dx + dy * dy).sqrt() - rx
    } else {
        sdf_ellipse_approx(dx, dy, rx, ry)
    }
}

/// Smooth gradient-normalized approximate SDF for an ellipse `(rx, ry)` in the first quadrant.
#[inline]
fn sdf_ellipse_approx(x: f32, y: f32, rx: f32, ry: f32) -> f32 {
    let rx = rx.max(1e-4);
    let ry = ry.max(1e-4);
    let nx = x / rx;
    let ny = y / ry;
    let k0 = (nx * nx + ny * ny).sqrt();
    if k0 < 1e-6 {
        return -rx.min(ry);
    }
    let gx = x / (rx * rx);
    let gy = y / (ry * ry);
    let k1 = (gx * gx + gy * gy).sqrt();
    k0 * (k0 - 1.0) / k1.max(1e-6)
}

/// Unsigned distance from `(x, y)` to the line segment `p0..p1`.
#[inline]
fn sdf_segment(x: f32, y: f32, p0: Point2D, p1: Point2D) -> f32 {
    let pax = x - p0.x;
    let pay = y - p0.y;
    let bax = p1.x - p0.x;
    let bay = p1.y - p0.y;
    let denom = bax * bax + bay * bay;
    let h = if denom <= 1e-8 {
        0.0
    } else {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance to an upward-pointing Android teardrop centered at `(0, 0)` with tip at
/// `(0, -tip_dist)` and circular bulb of radius `r` at `(0, 0)`.
fn sdf_teardrop_local(lx: f32, ly: f32, r: f32) -> f32 {
    // Classic Android Material teardrop: a circle of radius `r` merged with a 45-degree
    // corner tangent meeting at the apex `(0, -r * sqrt(2))`.
    let ax = lx.abs();
    let sqrt2 = std::f32::consts::SQRT_2;
    let tip_y = -r * sqrt2;
    // Lower half & circular belly
    let d_circle = (ax * ax + ly * ly).sqrt() - r;
    // Upper tangent wedge: lines at 45 degrees from `(0, tip_y)` through `(+-r/sqrt2, -r/sqrt2)`
    let tang_y = -r / sqrt2;
    if ly >= tang_y {
        d_circle
    } else {
        // Signed distance to the 45-degree triangle apex `(0, tip_y)` -> `(r/sqrt2, tang_y)`
        // Normal to right edge pointing outward: `(1/sqrt2, -1/sqrt2)`.
        let d_edge = (ax - (ly - tip_y)) / sqrt2;
        if ly < tip_y && ax < -(ly - tip_y) {
            // Above apex: Euclidean distance to tip vertex
            (ax * ax + (ly - tip_y) * (ly - tip_y)).sqrt()
        } else {
            d_edge.max(d_circle.min(0.0))
        }
    }
}

fn parse_number_list(s: &str) -> Result<Vec<f32>, ClipPathParseError> {
    let mut out = Vec::new();
    for tok in s.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        let v: f32 = tok
            .parse()
            .map_err(|_| ClipPathParseError::new(format!("invalid number '{tok}'")))?;
        if !v.is_finite() {
            return Err(ClipPathParseError::new(format!("non-finite number '{tok}'")));
        }
        out.push(v);
    }
    Ok(out)
}

// ============================================================================
// Section 1: Chrome Android Native Form Control Painter (D-13..D-15)
// ============================================================================

/// CSS `accent-color` value for Chrome Android native form controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccentColor {
    /// Browser default Chrome Material Blue (`#1A73E8` light / `#8AB4F8` dark).
    #[default]
    Auto,
    /// Explicit author-supplied `accent-color`.
    Custom(Rgba8),
}

impl AccentColor {
    /// Resolve the active fill color for the given theme.
    pub fn resolve(self, theme: ControlTheme) -> Rgba8 {
        match self {
            Self::Auto => match theme {
                ControlTheme::Light => Rgba8::from_hex_rgb(0x1A73E8),
                ControlTheme::Dark => Rgba8::from_hex_rgb(0x8AB4F8),
                ControlTheme::HighContrastLight => Rgba8::from_hex_rgb(0x0047AB),
                ControlTheme::HighContrastDark => Rgba8::from_hex_rgb(0xA8C7FA),
            },
            Self::Custom(c) => c.with_alpha(255),
        }
    }

    /// Pick a WCAG-contrasting foreground color (white or near-black) for glyphs
    /// painted atop the accent color (e.g. checkbox checkmark / indeterminate bar).
    pub fn contrasting_foreground(self, theme: ControlTheme) -> Rgba8 {
        let bg = self.resolve(theme);
        let white = Rgba8::WHITE;
        let dark = Rgba8::from_hex_rgb(0x1F1F1F);
        if bg.contrast_ratio(white) >= bg.contrast_ratio(dark) {
            white
        } else {
            dark
        }
    }
}

/// Visual theme for Chrome Android native form controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlTheme {
    #[default]
    Light,
    Dark,
    HighContrastLight,
    HighContrastDark,
}

/// Resolved Chrome Android Material palette for a theme + accent combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlThemePalette {
    pub accent: Rgba8,
    pub accent_hover: Rgba8,
    pub accent_pressed: Rgba8,
    pub on_accent: Rgba8,
    pub surface: Rgba8,
    pub surface_disabled: Rgba8,
    pub border: Rgba8,
    pub border_hover: Rgba8,
    pub border_disabled: Rgba8,
    pub track_inactive: Rgba8,
    pub track_disabled: Rgba8,
    pub tick_mark: Rgba8,
    pub thumb_shadow: Rgba8,
    pub state_halo_hover: Rgba8,
    pub state_halo_active: Rgba8,
    pub chevron: Rgba8,
    pub chevron_disabled: Rgba8,
    pub meter_optimum: Rgba8,
    pub meter_suboptimum: Rgba8,
    pub meter_even_less_good: Rgba8,
    pub focus_outer: Rgba8,
    pub focus_inner: Rgba8,
    pub selection_bg: Rgba8,
    pub selection_handle: Rgba8,
    pub invalid_border: Rgba8,
}

impl ControlThemePalette {
    pub fn resolve(theme: ControlTheme, accent_spec: AccentColor) -> Self {
        let accent = accent_spec.resolve(theme);
        let on_accent = accent_spec.contrasting_foreground(theme);
        match theme {
            ControlTheme::Light => Self {
                accent,
                accent_hover: accent.mix_srgb(Rgba8::BLACK, 0.08),
                accent_pressed: accent.mix_srgb(Rgba8::BLACK, 0.16),
                on_accent,
                surface: Rgba8::WHITE,
                surface_disabled: Rgba8::from_hex_rgb(0xF1F3F4),
                border: Rgba8::from_hex_rgb(0x767676),
                border_hover: Rgba8::from_hex_rgb(0x3C4043),
                border_disabled: Rgba8::from_hex_rgb(0xBDC1C6),
                track_inactive: Rgba8::from_hex_rgb(0xDDE3EA),
                track_disabled: Rgba8::from_hex_rgb(0xE8EAED),
                tick_mark: Rgba8::from_hex_rgb(0x5F6368),
                thumb_shadow: Rgba8::new(0, 0, 0, 64),
                state_halo_hover: accent.with_alpha(28),
                state_halo_active: accent.with_alpha(48),
                chevron: Rgba8::from_hex_rgb(0x3C4043),
                chevron_disabled: Rgba8::from_hex_rgb(0x9AA0A6),
                meter_optimum: Rgba8::from_hex_rgb(0x1E8E3E),
                meter_suboptimum: Rgba8::from_hex_rgb(0xF9AB00),
                meter_even_less_good: Rgba8::from_hex_rgb(0xD93025),
                focus_outer: Rgba8::from_hex_rgb(0x101010),
                focus_inner: Rgba8::WHITE,
                selection_bg: accent.with_alpha(76),
                selection_handle: accent,
                invalid_border: Rgba8::from_hex_rgb(0xD93025),
            },
            ControlTheme::Dark => Self {
                accent,
                accent_hover: accent.mix_srgb(Rgba8::WHITE, 0.10),
                accent_pressed: accent.mix_srgb(Rgba8::WHITE, 0.20),
                on_accent,
                surface: Rgba8::from_hex_rgb(0x202124),
                surface_disabled: Rgba8::from_hex_rgb(0x2D2E31),
                border: Rgba8::from_hex_rgb(0x9AA0A6),
                border_hover: Rgba8::from_hex_rgb(0xE8EAED),
                border_disabled: Rgba8::from_hex_rgb(0x5F6368),
                track_inactive: Rgba8::from_hex_rgb(0x4A4D52),
                track_disabled: Rgba8::from_hex_rgb(0x3C4043),
                tick_mark: Rgba8::from_hex_rgb(0xBDC1C6),
                thumb_shadow: Rgba8::new(0, 0, 0, 110),
                state_halo_hover: accent.with_alpha(36),
                state_halo_active: accent.with_alpha(64),
                chevron: Rgba8::from_hex_rgb(0xE8EAED),
                chevron_disabled: Rgba8::from_hex_rgb(0x5F6368),
                meter_optimum: Rgba8::from_hex_rgb(0x81C995),
                meter_suboptimum: Rgba8::from_hex_rgb(0xFDD663),
                meter_even_less_good: Rgba8::from_hex_rgb(0xF28B82),
                focus_outer: Rgba8::WHITE,
                focus_inner: Rgba8::from_hex_rgb(0x101010),
                selection_bg: accent.with_alpha(96),
                selection_handle: accent,
                invalid_border: Rgba8::from_hex_rgb(0xF28B82),
            },
            ControlTheme::HighContrastLight => Self {
                accent,
                accent_hover: accent.mix_srgb(Rgba8::BLACK, 0.14),
                accent_pressed: accent.mix_srgb(Rgba8::BLACK, 0.25),
                on_accent,
                surface: Rgba8::WHITE,
                surface_disabled: Rgba8::from_hex_rgb(0xE0E0E0),
                border: Rgba8::BLACK,
                border_hover: Rgba8::BLACK,
                border_disabled: Rgba8::from_hex_rgb(0x6E6E6E),
                track_inactive: Rgba8::from_hex_rgb(0xC0C0C0),
                track_disabled: Rgba8::from_hex_rgb(0xDCDCDC),
                tick_mark: Rgba8::BLACK,
                thumb_shadow: Rgba8::new(0, 0, 0, 80),
                state_halo_hover: accent.with_alpha(44),
                state_halo_active: accent.with_alpha(72),
                chevron: Rgba8::BLACK,
                chevron_disabled: Rgba8::from_hex_rgb(0x6E6E6E),
                meter_optimum: Rgba8::from_hex_rgb(0x0B6B2E),
                meter_suboptimum: Rgba8::from_hex_rgb(0xB06000),
                meter_even_less_good: Rgba8::from_hex_rgb(0xB31412),
                focus_outer: Rgba8::BLACK,
                focus_inner: Rgba8::WHITE,
                selection_bg: accent.with_alpha(110),
                selection_handle: accent,
                invalid_border: Rgba8::from_hex_rgb(0xB31412),
            },
            ControlTheme::HighContrastDark => Self {
                accent,
                accent_hover: accent.mix_srgb(Rgba8::WHITE, 0.14),
                accent_pressed: accent.mix_srgb(Rgba8::WHITE, 0.24),
                on_accent,
                surface: Rgba8::BLACK,
                surface_disabled: Rgba8::from_hex_rgb(0x262626),
                border: Rgba8::WHITE,
                border_hover: Rgba8::WHITE,
                border_disabled: Rgba8::from_hex_rgb(0x8A8A8A),
                track_inactive: Rgba8::from_hex_rgb(0x666666),
                track_disabled: Rgba8::from_hex_rgb(0x3D3D3D),
                tick_mark: Rgba8::WHITE,
                thumb_shadow: Rgba8::new(0, 0, 0, 140),
                state_halo_hover: accent.with_alpha(52),
                state_halo_active: accent.with_alpha(84),
                chevron: Rgba8::WHITE,
                chevron_disabled: Rgba8::from_hex_rgb(0x8A8A8A),
                meter_optimum: Rgba8::from_hex_rgb(0x5BB974),
                meter_suboptimum: Rgba8::from_hex_rgb(0xFDE293),
                meter_even_less_good: Rgba8::from_hex_rgb(0xF6AEA9),
                focus_outer: Rgba8::WHITE,
                focus_inner: Rgba8::BLACK,
                selection_bg: accent.with_alpha(128),
                selection_handle: accent,
                invalid_border: Rgba8::from_hex_rgb(0xF6AEA9),
            },
        }
    }
}

/// Interactive state of a native form control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlState {
    pub hovered: bool,
    pub active: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub disabled: bool,
    pub readonly: bool,
    pub rtl: bool,
    pub device_pixel_ratio: f32,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            hovered: false,
            active: false,
            focused: false,
            focus_visible: false,
            disabled: false,
            readonly: false,
            rtl: false,
            device_pixel_ratio: 1.0,
        }
    }
}

impl ControlState {
    pub fn normal() -> Self {
        Self::default()
    }

    pub fn disabled() -> Self {
        Self {
            disabled: true,
            ..Self::default()
        }
    }

    pub fn focus_visible() -> Self {
        Self {
            focused: true,
            focus_visible: true,
            ..Self::default()
        }
    }

    pub fn with_dpr(mut self, dpr: f32) -> Self {
        self.device_pixel_ratio = dpr.clamp(0.5, 4.0);
        self
    }

    #[inline]
    fn dpr(&self) -> f32 {
        self.device_pixel_ratio.clamp(0.5, 4.0)
    }
}

/// Tri-state value for `<input type="checkbox">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckboxValue {
    Unchecked,
    Checked,
    Indeterminate,
}

/// Orientation for `<input type="range">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RangeOrientation {
    #[default]
    Horizontal,
    Vertical,
}

/// Tick mark on an `<input type="range">` (`<datalist>` option).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeTickMark {
    pub value: f32,
}

/// Parameters for painting `<input type="range">`.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeSpec {
    pub min: f32,
    pub max: f32,
    pub value: f32,
    pub orientation: RangeOrientation,
    pub ticks: Vec<RangeTickMark>,
}

impl RangeSpec {
    pub fn new(min: f32, max: f32, value: f32) -> Self {
        Self {
            min,
            max,
            value,
            orientation: RangeOrientation::Horizontal,
            ticks: Vec::new(),
        }
    }

    /// Normalized thumb fraction in `[0.0, 1.0]`.
    pub fn fraction(&self) -> f32 {
        let span = self.max - self.min;
        if span.abs() <= 1e-6 {
            0.0
        } else {
            ((self.value - self.min) / span).clamp(0.0, 1.0)
        }
    }
}

/// Parameters for painting `<select>` native dropdown box & chevron.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectSpec {
    pub open: bool,
    pub border_radius: f32,
    pub chevron_size: f32,
}

impl Default for SelectSpec {
    fn default() -> Self {
        Self {
            open: false,
            border_radius: 4.0,
            chevron_size: 8.0,
        }
    }
}

/// Parameters for painting `<progress>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressSpec {
    /// `Some(v)` for determinate progress; `None` for indeterminate sliding animation.
    pub value: Option<f32>,
    pub max: f32,
    /// Animation phase in `[0.0, 1.0)` when indeterminate.
    pub indeterminate_phase: f32,
}

impl ProgressSpec {
    pub fn determinate(value: f32, max: f32) -> Self {
        Self {
            value: Some(value),
            max: max.max(1e-6),
            indeterminate_phase: 0.0,
        }
    }

    pub fn indeterminate(phase: f32) -> Self {
        Self {
            value: None,
            max: 1.0,
            indeterminate_phase: phase.rem_euclid(1.0),
        }
    }
}

/// HTML5 §4.10.14 `<meter>` semantic value region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterRegion {
    Optimum,
    Suboptimum,
    EvenLessGood,
}

/// Parameters for painting `<meter>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterSpec {
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub low: Option<f32>,
    pub high: Option<f32>,
    pub optimum: Option<f32>,
}

impl MeterSpec {
    pub fn new(value: f32, min: f32, max: f32) -> Self {
        Self {
            value,
            min,
            max,
            low: None,
            high: None,
            optimum: None,
        }
    }

    /// Fraction in `[0.0, 1.0]`.
    pub fn fraction(&self) -> f32 {
        let lo = self.min;
        let hi = self.max.max(lo);
        let span = hi - lo;
        if span <= 1e-6 {
            0.0
        } else {
            ((self.value.clamp(lo, hi) - lo) / span).clamp(0.0, 1.0)
        }
    }

    /// Classify the current value into Optimum / Suboptimum / EvenLessGood per HTML5 §4.10.14.
    pub fn region(&self) -> MeterRegion {
        let min = self.min;
        let max = self.max.max(min);
        let val = self.value.clamp(min, max);
        let low = self.low.unwrap_or(min).clamp(min, max);
        let high = self.high.unwrap_or(max).clamp(low, max);
        let opt = self
            .optimum
            .unwrap_or(min + (max - min) * 0.5)
            .clamp(min, max);

        if opt < low {
            // Optimal region is the low segment `[min, low]`
            if val <= low {
                MeterRegion::Optimum
            } else if val <= high {
                MeterRegion::Suboptimum
            } else {
                MeterRegion::EvenLessGood
            }
        } else if opt > high {
            // Optimal region is the high segment `[high, max]`
            if val >= high {
                MeterRegion::Optimum
            } else if val >= low {
                MeterRegion::Suboptimum
            } else {
                MeterRegion::EvenLessGood
            }
        } else {
            // Optimal region is the middle segment `[low, high]`
            if val >= low && val <= high {
                MeterRegion::Optimum
            } else {
                MeterRegion::Suboptimum
            }
        }
    }
}

/// Visual kind of a native form control to paint.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlKind {
    Checkbox(CheckboxValue),
    Radio { checked: bool },
    Range(RangeSpec),
    Select(SelectSpec),
    Progress(ProgressSpec),
    Meter(MeterSpec),
    Switch { checked: bool },
    Button { primary: bool, border_radius: f32 },
    TextField { border_radius: f32, invalid: bool },
}

/// Style of a `:focus-visible` focus ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusRingStyle {
    /// Chrome's dual-ring high-contrast ring (outer dark + inner white or vice-versa)
    /// guaranteed to be visible on any page background.
    #[default]
    DualRing,
    /// Single solid focus ring.
    Solid,
}

/// Configuration for `:focus-visible` focus ring painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocusRingSpec {
    pub outer_color: Rgba8,
    pub inner_color: Rgba8,
    pub outer_width: f32,
    pub inner_width: f32,
    pub offset: f32,
    pub radii: Radii2D,
    pub style: FocusRingStyle,
}

impl FocusRingSpec {
    pub fn for_palette(palette: &ControlThemePalette, radii: Radii2D, dpr: f32) -> Self {
        Self {
            outer_color: palette.focus_outer,
            inner_color: palette.focus_inner,
            outer_width: 2.0 * dpr,
            inner_width: 1.5 * dpr,
            offset: 2.0 * dpr,
            radii,
            style: FocusRingStyle::DualRing,
        }
    }
}

/// Orientation of an Android text-selection teardrop drag handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionHandleKind {
    /// Start-of-selection handle: teardrop pointing top-right toward the selection start.
    LeftTeardrop,
    /// End-of-selection handle: teardrop pointing top-left toward the selection end.
    RightTeardrop,
    /// Collapsed caret insertion handle: symmetrical teardrop pointing straight up.
    CenterInsertion,
}

/// Specification for an Android text-selection teardrop drag handle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionHandleSpec {
    pub kind: SelectionHandleKind,
    /// Anchor point `(x, y)` where the tip of the handle touches the bottom of the caret/selection.
    pub anchor_x: f32,
    pub anchor_y: f32,
    /// Bulb radius in CSS pixels (typically `10.0..=12.0`).
    pub radius: f32,
    /// Optional explicit color (defaults to palette `selection_handle`).
    pub color: Option<Rgba8>,
    pub shadow: bool,
    pub dpr: f32,
}

impl SelectionHandleSpec {
    pub fn new(kind: SelectionHandleKind, anchor_x: f32, anchor_y: f32, radius: f32) -> Self {
        Self {
            kind,
            anchor_x,
            anchor_y,
            radius: radius.max(3.0),
            color: None,
            shadow: true,
            dpr: 1.0,
        }
    }
}

/// Blinking text caret specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaretSpec {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub width: f32,
    pub color: Option<Rgba8>,
}

/// Composite text selection range (highlight rects + optional Android handles & caret).
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionRangeSpec {
    pub rects: Vec<Rect2D>,
    pub highlight_color: Option<Rgba8>,
    pub start_handle: Option<SelectionHandleSpec>,
    pub end_handle: Option<SelectionHandleSpec>,
    pub caret: Option<CaretSpec>,
}

/// Diagnostic summary returned after painting a native control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlPaintMetrics {
    pub pixels_touched: usize,
    pub focus_ring_painted: bool,
    pub active_accent: Rgba8,
    pub accent_contrast_ratio: f32,
}

/// Chrome Android Material native form control painter.
#[derive(Debug, Clone, Copy)]
pub struct NativeControlPainter {
    pub theme: ControlTheme,
    pub accent: AccentColor,
    pub palette: ControlThemePalette,
}

impl NativeControlPainter {
    pub fn new(theme: ControlTheme, accent: AccentColor) -> Self {
        let palette = ControlThemePalette::resolve(theme, accent);
        Self {
            theme,
            accent,
            palette,
        }
    }

    /// Paint any supported Chrome Android native form control into `surface`.
    pub fn paint_control(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        kind: &ControlKind,
        state: &ControlState,
    ) -> ControlPaintMetrics {
        let (mut touched, focus_radii) = match kind {
            ControlKind::Checkbox(val) => {
                let n = self.paint_checkbox(surface, rect, *val, state);
                let r = (rect.width.min(rect.height) * 0.14).max(2.0 * state.dpr());
                (n, Radii2D::uniform(r))
            }
            ControlKind::Radio { checked } => {
                let n = self.paint_radio(surface, rect, *checked, state);
                let r = rect.width.min(rect.height) * 0.5;
                (n, Radii2D::uniform(r))
            }
            ControlKind::Range(spec) => {
                let n = self.paint_range(surface, rect, spec, state);
                (n, Radii2D::uniform(4.0 * state.dpr()))
            }
            ControlKind::Select(spec) => {
                let n = self.paint_select(surface, rect, spec, state);
                (n, Radii2D::uniform(spec.border_radius * state.dpr()))
            }
            ControlKind::Progress(spec) => {
                let n = self.paint_progress(surface, rect, spec, state);
                (n, Radii2D::uniform(rect.height * 0.5))
            }
            ControlKind::Meter(spec) => {
                let n = self.paint_meter(surface, rect, spec, state);
                (n, Radii2D::uniform(rect.height * 0.5))
            }
            ControlKind::Switch { checked } => {
                let n = self.paint_switch(surface, rect, *checked, state);
                (n, Radii2D::uniform(rect.height * 0.5))
            }
            ControlKind::Button {
                primary,
                border_radius,
            } => {
                let n = self.paint_button(surface, rect, *primary, *border_radius, state);
                (n, Radii2D::uniform(*border_radius * state.dpr()))
            }
            ControlKind::TextField {
                border_radius,
                invalid,
            } => {
                let n = self.paint_text_field(surface, rect, *border_radius, *invalid, state);
                (n, Radii2D::uniform(*border_radius * state.dpr()))
            }
        };

        let mut focus_ring_painted = false;
        if state.focus_visible && !state.disabled {
            let ring_spec = FocusRingSpec::for_palette(&self.palette, focus_radii, state.dpr());
            touched += self.paint_focus_ring(surface, rect, &ring_spec);
            focus_ring_painted = true;
        }

        ControlPaintMetrics {
            pixels_touched: touched,
            focus_ring_painted,
            active_accent: self.palette.accent,
            accent_contrast_ratio: self.palette.accent.contrast_ratio(self.palette.on_accent),
        }
    }

    fn effective_accent(&self, state: &ControlState) -> Rgba8 {
        if state.disabled {
            self.palette.border_disabled
        } else if state.active {
            self.palette.accent_pressed
        } else if state.hovered {
            self.palette.accent_hover
        } else {
            self.palette.accent
        }
    }

    fn effective_border(&self, state: &ControlState) -> Rgba8 {
        if state.disabled {
            self.palette.border_disabled
        } else if state.hovered || state.focused {
            self.palette.border_hover
        } else {
            self.palette.border
        }
    }

    /// Paint `<input type="checkbox">` (unchecked, checked, indeterminate, disabled).
    pub fn paint_checkbox(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        value: CheckboxValue,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let side = rect.width.min(rect.height);
        let box_rect = Rect2D::new(
            rect.center_x() - side * 0.5,
            rect.center_y() - side * 0.5,
            side,
            side,
        );
        let radius = (side * 0.14).max(2.0 * dpr);
        let radii = Radii2D::uniform(radius);
        let mut touched = 0;

        // Material touch/hover halo
        if !state.disabled && (state.hovered || state.active) {
            let halo_color = if state.active {
                self.palette.state_halo_active
            } else {
                self.palette.state_halo_hover
            };
            touched += surface.fill_circle_aa(
                box_rect.center_x(),
                box_rect.center_y(),
                side * 0.82,
                halo_color,
            );
        }

        match value {
            CheckboxValue::Unchecked => {
                let fill = if state.disabled {
                    self.palette.surface_disabled
                } else {
                    self.palette.surface
                };
                let stroke = (side * 0.11).clamp(1.5 * dpr, 3.0 * dpr);
                touched += surface.fill_rounded_rect_aa(box_rect, radii, fill);
                let inner = box_rect.inset(stroke * 0.5, stroke * 0.5);
                touched += surface.stroke_rounded_rect_aa(
                    inner,
                    radii.offset(-stroke * 0.5),
                    stroke,
                    self.effective_border(state),
                );
            }
            CheckboxValue::Checked => {
                let fill = self.effective_accent(state);
                let fg = if state.disabled {
                    self.palette.surface
                } else {
                    self.palette.on_accent
                };
                touched += surface.fill_rounded_rect_aa(box_rect, radii, fill);
                // Crisp 2-segment Material checkmark
                let p0 = Point2D::new(box_rect.x + side * 0.21, box_rect.y + side * 0.52);
                let p1 = Point2D::new(box_rect.x + side * 0.42, box_rect.y + side * 0.73);
                let p2 = Point2D::new(box_rect.x + side * 0.80, box_rect.y + side * 0.28);
                let stroke = (side * 0.13).clamp(1.6 * dpr, 4.0 * dpr);
                touched += surface.stroke_polyline_round_aa(&[p0, p1, p2], stroke, fg);
            }
            CheckboxValue::Indeterminate => {
                let fill = self.effective_accent(state);
                let fg = if state.disabled {
                    self.palette.surface
                } else {
                    self.palette.on_accent
                };
                touched += surface.fill_rounded_rect_aa(box_rect, radii, fill);
                let bar_y = box_rect.center_y();
                let p0 = Point2D::new(box_rect.x + side * 0.24, bar_y);
                let p1 = Point2D::new(box_rect.x + side * 0.76, bar_y);
                let bar_r = (side * 0.065).clamp(0.9 * dpr, 2.5 * dpr);
                touched += surface.fill_capsule_aa(p0, p1, bar_r, fg);
            }
        }
        touched
    }

    /// Paint `<input type="radio">` (unchecked, checked, disabled).
    pub fn paint_radio(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        checked: bool,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let diameter = rect.width.min(rect.height);
        let cx = rect.center_x();
        let cy = rect.center_y();
        let outer_r = diameter * 0.5;
        let stroke = (diameter * 0.11).clamp(1.5 * dpr, 3.0 * dpr);
        let mut touched = 0;

        if !state.disabled && (state.hovered || state.active) {
            let halo = if state.active {
                self.palette.state_halo_active
            } else {
                self.palette.state_halo_hover
            };
            touched += surface.fill_circle_aa(cx, cy, outer_r * 1.45, halo);
        }

        let fill = if state.disabled {
            self.palette.surface_disabled
        } else {
            self.palette.surface
        };
        touched += surface.fill_circle_aa(cx, cy, outer_r, fill);

        let ring_color = if checked {
            self.effective_accent(state)
        } else {
            self.effective_border(state)
        };
        touched += surface.stroke_circle_aa(cx, cy, outer_r - stroke * 0.5, stroke, ring_color);

        if checked {
            let dot_r = (outer_r * 0.52).max(2.0 * dpr);
            touched += surface.fill_circle_aa(cx, cy, dot_r, ring_color);
        }
        touched
    }

    /// Paint `<input type="range">` with rounded track, active fill, optional tick marks,
    /// and elevated Material circular thumb.
    pub fn paint_range(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &RangeSpec,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let frac = spec.fraction();
        let mut touched = 0;

        let track_color = if state.disabled {
            self.palette.track_disabled
        } else {
            self.palette.track_inactive
        };
        let active_color = self.effective_accent(state);

        match spec.orientation {
            RangeOrientation::Horizontal => {
                let thumb_r = (rect.height * 0.42).clamp(6.0 * dpr, 14.0 * dpr);
                let track_h = (rect.height * 0.22).clamp(3.0 * dpr, 6.0 * dpr);
                let track_r = track_h * 0.5;
                let cy = rect.center_y();
                let x_start = rect.x + thumb_r;
                let x_end = (rect.right() - thumb_r).max(x_start);
                let visual_frac = if state.rtl { 1.0 - frac } else { frac };
                let thumb_x = x_start + (x_end - x_start) * visual_frac;

                // Full inactive track
                touched += surface.fill_capsule_aa(
                    Point2D::new(x_start, cy),
                    Point2D::new(x_end, cy),
                    track_r,
                    track_color,
                );

                // Active filled track segment
                let (act_a, act_b) = if state.rtl {
                    (thumb_x, x_end)
                } else {
                    (x_start, thumb_x)
                };
                if (act_b - act_a).abs() > 0.25 {
                    touched += surface.fill_capsule_aa(
                        Point2D::new(act_a, cy),
                        Point2D::new(act_b, cy),
                        track_r,
                        active_color,
                    );
                }

                // Tick marks below or on track
                let span = (spec.max - spec.min).abs();
                if span > 1e-6 {
                    let tick_w = (1.5 * dpr).max(1.0);
                    let tick_h = (4.0 * dpr).min(rect.height * 0.25);
                    let tick_y = (cy + track_r + 2.0 * dpr).min(rect.bottom() - tick_h);
                    for tick in &spec.ticks {
                        let tf = ((tick.value - spec.min) / (spec.max - spec.min)).clamp(0.0, 1.0);
                        let vf = if state.rtl { 1.0 - tf } else { tf };
                        let tx = x_start + (x_end - x_start) * vf;
                        touched += surface.fill_rect_aa(
                            Rect2D::new(tx - tick_w * 0.5, tick_y, tick_w, tick_h),
                            self.palette.tick_mark,
                        );
                    }
                }

                // Thumb halo & shadow & bulb
                if !state.disabled && (state.hovered || state.active) {
                    let halo = if state.active {
                        self.palette.state_halo_active
                    } else {
                        self.palette.state_halo_hover
                    };
                    touched += surface.fill_circle_aa(thumb_x, cy, thumb_r * 1.65, halo);
                }
                if !state.disabled {
                    touched += surface.fill_circle_shadow_aa(
                        thumb_x,
                        cy + 1.0 * dpr,
                        thumb_r,
                        2.5 * dpr,
                        self.palette.thumb_shadow,
                    );
                }
                touched += surface.fill_circle_aa(thumb_x, cy, thumb_r, active_color);
            }
            RangeOrientation::Vertical => {
                let thumb_r = (rect.width * 0.42).clamp(6.0 * dpr, 14.0 * dpr);
                let track_w = (rect.width * 0.22).clamp(3.0 * dpr, 6.0 * dpr);
                let track_r = track_w * 0.5;
                let cx = rect.center_x();
                let y_top = rect.y + thumb_r;
                let y_bottom = (rect.bottom() - thumb_r).max(y_top);
                // Vertical sliders grow upward from bottom (min) to top (max)
                let thumb_y = y_bottom - (y_bottom - y_top) * frac;

                touched += surface.fill_capsule_aa(
                    Point2D::new(cx, y_top),
                    Point2D::new(cx, y_bottom),
                    track_r,
                    track_color,
                );
                if (y_bottom - thumb_y).abs() > 0.25 {
                    touched += surface.fill_capsule_aa(
                        Point2D::new(cx, thumb_y),
                        Point2D::new(cx, y_bottom),
                        track_r,
                        active_color,
                    );
                }
                if !state.disabled {
                    touched += surface.fill_circle_shadow_aa(
                        cx,
                        thumb_y + 1.0 * dpr,
                        thumb_r,
                        2.5 * dpr,
                        self.palette.thumb_shadow,
                    );
                }
                touched += surface.fill_circle_aa(cx, thumb_y, thumb_r, active_color);
            }
        }
        touched
    }

    /// Paint `<select>` box and dropdown chevron arrow.
    pub fn paint_select(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &SelectSpec,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let radii = Radii2D::uniform(spec.border_radius * dpr);
        let fill = if state.disabled {
            self.palette.surface_disabled
        } else {
            self.palette.surface
        };
        let border = self.effective_border(state);
        let stroke = (1.25 * dpr).max(1.0);
        let mut touched = 0;

        touched += surface.fill_rounded_rect_aa(rect, radii, fill);
        let inset_rect = rect.inset(stroke * 0.5, stroke * 0.5);
        touched += surface.stroke_rounded_rect_aa(
            inset_rect,
            radii.offset(-stroke * 0.5),
            stroke,
            border,
        );

        // Chevron position (right side in LTR, left side in RTL)
        let chev = spec.chevron_size * dpr;
        let pad = (rect.height * 0.35).max(8.0 * dpr);
        let cx = if state.rtl {
            rect.x + pad
        } else {
            rect.right() - pad
        };
        let cy = rect.center_y();
        let half_w = chev * 0.5;
        let half_h = chev * 0.28;
        let pts = if spec.open {
            [
                Point2D::new(cx - half_w, cy + half_h),
                Point2D::new(cx, cy - half_h),
                Point2D::new(cx + half_w, cy + half_h),
            ]
        } else {
            [
                Point2D::new(cx - half_w, cy - half_h),
                Point2D::new(cx, cy + half_h),
                Point2D::new(cx + half_w, cy - half_h),
            ]
        };
        let chev_color = if state.disabled {
            self.palette.chevron_disabled
        } else {
            self.palette.chevron
        };
        touched += surface.stroke_polyline_round_aa(&pts, (1.6 * dpr).max(1.2), chev_color);
        touched
    }

    /// Paint `<progress>` bar (determinate fill or indeterminate sliding Material bar).
    pub fn paint_progress(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &ProgressSpec,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let radii = Radii2D::uniform(rect.height * 0.5);
        let track_color = if state.disabled {
            self.palette.track_disabled
        } else {
            self.palette.track_inactive
        };
        let fill_color = self.effective_accent(state);
        let mut touched = surface.fill_rounded_rect_aa(rect, radii, track_color);

        match spec.value {
            Some(val) => {
                let frac = (val / spec.max.max(1e-6)).clamp(0.0, 1.0);
                let fill_w = rect.width * frac;
                if fill_w > 0.5 {
                    let fill_rect = if state.rtl {
                        Rect2D::new(rect.right() - fill_w, rect.y, fill_w, rect.height)
                    } else {
                        Rect2D::new(rect.x, rect.y, fill_w, rect.height)
                    };
                    touched += surface.fill_rounded_rect_aa(fill_rect, radii, fill_color);
                }
            }
            None => {
                // Indeterminate Material sliding segment
                let phase = spec.indeterminate_phase.rem_euclid(1.0);
                let seg_w = rect.width * 0.35;
                let travel = rect.width + seg_w;
                let raw_start = rect.x - seg_w + travel * phase;
                let seg_rect = Rect2D::new(raw_start, rect.y, seg_w, rect.height).intersect(rect);
                if !seg_rect.is_empty() {
                    touched += surface.fill_rounded_rect_aa(seg_rect, radii, fill_color);
                }
            }
        }
        touched
    }

    /// Paint `<meter>` bar with HTML5 optimum / suboptimum / even-less-good semantic color.
    pub fn paint_meter(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &MeterSpec,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let radii = Radii2D::uniform(rect.height * 0.5);
        let track_color = if state.disabled {
            self.palette.track_disabled
        } else {
            self.palette.track_inactive
        };
        let fill_color = if state.disabled {
            self.palette.border_disabled
        } else {
            match spec.region() {
                MeterRegion::Optimum => self.palette.meter_optimum,
                MeterRegion::Suboptimum => self.palette.meter_suboptimum,
                MeterRegion::EvenLessGood => self.palette.meter_even_less_good,
            }
        };
        let mut touched = surface.fill_rounded_rect_aa(rect, radii, track_color);
        let fill_w = rect.width * spec.fraction();
        if fill_w > 0.5 {
            let fill_rect = if state.rtl {
                Rect2D::new(rect.right() - fill_w, rect.y, fill_w, rect.height)
            } else {
                Rect2D::new(rect.x, rect.y, fill_w, rect.height)
            };
            touched += surface.fill_rounded_rect_aa(fill_rect, radii, fill_color);
        }
        touched
    }

    /// Paint an Android Material toggle switch (`<input type="checkbox" switch>`).
    pub fn paint_switch(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        checked: bool,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let radii = Radii2D::uniform(rect.height * 0.5);
        let track_color = if checked {
            self.effective_accent(state)
        } else if state.disabled {
            self.palette.track_disabled
        } else {
            self.palette.track_inactive
        };
        let mut touched = surface.fill_rounded_rect_aa(rect, radii, track_color);
        let pad = (rect.height * 0.14).max(2.0 * dpr);
        let thumb_r = (rect.height * 0.5 - pad).max(2.0 * dpr);
        let cy = rect.center_y();
        let on_right = checked ^ state.rtl;
        let thumb_x = if on_right {
            rect.right() - pad - thumb_r
        } else {
            rect.x + pad + thumb_r
        };
        if !state.disabled {
            touched += surface.fill_circle_shadow_aa(
                thumb_x,
                cy + 0.8 * dpr,
                thumb_r,
                2.0 * dpr,
                self.palette.thumb_shadow,
            );
        }
        let thumb_color = if checked {
            self.palette.on_accent
        } else {
            self.palette.surface
        };
        touched += surface.fill_circle_aa(thumb_x, cy, thumb_r, thumb_color);
        touched
    }

    /// Paint a native `<button>`.
    pub fn paint_button(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        primary: bool,
        border_radius: f32,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let radii = Radii2D::uniform(border_radius * dpr);
        let mut touched = 0;
        if primary {
            let fill = self.effective_accent(state);
            touched += surface.fill_rounded_rect_aa(rect, radii, fill);
        } else {
            let fill = if state.disabled {
                self.palette.surface_disabled
            } else if state.active {
                self.palette.surface.mix_srgb(self.palette.border, 0.14)
            } else if state.hovered {
                self.palette.surface.mix_srgb(self.palette.border, 0.06)
            } else {
                self.palette.surface
            };
            let stroke = (1.25 * dpr).max(1.0);
            touched += surface.fill_rounded_rect_aa(rect, radii, fill);
            touched += surface.stroke_rounded_rect_aa(
                rect.inset(stroke * 0.5, stroke * 0.5),
                radii.offset(-stroke * 0.5),
                stroke,
                self.effective_border(state),
            );
        }
        touched
    }

    /// Paint a native `<input type="text">` / `<textarea>` chrome frame.
    pub fn paint_text_field(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        border_radius: f32,
        invalid: bool,
        state: &ControlState,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let dpr = state.dpr();
        let radii = Radii2D::uniform(border_radius * dpr);
        let fill = if state.disabled {
            self.palette.surface_disabled
        } else {
            self.palette.surface
        };
        let border = if invalid && !state.disabled {
            self.palette.invalid_border
        } else if state.focused && !state.disabled {
            self.palette.accent
        } else {
            self.effective_border(state)
        };
        let stroke = if state.focused && !state.disabled {
            (2.0 * dpr).max(1.5)
        } else {
            (1.25 * dpr).max(1.0)
        };
        let mut touched = surface.fill_rounded_rect_aa(rect, radii, fill);
        touched += surface.stroke_rounded_rect_aa(
            rect.inset(stroke * 0.5, stroke * 0.5),
            radii.offset(-stroke * 0.5),
            stroke,
            border,
        );
        touched
    }

    /// Paint a dual-ring high-contrast `:focus-visible` focus ring around `rect`.
    pub fn paint_focus_ring(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &FocusRingSpec,
    ) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let mut touched = 0;
        match spec.style {
            FocusRingStyle::DualRing => {
                // Inner ring sits immediately outside `rect + offset`
                let inner_expand = spec.offset + spec.inner_width * 0.5;
                let inner_rect = rect.outset(inner_expand, inner_expand);
                let inner_radii = spec.radii.offset(inner_expand);
                touched += surface.stroke_rounded_rect_aa(
                    inner_rect,
                    inner_radii,
                    spec.inner_width,
                    spec.inner_color,
                );
                // Outer ring wraps cleanly around the inner ring
                let outer_expand = spec.offset + spec.inner_width + spec.outer_width * 0.5;
                let outer_rect = rect.outset(outer_expand, outer_expand);
                let outer_radii = spec.radii.offset(outer_expand);
                touched += surface.stroke_rounded_rect_aa(
                    outer_rect,
                    outer_radii,
                    spec.outer_width,
                    spec.outer_color,
                );
            }
            FocusRingStyle::Solid => {
                let expand = spec.offset + spec.outer_width * 0.5;
                let ring_rect = rect.outset(expand, expand);
                let ring_radii = spec.radii.offset(expand);
                touched += surface.stroke_rounded_rect_aa(
                    ring_rect,
                    ring_radii,
                    spec.outer_width,
                    spec.outer_color,
                );
            }
        }
        touched
    }

    /// Paint translucent text selection highlight rectangles.
    pub fn paint_selection_highlight(
        &self,
        surface: &mut PaintSurface,
        rects: &[Rect2D],
        override_color: Option<Rgba8>,
    ) -> usize {
        let color = override_color.unwrap_or(self.palette.selection_bg);
        let mut touched = 0;
        for &r in rects {
            touched += surface.fill_rect_aa(r, color);
        }
        touched
    }

    /// Paint an Android Material teardrop selection drag handle anchored at `(anchor_x, anchor_y)`.
    pub fn paint_selection_handle(
        &self,
        surface: &mut PaintSurface,
        spec: &SelectionHandleSpec,
    ) -> usize {
        let dpr = spec.dpr.clamp(0.5, 4.0);
        let r = spec.radius * dpr;
        if r <= 0.5 {
            return 0;
        }
        let color = spec.color.unwrap_or(self.palette.selection_handle);
        let sqrt2 = std::f32::consts::SQRT_2;

        // Angle of rotation so the teardrop tip touches `(anchor_x, anchor_y)` and the bulb
        // hangs downward:
        // - CenterInsertion: tip straight up (angle = 0), bulb at `(anchor_x, anchor_y + r*sqrt2)`
        // - LeftTeardrop: tip top-right (angle = +45°), bulb at `(anchor_x - r, anchor_y + r)`
        // - RightTeardrop: tip top-left (angle = -45°), bulb at `(anchor_x + r, anchor_y + r)`
        let (bulb_x, bulb_y, cos_a, sin_a) = match spec.kind {
            SelectionHandleKind::CenterInsertion => {
                (spec.anchor_x, spec.anchor_y + r * sqrt2, 1.0_f32, 0.0_f32)
            }
            SelectionHandleKind::LeftTeardrop => {
                let inv_s2 = std::f32::consts::FRAC_1_SQRT_2;
                (spec.anchor_x - r, spec.anchor_y + r, inv_s2, inv_s2)
            }
            SelectionHandleKind::RightTeardrop => {
                let inv_s2 = std::f32::consts::FRAC_1_SQRT_2;
                (spec.anchor_x + r, spec.anchor_y + r, inv_s2, -inv_s2)
            }
        };

        let mut touched = 0;
        if spec.shadow {
            touched += surface.fill_circle_shadow_aa(
                bulb_x,
                bulb_y + 1.5 * dpr,
                r * 0.96,
                2.5 * dpr,
                self.palette.thumb_shadow,
            );
        }

        let extent = r * 1.65;
        let bounds = Rect2D::new(
            bulb_x - extent,
            bulb_y - extent,
            extent * 2.0,
            extent * 2.0,
        );
        let (x0, y0, x1, y1) = surface.clamped_pixel_bounds(bounds, 1.5);
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - bulb_y;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - bulb_x;
                // Rotate into teardrop local frame (inverse rotation by -angle)
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;
                let sd = sdf_teardrop_local(lx, ly, r);
                let cov = sdf_to_coverage(sd);
                if surface.blend_pixel_cov(px, py, color, cov) {
                    touched += 1;
                }
            }
        }
        touched
    }

    /// Paint a vertical text-editing caret.
    pub fn paint_caret(&self, surface: &mut PaintSurface, caret: &CaretSpec) -> usize {
        let color = caret.color.unwrap_or(self.palette.accent);
        let rect = Rect2D::new(
            caret.x - caret.width * 0.5,
            caret.y,
            caret.width.max(1.0),
            caret.height.max(0.0),
        );
        surface.fill_rect_aa(rect, color)
    }

    /// Paint a full text selection range: highlight rects, optional caret, and start/end handles.
    pub fn paint_selection_range(
        &self,
        surface: &mut PaintSurface,
        range: &SelectionRangeSpec,
    ) -> usize {
        let mut touched =
            self.paint_selection_highlight(surface, &range.rects, range.highlight_color);
        if let Some(caret) = &range.caret {
            touched += self.paint_caret(surface, caret);
        }
        if let Some(start) = &range.start_handle {
            touched += self.paint_selection_handle(surface, start);
        }
        if let Some(end) = &range.end_handle {
            touched += self.paint_selection_handle(surface, end);
        }
        touched
    }
}

// ============================================================================
// Section 2: CSS `clip-path` Engine (D-16..D-18)
// ============================================================================

/// SVG / CSS fill rule for polygon and path rasterization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Structured error returned by CSS `clip-path` or SVG path/transform parsers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipPathParseError {
    pub message: String,
}

impl ClipPathParseError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ClipPathParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "clip-path parse error: {}", self.message)
    }
}

impl std::error::Error for ClipPathParseError {}

/// CSS length or percentage resolved against a reference box dimension.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CssLength {
    Zero,
    Px(f32),
    Percent(f32),
}

impl CssLength {
    /// Resolve to CSS pixels against `reference` (e.g. box width, height, or diagonal).
    #[inline]
    pub fn resolve(self, reference: f32) -> f32 {
        match self {
            Self::Zero => 0.0,
            Self::Px(v) => v,
            Self::Percent(p) => (p / 100.0) * reference,
        }
    }

    pub fn parse(token: &str) -> Result<Self, ClipPathParseError> {
        let t = token.trim();
        if t.is_empty() {
            return Err(ClipPathParseError::new("empty CSS length"));
        }
        if t == "0" {
            return Ok(Self::Zero);
        }
        if let Some(pct) = t.strip_suffix('%') {
            let v: f32 = pct
                .trim()
                .parse()
                .map_err(|_| ClipPathParseError::new(format!("invalid percentage '{t}'")))?;
            if !v.is_finite() {
                return Err(ClipPathParseError::new(format!("non-finite percentage '{t}'")));
            }
            return Ok(Self::Percent(v));
        }
        if let Some(px) = t.strip_suffix("px") {
            let v: f32 = px
                .trim()
                .parse()
                .map_err(|_| ClipPathParseError::new(format!("invalid px length '{t}'")))?;
            if !v.is_finite() {
                return Err(ClipPathParseError::new(format!("non-finite px length '{t}'")));
            }
            return Ok(Self::Px(v));
        }
        // Unitless number accepted for convenience / 0
        let v: f32 = t
            .parse()
            .map_err(|_| ClipPathParseError::new(format!("invalid length '{t}'")))?;
        if !v.is_finite() {
            return Err(ClipPathParseError::new(format!("non-finite length '{t}'")));
        }
        Ok(Self::Px(v))
    }
}

/// Radius specification for CSS `circle()` and `ellipse()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CircleRadius {
    Length(CssLength),
    ClosestSide,
    FarthestSide,
}

impl Default for CircleRadius {
    fn default() -> Self {
        Self::ClosestSide
    }
}

/// 2D position inside a reference box (default `50% 50%`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position2D {
    pub x: CssLength,
    pub y: CssLength,
}

impl Default for Position2D {
    fn default() -> Self {
        Self {
            x: CssLength::Percent(50.0),
            y: CssLength::Percent(50.0),
        }
    }
}

impl Position2D {
    #[inline]
    pub fn resolve(self, rect: Rect2D) -> Point2D {
        Point2D::new(
            rect.x + self.x.resolve(rect.width),
            rect.y + self.y.resolve(rect.height),
        )
    }
}

/// Parsed CSS `inset(top right bottom left round ...)` specification.
#[derive(Debug, Clone, PartialEq)]
pub struct InsetSpec {
    pub top: CssLength,
    pub right: CssLength,
    pub bottom: CssLength,
    pub left: CssLength,
    pub radii_x: [CssLength; 4],
    pub radii_y: [CssLength; 4],
}

impl InsetSpec {
    pub fn resolve_rect_and_radii(&self, reference_box: Rect2D) -> (Rect2D, Radii2D) {
        let t = self.top.resolve(reference_box.height);
        let r = self.right.resolve(reference_box.width);
        let b = self.bottom.resolve(reference_box.height);
        let l = self.left.resolve(reference_box.width);

        let x = reference_box.x + l;
        let y = reference_box.y + t;
        let w = (reference_box.width - l - r).max(0.0);
        let h = (reference_box.height - t - b).max(0.0);
        let inset_rect = Rect2D::new(x, y, w, h);

        let radii = Radii2D::new(
            (
                self.radii_x[0].resolve(reference_box.width),
                self.radii_y[0].resolve(reference_box.height),
            ),
            (
                self.radii_x[1].resolve(reference_box.width),
                self.radii_y[1].resolve(reference_box.height),
            ),
            (
                self.radii_x[2].resolve(reference_box.width),
                self.radii_y[2].resolve(reference_box.height),
            ),
            (
                self.radii_x[3].resolve(reference_box.width),
                self.radii_y[3].resolve(reference_box.height),
            ),
        )
        .normalized_for(w, h);
        (inset_rect, radii)
    }
}

/// Parsed CSS `circle(radius at cx cy)` specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircleSpec {
    pub radius: CircleRadius,
    pub center: Position2D,
}

impl CircleSpec {
    pub fn resolve(&self, reference_box: Rect2D) -> (Point2D, f32) {
        let center = self.center.resolve(reference_box);
        let dx_left = (center.x - reference_box.x).abs();
        let dx_right = (reference_box.right() - center.x).abs();
        let dy_top = (center.y - reference_box.y).abs();
        let dy_bottom = (reference_box.bottom() - center.y).abs();
        let radius = match self.radius {
            CircleRadius::ClosestSide => dx_left.min(dx_right).min(dy_top).min(dy_bottom),
            CircleRadius::FarthestSide => dx_left.max(dx_right).max(dy_top).max(dy_bottom),
            CircleRadius::Length(len) => {
                // CSS Shapes §2.2: percentage circle radius resolves against sqrt(w^2 + h^2) / sqrt(2)
                let diag_ref = ((reference_box.width * reference_box.width
                    + reference_box.height * reference_box.height)
                    * 0.5)
                    .sqrt();
                len.resolve(diag_ref).max(0.0)
            }
        };
        (center, radius)
    }
}

/// Parsed CSS `ellipse(rx ry at cx cy)` specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EllipseSpec {
    pub rx: CircleRadius,
    pub ry: CircleRadius,
    pub center: Position2D,
}

impl EllipseSpec {
    pub fn resolve(&self, reference_box: Rect2D) -> (Point2D, f32, f32) {
        let center = self.center.resolve(reference_box);
        let dx_left = (center.x - reference_box.x).abs();
        let dx_right = (reference_box.right() - center.x).abs();
        let dy_top = (center.y - reference_box.y).abs();
        let dy_bottom = (reference_box.bottom() - center.y).abs();

        let rx = match self.rx {
            CircleRadius::ClosestSide => dx_left.min(dx_right),
            CircleRadius::FarthestSide => dx_left.max(dx_right),
            CircleRadius::Length(len) => len.resolve(reference_box.width).max(0.0),
        };
        let ry = match self.ry {
            CircleRadius::ClosestSide => dy_top.min(dy_bottom),
            CircleRadius::FarthestSide => dy_top.max(dy_bottom),
            CircleRadius::Length(len) => len.resolve(reference_box.height).max(0.0),
        };
        (center, rx, ry)
    }
}

/// Parsed CSS `polygon([evenodd|nonzero,] x1 y1, x2 y2, ...)` specification.
#[derive(Debug, Clone, PartialEq)]
pub struct PolygonSpec {
    pub fill_rule: FillRule,
    pub points: Vec<(CssLength, CssLength)>,
}

/// Parsed SVG path command (`M/L/H/V/C/S/Q/T/A/Z`, both absolute and relative).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgPathCommand {
    MoveTo {
        x: f32,
        y: f32,
        relative: bool,
    },
    LineTo {
        x: f32,
        y: f32,
        relative: bool,
    },
    HorizontalLineTo {
        x: f32,
        relative: bool,
    },
    VerticalLineTo {
        y: f32,
        relative: bool,
    },
    CubicTo {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        x: f32,
        y: f32,
        relative: bool,
    },
    SmoothCubicTo {
        x2: f32,
        y2: f32,
        x: f32,
        y: f32,
        relative: bool,
    },
    QuadraticTo {
        x1: f32,
        y1: f32,
        x: f32,
        y: f32,
        relative: bool,
    },
    SmoothQuadraticTo {
        x: f32,
        y: f32,
        relative: bool,
    },
    ArcTo {
        rx: f32,
        ry: f32,
        x_axis_rotation: f32,
        large_arc: bool,
        sweep: bool,
        x: f32,
        y: f32,
        relative: bool,
    },
    ClosePath,
}

/// Parsed CSS `path([evenodd|nonzero,] "M ...")` specification.
#[derive(Debug, Clone, PartialEq)]
pub struct PathClipSpec {
    pub fill_rule: FillRule,
    pub commands: Vec<SvgPathCommand>,
}

/// CSS `clip-path` basic shape or reference.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPathShape {
    None,
    Inset(InsetSpec),
    Circle(CircleSpec),
    Ellipse(EllipseSpec),
    Polygon(PolygonSpec),
    Path(PathClipSpec),
    UrlReference(String),
}

impl ClipPathShape {
    /// Parse a CSS `clip-path` value string.
    pub fn parse(input: &str) -> Result<Self, ClipPathParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        let open_idx = trimmed.find('(').ok_or_else(|| {
            ClipPathParseError::new(format!("expected shape function in '{trimmed}'"))
        })?;
        let close_idx = trimmed.rfind(')').ok_or_else(|| {
            ClipPathParseError::new(format!("missing closing ')' in '{trimmed}'"))
        })?;
        if close_idx <= open_idx {
            return Err(ClipPathParseError::new("malformed parentheses"));
        }
        let func = trimmed[..open_idx].trim().to_ascii_lowercase();
        let args = trimmed[open_idx + 1..close_idx].trim();

        match func.as_str() {
            "inset" => Ok(Self::Inset(parse_inset_args(args)?)),
            "circle" => Ok(Self::Circle(parse_circle_args(args)?)),
            "ellipse" => Ok(Self::Ellipse(parse_ellipse_args(args)?)),
            "polygon" => Ok(Self::Polygon(parse_polygon_args(args)?)),
            "path" => Ok(Self::Path(parse_path_clip_args(args)?)),
            "url" => {
                let id = args.trim().trim_matches(|c| c == '"' || c == '\'').trim();
                let clean = id.strip_prefix('#').unwrap_or(id);
                if clean.is_empty() {
                    return Err(ClipPathParseError::new("empty url() clip-path reference"));
                }
                Ok(Self::UrlReference(clean.to_string()))
            }
            _ => Err(ClipPathParseError::new(format!(
                "unsupported clip-path function '{func}'"
            ))),
        }
    }
}

fn expand_four_box_values(vals: &[CssLength]) -> Result<[CssLength; 4], ClipPathParseError> {
    match vals.len() {
        1 => Ok([vals[0], vals[0], vals[0], vals[0]]),
        2 => Ok([vals[0], vals[1], vals[0], vals[1]]),
        3 => Ok([vals[0], vals[1], vals[2], vals[1]]),
        4 => Ok([vals[0], vals[1], vals[2], vals[3]]),
        _ => Err(ClipPathParseError::new(format!(
            "expected 1..=4 values, got {}",
            vals.len()
        ))),
    }
}

fn parse_inset_args(args: &str) -> Result<InsetSpec, ClipPathParseError> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(ClipPathParseError::new("inset() requires at least 1 length"));
    }
    let round_pos = tokens.iter().position(|t| t.eq_ignore_ascii_case("round"));
    let (inset_tokens, round_tokens) = match round_pos {
        Some(idx) => (&tokens[..idx], Some(&tokens[idx + 1..])),
        None => (&tokens[..], None),
    };
    let mut inset_vals = Vec::with_capacity(inset_tokens.len());
    for tok in inset_tokens {
        inset_vals.push(CssLength::parse(tok)?);
    }
    let [top, right, bottom, left] = expand_four_box_values(&inset_vals)?;

    let (radii_x, radii_y) = if let Some(rt) = round_tokens {
        let joined = rt.join(" ");
        if let Some((lhs, rhs)) = joined.split_once('/') {
            let lx: Vec<CssLength> = lhs
                .split_whitespace()
                .map(CssLength::parse)
                .collect::<Result<_, _>>()?;
            let ly: Vec<CssLength> = rhs
                .split_whitespace()
                .map(CssLength::parse)
                .collect::<Result<_, _>>()?;
            (expand_four_box_values(&lx)?, expand_four_box_values(&ly)?)
        } else {
            let l: Vec<CssLength> = rt
                .iter()
                .map(|t| CssLength::parse(t))
                .collect::<Result<_, _>>()?;
            let expanded = expand_four_box_values(&l)?;
            (expanded, expanded)
        }
    } else {
        ([CssLength::Zero; 4], [CssLength::Zero; 4])
    };

    Ok(InsetSpec {
        top,
        right,
        bottom,
        left,
        radii_x,
        radii_y,
    })
}

fn parse_radius_token(token: &str) -> Result<CircleRadius, ClipPathParseError> {
    match token.to_ascii_lowercase().as_str() {
        "closest-side" => Ok(CircleRadius::ClosestSide),
        "farthest-side" => Ok(CircleRadius::FarthestSide),
        _ => Ok(CircleRadius::Length(CssLength::parse(token)?)),
    }
}

fn parse_position_tokens(tokens: &[&str]) -> Result<Position2D, ClipPathParseError> {
    if tokens.is_empty() {
        return Ok(Position2D::default());
    }
    let parse_axis_x = |t: &str| -> Result<CssLength, ClipPathParseError> {
        match t.to_ascii_lowercase().as_str() {
            "left" => Ok(CssLength::Percent(0.0)),
            "center" => Ok(CssLength::Percent(50.0)),
            "right" => Ok(CssLength::Percent(100.0)),
            _ => CssLength::parse(t),
        }
    };
    let parse_axis_y = |t: &str| -> Result<CssLength, ClipPathParseError> {
        match t.to_ascii_lowercase().as_str() {
            "top" => Ok(CssLength::Percent(0.0)),
            "center" => Ok(CssLength::Percent(50.0)),
            "bottom" => Ok(CssLength::Percent(100.0)),
            _ => CssLength::parse(t),
        }
    };
    match tokens.len() {
        1 => {
            let lower = tokens[0].to_ascii_lowercase();
            match lower.as_str() {
                "top" => Ok(Position2D {
                    x: CssLength::Percent(50.0),
                    y: CssLength::Percent(0.0),
                }),
                "bottom" => Ok(Position2D {
                    x: CssLength::Percent(50.0),
                    y: CssLength::Percent(100.0),
                }),
                _ => Ok(Position2D {
                    x: parse_axis_x(tokens[0])?,
                    y: CssLength::Percent(50.0),
                }),
            }
        }
        2 => {
            let t0 = tokens[0].to_ascii_lowercase();
            let t1 = tokens[1].to_ascii_lowercase();
            // Handle reversed keyword order like `top left`
            if matches!(t0.as_str(), "top" | "bottom")
                && matches!(t1.as_str(), "left" | "right" | "center")
            {
                Ok(Position2D {
                    x: parse_axis_x(tokens[1])?,
                    y: parse_axis_y(tokens[0])?,
                })
            } else {
                Ok(Position2D {
                    x: parse_axis_x(tokens[0])?,
                    y: parse_axis_y(tokens[1])?,
                })
            }
        }
        _ => Err(ClipPathParseError::new(format!(
            "unsupported position syntax '{}'",
            tokens.join(" ")
        ))),
    }
}

fn parse_circle_args(args: &str) -> Result<CircleSpec, ClipPathParseError> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(CircleSpec {
            radius: CircleRadius::ClosestSide,
            center: Position2D::default(),
        });
    }
    let at_pos = tokens.iter().position(|t| t.eq_ignore_ascii_case("at"));
    let (r_tokens, pos_tokens) = match at_pos {
        Some(idx) => (&tokens[..idx], Some(&tokens[idx + 1..])),
        None => (&tokens[..], None),
    };
    let radius = match r_tokens.len() {
        0 => CircleRadius::ClosestSide,
        1 => parse_radius_token(r_tokens[0])?,
        _ => {
            return Err(ClipPathParseError::new(
                "circle() accepts at most one radius",
            ));
        }
    };
    let center = match pos_tokens {
        Some(pt) => parse_position_tokens(pt)?,
        None => Position2D::default(),
    };
    Ok(CircleSpec { radius, center })
}

fn parse_ellipse_args(args: &str) -> Result<EllipseSpec, ClipPathParseError> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(EllipseSpec {
            rx: CircleRadius::ClosestSide,
            ry: CircleRadius::ClosestSide,
            center: Position2D::default(),
        });
    }
    let at_pos = tokens.iter().position(|t| t.eq_ignore_ascii_case("at"));
    let (r_tokens, pos_tokens) = match at_pos {
        Some(idx) => (&tokens[..idx], Some(&tokens[idx + 1..])),
        None => (&tokens[..], None),
    };
    let (rx, ry) = match r_tokens.len() {
        0 => (CircleRadius::ClosestSide, CircleRadius::ClosestSide),
        2 => (
            parse_radius_token(r_tokens[0])?,
            parse_radius_token(r_tokens[1])?,
        ),
        _ => {
            return Err(ClipPathParseError::new(
                "ellipse() requires 0 or 2 radii before 'at'",
            ));
        }
    };
    let center = match pos_tokens {
        Some(pt) => parse_position_tokens(pt)?,
        None => Position2D::default(),
    };
    Ok(EllipseSpec { rx, ry, center })
}

fn parse_polygon_args(args: &str) -> Result<PolygonSpec, ClipPathParseError> {
    let mut parts: Vec<&str> = args.split(',').map(str::trim).collect();
    if parts.is_empty() {
        return Err(ClipPathParseError::new("polygon() cannot be empty"));
    }
    let mut fill_rule = FillRule::NonZero;
    if parts[0].eq_ignore_ascii_case("evenodd") {
        fill_rule = FillRule::EvenOdd;
        parts.remove(0);
    } else if parts[0].eq_ignore_ascii_case("nonzero") {
        fill_rule = FillRule::NonZero;
        parts.remove(0);
    }
    if parts.len() < 3 {
        return Err(ClipPathParseError::new(
            "polygon() requires at least 3 vertices",
        ));
    }
    let mut points = Vec::with_capacity(parts.len());
    for part in parts {
        let coords: Vec<&str> = part.split_whitespace().collect();
        if coords.len() != 2 {
            return Err(ClipPathParseError::new(format!(
                "invalid polygon vertex '{part}'"
            )));
        }
        points.push((CssLength::parse(coords[0])?, CssLength::parse(coords[1])?));
    }
    Ok(PolygonSpec { fill_rule, points })
}

fn parse_path_clip_args(args: &str) -> Result<PathClipSpec, ClipPathParseError> {
    let trimmed = args.trim();
    let (fill_rule, rest) = if let Some(after) = strip_prefix_ignore_ascii_case(trimmed, "evenodd")
    {
        let after = after
            .trim_start()
            .strip_prefix(',')
            .ok_or_else(|| ClipPathParseError::new("expected ',' after fill-rule in path()"))?;
        (FillRule::EvenOdd, after.trim())
    } else if let Some(after) = strip_prefix_ignore_ascii_case(trimmed, "nonzero") {
        let after = after
            .trim_start()
            .strip_prefix(',')
            .ok_or_else(|| ClipPathParseError::new("expected ',' after fill-rule in path()"))?;
        (FillRule::NonZero, after.trim())
    } else {
        (FillRule::NonZero, trimmed)
    };

    let quote = rest.as_bytes().first().copied().ok_or_else(|| {
        ClipPathParseError::new("expected quoted SVG path string inside path()")
    })?;
    if (quote != b'"' && quote != b'\'') || rest.len() < 2 || rest.as_bytes()[rest.len() - 1] != quote
    {
        return Err(ClipPathParseError::new(
            "path() argument must be a quoted string",
        ));
    }
    let path_str = &rest[1..rest.len() - 1];
    let commands = parse_svg_path_data(path_str)?;
    Ok(PathClipSpec {
        fill_rule,
        commands,
    })
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Parse an SVG `d="..."` path data string supporting all SVG 1.1 / SVG 2 commands:
/// `M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, `Z/z`.
pub fn parse_svg_path_data(d: &str) -> Result<Vec<SvgPathCommand>, ClipPathParseError> {
    let mut lexer = SvgPathLexer::new(d);
    let mut commands = Vec::new();
    let mut current_cmd: Option<u8> = None;

    while let Some(next_byte) = lexer.peek_non_sep() {
        let cmd = if next_byte.is_ascii_alphabetic() {
            lexer.pos += 1;
            current_cmd = Some(next_byte);
            next_byte
        } else {
            match current_cmd {
                // Per SVG spec: subsequent coordinate pairs after M/m are implicit L/l
                Some(b'M') => b'L',
                Some(b'm') => b'l',
                Some(c) => c,
                None => {
                    return Err(ClipPathParseError::new(format!(
                        "expected SVG path command at offset {}",
                        lexer.pos
                    )));
                }
            }
        };

        let relative = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::MoveTo { x, y, relative });
                current_cmd = Some(if relative { b'l' } else { b'L' });
            }
            b'L' => {
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::LineTo { x, y, relative });
            }
            b'H' => {
                let x = lexer.next_number()?;
                commands.push(SvgPathCommand::HorizontalLineTo { x, relative });
            }
            b'V' => {
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::VerticalLineTo { y, relative });
            }
            b'C' => {
                let x1 = lexer.next_number()?;
                let y1 = lexer.next_number()?;
                let x2 = lexer.next_number()?;
                let y2 = lexer.next_number()?;
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                    relative,
                });
            }
            b'S' => {
                let x2 = lexer.next_number()?;
                let y2 = lexer.next_number()?;
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::SmoothCubicTo {
                    x2,
                    y2,
                    x,
                    y,
                    relative,
                });
            }
            b'Q' => {
                let x1 = lexer.next_number()?;
                let y1 = lexer.next_number()?;
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::QuadraticTo {
                    x1,
                    y1,
                    x,
                    y,
                    relative,
                });
            }
            b'T' => {
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::SmoothQuadraticTo { x, y, relative });
            }
            b'A' => {
                let rx = lexer.next_number()?;
                let ry = lexer.next_number()?;
                let x_axis_rotation = lexer.next_number()?;
                let large_arc = lexer.next_flag()?;
                let sweep = lexer.next_flag()?;
                let x = lexer.next_number()?;
                let y = lexer.next_number()?;
                commands.push(SvgPathCommand::ArcTo {
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    x,
                    y,
                    relative,
                });
            }
            b'Z' => {
                commands.push(SvgPathCommand::ClosePath);
                current_cmd = None;
            }
            other => {
                return Err(ClipPathParseError::new(format!(
                    "unknown SVG path command '{}'",
                    other as char
                )));
            }
        }
    }
    Ok(commands)
}

struct SvgPathLexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SvgPathLexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_non_sep(&mut self) -> Option<u8> {
        self.skip_sep();
        self.bytes.get(self.pos).copied()
    }

    /// SVG arc flags are single `'0'` or `'1'` characters and may omit separators (`01`).
    fn next_flag(&mut self) -> Result<bool, ClipPathParseError> {
        self.skip_sep();
        if self.pos >= self.bytes.len() {
            return Err(ClipPathParseError::new("unexpected end of SVG arc flags"));
        }
        match self.bytes[self.pos] {
            b'0' => {
                self.pos += 1;
                Ok(false)
            }
            b'1' => {
                self.pos += 1;
                Ok(true)
            }
            other => Err(ClipPathParseError::new(format!(
                "invalid SVG arc flag '{}' at offset {}",
                other as char, self.pos
            ))),
        }
    }

    /// Parse a floating-point number per SVG path grammar (handles `10-20`, `.5.5`, `1e-3`).
    fn next_number(&mut self) -> Result<f32, ClipPathParseError> {
        self.skip_sep();
        let start = self.pos;
        if self.pos >= self.bytes.len() {
            return Err(ClipPathParseError::new(
                "unexpected end of SVG path while reading number",
            ));
        }
        if self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let mut has_digits = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
            has_digits = true;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                has_digits = true;
            }
        }
        if !has_digits {
            return Err(ClipPathParseError::new(format!(
                "expected number at offset {}",
                start
            )));
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'e' || self.bytes[self.pos] == b'E')
        {
            let exp_mark = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                exp_digits = true;
            }
            if !exp_digits {
                self.pos = exp_mark;
            }
        }
        let slice = &self.src[start..self.pos];
        let val: f32 = slice
            .parse()
            .map_err(|_| ClipPathParseError::new(format!("invalid SVG number '{slice}'")))?;
        if !val.is_finite() {
            return Err(ClipPathParseError::new(format!(
                "non-finite SVG number '{slice}'"
            )));
        }
        Ok(val)
    }
}

/// Flattened closed or open polygonal contour produced from an SVG path.
#[derive(Debug, Clone)]
pub struct FlattenedContour {
    pub points: Vec<Point2D>,
    pub closed: bool,
}

/// Flatten a list of `SvgPathCommand`s into polygonal contours with adaptive Bézier subdivision
/// and exact SVG F.6.5–F.6.6 elliptical arc conversion.
pub fn flatten_svg_path(
    commands: &[SvgPathCommand],
    transform: &Transform2D,
    tolerance: f32,
) -> Vec<FlattenedContour> {
    let tol = tolerance.max(0.05);
    let mut contours: Vec<FlattenedContour> = Vec::new();
    let mut current: Vec<Point2D> = Vec::new();
    let mut cur = Point2D::new(0.0, 0.0);
    let mut subpath_start = cur;
    let mut last_cubic_ctrl: Option<Point2D> = None;
    let mut last_quad_ctrl: Option<Point2D> = None;

    let flush_open = |contours: &mut Vec<FlattenedContour>, current: &mut Vec<Point2D>| {
        if current.len() >= 2 {
            contours.push(FlattenedContour {
                points: std::mem::take(current),
                closed: false,
            });
        } else {
            current.clear();
        }
    };

    for &cmd in commands {
        match cmd {
            SvgPathCommand::MoveTo { x, y, relative } => {
                flush_open(&mut contours, &mut current);
                let target = if relative {
                    Point2D::new(cur.x + x, cur.y + y)
                } else {
                    Point2D::new(x, y)
                };
                cur = target;
                subpath_start = target;
                current.push(transform.transform_point(cur));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            SvgPathCommand::LineTo { x, y, relative } => {
                let target = if relative {
                    Point2D::new(cur.x + x, cur.y + y)
                } else {
                    Point2D::new(x, y)
                };
                if current.is_empty() {
                    current.push(transform.transform_point(cur));
                }
                cur = target;
                current.push(transform.transform_point(cur));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            SvgPathCommand::HorizontalLineTo { x, relative } => {
                let nx = if relative { cur.x + x } else { x };
                if current.is_empty() {
                    current.push(transform.transform_point(cur));
                }
                cur.x = nx;
                current.push(transform.transform_point(cur));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            SvgPathCommand::VerticalLineTo { y, relative } => {
                let ny = if relative { cur.y + y } else { y };
                if current.is_empty() {
                    current.push(transform.transform_point(cur));
                }
                cur.y = ny;
                current.push(transform.transform_point(cur));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            SvgPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
                relative,
            } => {
                let p0 = cur;
                let (p1, p2, p3) = if relative {
                    (
                        Point2D::new(cur.x + x1, cur.y + y1),
                        Point2D::new(cur.x + x2, cur.y + y2),
                        Point2D::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (
                        Point2D::new(x1, y1),
                        Point2D::new(x2, y2),
                        Point2D::new(x, y),
                    )
                };
                if current.is_empty() {
                    current.push(transform.transform_point(p0));
                }
                flatten_cubic_recursive(
                    transform.transform_point(p0),
                    transform.transform_point(p1),
                    transform.transform_point(p2),
                    transform.transform_point(p3),
                    tol,
                    0,
                    &mut current,
                );
                cur = p3;
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
            }
            SvgPathCommand::SmoothCubicTo {
                x2,
                y2,
                x,
                y,
                relative,
            } => {
                let p0 = cur;
                let p1 = match last_cubic_ctrl {
                    Some(prev) => Point2D::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y),
                    None => cur,
                };
                let (p2, p3) = if relative {
                    (
                        Point2D::new(cur.x + x2, cur.y + y2),
                        Point2D::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (Point2D::new(x2, y2), Point2D::new(x, y))
                };
                if current.is_empty() {
                    current.push(transform.transform_point(p0));
                }
                flatten_cubic_recursive(
                    transform.transform_point(p0),
                    transform.transform_point(p1),
                    transform.transform_point(p2),
                    transform.transform_point(p3),
                    tol,
                    0,
                    &mut current,
                );
                cur = p3;
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
            }
            SvgPathCommand::QuadraticTo {
                x1,
                y1,
                x,
                y,
                relative,
            } => {
                let p0 = cur;
                let (p1, p2) = if relative {
                    (
                        Point2D::new(cur.x + x1, cur.y + y1),
                        Point2D::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (Point2D::new(x1, y1), Point2D::new(x, y))
                };
                if current.is_empty() {
                    current.push(transform.transform_point(p0));
                }
                flatten_quadratic_recursive(
                    transform.transform_point(p0),
                    transform.transform_point(p1),
                    transform.transform_point(p2),
                    tol,
                    0,
                    &mut current,
                );
                cur = p2;
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
            }
            SvgPathCommand::SmoothQuadraticTo { x, y, relative } => {
                let p0 = cur;
                let p1 = match last_quad_ctrl {
                    Some(prev) => Point2D::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y),
                    None => cur,
                };
                let p2 = if relative {
                    Point2D::new(cur.x + x, cur.y + y)
                } else {
                    Point2D::new(x, y)
                };
                if current.is_empty() {
                    current.push(transform.transform_point(p0));
                }
                flatten_quadratic_recursive(
                    transform.transform_point(p0),
                    transform.transform_point(p1),
                    transform.transform_point(p2),
                    tol,
                    0,
                    &mut current,
                );
                cur = p2;
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
            }
            SvgPathCommand::ArcTo {
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
                relative,
            } => {
                let target = if relative {
                    Point2D::new(cur.x + x, cur.y + y)
                } else {
                    Point2D::new(x, y)
                };
                if current.is_empty() {
                    current.push(transform.transform_point(cur));
                }
                flatten_svg_arc(
                    cur,
                    target,
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    transform,
                    tol,
                    &mut current,
                );
                cur = target;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            SvgPathCommand::ClosePath => {
                if !current.is_empty() {
                    let start_t = transform.transform_point(subpath_start);
                    if current
                        .last()
                        .is_some_and(|p| p.distance_to(start_t) > 1e-4)
                    {
                        current.push(start_t);
                    }
                    contours.push(FlattenedContour {
                        points: std::mem::take(&mut current),
                        closed: true,
                    });
                }
                cur = subpath_start;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
        }
    }
    flush_open(&mut contours, &mut current);
    contours
}

fn flatten_cubic_recursive(
    p0: Point2D,
    p1: Point2D,
    p2: Point2D,
    p3: Point2D,
    tol: f32,
    depth: u32,
    out: &mut Vec<Point2D>,
) {
    // Wang's flatness metric: max distance of control points to chord p0->p3
    let d1 = point_to_line_dist(p1, p0, p3);
    let d2 = point_to_line_dist(p2, p0, p3);
    if depth >= 10 || (d1.max(d2) <= tol) {
        out.push(p3);
        return;
    }
    let p01 = p0.lerp(p1, 0.5);
    let p12 = p1.lerp(p2, 0.5);
    let p23 = p2.lerp(p3, 0.5);
    let p012 = p01.lerp(p12, 0.5);
    let p123 = p12.lerp(p23, 0.5);
    let mid = p012.lerp(p123, 0.5);
    flatten_cubic_recursive(p0, p01, p012, mid, tol, depth + 1, out);
    flatten_cubic_recursive(mid, p123, p23, p3, tol, depth + 1, out);
}

fn flatten_quadratic_recursive(
    p0: Point2D,
    p1: Point2D,
    p2: Point2D,
    tol: f32,
    depth: u32,
    out: &mut Vec<Point2D>,
) {
    let d = point_to_line_dist(p1, p0, p2);
    if depth >= 10 || d <= tol {
        out.push(p2);
        return;
    }
    let p01 = p0.lerp(p1, 0.5);
    let p12 = p1.lerp(p2, 0.5);
    let mid = p01.lerp(p12, 0.5);
    flatten_quadratic_recursive(p0, p01, mid, tol, depth + 1, out);
    flatten_quadratic_recursive(mid, p12, p2, tol, depth + 1, out);
}

#[inline]
fn point_to_line_dist(p: Point2D, a: Point2D, b: Point2D) -> f32 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-8 {
        return p.distance_to(a);
    }
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len_sq.sqrt()
}

/// Convert an SVG elliptical arc (SVG 1.1 Appendix F.6.5–F.6.6) into flattened points.
#[allow(clippy::too_many_arguments)]
fn flatten_svg_arc(
    p0: Point2D,
    p1: Point2D,
    rx_in: f32,
    ry_in: f32,
    x_axis_rotation_deg: f32,
    large_arc: bool,
    sweep: bool,
    transform: &Transform2D,
    tol: f32,
    out: &mut Vec<Point2D>,
) {
    if p0.distance_to(p1) <= 1e-5 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx <= 1e-5 || ry <= 1e-5 {
        out.push(transform.transform_point(p1));
        return;
    }

    let phi = x_axis_rotation_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    // F.6.5.1: Midpoint in rotated frame
    let dx2 = (p0.x - p1.x) * 0.5;
    let dy2 = (p0.y - p1.y) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    // F.6.6.2: Ensure radii are large enough
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    // F.6.5.2: Center in rotated frame
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let denom = rx2 * y1p2 + ry2 * x1p2;
    let num = (rx2 * ry2 - denom).max(0.0);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * (num / denom.max(1e-12)).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);

    // F.6.5.3: Center in original coordinates
    let mx = (p0.x + p1.x) * 0.5;
    let my = (p0.y + p1.y) * 0.5;
    let cx = cos_phi * cxp - sin_phi * cyp + mx;
    let cy = sin_phi * cxp + cos_phi * cyp + my;

    // F.6.5.5–F.6.5.6: Start and sweep angles
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = vector_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vector_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }

    // Choose adaptive segment count based on arc radius and tolerance
    let max_r = rx.max(ry) * transform.average_scale().max(1.0);
    let step_angle = (2.0 * (1.0 - (tol / max_r).clamp(1e-4, 0.5)).acos()).clamp(0.03, FRAC_PI_2 * 0.5);
    let segs = ((dtheta.abs() / step_angle).ceil() as usize).clamp(4, 256);

    for i in 1..=segs {
        let t = i as f32 / segs as f32;
        let angle = theta1 + dtheta * t;
        let (sa, ca) = angle.sin_cos();
        let ex = rx * ca;
        let ey = ry * sa;
        let px = cos_phi * ex - sin_phi * ey + cx;
        let py = sin_phi * ex + cos_phi * ey + cy;
        out.push(transform.transform_point(Point2D::new(px, py)));
    }
}

fn vector_angle(ux: f32, uy: f32, vx: f32, vy: f32) -> f32 {
    let dot = ux * vx + uy * vy;
    let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt().max(1e-12);
    let cos_v = (dot / len).clamp(-1.0, 1.0);
    let sign = if ux * vy - uy * vx < 0.0 { -1.0 } else { 1.0 };
    sign * cos_v.acos()
}

/// Active edge used by the supersampled scanline polygon/path rasterizer.
#[derive(Debug, Clone, Copy)]
struct ScanEdge {
    y_min: f32,
    y_max: f32,
    x_at_y_min: f32,
    inv_slope: f32,
    winding: i32,
}

/// Anti-aliased CSS `clip-path` rasterizer producing 8-bit coverage `AlphaMask`s.
#[derive(Debug, Clone, Copy)]
pub struct ClipPathRasterizer {
    /// Vertical sub-scanlines per pixel row for polygon/path anti-aliasing (default 8).
    pub vertical_samples: u32,
    /// Flattening tolerance in pixels for Bézier/arc curves (default 0.2).
    pub curve_tolerance: f32,
}

impl Default for ClipPathRasterizer {
    fn default() -> Self {
        Self {
            vertical_samples: 8,
            curve_tolerance: 0.2,
        }
    }
}

impl ClipPathRasterizer {
    pub fn new(vertical_samples: u32, curve_tolerance: f32) -> Self {
        Self {
            vertical_samples: vertical_samples.clamp(1, 16),
            curve_tolerance: curve_tolerance.clamp(0.05, 2.0),
        }
    }

    /// Rasterize a `ClipPathShape` into an anti-aliased `AlphaMask` of size `width x height`.
    pub fn rasterize_mask(
        &self,
        shape: &ClipPathShape,
        reference_box: Rect2D,
        width: u32,
        height: u32,
    ) -> AlphaMask {
        match shape {
            ClipPathShape::None | ClipPathShape::UrlReference(_) => {
                AlphaMask::filled(width, height, 255)
            }
            ClipPathShape::Inset(spec) => {
                self.rasterize_inset_mask(spec, reference_box, width, height)
            }
            ClipPathShape::Circle(spec) => {
                self.rasterize_circle_mask(spec, reference_box, width, height)
            }
            ClipPathShape::Ellipse(spec) => {
                self.rasterize_ellipse_mask(spec, reference_box, width, height)
            }
            ClipPathShape::Polygon(spec) => {
                let pts: Vec<Point2D> = spec
                    .points
                    .iter()
                    .map(|(lx, ly)| {
                        Point2D::new(
                            reference_box.x + lx.resolve(reference_box.width),
                            reference_box.y + ly.resolve(reference_box.height),
                        )
                    })
                    .collect();
                let contour = FlattenedContour {
                    points: pts,
                    closed: true,
                };
                self.rasterize_contours_mask(&[contour], spec.fill_rule, width, height)
            }
            ClipPathShape::Path(spec) => {
                let xform = Transform2D::translate(reference_box.x, reference_box.y);
                let contours = flatten_svg_path(&spec.commands, &xform, self.curve_tolerance);
                self.rasterize_contours_mask(&contours, spec.fill_rule, width, height)
            }
        }
    }

    /// Apply a `ClipPathShape` directly to `surface` by multiplying its alpha channel with the
    /// rasterized coverage mask.
    pub fn apply_clip_path(
        &self,
        surface: &mut PaintSurface,
        shape: &ClipPathShape,
        reference_box: Rect2D,
    ) -> AlphaMask {
        let mask = self.rasterize_mask(shape, reference_box, surface.width, surface.height);
        surface.apply_alpha_mask(&mask);
        mask
    }

    /// Analytic hit-test: returns `true` if point `(x, y)` lies inside `shape`.
    pub fn hit_test(&self, shape: &ClipPathShape, reference_box: Rect2D, x: f32, y: f32) -> bool {
        match shape {
            ClipPathShape::None | ClipPathShape::UrlReference(_) => true,
            ClipPathShape::Inset(spec) => {
                let (rect, radii) = spec.resolve_rect_and_radii(reference_box);
                !rect.is_empty() && sdf_rounded_rect(x, y, rect, radii) <= 0.0
            }
            ClipPathShape::Circle(spec) => {
                let (center, r) = spec.resolve(reference_box);
                let dx = x - center.x;
                let dy = y - center.y;
                dx * dx + dy * dy <= r * r
            }
            ClipPathShape::Ellipse(spec) => {
                let (center, rx, ry) = spec.resolve(reference_box);
                if rx <= 0.0 || ry <= 0.0 {
                    return false;
                }
                let nx = (x - center.x) / rx;
                let ny = (y - center.y) / ry;
                nx * nx + ny * ny <= 1.0
            }
            ClipPathShape::Polygon(spec) => {
                let pts: Vec<Point2D> = spec
                    .points
                    .iter()
                    .map(|(lx, ly)| {
                        Point2D::new(
                            reference_box.x + lx.resolve(reference_box.width),
                            reference_box.y + ly.resolve(reference_box.height),
                        )
                    })
                    .collect();
                let contour = FlattenedContour {
                    points: pts,
                    closed: true,
                };
                point_in_contours(&[contour], spec.fill_rule, x, y)
            }
            ClipPathShape::Path(spec) => {
                let xform = Transform2D::translate(reference_box.x, reference_box.y);
                let contours = flatten_svg_path(&spec.commands, &xform, self.curve_tolerance);
                point_in_contours(&contours, spec.fill_rule, x, y)
            }
        }
    }

    fn rasterize_inset_mask(
        &self,
        spec: &InsetSpec,
        reference_box: Rect2D,
        width: u32,
        height: u32,
    ) -> AlphaMask {
        let mut mask = AlphaMask::new(width, height);
        let (rect, radii) = spec.resolve_rect_and_radii(reference_box);
        if rect.is_empty() {
            return mask;
        }
        let x0 = (rect.x - 1.5).floor().max(0.0).min(width as f32) as u32;
        let y0 = (rect.y - 1.5).floor().max(0.0).min(height as f32) as u32;
        let x1 = (rect.right() + 1.5).ceil().max(0.0).min(width as f32) as u32;
        let y1 = (rect.bottom() + 1.5)
            .ceil()
            .max(0.0)
            .min(height as f32) as u32;
        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let cov = sdf_to_coverage(sdf_rounded_rect(x, y, rect, radii));
                if cov > 0.0 {
                    mask.set_coverage(px, py, float_to_u8(cov));
                }
            }
        }
        mask
    }

    fn rasterize_circle_mask(
        &self,
        spec: &CircleSpec,
        reference_box: Rect2D,
        width: u32,
        height: u32,
    ) -> AlphaMask {
        let mut mask = AlphaMask::new(width, height);
        let (center, radius) = spec.resolve(reference_box);
        if radius <= 0.0 {
            return mask;
        }
        let x0 = (center.x - radius - 1.5).floor().max(0.0).min(width as f32) as u32;
        let y0 = (center.y - radius - 1.5).floor().max(0.0).min(height as f32) as u32;
        let x1 = (center.x + radius + 1.5).ceil().max(0.0).min(width as f32) as u32;
        let y1 = (center.y + radius + 1.5).ceil().max(0.0).min(height as f32) as u32;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - center.y;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - center.x;
                let sd = (dx * dx + dy * dy).sqrt() - radius;
                let cov = sdf_to_coverage(sd);
                if cov > 0.0 {
                    mask.set_coverage(px, py, float_to_u8(cov));
                }
            }
        }
        mask
    }

    fn rasterize_ellipse_mask(
        &self,
        spec: &EllipseSpec,
        reference_box: Rect2D,
        width: u32,
        height: u32,
    ) -> AlphaMask {
        let mut mask = AlphaMask::new(width, height);
        let (center, rx, ry) = spec.resolve(reference_box);
        if rx <= 0.0 || ry <= 0.0 {
            return mask;
        }
        let x0 = (center.x - rx - 1.5).floor().max(0.0).min(width as f32) as u32;
        let y0 = (center.y - ry - 1.5).floor().max(0.0).min(height as f32) as u32;
        let x1 = (center.x + rx + 1.5).ceil().max(0.0).min(width as f32) as u32;
        let y1 = (center.y + ry + 1.5).ceil().max(0.0).min(height as f32) as u32;
        for py in y0..y1 {
            let dy = ((py as f32 + 0.5) - center.y).abs();
            for px in x0..x1 {
                let dx = ((px as f32 + 0.5) - center.x).abs();
                let sd = sdf_ellipse_approx(dx, dy, rx, ry);
                let cov = sdf_to_coverage(sd);
                if cov > 0.0 {
                    mask.set_coverage(px, py, float_to_u8(cov));
                }
            }
        }
        mask
    }

    /// Rasterize flattened contours into an anti-aliased `AlphaMask` using vertical supersampling
    /// and exact horizontal sub-pixel coverage integration with `NonZero` or `EvenOdd` fill rule.
    pub fn rasterize_contours_mask(
        &self,
        contours: &[FlattenedContour],
        fill_rule: FillRule,
        width: u32,
        height: u32,
    ) -> AlphaMask {
        let mut mask = AlphaMask::new(width, height);
        if width == 0 || height == 0 {
            return mask;
        }

        let edges = build_scan_edges(contours);
        if edges.is_empty() {
            return mask;
        }

        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for e in &edges {
            min_y = min_y.min(e.y_min);
            max_y = max_y.max(e.y_max);
        }
        let row_start = min_y.floor().max(0.0).min(height as f32) as u32;
        let row_end = max_y.ceil().max(0.0).min(height as f32) as u32;
        let samples = self.vertical_samples.max(1);
        let inv_samples = 1.0 / samples as f32;

        let mut row_accum = vec![0.0_f32; width as usize];
        let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(32);

        for py in row_start..row_end {
            row_accum.fill(0.0);
            for s in 0..samples {
                let sy = py as f32 + (s as f32 + 0.5) * inv_samples;
                crossings.clear();
                for e in &edges {
                    if sy >= e.y_min && sy < e.y_max {
                        let x = e.x_at_y_min + (sy - e.y_min) * e.inv_slope;
                        crossings.push((x, e.winding));
                    }
                }
                if crossings.len() < 2 {
                    continue;
                }
                crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

                let mut winding = 0_i32;
                let mut inside = false;
                let mut span_start = 0.0_f32;

                for &(cx, dw) in &crossings {
                    let was_inside = inside;
                    winding += dw;
                    inside = match fill_rule {
                        FillRule::NonZero => winding != 0,
                        FillRule::EvenOdd => (winding & 1) != 0,
                    };
                    if !was_inside && inside {
                        span_start = cx;
                    } else if was_inside && !inside {
                        accumulate_horizontal_span(&mut row_accum, span_start, cx, inv_samples);
                    }
                }
            }

            let row_offset = (py as usize) * (width as usize);
            for (px, &cov) in row_accum.iter().enumerate() {
                if cov > 0.0 {
                    mask.data[row_offset + px] = float_to_u8(cov);
                }
            }
        }
        mask
    }
}

fn build_scan_edges(contours: &[FlattenedContour]) -> Vec<ScanEdge> {
    let mut edges = Vec::new();
    for contour in contours {
        let pts = &contour.points;
        if pts.len() < 2 {
            continue;
        }
        let seg_count = pts.len() - 1;
        for i in 0..seg_count {
            push_scan_edge(&mut edges, pts[i], pts[i + 1]);
        }
        // Implicitly close every contour for fill operations per SVG/CSS fill semantics
        let first = pts[0];
        let last = pts[pts.len() - 1];
        if first.distance_to(last) > 1e-4 {
            push_scan_edge(&mut edges, last, first);
        }
    }
    edges
}

fn push_scan_edge(edges: &mut Vec<ScanEdge>, a: Point2D, b: Point2D) {
    let dy = b.y - a.y;
    if dy.abs() < 1e-6 {
        return;
    }
    if dy > 0.0 {
        edges.push(ScanEdge {
            y_min: a.y,
            y_max: b.y,
            x_at_y_min: a.x,
            inv_slope: (b.x - a.x) / dy,
            winding: 1,
        });
    } else {
        edges.push(ScanEdge {
            y_min: b.y,
            y_max: a.y,
            x_at_y_min: b.x,
            inv_slope: (a.x - b.x) / (-dy),
            winding: -1,
        });
    }
}

/// Integrate exact sub-pixel coverage of `[x0, x1]` into `row_accum`, scaled by `weight`.
fn accumulate_horizontal_span(row_accum: &mut [f32], x0: f32, x1: f32, weight: f32) {
    let w = row_accum.len() as f32;
    let start = x0.max(0.0).min(w);
    let end = x1.max(0.0).min(w);
    if end <= start {
        return;
    }
    let first_px = start.floor() as usize;
    let last_px = (end - 1e-6).floor().max(0.0) as usize;
    let max_idx = row_accum.len().saturating_sub(1);
    let first_px = first_px.min(max_idx);
    let last_px = last_px.min(max_idx);

    if first_px == last_px {
        row_accum[first_px] += (end - start) * weight;
        return;
    }
    row_accum[first_px] += ((first_px as f32 + 1.0) - start) * weight;
    for slot in &mut row_accum[(first_px + 1)..last_px] {
        *slot += weight;
    }
    row_accum[last_px] += (end - last_px as f32) * weight;
}

fn point_in_contours(contours: &[FlattenedContour], fill_rule: FillRule, x: f32, y: f32) -> bool {
    let edges = build_scan_edges(contours);
    let mut winding = 0_i32;
    for e in &edges {
        if y >= e.y_min && y < e.y_max {
            let ix = e.x_at_y_min + (y - e.y_min) * e.inv_slope;
            if ix > x {
                winding += e.winding;
            }
        }
    }
    match fill_rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => (winding & 1) != 0,
    }
}

// ============================================================================
// Section 3: SVG `<use>` & `<foreignObject>` Painter (D-19..D-21)
// ============================================================================

/// SVG paint value for `fill` or `stroke`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgPaint {
    None,
    CurrentColor,
    Color(Rgba8),
}

/// Inheritable and non-inheritable SVG presentation attributes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SvgStyleProps {
    pub fill: Option<SvgPaint>,
    pub stroke: Option<SvgPaint>,
    pub stroke_width: Option<f32>,
    pub fill_opacity: Option<f32>,
    pub stroke_opacity: Option<f32>,
    pub opacity: Option<f32>,
    pub fill_rule: Option<FillRule>,
    pub color: Option<Rgba8>,
    pub display_none: bool,
    pub visibility_hidden: bool,
}

impl SvgStyleProps {
    pub fn with_fill(mut self, paint: SvgPaint) -> Self {
        self.fill = Some(paint);
        self
    }

    pub fn with_stroke(mut self, paint: SvgPaint, width: f32) -> Self {
        self.stroke = Some(paint);
        self.stroke_width = Some(width);
        self
    }

    pub fn with_color(mut self, color: Rgba8) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = Some(opacity.clamp(0.0, 1.0));
        self
    }

    /// Cascade `self` over an inherited `parent` style.
    pub fn cascade_over(&self, parent: &ResolvedSvgStyle) -> ResolvedSvgStyle {
        let color = self.color.unwrap_or(parent.color);
        let fill = self.fill.clone().unwrap_or_else(|| parent.fill.clone());
        let stroke = self.stroke.clone().unwrap_or_else(|| parent.stroke.clone());
        let stroke_width = self.stroke_width.unwrap_or(parent.stroke_width).max(0.0);
        let fill_opacity = self.fill_opacity.unwrap_or(parent.fill_opacity).clamp(0.0, 1.0);
        let stroke_opacity = self
            .stroke_opacity
            .unwrap_or(parent.stroke_opacity)
            .clamp(0.0, 1.0);
        let opacity = (parent.opacity * self.opacity.unwrap_or(1.0)).clamp(0.0, 1.0);
        let fill_rule = self.fill_rule.unwrap_or(parent.fill_rule);
        let visible = parent.visible && !self.display_none && !self.visibility_hidden;

        ResolvedSvgStyle {
            fill,
            stroke,
            stroke_width,
            fill_opacity,
            stroke_opacity,
            opacity,
            fill_rule,
            color,
            visible,
        }
    }
}

/// Fully cascaded SVG style ready for rasterization.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSvgStyle {
    pub fill: SvgPaint,
    pub stroke: SvgPaint,
    pub stroke_width: f32,
    pub fill_opacity: f32,
    pub stroke_opacity: f32,
    pub opacity: f32,
    pub fill_rule: FillRule,
    pub color: Rgba8,
    pub visible: bool,
}

impl Default for ResolvedSvgStyle {
    fn default() -> Self {
        Self {
            fill: SvgPaint::Color(Rgba8::BLACK),
            stroke: SvgPaint::None,
            stroke_width: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            fill_rule: FillRule::NonZero,
            color: Rgba8::BLACK,
            visible: true,
        }
    }
}

impl ResolvedSvgStyle {
    /// Resolve concrete fill `Rgba8` taking `currentColor`, `fill-opacity`, and group `opacity` into account.
    pub fn resolved_fill_color(&self) -> Option<Rgba8> {
        let base = match &self.fill {
            SvgPaint::None => return None,
            SvgPaint::CurrentColor => self.color,
            SvgPaint::Color(c) => *c,
        };
        let combined = base.with_alpha_scale(self.fill_opacity * self.opacity);
        if combined.a == 0 {
            None
        } else {
            Some(combined)
        }
    }

    /// Resolve concrete stroke `Rgba8` taking `currentColor`, `stroke-opacity`, and `opacity` into account.
    pub fn resolved_stroke_color(&self) -> Option<Rgba8> {
        if self.stroke_width <= 0.0 {
            return None;
        }
        let base = match &self.stroke {
            SvgPaint::None => return None,
            SvgPaint::CurrentColor => self.color,
            SvgPaint::Color(c) => *c,
        };
        let combined = base.with_alpha_scale(self.stroke_opacity * self.opacity);
        if combined.a == 0 {
            None
        } else {
            Some(combined)
        }
    }
}

/// SVG `viewBox="min_x min_y width height"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgViewBox {
    pub min_x: f32,
    pub min_y: f32,
    pub width: f32,
    pub height: f32,
}

impl SvgViewBox {
    pub const fn new(min_x: f32, min_y: f32, width: f32, height: f32) -> Self {
        Self {
            min_x,
            min_y,
            width,
            height,
        }
    }

    /// Compute the viewport mapping transform from `self` into `(0, 0, viewport_w, viewport_h)`.
    pub fn compute_transform(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        par: PreserveAspectRatio,
    ) -> Transform2D {
        if self.width <= 1e-6 || self.height <= 1e-6 || viewport_w <= 1e-6 || viewport_h <= 1e-6 {
            return Transform2D::IDENTITY;
        }
        let sx = viewport_w / self.width;
        let sy = viewport_h / self.height;
        match par {
            PreserveAspectRatio::None => Transform2D::scale(sx, sy)
                .then(&Transform2D::translate(-self.min_x, -self.min_y)),
            PreserveAspectRatio::Meet { align_x, align_y } => {
                let s = sx.min(sy);
                let tx = (viewport_w - self.width * s) * align_x.factor();
                let ty = (viewport_h - self.height * s) * align_y.factor();
                Transform2D::translate(tx, ty)
                    .then(&Transform2D::scale(s, s))
                    .then(&Transform2D::translate(-self.min_x, -self.min_y))
            }
            PreserveAspectRatio::Slice { align_x, align_y } => {
                let s = sx.max(sy);
                let tx = (viewport_w - self.width * s) * align_x.factor();
                let ty = (viewport_h - self.height * s) * align_y.factor();
                Transform2D::translate(tx, ty)
                    .then(&Transform2D::scale(s, s))
                    .then(&Transform2D::translate(-self.min_x, -self.min_y))
            }
        }
    }
}

/// Alignment axis for SVG `preserveAspectRatio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AspectAlign {
    Min,
    #[default]
    Mid,
    Max,
}

impl AspectAlign {
    #[inline]
    fn factor(self) -> f32 {
        match self {
            Self::Min => 0.0,
            Self::Mid => 0.5,
            Self::Max => 1.0,
        }
    }
}

/// SVG `preserveAspectRatio` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreserveAspectRatio {
    None,
    Meet {
        align_x: AspectAlign,
        align_y: AspectAlign,
    },
    Slice {
        align_x: AspectAlign,
        align_y: AspectAlign,
    },
}

impl Default for PreserveAspectRatio {
    fn default() -> Self {
        Self::Meet {
            align_x: AspectAlign::Mid,
            align_y: AspectAlign::Mid,
        }
    }
}

/// Rectangular HTML block painted inside an SVG `<foreignObject>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForeignHtmlBlock {
    pub rect: Rect2D,
    pub fill: Rgba8,
    pub border_color: Option<Rgba8>,
    pub border_width: f32,
    pub border_radius: f32,
}

/// Content carried by an SVG `<foreignObject>` element.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgForeignObjectContent {
    /// Pre-rasterized HTML/CSS subtree surface.
    Surface(PaintSurface),
    /// Structured HTML box subtree rasterized directly into the `<foreignObject>` viewport.
    HtmlBlocks {
        background: Option<Rgba8>,
        blocks: Vec<ForeignHtmlBlock>,
    },
}

/// SVG `<foreignObject x y width height>` viewport-clipped HTML-in-SVG box.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgForeignObjectBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub overflow_hidden: bool,
    pub opacity: f32,
    pub content: SvgForeignObjectContent,
}

impl SvgForeignObjectBox {
    pub fn from_surface(x: f32, y: f32, width: f32, height: f32, surface: PaintSurface) -> Self {
        Self {
            x,
            y,
            width,
            height,
            overflow_hidden: true,
            opacity: 1.0,
            content: SvgForeignObjectContent::Surface(surface),
        }
    }

    pub fn from_blocks(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        background: Option<Rgba8>,
        blocks: Vec<ForeignHtmlBlock>,
    ) -> Self {
        Self {
            x,
            y,
            width,
            height,
            overflow_hidden: true,
            opacity: 1.0,
            content: SvgForeignObjectContent::HtmlBlocks { background, blocks },
        }
    }
}

/// Variant payload of an `SvgNode`.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgNodeKind {
    Group {
        children: Vec<SvgNode>,
    },
    /// `<defs>` container: registers children by `id` in `SvgSymbolRegistry` but does not paint directly.
    Defs {
        children: Vec<SvgNode>,
    },
    /// `<symbol>` template: only paints when instantiated via `<use>`.
    Symbol {
        view_box: Option<SvgViewBox>,
        preserve_aspect_ratio: PreserveAspectRatio,
        children: Vec<SvgNode>,
    },
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        rx: f32,
        ry: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
    },
    Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    Polygon {
        points: Vec<Point2D>,
    },
    Polyline {
        points: Vec<Point2D>,
    },
    Path {
        commands: Vec<SvgPathCommand>,
    },
    /// `<use href="#id" x y width height>` shadow instantiation.
    Use {
        href: String,
        x: f32,
        y: f32,
        width: Option<f32>,
        height: Option<f32>,
    },
    /// `<foreignObject>` HTML-in-SVG box.
    ForeignObject(SvgForeignObjectBox),
}

/// Scene-graph node for SVG painting with `<use>` and `<foreignObject>`.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgNode {
    pub id: Option<String>,
    pub transform: Transform2D,
    pub style: SvgStyleProps,
    pub clip_path: Option<ClipPathShape>,
    pub kind: SvgNodeKind,
}

impl SvgNode {
    pub fn new(kind: SvgNodeKind) -> Self {
        Self {
            id: None,
            transform: Transform2D::IDENTITY,
            style: SvgStyleProps::default(),
            clip_path: None,
            kind,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self
    }

    pub fn with_style(mut self, style: SvgStyleProps) -> Self {
        self.style = style;
        self
    }

    pub fn with_clip_path(mut self, clip: ClipPathShape) -> Self {
        self.clip_path = Some(clip);
        self
    }
}

/// Registry mapping SVG `id` strings to reusable `<symbol>` / `<defs>` / element templates
/// and named `<clipPath>` definitions.
#[derive(Debug, Clone, Default)]
pub struct SvgSymbolRegistry {
    nodes: HashMap<String, SvgNode>,
    clip_paths: HashMap<String, ClipPathShape>,
}

impl SvgSymbolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Normalize an SVG `href` / `xlink:href` reference (strips leading `#` or `url(#...)`).
    pub fn normalize_href(href: &str) -> &str {
        let s = href.trim();
        let s = s
            .strip_prefix("url(")
            .and_then(|inner| inner.strip_suffix(')'))
            .unwrap_or(s)
            .trim()
            .trim_matches(|c| c == '"' || c == '\'');
        s.strip_prefix('#').unwrap_or(s)
    }

    /// Register a single node under an explicit `id`.
    pub fn register(&mut self, id: impl Into<String>, node: SvgNode) {
        let key = id.into();
        let clean = Self::normalize_href(&key).to_string();
        if !clean.is_empty() {
            self.nodes.insert(clean, node);
        }
    }

    /// Recursively walk an SVG tree and index every node that has an `id`.
    pub fn register_tree(&mut self, root: &SvgNode) {
        if let Some(id) = &root.id {
            self.register(id.clone(), root.clone());
        }
        match &root.kind {
            SvgNodeKind::Group { children }
            | SvgNodeKind::Defs { children }
            | SvgNodeKind::Symbol { children, .. } => {
                for child in children {
                    self.register_tree(child);
                }
            }
            _ => {}
        }
    }

    /// Register a named `<clipPath id="...">` shape.
    pub fn register_clip_path(&mut self, id: impl Into<String>, shape: ClipPathShape) {
        let key = id.into();
        let clean = Self::normalize_href(&key).to_string();
        if !clean.is_empty() {
            self.clip_paths.insert(clean, shape);
        }
    }

    pub fn get(&self, href: &str) -> Option<&SvgNode> {
        let key = Self::normalize_href(href);
        self.nodes.get(key)
    }

    pub fn get_clip_path(&self, id: &str) -> Option<&ClipPathShape> {
        let key = Self::normalize_href(id);
        self.clip_paths.get(key)
    }

    pub fn contains(&self, href: &str) -> bool {
        self.get(href).is_some()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Error produced when resolving a `<use>` reference in strict mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgUseError {
    CycleDetected { chain: Vec<String> },
    MissingTarget(String),
    MaxDepthExceeded { max_depth: usize },
    MaxInstancesExceeded { max_instances: usize },
}

impl fmt::Display for SvgUseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CycleDetected { chain } => {
                write!(f, "SVG <use> cycle detected: {}", chain.join(" -> "))
            }
            Self::MissingTarget(id) => write!(f, "SVG <use> target '#{id}' not found"),
            Self::MaxDepthExceeded { max_depth } => {
                write!(f, "SVG <use> nesting exceeded max depth {max_depth}")
            }
            Self::MaxInstancesExceeded { max_instances } => {
                write!(f, "SVG <use> expansion exceeded max instances {max_instances}")
            }
        }
    }
}

impl std::error::Error for SvgUseError {}

/// Flattened, cycle-safe shadow instance ready for painting.
#[derive(Debug, Clone)]
pub struct ResolvedUseNode {
    pub transform: Transform2D,
    pub style: ResolvedSvgStyle,
    pub clip_path: Option<ClipPathShape>,
    pub kind: SvgNodeKind,
}

/// Diagnostic report from resolving `<use>` references across an SVG tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SvgUseResolutionReport {
    pub instances_resolved: usize,
    pub cycles_blocked: Vec<Vec<String>>,
    pub missing_targets: Vec<String>,
    pub max_depth_reached: usize,
    pub instance_cap_hit: bool,
}

/// Cycle-safe `<use href="#id">` shadow-tree resolver with depth & instance-count guards.
#[derive(Debug, Clone, Copy)]
pub struct SvgUseResolver {
    pub max_depth: usize,
    pub max_instances: usize,
}

impl Default for SvgUseResolver {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_instances: 4096,
        }
    }
}

impl SvgUseResolver {
    pub fn new(max_depth: usize, max_instances: usize) -> Self {
        Self {
            max_depth: max_depth.max(1),
            max_instances: max_instances.max(1),
        }
    }

    /// Resolve an entire SVG scene rooted at `root` against `registry`, expanding all `<use>`
    /// shadow trees safely (blocking cycles while allowing non-cyclic diamond reuse).
    pub fn resolve_scene(
        &self,
        root: &SvgNode,
        registry: &SvgSymbolRegistry,
    ) -> (Vec<ResolvedUseNode>, SvgUseResolutionReport) {
        let mut out = Vec::new();
        let mut report = SvgUseResolutionReport::default();
        let mut active_stack: Vec<String> = Vec::new();
        let mut active_set: HashSet<String> = HashSet::new();

        self.walk_node(
            root,
            registry,
            Transform2D::IDENTITY,
            &ResolvedSvgStyle::default(),
            None,
            0,
            false,
            &mut active_stack,
            &mut active_set,
            &mut out,
            &mut report,
        );
        (out, report)
    }

    /// Strictly validate a single `<use href>` reference chain, returning `Err(SvgUseError)`
    /// if a cycle, missing target, or depth limit is encountered.
    pub fn validate_use_href(
        &self,
        href: &str,
        registry: &SvgSymbolRegistry,
    ) -> Result<usize, SvgUseError> {
        let id = SvgSymbolRegistry::normalize_href(href).to_string();
        if !registry.contains(&id) {
            return Err(SvgUseError::MissingTarget(id));
        }
        let mut stack = Vec::new();
        let mut set = HashSet::new();
        let mut count = 0usize;
        self.validate_recursive(&id, registry, 0, &mut stack, &mut set, &mut count)?;
        Ok(count)
    }

    fn validate_recursive(
        &self,
        id: &str,
        registry: &SvgSymbolRegistry,
        depth: usize,
        stack: &mut Vec<String>,
        set: &mut HashSet<String>,
        count: &mut usize,
    ) -> Result<(), SvgUseError> {
        if depth > self.max_depth {
            return Err(SvgUseError::MaxDepthExceeded {
                max_depth: self.max_depth,
            });
        }
        if set.contains(id) {
            let mut chain = stack.clone();
            chain.push(id.to_string());
            return Err(SvgUseError::CycleDetected { chain });
        }
        let target = registry
            .get(id)
            .ok_or_else(|| SvgUseError::MissingTarget(id.to_string()))?;
        *count += 1;
        if *count > self.max_instances {
            return Err(SvgUseError::MaxInstancesExceeded {
                max_instances: self.max_instances,
            });
        }
        stack.push(id.to_string());
        set.insert(id.to_string());
        self.validate_node_children(target, registry, depth, stack, set, count)?;
        stack.pop();
        set.remove(id);
        Ok(())
    }

    fn validate_node_children(
        &self,
        node: &SvgNode,
        registry: &SvgSymbolRegistry,
        depth: usize,
        stack: &mut Vec<String>,
        set: &mut HashSet<String>,
        count: &mut usize,
    ) -> Result<(), SvgUseError> {
        match &node.kind {
            SvgNodeKind::Group { children } | SvgNodeKind::Symbol { children, .. } => {
                for ch in children {
                    self.validate_node_children(ch, registry, depth, stack, set, count)?;
                }
            }
            SvgNodeKind::Use { href, .. } => {
                let target_id = SvgSymbolRegistry::normalize_href(href);
                self.validate_recursive(target_id, registry, depth + 1, stack, set, count)?;
            }
            _ => {}
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &self,
        node: &SvgNode,
        registry: &SvgSymbolRegistry,
        parent_transform: Transform2D,
        parent_style: &ResolvedSvgStyle,
        inherited_clip: Option<&ClipPathShape>,
        depth: usize,
        in_use_shadow: bool,
        active_stack: &mut Vec<String>,
        active_set: &mut HashSet<String>,
        out: &mut Vec<ResolvedUseNode>,
        report: &mut SvgUseResolutionReport,
    ) {
        if out.len() >= self.max_instances {
            report.instance_cap_hit = true;
            return;
        }
        let style = node.style.cascade_over(parent_style);
        if !style.visible {
            return;
        }
        let local_xform = parent_transform.then(&node.transform);
        let effective_clip = node
            .clip_path
            .as_ref()
            .and_then(|c| resolve_clip_ref(c, registry))
            .or_else(|| inherited_clip.cloned());

        match &node.kind {
            SvgNodeKind::Defs { .. } => {
                // `<defs>` never renders directly.
            }
            SvgNodeKind::Symbol { children, .. } => {
                // `<symbol>` only renders when instantiated inside `<use>`.
                if in_use_shadow {
                    for ch in children {
                        self.walk_node(
                            ch,
                            registry,
                            local_xform,
                            &style,
                            effective_clip.as_ref(),
                            depth,
                            true,
                            active_stack,
                            active_set,
                            out,
                            report,
                        );
                    }
                }
            }
            SvgNodeKind::Group { children } => {
                for ch in children {
                    self.walk_node(
                        ch,
                        registry,
                        local_xform,
                        &style,
                        effective_clip.as_ref(),
                        depth,
                        in_use_shadow,
                        active_stack,
                        active_set,
                        out,
                        report,
                    );
                }
            }
            SvgNodeKind::Use {
                href,
                x,
                y,
                width,
                height,
            } => {
                let target_id = SvgSymbolRegistry::normalize_href(href).to_string();
                if depth >= self.max_depth {
                    return;
                }
                if active_set.contains(&target_id) {
                    let mut chain = active_stack.clone();
                    chain.push(target_id);
                    report.cycles_blocked.push(chain);
                    return;
                }
                let Some(target) = registry.get(&target_id) else {
                    report.missing_targets.push(target_id);
                    return;
                };

                report.instances_resolved += 1;
                report.max_depth_reached = report.max_depth_reached.max(depth + 1);

                // Apply `<use x y>` translation
                let mut use_xform = local_xform.then(&Transform2D::translate(*x, *y));

                // If target is a `<symbol>` with a `viewBox`, apply viewport mapping for `width`/`height`
                if let SvgNodeKind::Symbol {
                    view_box: Some(vb),
                    preserve_aspect_ratio,
                    ..
                } = &target.kind
                {
                    let vw = width.unwrap_or(vb.width);
                    let vh = height.unwrap_or(vb.height);
                    let vb_xform = vb.compute_transform(vw, vh, *preserve_aspect_ratio);
                    use_xform = use_xform.then(&vb_xform);
                }

                // Track active ancestor IDs so direct or indirect cycles are blocked,
                // while sibling/diamond reuse of the same symbol succeeds cleanly.
                let pushed_self = if let Some(self_id) = &node.id {
                    let clean_self = SvgSymbolRegistry::normalize_href(self_id).to_string();
                    if active_set.insert(clean_self.clone()) {
                        active_stack.push(clean_self);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                active_stack.push(target_id.clone());
                active_set.insert(target_id.clone());

                self.walk_node(
                    target,
                    registry,
                    use_xform,
                    &style,
                    effective_clip.as_ref(),
                    depth + 1,
                    true,
                    active_stack,
                    active_set,
                    out,
                    report,
                );

                active_stack.pop();
                active_set.remove(&target_id);
                if pushed_self {
                    if let Some(popped) = active_stack.pop() {
                        active_set.remove(&popped);
                    }
                }
            }
            // Leaf geometric & foreignObject nodes
            SvgNodeKind::Rect { .. }
            | SvgNodeKind::Circle { .. }
            | SvgNodeKind::Ellipse { .. }
            | SvgNodeKind::Line { .. }
            | SvgNodeKind::Polygon { .. }
            | SvgNodeKind::Polyline { .. }
            | SvgNodeKind::Path { .. }
            | SvgNodeKind::ForeignObject(_) => {
                out.push(ResolvedUseNode {
                    transform: local_xform,
                    style,
                    clip_path: effective_clip,
                    kind: node.kind.clone(),
                });
            }
        }
    }
}

fn resolve_clip_ref(shape: &ClipPathShape, registry: &SvgSymbolRegistry) -> Option<ClipPathShape> {
    match shape {
        ClipPathShape::UrlReference(id) => registry.get_clip_path(id).cloned(),
        other => Some(other.clone()),
    }
}

/// Summary report returned after painting an SVG scene.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SvgPaintReport {
    pub shapes_painted: usize,
    pub use_instances_resolved: usize,
    pub foreign_objects_painted: usize,
    pub cycles_blocked: usize,
    pub missing_targets: usize,
    pub pixels_touched: usize,
}

/// Painter for SVG trees with `<use>` shadow instantiation, `clip-path` masking,
/// and viewport-clipped `<foreignObject>` HTML-in-SVG compositing.
#[derive(Debug, Clone, Copy)]
pub struct SvgEmbeddedPainter {
    pub use_resolver: SvgUseResolver,
    pub clip_rasterizer: ClipPathRasterizer,
}

impl Default for SvgEmbeddedPainter {
    fn default() -> Self {
        Self {
            use_resolver: SvgUseResolver::default(),
            clip_rasterizer: ClipPathRasterizer::default(),
        }
    }
}

impl SvgEmbeddedPainter {
    pub fn new(use_resolver: SvgUseResolver, clip_rasterizer: ClipPathRasterizer) -> Self {
        Self {
            use_resolver,
            clip_rasterizer,
        }
    }

    /// Paint `root` into `surface`, resolving all `<use>` references from `registry`
    /// (and any `<defs>`/`id`-bearing nodes found inside `root`).
    pub fn paint_svg_tree(
        &self,
        surface: &mut PaintSurface,
        root: &SvgNode,
        external_registry: Option<&SvgSymbolRegistry>,
    ) -> SvgPaintReport {
        let mut combined = external_registry.cloned().unwrap_or_default();
        combined.register_tree(root);

        let (resolved, use_report) = self.use_resolver.resolve_scene(root, &combined);
        let mut paint_report = SvgPaintReport {
            use_instances_resolved: use_report.instances_resolved,
            cycles_blocked: use_report.cycles_blocked.len(),
            missing_targets: use_report.missing_targets.len(),
            ..SvgPaintReport::default()
        };

        let viewport = Rect2D::new(0.0, 0.0, surface.width as f32, surface.height as f32);

        for item in &resolved {
            let clip_mask = item.clip_path.as_ref().map(|clip| {
                self.clip_rasterizer
                    .rasterize_mask(clip, viewport, surface.width, surface.height)
            });

            match &item.kind {
                SvgNodeKind::ForeignObject(fo) => {
                    let touched = self.paint_foreign_object(
                        surface,
                        fo,
                        &item.transform,
                        item.style.opacity,
                        clip_mask.as_ref(),
                    );
                    paint_report.foreign_objects_painted += 1;
                    paint_report.pixels_touched += touched;
                }
                _ => {
                    let touched = self.paint_leaf_shape(
                        surface,
                        &item.kind,
                        &item.transform,
                        &item.style,
                        clip_mask.as_ref(),
                    );
                    paint_report.shapes_painted += 1;
                    paint_report.pixels_touched += touched;
                }
            }
        }
        paint_report
    }

    /// Paint a single `<foreignObject>` box with strict viewport clipping (`x, y, width, height`),
    /// ancestor SVG transform, and opacity compositing.
    pub fn paint_foreign_object(
        &self,
        surface: &mut PaintSurface,
        fo: &SvgForeignObjectBox,
        transform: &Transform2D,
        inherited_opacity: f32,
        clip_mask: Option<&AlphaMask>,
    ) -> usize {
        if fo.width <= 0.0 || fo.height <= 0.0 {
            return 0;
        }
        let total_opacity = (fo.opacity * inherited_opacity).clamp(0.0, 1.0);
        if total_opacity <= 1e-4 {
            return 0;
        }
        let vp_w = fo.width.ceil().max(1.0) as u32;
        let vp_h = fo.height.ceil().max(1.0) as u32;

        // Render or crop `<foreignObject>` content into its local viewport buffer so
        // `overflow_hidden` enforces strict viewport clipping in the local SVG frame even
        // under arbitrary rotation/scaling transforms!
        let local_surface = match &fo.content {
            SvgForeignObjectContent::Surface(src) => {
                if fo.overflow_hidden {
                    let mut cropped = PaintSurface::new(vp_w, vp_h);
                    let copy_w = src.width.min(vp_w);
                    let copy_h = src.height.min(vp_h);
                    for y in 0..copy_h {
                        for x in 0..copy_w {
                            cropped.set_pixel(x, y, src.pixel(x, y));
                        }
                    }
                    cropped
                } else {
                    src.clone()
                }
            }
            SvgForeignObjectContent::HtmlBlocks { background, blocks } => {
                let mut local = PaintSurface::new(vp_w, vp_h);
                if let Some(bg) = *background {
                    local.fill(bg);
                }
                for block in blocks {
                    let radii = Radii2D::uniform(block.border_radius.max(0.0));
                    if block.border_radius > 0.0 {
                        local.fill_rounded_rect_aa(block.rect, radii, block.fill);
                    } else {
                        local.fill_rect_aa(block.rect, block.fill);
                    }
                    if let Some(bc) = block.border_color {
                        if block.border_width > 0.0 {
                            local.stroke_rounded_rect_aa(
                                block.rect.inset(block.border_width * 0.5, block.border_width * 0.5),
                                radii.offset(-block.border_width * 0.5),
                                block.border_width,
                                bc,
                            );
                        }
                    }
                }
                local
            }
        };

        let placed_xform = transform.then(&Transform2D::translate(fo.x, fo.y));
        surface.blit_transformed(&local_surface, &placed_xform, None, clip_mask, total_opacity)
    }

    fn paint_leaf_shape(
        &self,
        surface: &mut PaintSurface,
        kind: &SvgNodeKind,
        transform: &Transform2D,
        style: &ResolvedSvgStyle,
        clip_mask: Option<&AlphaMask>,
    ) -> usize {
        let contours = shape_to_contours(kind, transform, self.clip_rasterizer.curve_tolerance);
        if contours.is_empty() {
            return 0;
        }
        let mut touched = 0;

        // Fill pass (closed shapes only — skip Line and Polyline fill if open? SVG fills Polyline too,
        // only Line has zero area).
        if !matches!(kind, SvgNodeKind::Line { .. }) {
            if let Some(fill_color) = style.resolved_fill_color() {
                let mut mask = self.clip_rasterizer.rasterize_contours_mask(
                    &contours,
                    style.fill_rule,
                    surface.width,
                    surface.height,
                );
                if let Some(cm) = clip_mask {
                    mask.intersect_in_place(cm);
                }
                touched += paint_solid_with_mask(surface, &mask, fill_color);
            }
        }

        // Stroke pass
        if let Some(stroke_color) = style.resolved_stroke_color() {
            let sw = (style.stroke_width * transform.average_scale()).max(0.5);
            touched += paint_stroked_contours(surface, &contours, sw, stroke_color, clip_mask);
        }
        touched
    }
}

fn shape_to_contours(
    kind: &SvgNodeKind,
    transform: &Transform2D,
    tolerance: f32,
) -> Vec<FlattenedContour> {
    match kind {
        SvgNodeKind::Rect {
            x,
            y,
            width,
            height,
            rx,
            ry,
        } => {
            if *width <= 0.0 || *height <= 0.0 {
                return Vec::new();
            }
            let rx = rx.clamp(0.0, width * 0.5);
            let ry = ry.clamp(0.0, height * 0.5);
            if rx <= 1e-4 || ry <= 1e-4 {
                let pts = vec![
                    transform.transform_point(Point2D::new(*x, *y)),
                    transform.transform_point(Point2D::new(x + width, *y)),
                    transform.transform_point(Point2D::new(x + width, y + height)),
                    transform.transform_point(Point2D::new(*x, y + height)),
                ];
                vec![FlattenedContour {
                    points: pts,
                    closed: true,
                }]
            } else {
                let cmds = rounded_rect_commands(*x, *y, *width, *height, rx, ry);
                flatten_svg_path(&cmds, transform, tolerance)
            }
        }
        SvgNodeKind::Circle { cx, cy, r } => {
            if *r <= 0.0 {
                return Vec::new();
            }
            let cmds = ellipse_commands(*cx, *cy, *r, *r);
            flatten_svg_path(&cmds, transform, tolerance)
        }
        SvgNodeKind::Ellipse { cx, cy, rx, ry } => {
            if *rx <= 0.0 || *ry <= 0.0 {
                return Vec::new();
            }
            let cmds = ellipse_commands(*cx, *cy, *rx, *ry);
            flatten_svg_path(&cmds, transform, tolerance)
        }
        SvgNodeKind::Line { x1, y1, x2, y2 } => {
            vec![FlattenedContour {
                points: vec![
                    transform.transform_point(Point2D::new(*x1, *y1)),
                    transform.transform_point(Point2D::new(*x2, *y2)),
                ],
                closed: false,
            }]
        }
        SvgNodeKind::Polygon { points } => {
            if points.len() < 2 {
                return Vec::new();
            }
            vec![FlattenedContour {
                points: points.iter().map(|&p| transform.transform_point(p)).collect(),
                closed: true,
            }]
        }
        SvgNodeKind::Polyline { points } => {
            if points.len() < 2 {
                return Vec::new();
            }
            vec![FlattenedContour {
                points: points.iter().map(|&p| transform.transform_point(p)).collect(),
                closed: false,
            }]
        }
        SvgNodeKind::Path { commands } => flatten_svg_path(commands, transform, tolerance),
        _ => Vec::new(),
    }
}

fn ellipse_commands(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<SvgPathCommand> {
    // 4-cubic kappa approximation of an ellipse
    const KAPPA: f32 = 0.552_284_8;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    vec![
        SvgPathCommand::MoveTo {
            x: cx + rx,
            y: cy,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: cx + rx,
            y1: cy + ky,
            x2: cx + kx,
            y2: cy + ry,
            x: cx,
            y: cy + ry,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: cx - kx,
            y1: cy + ry,
            x2: cx - rx,
            y2: cy + ky,
            x: cx - rx,
            y: cy,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: cx - rx,
            y1: cy - ky,
            x2: cx - kx,
            y2: cy - ry,
            x: cx,
            y: cy - ry,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: cx + kx,
            y1: cy - ry,
            x2: cx + rx,
            y2: cy - ky,
            x: cx + rx,
            y: cy,
            relative: false,
        },
        SvgPathCommand::ClosePath,
    ]
}

fn rounded_rect_commands(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx: f32,
    ry: f32,
) -> Vec<SvgPathCommand> {
    const KAPPA: f32 = 0.552_284_8;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    let x1 = x + w;
    let y1 = y + h;
    vec![
        SvgPathCommand::MoveTo {
            x: x + rx,
            y,
            relative: false,
        },
        SvgPathCommand::LineTo {
            x: x1 - rx,
            y,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: x1 - rx + kx,
            y1: y,
            x2: x1,
            y2: y + ry - ky,
            x: x1,
            y: y + ry,
            relative: false,
        },
        SvgPathCommand::LineTo {
            x: x1,
            y: y1 - ry,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1,
            y1: y1 - ry + ky,
            x2: x1 - rx + kx,
            y2: y1,
            x: x1 - rx,
            y: y1,
            relative: false,
        },
        SvgPathCommand::LineTo {
            x: x + rx,
            y: y1,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: x + rx - kx,
            y1,
            x2: x,
            y2: y1 - ry + ky,
            x: x,
            y: y1 - ry,
            relative: false,
        },
        SvgPathCommand::LineTo {
            x,
            y: y + ry,
            relative: false,
        },
        SvgPathCommand::CubicTo {
            x1: x,
            y1: y + ry - ky,
            x2: x + rx - kx,
            y2: y,
            x: x + rx,
            y,
            relative: false,
        },
        SvgPathCommand::ClosePath,
    ]
}

fn paint_solid_with_mask(surface: &mut PaintSurface, mask: &AlphaMask, color: Rgba8) -> usize {
    let w = surface.width.min(mask.width);
    let h = surface.height.min(mask.height);
    let mut touched = 0;
    for py in 0..h {
        let row = (py as usize) * (mask.width as usize);
        for px in 0..w {
            let cov = mask.data[row + px as usize];
            if cov > 0 && surface.blend_pixel_cov(px, py, color, cov as f32 / 255.0) {
                touched += 1;
            }
        }
    }
    touched
}

fn paint_stroked_contours(
    surface: &mut PaintSurface,
    contours: &[FlattenedContour],
    stroke_width: f32,
    color: Rgba8,
    clip_mask: Option<&AlphaMask>,
) -> usize {
    let radius = stroke_width * 0.5;
    let mut touched = 0;
    for contour in contours {
        if contour.points.len() < 2 {
            continue;
        }
        let mut pts = contour.points.clone();
        if contour.closed && pts.first() != pts.last() {
            pts.push(pts[0]);
        }
        if clip_mask.is_none() {
            touched += surface.stroke_polyline_round_aa(&pts, stroke_width, color);
        } else {
            let mut tmp = PaintSurface::new(surface.width, surface.height);
            tmp.stroke_polyline_round_aa(&pts, stroke_width, color);
            if let Some(cm) = clip_mask {
                tmp.apply_alpha_mask(cm);
            }
            for py in 0..surface.height {
                for px in 0..surface.width {
                    let p = tmp.pixel(px, py);
                    if p.a > 0 && surface.blend_pixel_cov(px, py, p, 1.0) {
                        touched += 1;
                    }
                }
            }
            let _ = radius;
        }
    }
    touched
}

// ============================================================================
// Section 4: Banding-Free Dithered Gradients (D-22..D-24)
// ============================================================================

/// Dithering algorithm applied before 8-bit quantization to eliminate color banding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DitherMode {
    /// No dithering (pure round-to-nearest 8-bit quantization).
    None,
    /// Ordered 4x4 Bayer threshold matrix (16 levels, periodic over 4x4 tiles).
    OrderedBayer4x4,
    /// Ordered 8x8 Bayer threshold matrix (64 levels, periodic over 8x8 tiles).
    OrderedBayer8x8,
    /// Jorge Jimenez Interleaved Gradient Noise (high-frequency blue-noise-like pattern).
    #[default]
    InterleavedGradientNoise,
}

/// Color interpolation space for multi-stop gradients (CSS Images 4 / CSS Color 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GradientInterpolation {
    /// Legacy sRGB premultiplied interpolation.
    #[default]
    Srgb,
    /// Linear-light sRGB premultiplied interpolation.
    LinearSrgb,
    /// Perceptually uniform OKLab interpolation (eliminates muddy gray midpoints).
    Oklab,
    /// Cylindrical OKLCH interpolation along the shorter hue arc.
    OklchShorter,
    /// Cylindrical OKLCH interpolation along the longer hue arc.
    OklchLonger,
}

/// Out-of-range spread method for gradient parameter `t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GradientSpread {
    #[default]
    Pad,
    Repeat,
    Reflect,
}

/// Single color stop in a gradient with optional CSS Color 4 midpoint interpolation hint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Normalized stop position (usually `0.0..=1.0`, or arbitrary range for repeating gradients).
    pub offset: f32,
    pub color: Rgba8,
    /// Optional color transition hint in `(0.0, 1.0)` relative to the interval to the next stop.
    pub hint: Option<f32>,
}

impl GradientStop {
    pub const fn new(offset: f32, color: Rgba8) -> Self {
        Self {
            offset,
            color,
            hint: None,
        }
    }

    pub const fn with_hint(offset: f32, color: Rgba8, hint: f32) -> Self {
        Self {
            offset,
            color,
            hint: Some(hint),
        }
    }
}

/// Linear gradient geometry & styling specification.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearGradientSpec {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub stops: Vec<GradientStop>,
    pub spread: GradientSpread,
    pub interpolation: GradientInterpolation,
    pub dither: DitherMode,
    /// Dither amplitude in 8-bit LSB units (default `1.0` = ±0.5 LSB zero-mean noise).
    pub dither_strength: f32,
}

impl LinearGradientSpec {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, stops: Vec<GradientStop>) -> Self {
        Self {
            x0,
            y0,
            x1,
            y1,
            stops,
            spread: GradientSpread::Pad,
            interpolation: GradientInterpolation::Srgb,
            dither: DitherMode::InterleavedGradientNoise,
            dither_strength: 1.0,
        }
    }

    /// Construct a CSS `linear-gradient(<angle>deg, ...)` fitted to `rect` using the exact
    /// CSS Images Level 3 §3.4.1 gradient-line length formula:
    /// `L = |W * sin(angle)| + |H * cos(angle)|`.
    pub fn from_css_angle(
        angle_deg: f32,
        rect: Rect2D,
        stops: Vec<GradientStop>,
        interpolation: GradientInterpolation,
        dither: DitherMode,
    ) -> Self {
        // CSS angle 0deg points upward (0, -1); 90deg points right (+1, 0).
        let rad = angle_deg.to_radians();
        let dx = rad.sin();
        let dy = -rad.cos();
        let line_len = (rect.width * dx.abs() + rect.height * dy.abs()).max(1e-4);
        let half = line_len * 0.5;
        let cx = rect.center_x();
        let cy = rect.center_y();
        Self {
            x0: cx - dx * half,
            y0: cy - dy * half,
            x1: cx + dx * half,
            y1: cy + dy * half,
            stops,
            spread: GradientSpread::Pad,
            interpolation,
            dither,
            dither_strength: 1.0,
        }
    }
}

/// Elliptical / circular radial gradient specification with optional focal point `(fx, fy)`.
#[derive(Debug, Clone, PartialEq)]
pub struct RadialGradientSpec {
    pub cx: f32,
    pub cy: f32,
    pub rx: f32,
    pub ry: f32,
    pub fx: f32,
    pub fy: f32,
    pub stops: Vec<GradientStop>,
    pub spread: GradientSpread,
    pub interpolation: GradientInterpolation,
    pub dither: DitherMode,
    pub dither_strength: f32,
}

impl RadialGradientSpec {
    pub fn circle(cx: f32, cy: f32, radius: f32, stops: Vec<GradientStop>) -> Self {
        Self {
            cx,
            cy,
            rx: radius.max(1e-4),
            ry: radius.max(1e-4),
            fx: cx,
            fy: cy,
            stops,
            spread: GradientSpread::Pad,
            interpolation: GradientInterpolation::Srgb,
            dither: DitherMode::InterleavedGradientNoise,
            dither_strength: 1.0,
        }
    }

    pub fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32, stops: Vec<GradientStop>) -> Self {
        Self {
            cx,
            cy,
            rx: rx.max(1e-4),
            ry: ry.max(1e-4),
            fx: cx,
            fy: cy,
            stops,
            spread: GradientSpread::Pad,
            interpolation: GradientInterpolation::Srgb,
            dither: DitherMode::InterleavedGradientNoise,
            dither_strength: 1.0,
        }
    }
}

/// Conic (angular) gradient specification (`conic-gradient(from <angle>deg at cx cy, ...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct ConicGradientSpec {
    pub cx: f32,
    pub cy: f32,
    /// Starting angle in degrees where `0deg` is 12 o'clock (top) rotating clockwise, matching CSS.
    pub from_angle_deg: f32,
    pub stops: Vec<GradientStop>,
    pub spread: GradientSpread,
    pub interpolation: GradientInterpolation,
    pub dither: DitherMode,
    pub dither_strength: f32,
}

impl ConicGradientSpec {
    pub fn new(cx: f32, cy: f32, from_angle_deg: f32, stops: Vec<GradientStop>) -> Self {
        Self {
            cx,
            cy,
            from_angle_deg,
            stops,
            spread: GradientSpread::Pad,
            interpolation: GradientInterpolation::Srgb,
            dither: DitherMode::InterleavedGradientNoise,
            dither_strength: 1.0,
        }
    }
}

/// Unified gradient specification.
#[derive(Debug, Clone, PartialEq)]
pub enum GradientSpec {
    Linear(LinearGradientSpec),
    Radial(RadialGradientSpec),
    Conic(ConicGradientSpec),
}

impl GradientSpec {
    pub fn dither_mode(&self) -> DitherMode {
        match self {
            Self::Linear(s) => s.dither,
            Self::Radial(s) => s.dither,
            Self::Conic(s) => s.dither,
        }
    }

    pub fn interpolation(&self) -> GradientInterpolation {
        match self {
            Self::Linear(s) => s.interpolation,
            Self::Radial(s) => s.interpolation,
            Self::Conic(s) => s.interpolation,
        }
    }
}

/// Telemetry returned by `DitheredGradientPainter::paint_gradient`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GradientPaintStats {
    pub pixels_painted: usize,
    pub unique_colors_emitted: usize,
}

/// Quantitative banding analysis of a horizontal or vertical 1D gradient slice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BandingMetrics {
    pub total_samples: usize,
    pub unique_levels: usize,
    /// Longest contiguous run of identical RGB triplets along the measured scanline.
    pub max_flat_run: usize,
    /// Number of transitions between adjacent pixels along the scanline.
    pub transitions: usize,
}

/// Standard 4x4 Bayer ordered dithering matrix (values `0..=15`).
const BAYER_4X4: [[u8; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

/// Standard 8x8 Bayer ordered dithering matrix (values `0..=63`).
const BAYER_8X8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Compute a zero-mean dither offset in `[-0.5, +0.5]` LSB units for pixel `(px, py)`.
#[inline]
pub fn dither_threshold(mode: DitherMode, px: u32, py: u32) -> f32 {
    match mode {
        DitherMode::None => 0.0,
        DitherMode::OrderedBayer4x4 => {
            let v = BAYER_4X4[(py & 3) as usize][(px & 3) as usize] as f32;
            (v + 0.5) / 16.0 - 0.5
        }
        DitherMode::OrderedBayer8x8 => {
            let v = BAYER_8X8[(py & 7) as usize][(px & 7) as usize] as f32;
            (v + 0.5) / 64.0 - 0.5
        }
        DitherMode::InterleavedGradientNoise => {
            // Jorge Jimenez (Next Generation Post Processing in Call of Duty: Advanced Warfare)
            let x = px as f32;
            let y = py as f32;
            let inner = (0.067_110_56 * x + 0.005_837_15 * y).fract();
            let ign = (52.982_918 * inner).fract();
            ign - 0.5
        }
    }
}

/// Banding-free multi-stop gradient painter supporting linear, radial, and conic gradients
/// with sRGB / Linear-sRGB / OKLab / OKLCH interpolation and Bayer / IGN dithering.
#[derive(Debug, Clone, Copy, Default)]
pub struct DitheredGradientPainter;

impl DitheredGradientPainter {
    pub const fn new() -> Self {
        Self
    }

    /// Paint `spec` into `rect` on `surface`, optionally masked by `clip_mask`.
    pub fn paint_gradient(
        &self,
        surface: &mut PaintSurface,
        rect: Rect2D,
        spec: &GradientSpec,
        clip_mask: Option<&AlphaMask>,
    ) -> GradientPaintStats {
        if rect.is_empty() {
            return GradientPaintStats::default();
        }
        let (x0, y0, x1, y1) = surface.clamped_pixel_bounds(rect, 0.0);
        let mut pixels_painted = 0;
        let mut unique_set: HashSet<u32> = HashSet::new();

        for py in y0..y1 {
            let y = py as f32 + 0.5;
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                if !rect.contains(x, y) {
                    continue;
                }
                let mask_cov = match clip_mask {
                    Some(m) => m.coverage_at(px, py) as f32 / 255.0,
                    None => 1.0,
                };
                if mask_cov <= 1e-4 {
                    continue;
                }
                let color = self.sample_pixel(spec, x, y, px, py);
                if surface.blend_pixel_cov(px, py, color, mask_cov) {
                    pixels_painted += 1;
                    let key = ((color.r as u32) << 24)
                        | ((color.g as u32) << 16)
                        | ((color.b as u32) << 8)
                        | (color.a as u32);
                    unique_set.insert(key);
                }
            }
        }
        GradientPaintStats {
            pixels_painted,
            unique_colors_emitted: unique_set.len(),
        }
    }

    /// Evaluate the gradient at floating-point coordinates `(x, y)` using pixel `(px, py)`
    /// for spatial dither lookup.
    pub fn sample_pixel(&self, spec: &GradientSpec, x: f32, y: f32, px: u32, py: u32) -> Rgba8 {
        match spec {
            GradientSpec::Linear(lin) => {
                let raw_t = eval_linear_t(lin, x, y);
                let srgb = eval_stops(raw_t, &lin.stops, lin.spread, lin.interpolation);
                quantize_dithered(srgb, lin.dither, lin.dither_strength, px, py)
            }
            GradientSpec::Radial(rad) => {
                let raw_t = eval_radial_t(rad, x, y);
                let srgb = eval_stops(raw_t, &rad.stops, rad.spread, rad.interpolation);
                quantize_dithered(srgb, rad.dither, rad.dither_strength, px, py)
            }
            GradientSpec::Conic(con) => {
                let raw_t = eval_conic_t(con, x, y);
                let srgb = eval_stops(raw_t, &con.stops, con.spread, con.interpolation);
                quantize_dithered(srgb, con.dither, con.dither_strength, px, py)
            }
        }
    }

    /// Evaluate the exact unquantized floating-point sRGB `[r, g, b, a]` at `(x, y)`.
    pub fn sample_exact_srgb(&self, spec: &GradientSpec, x: f32, y: f32) -> [f32; 4] {
        match spec {
            GradientSpec::Linear(lin) => {
                eval_stops(eval_linear_t(lin, x, y), &lin.stops, lin.spread, lin.interpolation)
            }
            GradientSpec::Radial(rad) => {
                eval_stops(eval_radial_t(rad, x, y), &rad.stops, rad.spread, rad.interpolation)
            }
            GradientSpec::Conic(con) => {
                eval_stops(eval_conic_t(con, x, y), &con.stops, con.spread, con.interpolation)
            }
        }
    }

    /// Measure banding along a horizontal scanline `y` from `x0..x1` on `surface`.
    pub fn measure_horizontal_banding(
        surface: &PaintSurface,
        y: u32,
        x0: u32,
        x1: u32,
    ) -> BandingMetrics {
        let start = x0.min(surface.width);
        let end = x1.min(surface.width);
        if y >= surface.height || end <= start {
            return BandingMetrics {
                total_samples: 0,
                unique_levels: 0,
                max_flat_run: 0,
                transitions: 0,
            };
        }
        let mut unique: HashSet<(u8, u8, u8)> = HashSet::new();
        let mut max_run = 0usize;
        let mut cur_run = 0usize;
        let mut transitions = 0usize;
        let mut prev: Option<(u8, u8, u8)> = None;

        for x in start..end {
            let p = surface.pixel(x, y);
            let rgb = (p.r, p.g, p.b);
            unique.insert(rgb);
            if Some(rgb) == prev {
                cur_run += 1;
            } else {
                if prev.is_some() {
                    transitions += 1;
                }
                cur_run = 1;
                prev = Some(rgb);
            }
            if cur_run > max_run {
                max_run = cur_run;
            }
        }
        BandingMetrics {
            total_samples: (end - start) as usize,
            unique_levels: unique.len(),
            max_flat_run: max_run,
            transitions,
        }
    }
}

#[inline]
fn eval_linear_t(spec: &LinearGradientSpec, x: f32, y: f32) -> f32 {
    let dx = spec.x1 - spec.x0;
    let dy = spec.y1 - spec.y0;
    let denom = dx * dx + dy * dy;
    if denom <= 1e-8 {
        return 0.0;
    }
    ((x - spec.x0) * dx + (y - spec.y0) * dy) / denom
}

#[inline]
fn eval_radial_t(spec: &RadialGradientSpec, x: f32, y: f32) -> f32 {
    let rx = spec.rx.max(1e-4);
    let ry = spec.ry.max(1e-4);
    // Normalize into unit circle centered at (cx, cy)
    let px = (x - spec.cx) / rx;
    let py = (y - spec.cy) / ry;
    let fx = (spec.fx - spec.cx) / rx;
    let fy = (spec.fy - spec.cy) / ry;

    let f_len_sq = fx * fx + fy * fy;
    if f_len_sq <= 1e-6 {
        return (px * px + py * py).sqrt();
    }
    // Clamp focal point strictly inside unit circle
    let (fx, fy) = if f_len_sq >= 0.998 {
        let s = 0.99 / f_len_sq.sqrt();
        (fx * s, fy * s)
    } else {
        (fx, fy)
    };
    // Solve |(1 - t)*F + t*C - P| = t  =>  (1 - f^2) t^2 + 2*(F.(P - F)) t - |P - F|^2 = 0
    // Using ray from focal point F through P to unit circle boundary:
    let dx = px - fx;
    let dy = py - fy;
    let a = 1.0 - (fx * fx + fy * fy);
    let b = -(fx * dx + fy * dy);
    let c = -(dx * dx + dy * dy);
    let disc = (b * b - a * c).max(0.0);
    if a.abs() <= 1e-6 {
        return (px * px + py * py).sqrt();
    }
    ((-b + disc.sqrt()) / a).max(0.0)
}

#[inline]
fn eval_conic_t(spec: &ConicGradientSpec, x: f32, y: f32) -> f32 {
    let dx = x - spec.cx;
    let dy = y - spec.cy;
    // CSS conic angle: 0deg is straight up (0, -1), increasing clockwise: atan2(dx, -dy)
    let raw_rad = dx.atan2(-dy);
    let start_rad = spec.from_angle_deg.to_radians();
    let rel = (raw_rad - start_rad).rem_euclid(TAU);
    rel / TAU
}

#[inline]
fn apply_spread(t: f32, first: f32, last: f32, spread: GradientSpread) -> f32 {
    let span = last - first;
    if span <= 1e-6 {
        return first;
    }
    match spread {
        GradientSpread::Pad => t.clamp(first, last),
        GradientSpread::Repeat => first + (t - first).rem_euclid(span),
        GradientSpread::Reflect => {
            let period = 2.0 * span;
            let u = (t - first).rem_euclid(period);
            if u <= span {
                first + u
            } else {
                first + (period - u)
            }
        }
    }
}

fn eval_stops(
    raw_t: f32,
    stops: &[GradientStop],
    spread: GradientSpread,
    interpolation: GradientInterpolation,
) -> [f32; 4] {
    if stops.is_empty() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    if stops.len() == 1 {
        return stops[0].color.to_srgb_f32();
    }
    let first_off = stops[0].offset;
    let last_off = stops[stops.len() - 1].offset;
    let t = apply_spread(raw_t, first_off, last_off, spread);

    if t <= first_off {
        return stops[0].color.to_srgb_f32();
    }
    if t >= last_off {
        return stops[stops.len() - 1].color.to_srgb_f32();
    }

    // Locate surrounding stop pair
    let mut seg_idx = stops.len() - 2;
    for i in 0..(stops.len() - 1) {
        if t <= stops[i + 1].offset {
            seg_idx = i;
            break;
        }
    }
    let s0 = stops[seg_idx];
    let s1 = stops[seg_idx + 1];
    let seg_span = s1.offset - s0.offset;
    if seg_span <= 1e-6 {
        return s1.color.to_srgb_f32();
    }
    let mut local_t = ((t - s0.offset) / seg_span).clamp(0.0, 1.0);

    // Apply CSS Images 4 midpoint interpolation hint if present
    if let Some(hint) = s0.hint {
        let h = hint.clamp(1e-4, 1.0 - 1e-4);
        let power = (0.5_f32).ln() / h.ln();
        local_t = local_t.powf(power);
    }

    interpolate_colors(s0.color, s1.color, local_t, interpolation)
}

/// Premultiplied interpolation between `c0` and `c1` in the chosen color space.
fn interpolate_colors(
    c0: Rgba8,
    c1: Rgba8,
    t: f32,
    space: GradientInterpolation,
) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    match space {
        GradientInterpolation::Srgb => {
            let a0 = c0.to_srgb_f32();
            let a1 = c1.to_srgb_f32();
            let alpha = a0[3] * inv + a1[3] * t;
            if alpha <= 1e-6 {
                return [0.0, 0.0, 0.0, 0.0];
            }
            let r = (a0[0] * a0[3] * inv + a1[0] * a1[3] * t) / alpha;
            let g = (a0[1] * a0[3] * inv + a1[1] * a1[3] * t) / alpha;
            let b = (a0[2] * a0[3] * inv + a1[2] * a1[3] * t) / alpha;
            [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), alpha]
        }
        GradientInterpolation::LinearSrgb => {
            let l0 = c0.to_linear();
            let l1 = c1.to_linear();
            let alpha = l0.a * inv + l1.a * t;
            if alpha <= 1e-6 {
                return [0.0, 0.0, 0.0, 0.0];
            }
            let lin = LinearRgba {
                r: (l0.r * l0.a * inv + l1.r * l1.a * t) / alpha,
                g: (l0.g * l0.a * inv + l1.g * l1.a * t) / alpha,
                b: (l0.b * l0.a * inv + l1.b * l1.a * t) / alpha,
                a: alpha,
            };
            lin.to_srgb_f32()
        }
        GradientInterpolation::Oklab => {
            let o0 = c0.to_oklab();
            let o1 = c1.to_oklab();
            let alpha = o0.alpha * inv + o1.alpha * t;
            if alpha <= 1e-6 {
                return [0.0, 0.0, 0.0, 0.0];
            }
            let lab = OklabColor {
                l: (o0.l * o0.alpha * inv + o1.l * o1.alpha * t) / alpha,
                a: (o0.a * o0.alpha * inv + o1.a * o1.alpha * t) / alpha,
                b: (o0.b * o0.alpha * inv + o1.b * o1.alpha * t) / alpha,
                alpha,
            };
            lab.to_linear_gamut_mapped().to_srgb_f32()
        }
        GradientInterpolation::OklchShorter | GradientInterpolation::OklchLonger => {
            let lch0 = c0.to_oklab().to_oklch();
            let lch1 = c1.to_oklab().to_oklch();
            let alpha = lch0.alpha * inv + lch1.alpha * t;
            if alpha <= 1e-6 {
                return [0.0, 0.0, 0.0, 0.0];
            }
            let l = (lch0.l * lch0.alpha * inv + lch1.l * lch1.alpha * t) / alpha;
            let c = (lch0.c * lch0.alpha * inv + lch1.c * lch1.alpha * t) / alpha;

            // Powerless hue handling for achromatic endpoints
            let h = if lch0.c < 1e-4 {
                lch1.h
            } else if lch1.c < 1e-4 {
                lch0.h
            } else {
                let mut dh = lch1.h - lch0.h;
                match space {
                    GradientInterpolation::OklchShorter => {
                        if dh > PI {
                            dh -= TAU;
                        } else if dh < -PI {
                            dh += TAU;
                        }
                    }
                    GradientInterpolation::OklchLonger => {
                        if dh > 0.0 && dh < PI {
                            dh -= TAU;
                        } else if dh <= 0.0 && dh > -PI {
                            dh += TAU;
                        }
                    }
                    _ => {}
                }
                (lch0.h + dh * t).rem_euclid(TAU)
            };

            let lab = OklchColor { l, c, h, alpha }.to_oklab();
            lab.to_linear_gamut_mapped().to_srgb_f32()
        }
    }
}

/// Quantize normalized sRGB `[r, g, b, a]` to `Rgba8` with spatial dithering.
#[inline]
fn quantize_dithered(
    srgb: [f32; 4],
    mode: DitherMode,
    strength: f32,
    px: u32,
    py: u32,
) -> Rgba8 {
    let d = dither_threshold(mode, px, py) * strength.clamp(0.0, 2.0);
    let q = |v: f32| -> u8 {
        let scaled = v.clamp(0.0, 1.0) * 255.0;
        // Preserve exact 0 and 255 endpoints without introducing noise into solid black/white
        if scaled <= 0.0 {
            0
        } else if scaled >= 255.0 {
            255
        } else {
            (scaled + d).round().clamp(0.0, 255.0) as u8
        }
    };
    Rgba8 {
        r: q(srgb[0]),
        g: q(srgb[1]),
        b: q(srgb[2]),
        a: float_to_u8(srgb[3]),
    }
}

/// Normalize CSS gradient stop list: fills missing offsets and enforces monotonic ordering
/// per CSS Images Level 3 §3.4.3.
pub fn normalize_css_gradient_stops(raw: &[(Option<f32>, Rgba8)]) -> Vec<GradientStop> {
    if raw.is_empty() {
        return Vec::new();
    }
    let n = raw.len();
    let mut offsets: Vec<Option<f32>> = raw.iter().map(|(o, _)| *o).collect();
    if offsets[0].is_none() {
        offsets[0] = Some(0.0);
    }
    if offsets[n - 1].is_none() {
        offsets[n - 1] = Some(1.0);
    }
    // Enforce non-decreasing on known stops
    let mut max_seen = offsets[0].unwrap_or(0.0);
    for slot in &mut offsets {
        if let Some(v) = slot {
            if *v < max_seen {
                *v = max_seen;
            } else {
                max_seen = *v;
            }
        }
    }
    // Linearly distribute runs of `None`
    let mut i = 0;
    while i < n {
        if offsets[i].is_none() {
            let start = i - 1;
            let mut end = i + 1;
            while end < n && offsets[end].is_none() {
                end += 1;
            }
            let v0 = offsets[start].unwrap_or(0.0);
            let v1 = offsets[end].unwrap_or(1.0);
            let steps = (end - start) as f32;
            for k in (start + 1)..end {
                let frac = (k - start) as f32 / steps;
                offsets[k] = Some(v0 + (v1 - v0) * frac);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    raw.iter()
        .enumerate()
        .map(|(idx, (_, color))| GradientStop::new(offsets[idx].unwrap_or(0.0), *color))
        .collect()
}

/// Ordered stop lookup table for fast repeated sampling of a gradient across large surfaces.
#[derive(Debug, Clone)]
pub struct GradientColorRamp {
    pub samples: Vec<[f32; 4]>,
    pub first_offset: f32,
    pub last_offset: f32,
    pub spread: GradientSpread,
}

impl GradientColorRamp {
    /// Pre-bake a high-resolution floating-point sRGB LUT (e.g. `256` or `1024` entries)
    /// for a multi-stop gradient in any interpolation space (`Srgb`, `LinearSrgb`, `Oklab`, `Oklch`).
    pub fn bake(
        stops: &[GradientStop],
        spread: GradientSpread,
        interpolation: GradientInterpolation,
        resolution: usize,
    ) -> Self {
        let res = resolution.clamp(2, 4096);
        let first_offset = stops.first().map_or(0.0, |s| s.offset);
        let last_offset = stops.last().map_or(1.0, |s| s.offset);
        let span = last_offset - first_offset;
        let mut samples = Vec::with_capacity(res);
        for i in 0..res {
            let u = i as f32 / (res - 1) as f32;
            let t = first_offset + span * u;
            samples.push(eval_stops(t, stops, GradientSpread::Pad, interpolation));
        }
        Self {
            samples,
            first_offset,
            last_offset,
            spread,
        }
    }

    /// Linearly sample the baked LUT at parameter `raw_t` and quantize with dithering.
    pub fn sample_dithered(
        &self,
        raw_t: f32,
        dither: DitherMode,
        strength: f32,
        px: u32,
        py: u32,
    ) -> Rgba8 {
        if self.samples.is_empty() {
            return Rgba8::TRANSPARENT;
        }
        let t = apply_spread(raw_t, self.first_offset, self.last_offset, self.spread);
        let span = self.last_offset - self.first_offset;
        let u = if span <= 1e-6 {
            0.0
        } else {
            ((t - self.first_offset) / span).clamp(0.0, 1.0)
        };
        let f_idx = u * (self.samples.len() - 1) as f32;
        let i0 = (f_idx.floor() as usize).min(self.samples.len() - 1);
        let i1 = (i0 + 1).min(self.samples.len() - 1);
        let frac = f_idx - i0 as f32;
        let c0 = self.samples[i0];
        let c1 = self.samples[i1];
        let srgb = [
            c0[0] + (c1[0] - c0[0]) * frac,
            c0[1] + (c1[1] - c0[1]) * frac,
            c0[2] + (c1[2] - c0[2]) * frac,
            c0[3] + (c1[3] - c0[3]) * frac,
        ];
        quantize_dithered(srgb, dither, strength, px, py)
    }
}

/// Summary of color-space stop coverage for diagnostics & style inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientStopSummary {
    pub stop_count: usize,
    pub min_offset: f32,
    pub max_offset: f32,
    pub has_transparency: bool,
    pub stop_offsets: BTreeMap<usize, f32>,
}

impl GradientStopSummary {
    pub fn from_stops(stops: &[GradientStop]) -> Self {
        let mut min_offset = f32::INFINITY;
        let mut max_offset = f32::NEG_INFINITY;
        let mut has_transparency = false;
        let mut stop_offsets = BTreeMap::new();
        for (i, s) in stops.iter().enumerate() {
            min_offset = min_offset.min(s.offset);
            max_offset = max_offset.max(s.offset);
            if s.color.a < 255 {
                has_transparency = true;
            }
            stop_offsets.insert(i, s.offset);
        }
        if stops.is_empty() {
            min_offset = 0.0;
            max_offset = 0.0;
        }
        Self {
            stop_count: stops.len(),
            min_offset,
            max_offset,
            has_transparency,
            stop_offsets,
        }
    }
}
