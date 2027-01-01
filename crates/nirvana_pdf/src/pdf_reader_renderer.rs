//! Pure-Rust PDFium-Grade ISO 32000-1 PDF 1.7 Reader, Stream Decoder,
//! ToUnicode Text Extractor & Vector Content-Stream Rasterizer.
//!
//! # Architecture
//! 1. **Geometry, Color & Blend Primitives**: `PdfPoint`, `PdfRect`, `PdfMatrix`,
//!    `PdfRgba`, `PdfColorSpace`, `PdfBlendMode`.
//! 2. **ISO 32000-1 Lexer & Object Parser**: `PdfTokenizer`, `PdfToken`, `PdfObject`,
//!    `PdfDict`, `PdfStream`, `PdfObjRef`, PDFDocEncoding / WinAnsi / MacRoman tables.
//! 3. **Pure-Rust Stream Filter Pipeline**: `ASCIIHexDecode`, `ASCII85Decode`,
//!    `RunLengthDecode`, `LZWDecode`, and RFC 1950/1951 `FlateDecode` with PNG/TIFF
//!    predictor unfiltering and chained filter arrays.
//! 4. **Cross-Reference Engine & Document Loader**: classic `xref` + `trailer` +
//!    `/Prev` incremental updates, PDF 1.5+ `/Type /XRef` streams, `/Type /ObjStm`
//!    compressed object streams, brute-force recovery fallback, cycle-guarded
//!    indirect object resolution, `/Pages` inheritance, `/Outlines`, and `/Annots`.
//! 5. **ToUnicode CMap & Text Extraction**: `ToUnicodeCMap` (`bfchar`, `bfrange`,
//!    `codespacerange`), Standard-14 + custom width tables, `PdfTextExtractor` with
//!    positioned `ExtractedTextSpan` bounding boxes, reading-order sort, search, and
//!    region selection.
//! 6. **Vector Rasterizer & Content-Stream Interpreter**: anti-aliased scanline
//!    polygon rasterizer (NonZero & EvenOdd), stroke expansion (caps, joins, miter,
//!    dashes), `ClipMask` intersection stack, Form & Image XObjects (`Do`) with
//!    recursion guards, inline images, and `PdfPageRenderer` producing RGBA8 bitmaps.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

// ============================================================================
// Section 1: Errors, Limits, Geometry & Color Primitives
// ============================================================================

/// Default maximum decoded stream size (64 MiB) to guard against zip bombs.
pub const DEFAULT_MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Default maximum recursion depth for nested PDF objects / Form XObjects.
pub const MAX_OBJECT_PARSE_DEPTH: usize = 96;
/// Maximum graphics state stack depth (`q`/`Q`).
pub const MAX_GRAPHICS_STATE_DEPTH: usize = 64;
/// Maximum Form XObject recursion depth (`Do`).
pub const MAX_FORM_XOBJECT_DEPTH: usize = 16;
/// Maximum indirect reference resolution chain length.
pub const MAX_REF_CHAIN_DEPTH: usize = 32;
/// Maximum content stream operations executed per page render.
pub const DEFAULT_MAX_CONTENT_OPS: usize = 500_000;

/// Errors returned while reading, decoding, extracting text from, or rendering a PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfReadError {
    /// Input is too short or does not contain a recognizable PDF header/structure.
    InvalidHeader(String),
    /// Lexer or object parser encountered malformed syntax.
    SyntaxError { offset: usize, message: String },
    /// Cross-reference table or stream is invalid or missing.
    InvalidXref(String),
    /// Referenced indirect object was not found.
    ObjectNotFound { obj_num: u32, gen_num: u16 },
    /// Cyclic indirect object reference or page/outline/Form cycle detected.
    CyclicReference(String),
    /// Nesting depth exceeded safe bounds.
    NestingLimitExceeded(String),
    /// Stream filter decoding failed.
    StreamDecodeError(String),
    /// Stream filter is not supported.
    UnsupportedFilter(String),
    /// Decoded stream exceeded configured memory limit.
    OutputLimitExceeded { limit: usize },
    /// Requested page index is out of bounds.
    PageOutOfRange { index: usize, count: usize },
    /// Invalid render dimensions or options.
    InvalidRenderTarget(String),
    /// Structural error in PDF catalog, page tree, or resources.
    InvalidStructure(String),
}

impl fmt::Display for PdfReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader(m) => write!(f, "Invalid PDF header: {m}"),
            Self::SyntaxError { offset, message } => {
                write!(f, "PDF syntax error at byte {offset}: {message}")
            }
            Self::InvalidXref(m) => write!(f, "Invalid PDF cross-reference: {m}"),
            Self::ObjectNotFound { obj_num, gen_num } => {
                write!(f, "PDF object {obj_num} {gen_num} R not found")
            }
            Self::CyclicReference(m) => write!(f, "Cyclic PDF reference: {m}"),
            Self::NestingLimitExceeded(m) => write!(f, "PDF nesting limit exceeded: {m}"),
            Self::StreamDecodeError(m) => write!(f, "PDF stream decode error: {m}"),
            Self::UnsupportedFilter(m) => write!(f, "Unsupported PDF stream filter: {m}"),
            Self::OutputLimitExceeded { limit } => {
                write!(f, "Decoded PDF stream exceeded limit of {limit} bytes")
            }
            Self::PageOutOfRange { index, count } => {
                write!(f, "PDF page index {index} out of range (total pages: {count})")
            }
            Self::InvalidRenderTarget(m) => write!(f, "Invalid PDF render target: {m}"),
            Self::InvalidStructure(m) => write!(f, "Invalid PDF structure: {m}"),
        }
    }
}

impl std::error::Error for PdfReadError {}

/// Result alias for PDF reader/renderer operations.
pub type PdfResult<T> = Result<T, PdfReadError>;

/// 2D point in PDF user space or device pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PdfPoint {
    pub x: f64,
    pub y: f64,
}

impl PdfPoint {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn add_pt(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    #[inline]
    pub fn sub_pt(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    pub fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            Self {
                x: self.x / len,
                y: self.y / len,
            }
        } else {
            Self::new(0.0, 0.0)
        }
    }

    #[inline]
    pub fn perp(self) -> Self {
        Self {
            x: -self.y,
            y: self.x,
        }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
}

/// Axis-aligned rectangle `[x0, y0, x1, y1]` in PDF user space or pixel space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Default for PdfRect {
    fn default() -> Self {
        Self::LETTER
    }
}

impl PdfRect {
    /// Standard US Letter page size (612 x 792 pt).
    pub const LETTER: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 612.0,
        y1: 792.0,
    };

    /// Empty degenerate rectangle.
    pub const EMPTY: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    };

    #[inline]
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        }
    }

    #[inline]
    pub fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }

    #[inline]
    pub fn height(self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.width() <= 1e-9 || self.height() <= 1e-9
    }

    #[inline]
    pub fn contains_point(self, p: PdfPoint) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }

    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.x0 <= other.x1 && self.x1 >= other.x0 && self.y0 <= other.y1 && self.y1 >= other.y0
    }

    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1);
        let y1 = self.y1.min(other.y1);
        if x1 <= x0 || y1 <= y0 {
            Self::EMPTY
        } else {
            Self { x0, y0, x1, y1 }
        }
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

/// 2D affine transformation matrix `[a, b, c, d, e, f]` matching ISO 32000-1 §8.3.3.
///
/// Transforms row vector `[x y 1]` as:
/// `x' = a*x + c*y + e`
/// `y' = b*x + d*y + f`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfMatrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for PdfMatrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl PdfMatrix {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[inline]
    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    #[inline]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    #[inline]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    #[inline]
    pub fn rotate_deg(degrees: f64) -> Self {
        let rad = degrees.to_radians();
        let (s, c) = rad.sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    /// Concatenates `self` (applied first) followed by `next` (applied second):
    /// matches PDF `cm` where `CTM' = M_new * CTM_old`.
    #[inline]
    pub fn concat(self, next: Self) -> Self {
        Self {
            a: self.a * next.a + self.b * next.c,
            b: self.a * next.b + self.b * next.d,
            c: self.c * next.a + self.d * next.c,
            d: self.c * next.b + self.d * next.d,
            e: self.e * next.a + self.f * next.c + next.e,
            f: self.e * next.b + self.f * next.d + next.f,
        }
    }

    #[inline]
    pub fn transform_point(self, p: PdfPoint) -> PdfPoint {
        PdfPoint {
            x: self.a * p.x + self.c * p.y + self.e,
            y: self.b * p.x + self.d * p.y + self.f,
        }
    }

    #[inline]
    pub fn transform_rect(self, r: PdfRect) -> PdfRect {
        let p0 = self.transform_point(PdfPoint::new(r.x0, r.y0));
        let p1 = self.transform_point(PdfPoint::new(r.x1, r.y0));
        let p2 = self.transform_point(PdfPoint::new(r.x0, r.y1));
        let p3 = self.transform_point(PdfPoint::new(r.x1, r.y1));
        PdfRect {
            x0: p0.x.min(p1.x).min(p2.x).min(p3.x),
            y0: p0.y.min(p1.y).min(p2.y).min(p3.y),
            x1: p0.x.max(p1.x).max(p2.x).max(p3.x),
            y1: p0.y.max(p1.y).max(p2.y).max(p3.y),
        }
    }

    #[inline]
    pub fn determinant(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    #[inline]
    pub fn invert(self) -> Option<Self> {
        let det = self.determinant();
        if det.abs() < 1e-12 || !det.is_finite() {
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

    /// Average isotropic scale factor (used for stroke width and flatness scaling).
    #[inline]
    pub fn scale_factor(self) -> f64 {
        let sx = self.a.hypot(self.b);
        let sy = self.c.hypot(self.d);
        let avg = (sx + sy) * 0.5;
        if avg.is_finite() && avg > 1e-9 {
            avg
        } else {
            1.0
        }
    }
}

/// RGBA color with normalized `[0.0, 1.0]` components.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Default for PdfRgba {
    fn default() -> Self {
        Self::BLACK
    }
}

impl PdfRgba {
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    #[inline]
    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
        }
    }

    #[inline]
    pub fn from_gray(g: f64, alpha: f64) -> Self {
        let v = g.clamp(0.0, 1.0) as f32;
        Self::new(v, v, v, alpha as f32)
    }

    #[inline]
    pub fn from_rgb(r: f64, g: f64, b: f64, alpha: f64) -> Self {
        Self::new(r as f32, g as f32, b as f32, alpha as f32)
    }

    /// Converts DeviceCMYK `(c, m, y, k)` in `[0, 1]` to DeviceRGB per ISO 32000-1 §10.3.5.
    #[inline]
    pub fn from_cmyk(c: f64, m: f64, y: f64, k: f64, alpha: f64) -> Self {
        let c = c.clamp(0.0, 1.0);
        let m = m.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        let k = k.clamp(0.0, 1.0);
        let r = (1.0 - (c + k).min(1.0)).clamp(0.0, 1.0);
        let g = (1.0 - (m + k).min(1.0)).clamp(0.0, 1.0);
        let b = (1.0 - (y + k).min(1.0)).clamp(0.0, 1.0);
        Self::new(r as f32, g as f32, b as f32, alpha as f32)
    }

    #[inline]
    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        }
    }

    #[inline]
    pub fn to_u8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

/// PDF color space families supported during content-stream interpretation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PdfColorSpace {
    #[default]
    DeviceGray,
    DeviceRGB,
    DeviceCMYK,
    Indexed {
        base_components: u8,
        hival: u8,
        lookup: Vec<u8>,
    },
    Separation {
        colorant: String,
    },
    ICCBased {
        components: u8,
    },
}

impl PdfColorSpace {
    /// Number of color components expected by `SC`/`sc`/`SCN`/`scn`.
    pub fn components(&self) -> usize {
        match self {
            Self::DeviceGray | Self::Indexed { .. } | Self::Separation { .. } => 1,
            Self::DeviceRGB => 3,
            Self::DeviceCMYK => 4,
            Self::ICCBased { components } => (*components).max(1) as usize,
        }
    }

    /// Evaluates component values in this color space into normalized RGBA.
    pub fn to_rgba(&self, comps: &[f64], alpha: f64) -> PdfRgba {
        match self {
            Self::DeviceGray => {
                let g = comps.first().copied().unwrap_or(0.0);
                PdfRgba::from_gray(g, alpha)
            }
            Self::DeviceRGB => {
                let r = comps.first().copied().unwrap_or(0.0);
                let g = comps.get(1).copied().unwrap_or(0.0);
                let b = comps.get(2).copied().unwrap_or(0.0);
                PdfRgba::from_rgb(r, g, b, alpha)
            }
            Self::DeviceCMYK => {
                let c = comps.first().copied().unwrap_or(0.0);
                let m = comps.get(1).copied().unwrap_or(0.0);
                let y = comps.get(2).copied().unwrap_or(0.0);
                let k = comps.get(3).copied().unwrap_or(0.0);
                PdfRgba::from_cmyk(c, m, y, k, alpha)
            }
            Self::Indexed {
                base_components,
                hival,
                lookup,
            } => {
                let idx = (comps.first().copied().unwrap_or(0.0).round() as i64)
                    .clamp(0, i64::from(*hival)) as usize;
                let stride = usize::from((*base_components).max(1));
                let base = idx.saturating_mul(stride);
                if base + stride <= lookup.len() {
                    match stride {
                        1 => PdfRgba::from_gray(f64::from(lookup[base]) / 255.0, alpha),
                        3 => PdfRgba::from_rgb(
                            f64::from(lookup[base]) / 255.0,
                            f64::from(lookup[base + 1]) / 255.0,
                            f64::from(lookup[base + 2]) / 255.0,
                            alpha,
                        ),
                        4 => PdfRgba::from_cmyk(
                            f64::from(lookup[base]) / 255.0,
                            f64::from(lookup[base + 1]) / 255.0,
                            f64::from(lookup[base + 2]) / 255.0,
                            f64::from(lookup[base + 3]) / 255.0,
                            alpha,
                        ),
                        _ => PdfRgba::from_gray(0.0, alpha),
                    }
                } else {
                    PdfRgba::from_gray(0.0, alpha)
                }
            }
            Self::Separation { colorant } => {
                let tint = comps.first().copied().unwrap_or(1.0).clamp(0.0, 1.0);
                if colorant.eq_ignore_ascii_case("None") {
                    PdfRgba::TRANSPARENT
                } else {
                    PdfRgba::from_gray(1.0 - tint, alpha)
                }
            }
            Self::ICCBased { components } => match components {
                1 => Self::DeviceGray.to_rgba(comps, alpha),
                4 => Self::DeviceCMYK.to_rgba(comps, alpha),
                _ => Self::DeviceRGB.to_rgba(comps, alpha),
            },
        }
    }
}

/// PDF separable blend modes (ISO 32000-1 §11.3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfBlendMode {
    #[default]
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

impl PdfBlendMode {
    pub fn from_pdf_name(name: &str) -> Self {
        match name {
            "Multiply" => Self::Multiply,
            "Screen" => Self::Screen,
            "Overlay" => Self::Overlay,
            "Darken" => Self::Darken,
            "Lighten" => Self::Lighten,
            "ColorDodge" => Self::ColorDodge,
            "ColorBurn" => Self::ColorBurn,
            "HardLight" => Self::HardLight,
            "SoftLight" => Self::SoftLight,
            "Difference" => Self::Difference,
            "Exclusion" => Self::Exclusion,
            _ => Self::Normal,
        }
    }

    #[inline]
    pub fn blend_channel(self, backdrop: f32, source: f32) -> f32 {
        let b = backdrop.clamp(0.0, 1.0);
        let s = source.clamp(0.0, 1.0);
        match self {
            Self::Normal => s,
            Self::Multiply => b * s,
            Self::Screen => b + s - b * s,
            Self::Overlay => {
                if b <= 0.5 {
                    2.0 * b * s
                } else {
                    1.0 - 2.0 * (1.0 - b) * (1.0 - s)
                }
            }
            Self::Darken => b.min(s),
            Self::Lighten => b.max(s),
            Self::ColorDodge => {
                if b <= 0.0 {
                    0.0
                } else if s >= 1.0 {
                    1.0
                } else {
                    (b / (1.0 - s)).min(1.0)
                }
            }
            Self::ColorBurn => {
                if b >= 1.0 {
                    1.0
                } else if s <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - b) / s).min(1.0)
                }
            }
            Self::HardLight => {
                if s <= 0.5 {
                    2.0 * b * s
                } else {
                    1.0 - 2.0 * (1.0 - b) * (1.0 - s)
                }
            }
            Self::SoftLight => {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 {
                        ((16.0 * b - 12.0) * b + 4.0) * b
                    } else {
                        b.sqrt()
                    };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }
            Self::Difference => (b - s).abs(),
            Self::Exclusion => b + s - 2.0 * b * s,
        }
    }
}

// ============================================================================
// Section 2: ISO 32000-1 PDF Lexer / Tokenizer
// ============================================================================

/// Lexical token emitted by `PdfTokenizer`.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfToken {
    /// Signed 64-bit integer literal.
    Integer(i64),
    /// Floating-point real literal.
    Real(f64),
    /// PDF name without leading `/` (with `#XX` hex escapes decoded).
    Name(String),
    /// Literal `(...)` or hexadecimal `<...>` byte string.
    String(Vec<u8>),
    /// Opening array bracket `[`.
    ArrayStart,
    /// Closing array bracket `]`.
    ArrayEnd,
    /// Opening dictionary delimiter `<<`.
    DictStart,
    /// Closing dictionary delimiter `>>`.
    DictEnd,
    /// Keyword or content-stream operator (`true`, `false`, `null`, `obj`, `R`, `cm`, `Tj`, ...).
    Keyword(String),
}

#[inline]
fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// ISO 32000-1 §7.2 byte-stream tokenizer for PDF object and content streams.
#[derive(Debug, Clone)]
pub struct PdfTokenizer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PdfTokenizer<'a> {
    /// Creates a new tokenizer starting at byte offset 0.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Creates a new tokenizer starting at a specific byte offset.
    pub fn with_offset(data: &'a [u8], offset: usize) -> Self {
        Self {
            data,
            pos: offset.min(data.len()),
        }
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }

    #[inline]
    pub fn set_position(&mut self, offset: usize) {
        self.pos = offset.min(self.data.len());
    }

    #[inline]
    pub fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    /// Skips PDF whitespace and `% ... <EOL>` comments.
    pub fn skip_ws_and_comments(&mut self) {
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.data.len() {
                    let c = self.data[self.pos];
                    self.pos += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    /// Peeks the next token without advancing the tokenizer position.
    pub fn peek_token(&self) -> PdfResult<Option<PdfToken>> {
        let mut clone = self.clone();
        clone.next_token()
    }

    /// Reads the next token, or `Ok(None)` at EOF.
    pub fn next_token(&mut self) -> PdfResult<Option<PdfToken>> {
        self.skip_ws_and_comments();
        if self.pos >= self.data.len() {
            return Ok(None);
        }

        let start = self.pos;
        let b = self.data[self.pos];

        match b {
            b'[' => {
                self.pos += 1;
                Ok(Some(PdfToken::ArrayStart))
            }
            b']' => {
                self.pos += 1;
                Ok(Some(PdfToken::ArrayEnd))
            }
            b'<' => {
                if self.pos + 1 < self.data.len() && self.data[self.pos + 1] == b'<' {
                    self.pos += 2;
                    Ok(Some(PdfToken::DictStart))
                } else {
                    self.read_hex_string().map(Some)
                }
            }
            b'>' => {
                if self.pos + 1 < self.data.len() && self.data[self.pos + 1] == b'>' {
                    self.pos += 2;
                    Ok(Some(PdfToken::DictEnd))
                } else {
                    self.pos += 1;
                    Err(PdfReadError::SyntaxError {
                        offset: start,
                        message: "Unexpected single '>'".to_string(),
                    })
                }
            }
            b'(' => self.read_literal_string().map(Some),
            b')' => {
                self.pos += 1;
                Err(PdfReadError::SyntaxError {
                    offset: start,
                    message: "Unmatched ')'".to_string(),
                })
            }
            b'/' => self.read_name().map(Some),
            b'{' | b'}' => {
                self.pos += 1;
                Ok(Some(PdfToken::Keyword((b as char).to_string())))
            }
            _ => self.read_number_or_keyword().map(Some),
        }
    }

    /// Parses a PDF name `/Foo#20Bar`.
    fn read_name(&mut self) -> PdfResult<PdfToken> {
        self.pos += 1; // consume '/'
        let mut bytes = Vec::with_capacity(16);
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
                break;
            }
            if b == b'#' && self.pos + 2 < self.data.len()
                && let (Some(hi), Some(lo)) = (
                    hex_nibble(self.data[self.pos + 1]),
                    hex_nibble(self.data[self.pos + 2]),
                ) {
                    bytes.push((hi << 4) | lo);
                    self.pos += 3;
                    continue;
                }
            bytes.push(b);
            self.pos += 1;
        }
        let name = String::from_utf8(bytes)
            .unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect());
        Ok(PdfToken::Name(name))
    }

    /// Parses a PDF literal string `(...)` with balanced parentheses, octal escapes,
    /// backslash escapes, and line continuations per ISO 32000-1 §7.3.4.2.
    fn read_literal_string(&mut self) -> PdfResult<PdfToken> {
        self.pos += 1; // consume '('
        let mut out = Vec::with_capacity(32);
        let mut depth: usize = 1;

        while self.pos < self.data.len() && depth > 0 {
            let b = self.data[self.pos];
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth > 0 {
                        out.push(b')');
                    }
                }
                b'\\' => {
                    if self.pos >= self.data.len() {
                        break;
                    }
                    let esc = self.data[self.pos];
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            // Line continuation: skip optional following LF
                            if self.pos < self.data.len() && self.data[self.pos] == b'\n' {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {
                            // Line continuation
                        }
                        b'0'..=b'7' => {
                            let mut val: u16 = u16::from(esc - b'0');
                            for _ in 0..2 {
                                if self.pos < self.data.len() {
                                    let d = self.data[self.pos];
                                    if (b'0'..=b'7').contains(&d) {
                                        val = (val << 3) | u16::from(d - b'0');
                                        self.pos += 1;
                                        continue;
                                    }
                                }
                                break;
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    // ISO 32000-1 §7.3.4.2: unescaped CR or CRLF becomes LF
                    if self.pos < self.data.len() && self.data[self.pos] == b'\n' {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        Ok(PdfToken::String(out))
    }

    /// Parses a PDF hexadecimal string `<48656C6C6F>` per ISO 32000-1 §7.3.4.3.
    fn read_hex_string(&mut self) -> PdfResult<PdfToken> {
        self.pos += 1; // consume '<'
        let mut out = Vec::with_capacity(16);
        let mut high: Option<u8> = None;

        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if b == b'>' {
                break;
            }
            if is_pdf_whitespace(b) {
                continue;
            }
            if let Some(n) = hex_nibble(b) {
                if let Some(hi) = high.take() {
                    out.push((hi << 4) | n);
                } else {
                    high = Some(n);
                }
            }
        }
        if let Some(hi) = high {
            out.push(hi << 4);
        }
        Ok(PdfToken::String(out))
    }

    /// Parses an integer, real number, or regular keyword/operator.
    fn read_number_or_keyword(&mut self) -> PdfResult<PdfToken> {
        let start = self.pos;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
                break;
            }
            self.pos += 1;
        }
        let slice = &self.data[start..self.pos];
        let text = std::str::from_utf8(slice)
            .map(String::from)
            .unwrap_or_else(|_| slice.iter().map(|&c| char::from(c)).collect());

        if let Some(tok) = try_parse_pdf_number(&text) {
            return Ok(tok);
        }
        Ok(PdfToken::Keyword(text))
    }

    /// Reads a raw line up to `\r`, `\n`, or `\r\n` (used for classic `xref` parsing).
    pub fn read_line(&mut self) -> Option<&'a [u8]> {
        if self.pos >= self.data.len() {
            return None;
        }
        let start = self.pos;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if b == b'\r' || b == b'\n' {
                let end = self.pos;
                self.pos += 1;
                if b == b'\r' && self.pos < self.data.len() && self.data[self.pos] == b'\n' {
                    self.pos += 1;
                }
                return Some(&self.data[start..end]);
            }
            self.pos += 1;
        }
        Some(&self.data[start..self.pos])
    }
}

fn try_parse_pdf_number(s: &str) -> Option<PdfToken> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[0] == b'+' || bytes[0] == b'-' {
        i = 1;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return None;
        }
        i += 1;
    }
    if !saw_digit {
        return None;
    }
    if saw_dot {
        s.parse::<f64>().ok().map(PdfToken::Real)
    } else if let Ok(v) = s.parse::<i64>() {
        Some(PdfToken::Integer(v))
    } else {
        s.parse::<f64>().ok().map(PdfToken::Real)
    }
}

// ============================================================================
// Section 3: PDF Object Model, Encodings & Recursive Object Parser
// ============================================================================

/// Indirect object reference `obj_num gen_num R`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PdfObjRef {
    pub obj_num: u32,
    pub gen_num: u16,
}

impl PdfObjRef {
    #[inline]
    pub const fn new(obj_num: u32, gen_num: u16) -> Self {
        Self { obj_num, gen_num }
    }
}

/// PDF dictionary mapping name keys to `PdfObject` values.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PdfDict {
    entries: BTreeMap<String, PdfObject>,
}

impl PdfDict {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, value: PdfObject) {
        self.entries.insert(key.into(), value);
    }

    pub fn get(&self, key: &str) -> Option<&PdfObject> {
        self.entries.get(key)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &PdfObject)> {
        self.entries.iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn get_name(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(PdfObject::as_name)
    }

    pub fn get_int(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(PdfObject::as_int)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(PdfObject::as_f64)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(PdfObject::as_bool)
    }

    pub fn get_array(&self, key: &str) -> Option<&[PdfObject]> {
        self.get(key).and_then(PdfObject::as_array)
    }

    pub fn get_dict(&self, key: &str) -> Option<&PdfDict> {
        self.get(key).and_then(PdfObject::as_dict)
    }

    pub fn get_ref(&self, key: &str) -> Option<PdfObjRef> {
        self.get(key).and_then(PdfObject::as_ref)
    }

    pub fn get_string_bytes(&self, key: &str) -> Option<&[u8]> {
        self.get(key).and_then(PdfObject::as_bytes)
    }

    pub fn get_text_string(&self, key: &str) -> Option<String> {
        self.get(key).and_then(PdfObject::as_text_string)
    }

    pub fn get_rect(&self, key: &str) -> Option<PdfRect> {
        self.get(key).and_then(PdfObject::as_rect)
    }

    pub fn get_matrix(&self, key: &str) -> Option<PdfMatrix> {
        self.get(key).and_then(PdfObject::as_matrix)
    }
}

/// PDF stream object consisting of a dictionary and raw encoded payload bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfStream {
    pub dict: PdfDict,
    pub raw_data: Vec<u8>,
}

impl PdfStream {
    pub fn new(dict: PdfDict, raw_data: Vec<u8>) -> Self {
        Self { dict, raw_data }
    }

    /// Decodes this stream using its `/Filter` and `/DecodeParms` entries.
    pub fn decode(&self) -> PdfResult<Vec<u8>> {
        decode_pdf_stream(&self.raw_data, &self.dict, DEFAULT_MAX_STREAM_BYTES)
    }

    /// Decodes this stream with an explicit maximum output byte limit.
    pub fn decode_with_limit(&self, max_bytes: usize) -> PdfResult<Vec<u8>> {
        decode_pdf_stream(&self.raw_data, &self.dict, max_bytes)
    }
}

/// Core ISO 32000-1 PDF object value.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfObject {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    String(Vec<u8>),
    Array(Vec<PdfObject>),
    Dict(PdfDict),
    Stream(PdfStream),
    Ref(PdfObjRef),
}

impl PdfObject {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Real(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::String(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    /// Decodes a PDF text string (UTF-16BE with BOM, UTF-8 with BOM, or PDFDocEncoding).
    pub fn as_text_string(&self) -> Option<String> {
        let bytes = self.as_bytes()?;
        Some(decode_pdf_text_string(bytes))
    }

    pub fn as_array(&self) -> Option<&[PdfObject]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&PdfDict> {
        match self {
            Self::Dict(d) => Some(d),
            Self::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_stream(&self) -> Option<&PdfStream> {
        match self {
            Self::Stream(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<PdfObjRef> {
        match self {
            Self::Ref(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_rect(&self) -> Option<PdfRect> {
        let arr = self.as_array()?;
        if arr.len() < 4 {
            return None;
        }
        Some(PdfRect::new(
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
            arr[3].as_f64()?,
        ))
    }

    pub fn as_matrix(&self) -> Option<PdfMatrix> {
        let arr = self.as_array()?;
        if arr.len() < 6 {
            return None;
        }
        Some(PdfMatrix::new(
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
            arr[3].as_f64()?,
            arr[4].as_f64()?,
            arr[5].as_f64()?,
        ))
    }
}

/// Decodes a PDF text string per ISO 32000-1 §7.9.2.2 (UTF-16BE BOM, UTF-8 BOM, or PDFDocEncoding).
pub fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        return decode_utf16be(&bytes[2..]);
    }
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(pdf_doc_encoding_char(b));
    }
    out
}

/// Decodes big-endian UTF-16 bytes into a Rust `String`.
pub fn decode_utf16be(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        units.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }
    String::from_utf16_lossy(&units)
}

/// Maps a single byte through ISO 32000-1 Annex D.2 PDFDocEncoding.
pub fn pdf_doc_encoding_char(b: u8) -> char {
    match b {
        0x18 => '\u{02D8}', // breve
        0x19 => '\u{02C7}', // caron
        0x1A => '\u{02C6}', // circumflex
        0x1B => '\u{02D9}', // dotaccent
        0x1C => '\u{02DD}', // hungarumlaut
        0x1D => '\u{02DB}', // ogonek
        0x1E => '\u{02DA}', // ring
        0x1F => '\u{02DC}', // tilde
        0x80 => '\u{2022}', // bullet
        0x81 => '\u{2020}', // dagger
        0x82 => '\u{2021}', // daggerdbl
        0x83 => '\u{2026}', // ellipsis
        0x84 => '\u{2014}', // emdash
        0x85 => '\u{2013}', // endash
        0x86 => '\u{0192}', // florin
        0x87 => '\u{2044}', // fraction
        0x88 => '\u{2039}', // guilsinglleft
        0x89 => '\u{203A}', // guilsinglright
        0x8A => '\u{2212}', // minus
        0x8B => '\u{2030}', // perthousand
        0x8C => '\u{201E}', // quotedblbase
        0x8D => '\u{201C}', // quotedblleft
        0x8E => '\u{201D}', // quotedblright
        0x8F => '\u{2018}', // quoteleft
        0x90 => '\u{2019}', // quoteright
        0x91 => '\u{201A}', // quotesinglbase
        0x92 => '\u{2122}', // trademark
        0x93 => '\u{FB01}', // fi
        0x94 => '\u{FB02}', // fl
        0x95 => '\u{0141}', // Lslash
        0x96 => '\u{0152}', // OE
        0x97 => '\u{0160}', // Scaron
        0x98 => '\u{0178}', // Ydieresis
        0x99 => '\u{017D}', // Zcaron
        0x9A => '\u{0131}', // dotlessi
        0x9B => '\u{0142}', // lslash
        0x9C => '\u{0153}', // oe
        0x9D => '\u{0161}', // scaron
        0x9E => '\u{017E}', // zcaron
        0xA0 => '\u{20AC}', // Euro
        _ => char::from(b),
    }
}

/// Maps a single byte through Windows-1252 / WinAnsiEncoding.
pub fn win_ansi_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => char::from(b),
    }
}

/// Maps a single byte through MacRomanEncoding.
pub fn mac_roman_char(b: u8) -> char {
    if b < 0x80 {
        return char::from(b);
    }
    const TABLE: [char; 128] = [
        '\u{00C4}', '\u{00C5}', '\u{00C7}', '\u{00C9}', '\u{00D1}', '\u{00D6}', '\u{00DC}',
        '\u{00E1}', '\u{00E0}', '\u{00E2}', '\u{00E4}', '\u{00E3}', '\u{00E5}', '\u{00E7}',
        '\u{00E9}', '\u{00E8}', '\u{00EA}', '\u{00EB}', '\u{00ED}', '\u{00EC}', '\u{00EE}',
        '\u{00EF}', '\u{00F1}', '\u{00F3}', '\u{00F2}', '\u{00F4}', '\u{00F6}', '\u{00F5}',
        '\u{00FA}', '\u{00F9}', '\u{00FB}', '\u{00FC}', '\u{2020}', '\u{00B0}', '\u{00A2}',
        '\u{00A3}', '\u{00A7}', '\u{2022}', '\u{00B6}', '\u{00DF}', '\u{00AE}', '\u{00A9}',
        '\u{2122}', '\u{00B4}', '\u{00A8}', '\u{2260}', '\u{00C6}', '\u{00D8}', '\u{221E}',
        '\u{00B1}', '\u{2264}', '\u{2265}', '\u{00A5}', '\u{00B5}', '\u{2202}', '\u{2211}',
        '\u{220F}', '\u{03C0}', '\u{222B}', '\u{00AA}', '\u{00BA}', '\u{03A9}', '\u{00E6}',
        '\u{00F8}', '\u{00BF}', '\u{00A1}', '\u{00AC}', '\u{221A}', '\u{0192}', '\u{2248}',
        '\u{2206}', '\u{00AB}', '\u{00BB}', '\u{2026}', '\u{00A0}', '\u{00C0}', '\u{00C3}',
        '\u{00D5}', '\u{0152}', '\u{0153}', '\u{2013}', '\u{2014}', '\u{201C}', '\u{201D}',
        '\u{2018}', '\u{2019}', '\u{00F7}', '\u{25CA}', '\u{00FF}', '\u{0178}', '\u{2044}',
        '\u{20AC}', '\u{2039}', '\u{203A}', '\u{FB01}', '\u{FB02}', '\u{2021}', '\u{00B7}',
        '\u{201A}', '\u{201E}', '\u{2030}', '\u{00C2}', '\u{00CA}', '\u{00C1}', '\u{00CB}',
        '\u{00C8}', '\u{00CD}', '\u{00CE}', '\u{00CF}', '\u{00CC}', '\u{00D3}', '\u{00D4}',
        '\u{F8FF}', '\u{00D2}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{0131}', '\u{02C6}',
        '\u{02DC}', '\u{00AF}', '\u{02D8}', '\u{02D9}', '\u{02DA}', '\u{00B8}', '\u{02DD}',
        '\u{02DB}', '\u{02C7}',
    ];
    TABLE[(b - 0x80) as usize]
}

/// Maps common Adobe Glyph List (AGL) names to Unicode strings for `/Differences` encodings.
pub fn agl_glyph_to_unicode(glyph: &str) -> Option<String> {
    if glyph.len() == 1 && glyph.is_ascii() {
        return Some(glyph.to_string());
    }
    if let Some(hex) = glyph.strip_prefix("uni")
        && hex.len() >= 4 && hex.len() % 4 == 0 {
            let mut out = String::new();
            let mut valid = true;
            for chunk in hex.as_bytes().as_chunks::<4>().0 {
                if let Ok(s) = std::str::from_utf8(chunk)
                    && let Ok(cp) = u32::from_str_radix(s, 16)
                        && let Some(ch) = char::from_u32(cp) {
                            out.push(ch);
                            continue;
                        }
                valid = false;
                break;
            }
            if valid && !out.is_empty() {
                return Some(out);
            }
        }
    let mapped = match glyph {
        "space" | "nbspace" => " ",
        "exclam" => "!",
        "quotedbl" => "\"",
        "numbersign" => "#",
        "dollar" => "$",
        "percent" => "%",
        "ampersand" => "&",
        "quotesingle" => "'",
        "parenleft" => "(",
        "parenright" => ")",
        "asterisk" => "*",
        "plus" => "+",
        "comma" => ",",
        "hyphen" | "minus" => "-",
        "period" => ".",
        "slash" => "/",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "colon" => ":",
        "semicolon" => ";",
        "less" => "<",
        "equal" => "=",
        "greater" => ">",
        "question" => "?",
        "at" => "@",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "asciicircum" => "^",
        "underscore" => "_",
        "grave" => "`",
        "braceleft" => "{",
        "bar" => "|",
        "braceright" => "}",
        "asciitilde" => "~",
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "ffl" => "ffl",
        "endash" => "\u{2013}",
        "emdash" => "\u{2014}",
        "quoteleft" => "\u{2018}",
        "quoteright" => "\u{2019}",
        "quotedblleft" => "\u{201C}",
        "quotedblright" => "\u{201D}",
        "bullet" => "\u{2022}",
        "ellipsis" => "\u{2026}",
        "Euro" | "euro" => "\u{20AC}",
        "trademark" => "\u{2122}",
        "copyright" => "\u{00A9}",
        "registered" => "\u{00AE}",
        "degree" => "\u{00B0}",
        "plusminus" => "\u{00B1}",
        "multiply" => "\u{00D7}",
        "divide" => "\u{00F7}",
        "section" => "\u{00A7}",
        "paragraph" => "\u{00B6}",
        "sterling" => "\u{00A3}",
        "yen" => "\u{00A5}",
        "cent" => "\u{00A2}",
        "eacute" => "\u{00E9}",
        "egrave" => "\u{00E8}",
        "ecircumflex" => "\u{00EA}",
        "aacute" => "\u{00E1}",
        "agrave" => "\u{00E0}",
        "acircumflex" => "\u{00E2}",
        "adiaeresis" | "adieresis" => "\u{00E4}",
        "ntilde" => "\u{00F1}",
        "oacute" => "\u{00F3}",
        "odiaeresis" | "odieresis" => "\u{00F6}",
        "uacute" => "\u{00FA}",
        "udiaeresis" | "udieresis" => "\u{00FC}",
        "ccedilla" => "\u{00E7}",
        "germandbls" => "\u{00DF}",
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Parses a single `PdfObject` (including arrays, dicts, indirect refs, and optional streams)
/// from `tokenizer` with recursion-depth protection.
pub fn parse_pdf_object(
    tokenizer: &mut PdfTokenizer<'_>,
    allow_stream: bool,
    depth: usize,
) -> PdfResult<PdfObject> {
    if depth > MAX_OBJECT_PARSE_DEPTH {
        return Err(PdfReadError::NestingLimitExceeded(
            "PDF object nesting depth exceeded".to_string(),
        ));
    }

    let pos_before = tokenizer.position();
    let Some(tok) = tokenizer.next_token()? else {
        return Err(PdfReadError::SyntaxError {
            offset: pos_before,
            message: "Unexpected EOF while parsing PDF object".to_string(),
        });
    };

    match tok {
        PdfToken::Integer(n) => {
            // Look ahead for indirect reference `N G R`
            if n >= 0 {
                let saved = tokenizer.position();
                if let Ok(Some(PdfToken::Integer(gen_num))) = tokenizer.next_token()
                    && (0..=65535).contains(&gen_num)
                        && let Ok(Some(PdfToken::Keyword(kw))) = tokenizer.next_token()
                            && kw == "R" {
                                return Ok(PdfObject::Ref(PdfObjRef::new(
                                    n as u32,
                                    gen_num as u16,
                                )));
                            }
                tokenizer.set_position(saved);
            }
            Ok(PdfObject::Int(n))
        }
        PdfToken::Real(r) => Ok(PdfObject::Real(r)),
        PdfToken::Name(s) => Ok(PdfObject::Name(s)),
        PdfToken::String(b) => Ok(PdfObject::String(b)),
        PdfToken::Keyword(kw) => match kw.as_str() {
            "true" => Ok(PdfObject::Bool(true)),
            "false" => Ok(PdfObject::Bool(false)),
            "null" => Ok(PdfObject::Null),
            _ => Err(PdfReadError::SyntaxError {
                offset: pos_before,
                message: format!("Unexpected keyword '{kw}' in object context"),
            }),
        },
        PdfToken::ArrayStart => {
            let mut items = Vec::new();
            loop {
                tokenizer.skip_ws_and_comments();
                if tokenizer.is_eof() {
                    return Err(PdfReadError::SyntaxError {
                        offset: tokenizer.position(),
                        message: "Unterminated array '['".to_string(),
                    });
                }
                if let Some(PdfToken::ArrayEnd) = tokenizer.peek_token()? {
                    let _ = tokenizer.next_token()?;
                    break;
                }
                items.push(parse_pdf_object(tokenizer, false, depth + 1)?);
            }
            Ok(PdfObject::Array(items))
        }
        PdfToken::DictStart => {
            let mut dict = PdfDict::new();
            loop {
                tokenizer.skip_ws_and_comments();
                if tokenizer.is_eof() {
                    return Err(PdfReadError::SyntaxError {
                        offset: tokenizer.position(),
                        message: "Unterminated dictionary '<<'".to_string(),
                    });
                }
                match tokenizer.peek_token()? {
                    Some(PdfToken::DictEnd) => {
                        let _ = tokenizer.next_token()?;
                        break;
                    }
                    Some(PdfToken::Name(_)) => {
                        let key = match tokenizer.next_token()? {
                            Some(PdfToken::Name(k)) => k,
                            _ => unreachable!(),
                        };
                        let val = parse_pdf_object(tokenizer, false, depth + 1)?;
                        dict.insert(key, val);
                    }
                    other => {
                        return Err(PdfReadError::SyntaxError {
                            offset: tokenizer.position(),
                            message: format!("Expected dictionary key name, found {other:?}"),
                        });
                    }
                }
            }

            if allow_stream {
                let saved = tokenizer.position();
                if let Ok(Some(PdfToken::Keyword(kw))) = tokenizer.next_token()
                    && kw == "stream" {
                        let stream_data = read_stream_payload(tokenizer, &dict)?;
                        return Ok(PdfObject::Stream(PdfStream::new(dict, stream_data)));
                    }
                tokenizer.set_position(saved);
            }

            Ok(PdfObject::Dict(dict))
        }
        PdfToken::ArrayEnd | PdfToken::DictEnd => Err(PdfReadError::SyntaxError {
            offset: pos_before,
            message: format!("Unexpected closing delimiter {tok:?}"),
        }),
    }
}

/// Reads the raw bytes between `stream` and `endstream`.
fn read_stream_payload(tokenizer: &mut PdfTokenizer<'_>, dict: &PdfDict) -> PdfResult<Vec<u8>> {
    // ISO 32000-1 §7.3.8.1: `stream` keyword must be followed by CRLF or LF (some producers emit CR).
    let rem = tokenizer.remaining();
    let mut skip = 0usize;
    if rem.starts_with(b"\r\n") {
        skip = 2;
    } else if rem.starts_with(b"\n") || rem.starts_with(b"\r") {
        skip = 1;
    }
    let data_start = tokenizer.position() + skip;
    tokenizer.set_position(data_start);

    let full_rem = tokenizer.remaining();

    // Fast path: direct integer `/Length`
    if let Some(declared_len) = dict.get_int("Length")
        && declared_len >= 0 {
            let len = declared_len as usize;
            if len <= full_rem.len() {
                let candidate = &full_rem[..len];
                let after = &full_rem[len..];
                // Verify `endstream` appears shortly after declared length
                let mut probe = PdfTokenizer::new(after);
                if let Ok(Some(PdfToken::Keyword(kw))) = probe.next_token()
                    && kw == "endstream" {
                        tokenizer.set_position(data_start + len + probe.position());
                        return Ok(candidate.to_vec());
                    }
            }
        }

    // Fallback: scan for `endstream` marker
    if let Some(end_idx) = find_subslice(full_rem, b"endstream") {
        let mut trimmed_end = end_idx;
        if trimmed_end >= 2 && &full_rem[trimmed_end - 2..trimmed_end] == b"\r\n" {
            trimmed_end -= 2;
        } else if trimmed_end >= 1
            && (full_rem[trimmed_end - 1] == b'\n' || full_rem[trimmed_end - 1] == b'\r')
        {
            trimmed_end -= 1;
        }
        let payload = full_rem[..trimmed_end].to_vec();
        tokenizer.set_position(data_start + end_idx + b"endstream".len());
        return Ok(payload);
    }

    Err(PdfReadError::SyntaxError {
        offset: data_start,
        message: "Missing 'endstream' keyword".to_string(),
    })
}

#[inline]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[inline]
fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

// ============================================================================
// Section 4: Pure-Rust Stream Filter Pipeline (ISO 32000-1 §7.4)
// ============================================================================

/// Supported PDF stream compression and encoding filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfStreamFilter {
    ASCIIHexDecode,
    ASCII85Decode,
    RunLengthDecode,
    FlateDecode,
    LZWDecode,
    DCTDecode,
    Identity,
}

impl PdfStreamFilter {
    /// Parses standard and abbreviated PDF filter names.
    pub fn from_name(name: &str) -> PdfResult<Self> {
        match name {
            "ASCIIHexDecode" | "AHx" => Ok(Self::ASCIIHexDecode),
            "ASCII85Decode" | "A85" => Ok(Self::ASCII85Decode),
            "RunLengthDecode" | "RL" => Ok(Self::RunLengthDecode),
            "FlateDecode" | "Fl" => Ok(Self::FlateDecode),
            "LZWDecode" | "LZW" => Ok(Self::LZWDecode),
            "DCTDecode" | "DCT" => Ok(Self::DCTDecode),
            "Identity" => Ok(Self::Identity),
            other => Err(PdfReadError::UnsupportedFilter(other.to_string())),
        }
    }
}

/// Parameters from a `/DecodeParms` dictionary for FlateDecode / LZWDecode predictors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeParams {
    pub predictor: u32,
    pub colors: u32,
    pub bits_per_component: u32,
    pub columns: u32,
    pub early_change: bool,
}

impl Default for DecodeParams {
    fn default() -> Self {
        Self {
            predictor: 1,
            colors: 1,
            bits_per_component: 8,
            columns: 1,
            early_change: true,
        }
    }
}

impl DecodeParams {
    pub fn from_dict(dict: &PdfDict) -> Self {
        Self {
            predictor: dict.get_int("Predictor").unwrap_or(1).max(1) as u32,
            colors: dict.get_int("Colors").unwrap_or(1).clamp(1, 32) as u32,
            bits_per_component: dict.get_int("BitsPerComponent").unwrap_or(8).clamp(1, 16) as u32,
            columns: dict.get_int("Columns").unwrap_or(1).max(1) as u32,
            early_change: dict.get_int("EarlyChange").unwrap_or(1) != 0,
        }
    }
}

/// Decodes a PDF stream payload through its `/Filter` (single name or chained array)
/// and `/DecodeParms` (single dict or array), enforcing `max_bytes`.
pub fn decode_pdf_stream(
    raw: &[u8],
    dict: &PdfDict,
    max_bytes: usize,
) -> PdfResult<Vec<u8>> {
    let filters = extract_stream_filters(dict)?;
    if filters.is_empty() {
        if raw.len() > max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }
        return Ok(raw.to_vec());
    }

    let params_list = extract_decode_params(dict, filters.len());
    let mut current = raw.to_vec();

    for (idx, filter) in filters.iter().enumerate() {
        let params = params_list.get(idx).copied().unwrap_or_default();
        current = apply_single_filter(&current, filter, params, max_bytes)?;
    }

    Ok(current)
}

fn extract_stream_filters(dict: &PdfDict) -> PdfResult<Vec<PdfStreamFilter>> {
    let Some(obj) = dict.get("Filter") else {
        return Ok(Vec::new());
    };
    match obj {
        PdfObject::Name(n) => Ok(vec![PdfStreamFilter::from_name(n)?]),
        PdfObject::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                if let Some(n) = item.as_name() {
                    out.push(PdfStreamFilter::from_name(n)?);
                }
            }
            Ok(out)
        }
        PdfObject::Null => Ok(Vec::new()),
        _ => Err(PdfReadError::StreamDecodeError(
            "Invalid /Filter entry type".to_string(),
        )),
    }
}

fn extract_decode_params(dict: &PdfDict, count: usize) -> Vec<DecodeParams> {
    let Some(obj) = dict.get("DecodeParms").or_else(|| dict.get("DP")) else {
        return vec![DecodeParams::default(); count];
    };
    match obj {
        PdfObject::Dict(d) => vec![DecodeParams::from_dict(d); count.max(1)],
        PdfObject::Array(arr) => (0..count)
            .map(|i| {
                arr.get(i)
                    .and_then(PdfObject::as_dict)
                    .map(DecodeParams::from_dict)
                    .unwrap_or_default()
            })
            .collect(),
        _ => vec![DecodeParams::default(); count],
    }
}

fn apply_single_filter(
    input: &[u8],
    filter: &PdfStreamFilter,
    params: DecodeParams,
    max_bytes: usize,
) -> PdfResult<Vec<u8>> {
    match filter {
        PdfStreamFilter::Identity | PdfStreamFilter::DCTDecode => {
            if input.len() > max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            Ok(input.to_vec())
        }
        PdfStreamFilter::ASCIIHexDecode => decode_ascii_hex(input, max_bytes),
        PdfStreamFilter::ASCII85Decode => decode_ascii85(input, max_bytes),
        PdfStreamFilter::RunLengthDecode => decode_run_length(input, max_bytes),
        PdfStreamFilter::FlateDecode => {
            let inflated = inflate_zlib_or_raw(input, max_bytes)?;
            unfilter_predictor(&inflated, params, max_bytes)
        }
        PdfStreamFilter::LZWDecode => {
            let decoded = decode_lzw(input, params.early_change, max_bytes)?;
            unfilter_predictor(&decoded, params, max_bytes)
        }
    }
}

/// Decodes `/ASCIIHexDecode` data per ISO 32000-1 §7.4.2.
pub fn decode_ascii_hex(input: &[u8], max_bytes: usize) -> PdfResult<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut high: Option<u8> = None;

    for &b in input {
        if b == b'>' {
            break;
        }
        if is_pdf_whitespace(b) {
            continue;
        }
        let n = hex_nibble(b).ok_or_else(|| {
            PdfReadError::StreamDecodeError(format!("Invalid ASCIIHex byte 0x{b:02X}"))
        })?;
        if let Some(hi) = high.take() {
            if out.len() >= max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            out.push((hi << 4) | n);
        } else {
            high = Some(n);
        }
    }
    if let Some(hi) = high {
        if out.len() >= max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }
        out.push(hi << 4);
    }
    Ok(out)
}

/// Decodes `/ASCII85Decode` data (including `z` zero-tuple shortcut and `~>` EOD)
/// per ISO 32000-1 §7.4.3.
pub fn decode_ascii85(input: &[u8], max_bytes: usize) -> PdfResult<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 4) / 5 + 4);
    let mut tuple = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0usize;

    while i < input.len() {
        let b = input[i];
        i += 1;
        if is_pdf_whitespace(b) {
            continue;
        }
        if b == b'~' {
            if i < input.len() && input[i] == b'>' {
                break;
            }
            return Err(PdfReadError::StreamDecodeError(
                "Malformed ASCII85 EOD marker".to_string(),
            ));
        }
        if b == b'z' {
            if count != 0 {
                return Err(PdfReadError::StreamDecodeError(
                    "'z' shortcut inside partial ASCII85 tuple".to_string(),
                ));
            }
            if out.len() + 4 > max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(PdfReadError::StreamDecodeError(format!(
                "Invalid ASCII85 character 0x{b:02X}"
            )));
        }
        tuple[count] = u32::from(b - b'!');
        count += 1;
        if count == 5 {
            let val: u64 = u64::from(tuple[0]) * 52_200_625
                + u64::from(tuple[1]) * 614_125
                + u64::from(tuple[2]) * 7_225
                + u64::from(tuple[3]) * 85
                + u64::from(tuple[4]);
            if val > u64::from(u32::MAX) {
                return Err(PdfReadError::StreamDecodeError(
                    "ASCII85 tuple overflow".to_string(),
                ));
            }
            if out.len() + 4 > max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            out.extend_from_slice(&(val as u32).to_be_bytes());
            count = 0;
        }
    }

    if count == 1 {
        return Err(PdfReadError::StreamDecodeError(
            "Invalid single-byte trailing ASCII85 group".to_string(),
        ));
    }
    if count > 1 {
        for slot in tuple.iter_mut().skip(count) {
            *slot = 84; // pad with 'u'
        }
        let val: u64 = u64::from(tuple[0]) * 52_200_625
            + u64::from(tuple[1]) * 614_125
            + u64::from(tuple[2]) * 7_225
            + u64::from(tuple[3]) * 85
            + u64::from(tuple[4]);
        let bytes = (val.min(u64::from(u32::MAX)) as u32).to_be_bytes();
        let emit = count - 1;
        if out.len() + emit > max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }
        out.extend_from_slice(&bytes[..emit]);
    }

    Ok(out)
}

/// Decodes `/RunLengthDecode` data per ISO 32000-1 §7.4.5.
pub fn decode_run_length(input: &[u8], max_bytes: usize) -> PdfResult<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0usize;

    while i < input.len() {
        let len_byte = input[i];
        i += 1;
        if len_byte == 128 {
            break; // EOD
        } else if len_byte < 128 {
            let count = usize::from(len_byte) + 1;
            let avail = input.len().saturating_sub(i).min(count);
            if out.len() + avail > max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            out.extend_from_slice(&input[i..i + avail]);
            i += avail;
        } else {
            let repeat = 257usize - usize::from(len_byte);
            if i >= input.len() {
                break;
            }
            let val = input[i];
            i += 1;
            if out.len() + repeat > max_bytes {
                return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
            }
            out.resize(out.len() + repeat, val);
        }
    }
    Ok(out)
}

/// Decodes `/LZWDecode` (MSB-first 9..12-bit variable-width codes) per ISO 32000-1 §7.4.4.2.
pub fn decode_lzw(input: &[u8], early_change: bool, max_bytes: usize) -> PdfResult<Vec<u8>> {
    const CLEAR_CODE: u16 = 256;
    const EOD_CODE: u16 = 257;

    let mut bit_pos: usize = 0;
    let total_bits = input.len().saturating_mul(8);

    let read_code = |bit_pos: &mut usize, width: usize| -> Option<u16> {
        if *bit_pos + width > total_bits {
            return None;
        }
        let mut code: u32 = 0;
        for _ in 0..width {
            let byte_idx = *bit_pos / 8;
            let bit_in_byte = 7 - (*bit_pos % 8);
            let bit = (input[byte_idx] >> bit_in_byte) & 1;
            code = (code << 1) | u32::from(bit);
            *bit_pos += 1;
        }
        Some(code as u16)
    };

    let mut table: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
    table.push(Vec::new()); // 256 Clear
    table.push(Vec::new()); // 257 EOD

    let mut code_width = 9usize;
    let mut prev: Option<Vec<u8>> = None;
    let mut out = Vec::with_capacity(input.len() * 2);

    while let Some(code) = read_code(&mut bit_pos, code_width) {
        if code == EOD_CODE {
            break;
        }
        if code == CLEAR_CODE {
            table.truncate(258);
            code_width = 9;
            prev = None;
            continue;
        }

        let entry = if usize::from(code) < table.len() {
            table[usize::from(code)].clone()
        } else if usize::from(code) == table.len() {
            if let Some(ref p) = prev {
                let mut e = p.clone();
                if let Some(&first) = p.first() {
                    e.push(first);
                }
                e
            } else {
                return Err(PdfReadError::StreamDecodeError(
                    "Invalid LZW code before initial table entry".to_string(),
                ));
            }
        } else {
            return Err(PdfReadError::StreamDecodeError(format!(
                "Out-of-range LZW code {code}"
            )));
        };

        if out.len() + entry.len() > max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }
        out.extend_from_slice(&entry);

        if let Some(ref p) = prev
            && table.len() < 4096 {
                let mut next_entry = p.clone();
                if let Some(&first) = entry.first() {
                    next_entry.push(first);
                }
                table.push(next_entry);
                let limit = (1usize << code_width) - usize::from(early_change);
                if table.len() >= limit && code_width < 12 {
                    code_width += 1;
                }
            }
        prev = Some(entry);
    }

    Ok(out)
}

// ----------------------------------------------------------------------------
// Pure-Rust RFC 1950 (zlib) + RFC 1951 (DEFLATE) Inflater
// ----------------------------------------------------------------------------

/// Decodes a zlib-wrapped (RFC 1950) or raw DEFLATE (RFC 1951) stream.
pub fn inflate_zlib_or_raw(input: &[u8], max_bytes: usize) -> PdfResult<Vec<u8>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    // Check for valid RFC 1950 zlib header: CM == 8 and (CMF*256 + FLG) % 31 == 0
    if input.len() >= 2 {
        let cmf = input[0];
        let flg = input[1];
        let cm = cmf & 0x0F;
        let fcheck = (u16::from(cmf) * 256 + u16::from(flg)) % 31;
        if cm == 8 && fcheck == 0 {
            let fdict = (flg & 0x20) != 0;
            let start = if fdict { 6 } else { 2 };
            if start <= input.len() {
                return inflate_deflate(&input[start..], max_bytes);
            }
        }
    }
    // Fallback: try raw DEFLATE directly (some non-conforming PDFs omit zlib header)
    inflate_deflate(input, max_bytes)
}

struct DeflateBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> DeflateBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn ensure_bits(&mut self, n: u8) -> bool {
        while self.bit_count < n {
            if self.byte_pos >= self.data.len() {
                return false;
            }
            self.bit_buf |= u32::from(self.data[self.byte_pos]) << self.bit_count;
            self.byte_pos += 1;
            self.bit_count += 8;
        }
        true
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> PdfResult<u32> {
        if n == 0 {
            return Ok(0);
        }
        if !self.ensure_bits(n) {
            return Err(PdfReadError::StreamDecodeError(
                "Unexpected EOF in DEFLATE bitstream".to_string(),
            ));
        }
        let mask = (1u32 << n) - 1;
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    #[inline]
    fn align_to_byte(&mut self) {
        let discard = self.bit_count % 8;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn read_aligned_u16_le(&mut self) -> PdfResult<u16> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_aligned_bytes(&mut self, len: usize, out: &mut Vec<u8>, max_bytes: usize) -> PdfResult<()> {
        if out.len() + len > max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }
        let mut remaining = len;
        while remaining > 0 && self.bit_count >= 8 {
            out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
            remaining -= 1;
        }
        if self.byte_pos + remaining > self.data.len() {
            return Err(PdfReadError::StreamDecodeError(
                "Truncated stored DEFLATE block".to_string(),
            ));
        }
        out.extend_from_slice(&self.data[self.byte_pos..self.byte_pos + remaining]);
        self.byte_pos += remaining;
        Ok(())
    }
}

/// Canonical Huffman decoder for RFC 1951 DEFLATE (max code length 15).
struct HuffmanTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
    max_bits: u8,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> PdfResult<Self> {
        let mut counts = [0u16; 16];
        let mut max_bits = 0u8;
        for &len in lengths {
            if len > 15 {
                return Err(PdfReadError::StreamDecodeError(
                    "Huffman code length exceeds 15 bits".to_string(),
                ));
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
                if len > max_bits {
                    max_bits = len;
                }
            }
        }
        if max_bits == 0 {
            return Ok(Self {
                counts,
                symbols: Vec::new(),
                max_bits: 0,
            });
        }

        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total = total.saturating_add(counts[bits]);
        }

        let mut symbols = vec![0u16; usize::from(total)];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = usize::from(offsets[usize::from(len)]);
                offsets[usize::from(len)] += 1;
                symbols[idx] = sym as u16;
            }
        }

        Ok(Self {
            counts,
            symbols,
            max_bits,
        })
    }

    fn fixed_litlen() -> Self {
        let mut lengths = [0u8; 288];
        lengths[..144].fill(8);
        lengths[144..256].fill(9);
        lengths[256..280].fill(7);
        lengths[280..288].fill(8);
        Self::from_lengths(&lengths).expect("valid fixed literal/length table")
    }

    fn fixed_dist() -> Self {
        let lengths = [5u8; 32];
        Self::from_lengths(&lengths).expect("valid fixed distance table")
    }

    #[inline]
    fn decode(&self, reader: &mut DeflateBitReader<'_>) -> PdfResult<u16> {
        if self.max_bits == 0 {
            return Err(PdfReadError::StreamDecodeError(
                "Attempted to decode from empty Huffman table".to_string(),
            ));
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=usize::from(self.max_bits) {
            let bit = reader.read_bits(1)? as i32;
            code = (code << 1) | bit;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                let sym_idx = (index + (code - first)) as usize;
                return self.symbols.get(sym_idx).copied().ok_or_else(|| {
                    PdfReadError::StreamDecodeError("Invalid Huffman symbol index".to_string())
                });
            }
            index += count;
            first = (first + count) << 1;
        }
        Err(PdfReadError::StreamDecodeError(
            "Invalid Huffman code in DEFLATE stream".to_string(),
        ))
    }
}

/// Pure-Rust RFC 1951 DEFLATE inflater supporting stored, fixed, and dynamic blocks.
pub fn inflate_deflate(input: &[u8], max_bytes: usize) -> PdfResult<Vec<u8>> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut reader = DeflateBitReader::new(input);
    let mut out = Vec::with_capacity(input.len().saturating_mul(2).min(max_bytes));

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;

        match btype {
            0 => {
                // Uncompressed stored block
                reader.align_to_byte();
                let len = reader.read_aligned_u16_le()?;
                let nlen = reader.read_aligned_u16_le()?;
                if len != !nlen {
                    return Err(PdfReadError::StreamDecodeError(
                        "Stored DEFLATE block LEN/NLEN mismatch".to_string(),
                    ));
                }
                reader.read_aligned_bytes(usize::from(len), &mut out, max_bytes)?;
            }
            1 | 2 => {
                let (litlen_table, dist_table) = if btype == 1 {
                    (HuffmanTable::fixed_litlen(), HuffmanTable::fixed_dist())
                } else {
                    let hlit = reader.read_bits(5)? as usize + 257;
                    let hdist = reader.read_bits(5)? as usize + 1;
                    let hclen = reader.read_bits(4)? as usize + 4;
                    if hlit > 286 || hdist > 30 {
                        return Err(PdfReadError::StreamDecodeError(
                            "Invalid dynamic Huffman header counts".to_string(),
                        ));
                    }
                    let mut cl_lengths = [0u8; 19];
                    for &idx in CL_ORDER.iter().take(hclen) {
                        cl_lengths[idx] = reader.read_bits(3)? as u8;
                    }
                    let cl_table = HuffmanTable::from_lengths(&cl_lengths)?;
                    let total = hlit + hdist;
                    let mut lengths = Vec::with_capacity(total);
                    while lengths.len() < total {
                        let sym = cl_table.decode(&mut reader)?;
                        match sym {
                            0..=15 => lengths.push(sym as u8),
                            16 => {
                                let prev = *lengths.last().ok_or_else(|| {
                                    PdfReadError::StreamDecodeError(
                                        "DEFLATE repeat-previous with empty lengths".to_string(),
                                    )
                                })?;
                                let rep = reader.read_bits(2)? as usize + 3;
                                for _ in 0..rep {
                                    if lengths.len() < total {
                                        lengths.push(prev);
                                    }
                                }
                            }
                            17 => {
                                let rep = reader.read_bits(3)? as usize + 3;
                                for _ in 0..rep {
                                    if lengths.len() < total {
                                        lengths.push(0);
                                    }
                                }
                            }
                            18 => {
                                let rep = reader.read_bits(7)? as usize + 11;
                                for _ in 0..rep {
                                    if lengths.len() < total {
                                        lengths.push(0);
                                    }
                                }
                            }
                            _ => {
                                return Err(PdfReadError::StreamDecodeError(format!(
                                    "Invalid code-length symbol {sym}"
                                )));
                            }
                        }
                    }
                    (
                        HuffmanTable::from_lengths(&lengths[..hlit])?,
                        HuffmanTable::from_lengths(&lengths[hlit..total])?,
                    )
                };

                loop {
                    let sym = litlen_table.decode(&mut reader)?;
                    if sym < 256 {
                        if out.len() >= max_bytes {
                            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break; // End of block
                    } else if sym <= 285 {
                        let len_idx = usize::from(sym - 257);
                        let length = usize::from(LEN_BASE[len_idx])
                            + reader.read_bits(LEN_EXTRA[len_idx])? as usize;
                        let dist_sym = dist_table.decode(&mut reader)? as usize;
                        if dist_sym >= 30 {
                            return Err(PdfReadError::StreamDecodeError(format!(
                                "Invalid DEFLATE distance symbol {dist_sym}"
                            )));
                        }
                        let dist = usize::from(DIST_BASE[dist_sym])
                            + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err(PdfReadError::StreamDecodeError(
                                "DEFLATE back-reference exceeds output window".to_string(),
                            ));
                        }
                        if out.len() + length > max_bytes {
                            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
                        }
                        // Byte-by-byte copy handles overlapping RLE distances cleanly
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    } else {
                        return Err(PdfReadError::StreamDecodeError(format!(
                            "Invalid DEFLATE literal/length symbol {sym}"
                        )));
                    }
                }
            }
            _ => {
                return Err(PdfReadError::StreamDecodeError(
                    "Reserved DEFLATE block type 3".to_string(),
                ));
            }
        }

        if bfinal != 0 {
            break;
        }
    }

    Ok(out)
}

/// Reverses TIFF Predictor 2 or PNG Predictors (10-15: None, Sub, Up, Average, Paeth)
/// per ISO 32000-1 §7.4.4.4.
pub fn unfilter_predictor(
    data: &[u8],
    params: DecodeParams,
    max_bytes: usize,
) -> PdfResult<Vec<u8>> {
    if params.predictor <= 1 {
        return Ok(data.to_vec());
    }

    let colors = usize::try_from(params.colors).unwrap_or(1).max(1);
    let bpc = usize::try_from(params.bits_per_component).unwrap_or(8).max(1);
    let columns = usize::try_from(params.columns).unwrap_or(1).max(1);

    let bits_per_pixel = colors.saturating_mul(bpc);
    let bytes_per_pixel = bits_per_pixel.div_ceil(8).max(1);
    let row_bytes = columns
        .saturating_mul(bits_per_pixel)
        .div_ceil(8)
        .max(1);

    if params.predictor == 2 {
        // TIFF Predictor 2 (horizontal differencing)
        let mut out = data.to_vec();
        if bpc == 8 {
            for row in out.chunks_mut(row_bytes) {
                for i in bytes_per_pixel..row.len() {
                    row[i] = row[i].wrapping_add(row[i - bytes_per_pixel]);
                }
            }
        }
        return Ok(out);
    }

    if (10..=15).contains(&params.predictor) {
        let stride = row_bytes + 1; // 1 filter-type byte per scanline
        if stride <= 1 || data.is_empty() {
            return Ok(Vec::new());
        }
        let num_rows = data.len() / stride;
        let out_len = num_rows.saturating_mul(row_bytes);
        if out_len > max_bytes {
            return Err(PdfReadError::OutputLimitExceeded { limit: max_bytes });
        }

        let mut out = vec![0u8; out_len];
        let mut prev_row = vec![0u8; row_bytes];

        for r in 0..num_rows {
            let src = &data[r * stride..(r + 1) * stride];
            let filter_type = src[0];
            let raw_row = &src[1..];
            let dst = &mut out[r * row_bytes..(r + 1) * row_bytes];

            match filter_type {
                0 => {
                    // None
                    dst.copy_from_slice(raw_row);
                }
                1 => {
                    // Sub
                    for i in 0..row_bytes {
                        let left = if i >= bytes_per_pixel {
                            dst[i - bytes_per_pixel]
                        } else {
                            0
                        };
                        dst[i] = raw_row[i].wrapping_add(left);
                    }
                }
                2 => {
                    // Up
                    for i in 0..row_bytes {
                        dst[i] = raw_row[i].wrapping_add(prev_row[i]);
                    }
                }
                3 => {
                    // Average
                    for i in 0..row_bytes {
                        let left = if i >= bytes_per_pixel {
                            u16::from(dst[i - bytes_per_pixel])
                        } else {
                            0
                        };
                        let up = u16::from(prev_row[i]);
                        let avg = ((left + up) / 2) as u8;
                        dst[i] = raw_row[i].wrapping_add(avg);
                    }
                }
                4 => {
                    // Paeth
                    for i in 0..row_bytes {
                        let a = if i >= bytes_per_pixel {
                            dst[i - bytes_per_pixel]
                        } else {
                            0
                        };
                        let b = prev_row[i];
                        let c = if i >= bytes_per_pixel {
                            prev_row[i - bytes_per_pixel]
                        } else {
                            0
                        };
                        dst[i] = raw_row[i].wrapping_add(paeth_predictor(a, b, c));
                    }
                }
                _ => {
                    // Tolerant fallback for unknown filter byte
                    dst.copy_from_slice(raw_row);
                }
            }
            prev_row.copy_from_slice(dst);
        }
        return Ok(out);
    }

    Ok(data.to_vec())
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ia = i32::from(a);
    let ib = i32::from(b);
    let ic = i32::from(c);
    let p = ia + ib - ic;
    let pa = (p - ia).abs();
    let pb = (p - ib).abs();
    let pc = (p - ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

// ============================================================================
// Section 5: Cross-Reference Engine & Document Loader (ISO 32000-1 §7.5)
// ============================================================================

/// Cross-reference entry describing where an indirect PDF object is located.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XrefEntry {
    /// Free object slot (`f`).
    Free { next_free: u32, gen_num: u16 },
    /// Uncompressed in-use object at a byte offset (`n` or XRef stream type 1).
    InUse { offset: usize, gen_num: u16 },
    /// Compressed object inside an `/ObjStm` stream (XRef stream type 2).
    Compressed { obj_stream_num: u32, index: u32 },
}

/// Complete cross-reference table merged across incremental updates (`/Prev`)
/// and hybrid `/XRefStm` sections.
#[derive(Debug, Clone, Default)]
pub struct PdfXrefTable {
    entries: BTreeMap<u32, XrefEntry>,
    trailer: PdfDict,
    revisions: usize,
}

impl PdfXrefTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_if_absent(&mut self, obj_num: u32, entry: XrefEntry) {
        self.entries.entry(obj_num).or_insert(entry);
    }

    pub fn get(&self, obj_num: u32) -> Option<XrefEntry> {
        self.entries.get(&obj_num).copied()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn revisions(&self) -> usize {
        self.revisions
    }

    pub fn trailer(&self) -> &PdfDict {
        &self.trailer
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u32, &XrefEntry)> {
        self.entries.iter()
    }

    fn merge_trailer(&mut self, newer_or_older: &PdfDict) {
        for (k, v) in newer_or_older.iter() {
            if !self.trailer.contains_key(k) {
                self.trailer.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Document metadata extracted from `/Info` dictionary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PdfDocumentInfo {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub mod_date: Option<String>,
}

/// Bookmark / outline tree item extracted from `/Outlines`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfOutlineItem {
    pub title: String,
    pub page_index: Option<usize>,
    pub uri: Option<String>,
    pub children: Vec<PdfOutlineItem>,
}

/// Link annotation extracted from a page's `/Annots` array.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfLinkInfo {
    pub rect: PdfRect,
    pub uri: Option<String>,
    pub dest_page: Option<usize>,
}

/// Resolved page node with inherited `/MediaBox`, `/CropBox`, `/Resources`, and `/Rotate`.
#[derive(Debug, Clone)]
pub struct PdfPageNode {
    pub page_index: usize,
    pub obj_ref: PdfObjRef,
    pub media_box: PdfRect,
    pub crop_box: PdfRect,
    pub rotate: i32,
    pub resources: PdfDict,
    pub contents: Option<PdfObject>,
    pub annots: Option<PdfObject>,
}

impl PdfPageNode {
    /// Effective visible bounding box (intersection of CropBox and MediaBox).
    pub fn visible_box(&self) -> PdfRect {
        let inter = self.crop_box.intersect(self.media_box);
        if inter.is_empty() {
            self.media_box
        } else {
            inter
        }
    }
}

/// Parsed ISO 32000-1 PDF 1.0-1.7 document with random-access object resolution,
/// page tree, outlines, metadata, and stream caching.
#[derive(Debug, Clone)]
pub struct PdfDocument {
    data: Vec<u8>,
    version: (u8, u8),
    xref: PdfXrefTable,
    pages: Vec<PdfPageNode>,
    page_ref_to_index: HashMap<u32, usize>,
    obj_stream_cache: HashMap<u32, HashMap<u32, PdfObject>>,
}

impl PdfDocument {
    /// Parses a complete PDF document from raw bytes.
    pub fn parse(bytes: &[u8]) -> PdfResult<Self> {
        if bytes.len() < 8 {
            return Err(PdfReadError::InvalidHeader(
                "Input too short to be a PDF".to_string(),
            ));
        }

        let version = parse_pdf_version(bytes)?;
        let xref = parse_xref_chain(bytes).or_else(|_| recover_xref_by_scan(bytes))?;

        let mut doc = Self {
            data: bytes.to_vec(),
            version,
            xref,
            pages: Vec::new(),
            page_ref_to_index: HashMap::new(),
            obj_stream_cache: HashMap::new(),
        };

        doc.load_obj_streams_if_needed();
        doc.build_page_tree()?;
        Ok(doc)
    }

    pub fn version(&self) -> (u8, u8) {
        self.version
    }

    pub fn xref(&self) -> &PdfXrefTable {
        &self.xref
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn pages(&self) -> &[PdfPageNode] {
        &self.pages
    }

    pub fn page(&self, index: usize) -> PdfResult<&PdfPageNode> {
        self.pages.get(index).ok_or(PdfReadError::PageOutOfRange {
            index,
            count: self.pages.len(),
        })
    }

    /// Resolves an indirect object by number with cycle protection.
    pub fn get_object(&self, obj_num: u32) -> PdfResult<PdfObject> {
        let mut visited = HashSet::new();
        self.get_object_inner(obj_num, &mut visited, 0)
    }

    /// Resolves any `PdfObject::Ref` chain to its target value, guarding against cycles.
    pub fn resolve(&self, obj: &PdfObject) -> PdfResult<PdfObject> {
        match obj {
            PdfObject::Ref(r) => self.get_object(r.obj_num),
            other => Ok(other.clone()),
        }
    }

    fn get_object_inner(
        &self,
        obj_num: u32,
        visited: &mut HashSet<u32>,
        depth: usize,
    ) -> PdfResult<PdfObject> {
        if depth > MAX_REF_CHAIN_DEPTH {
            return Err(PdfReadError::NestingLimitExceeded(format!(
                "Indirect reference chain exceeded {MAX_REF_CHAIN_DEPTH} at object {obj_num}"
            )));
        }
        if !visited.insert(obj_num) {
            return Err(PdfReadError::CyclicReference(format!(
                "Cycle detected resolving object {obj_num}"
            )));
        }

        let Some(entry) = self.xref.get(obj_num) else {
            return Ok(PdfObject::Null);
        };

        let raw_obj = match entry {
            XrefEntry::Free { .. } => PdfObject::Null,
            XrefEntry::InUse { offset, .. } => self.parse_indirect_at(offset)?,
            XrefEntry::Compressed {
                obj_stream_num,
                index,
            } => {
                if let Some(stream_map) = self.obj_stream_cache.get(&obj_stream_num) {
                    stream_map.get(&obj_num).cloned().unwrap_or(PdfObject::Null)
                } else {
                    self.extract_from_obj_stream(obj_stream_num, obj_num, index, visited, depth + 1)?
                }
            }
        };

        if let PdfObject::Ref(next_ref) = raw_obj {
            self.get_object_inner(next_ref.obj_num, visited, depth + 1)
        } else {
            Ok(raw_obj)
        }
    }

    fn parse_indirect_at(&self, offset: usize) -> PdfResult<PdfObject> {
        if offset >= self.data.len() {
            return Err(PdfReadError::InvalidXref(format!(
                "Object offset {offset} beyond EOF ({})",
                self.data.len()
            )));
        }
        let mut tok = PdfTokenizer::with_offset(&self.data, offset);
        // Expect `obj_num gen_num obj`
        let _num = match tok.next_token()? {
            Some(PdfToken::Integer(n)) => n,
            other => {
                return Err(PdfReadError::SyntaxError {
                    offset,
                    message: format!("Expected indirect object number, found {other:?}"),
                });
            }
        };
        let _gen = match tok.next_token()? {
            Some(PdfToken::Integer(g)) => g,
            other => {
                return Err(PdfReadError::SyntaxError {
                    offset: tok.position(),
                    message: format!("Expected generation number, found {other:?}"),
                });
            }
        };
        match tok.next_token()? {
            Some(PdfToken::Keyword(kw)) if kw == "obj" => {}
            other => {
                return Err(PdfReadError::SyntaxError {
                    offset: tok.position(),
                    message: format!("Expected 'obj' keyword, found {other:?}"),
                });
            }
        }

        // Empty indirect object `N G obj endobj` -> Null
        if let Ok(Some(PdfToken::Keyword(kw))) = tok.peek_token()
            && kw == "endobj" {
                return Ok(PdfObject::Null);
            }

        parse_pdf_object(&mut tok, true, 0)
    }

    fn load_obj_streams_if_needed(&mut self) {
        let mut obj_stream_nums: Vec<u32> = Vec::new();
        for (_, entry) in self.xref.iter() {
            if let XrefEntry::Compressed { obj_stream_num, .. } = *entry
                && !obj_stream_nums.contains(&obj_stream_num) {
                    obj_stream_nums.push(obj_stream_num);
                }
        }
        for stm_num in obj_stream_nums {
            if let Ok(parsed) = self.decode_obj_stream_all(stm_num) {
                self.obj_stream_cache.insert(stm_num, parsed);
            }
        }
    }

    fn decode_obj_stream_all(&self, stm_num: u32) -> PdfResult<HashMap<u32, PdfObject>> {
        let Some(XrefEntry::InUse { offset, .. }) = self.xref.get(stm_num) else {
            return Ok(HashMap::new());
        };
        let obj = self.parse_indirect_at(offset)?;
        let Some(stream) = obj.as_stream() else {
            return Ok(HashMap::new());
        };
        let n = stream.dict.get_int("N").unwrap_or(0).max(0) as usize;
        let first = stream.dict.get_int("First").unwrap_or(0).max(0) as usize;
        let decoded = stream.decode()?;
        if first > decoded.len() {
            return Ok(HashMap::new());
        }

        let mut header_tok = PdfTokenizer::new(&decoded[..first]);
        let mut pairs = Vec::with_capacity(n);
        for _ in 0..n {
            let Ok(Some(PdfToken::Integer(onum))) = header_tok.next_token() else {
                break;
            };
            let Ok(Some(PdfToken::Integer(rel_off))) = header_tok.next_token() else {
                break;
            };
            if onum >= 0 && rel_off >= 0 {
                pairs.push((onum as u32, first + rel_off as usize));
            }
        }

        let mut result = HashMap::with_capacity(pairs.len());
        for (onum, abs_off) in pairs {
            if abs_off < decoded.len() {
                let mut val_tok = PdfTokenizer::with_offset(&decoded, abs_off);
                if let Ok(val) = parse_pdf_object(&mut val_tok, false, 0) {
                    result.insert(onum, val);
                }
            }
        }
        Ok(result)
    }

    fn extract_from_obj_stream(
        &self,
        obj_stream_num: u32,
        target_obj_num: u32,
        _index: u32,
        visited: &mut HashSet<u32>,
        depth: usize,
    ) -> PdfResult<PdfObject> {
        if depth > MAX_REF_CHAIN_DEPTH {
            return Err(PdfReadError::NestingLimitExceeded(
                "Object stream recursion limit exceeded".to_string(),
            ));
        }
        if !visited.insert(obj_stream_num) {
            return Err(PdfReadError::CyclicReference(format!(
                "Cyclic object stream {obj_stream_num}"
            )));
        }
        let map = self.decode_obj_stream_all(obj_stream_num)?;
        Ok(map.get(&target_obj_num).cloned().unwrap_or(PdfObject::Null))
    }

    /// Returns the document `/Root` catalog dictionary.
    pub fn catalog(&self) -> PdfResult<PdfDict> {
        let root_obj = self
            .xref
            .trailer()
            .get("Root")
            .ok_or_else(|| PdfReadError::InvalidStructure("Missing /Root in trailer".to_string()))?;
        let resolved = self.resolve(root_obj)?;
        resolved
            .as_dict()
            .cloned()
            .ok_or_else(|| PdfReadError::InvalidStructure("/Root is not a dictionary".to_string()))
    }

    /// Extracts metadata from the trailer `/Info` dictionary.
    pub fn info(&self) -> PdfDocumentInfo {
        let Some(info_obj) = self.xref.trailer().get("Info") else {
            return PdfDocumentInfo::default();
        };
        let Ok(resolved) = self.resolve(info_obj) else {
            return PdfDocumentInfo::default();
        };
        let Some(dict) = resolved.as_dict() else {
            return PdfDocumentInfo::default();
        };
        PdfDocumentInfo {
            title: dict.get_text_string("Title"),
            author: dict.get_text_string("Author"),
            subject: dict.get_text_string("Subject"),
            keywords: dict.get_text_string("Keywords"),
            creator: dict.get_text_string("Creator"),
            producer: dict.get_text_string("Producer"),
            creation_date: dict.get_text_string("CreationDate"),
            mod_date: dict.get_text_string("ModDate"),
        }
    }

    /// Walks the `/Pages` tree with inherited `/MediaBox`, `/CropBox`, `/Resources`, and `/Rotate`.
    fn build_page_tree(&mut self) -> PdfResult<()> {
        let catalog = self.catalog()?;
        let Some(pages_entry) = catalog.get("Pages") else {
            return Err(PdfReadError::InvalidStructure(
                "Missing /Pages in catalog".to_string(),
            ));
        };
        let root_ref = pages_entry.as_ref().unwrap_or(PdfObjRef::new(0, 0));
        let mut visited = HashSet::new();
        let inherited = InheritedPageAttrs {
            media_box: PdfRect::LETTER,
            crop_box: None,
            rotate: 0,
            resources: PdfDict::new(),
        };
        self.walk_pages_node(root_ref, pages_entry, &inherited, &mut visited, 0)?;
        Ok(())
    }

    fn walk_pages_node(
        &mut self,
        node_ref: PdfObjRef,
        node_obj: &PdfObject,
        inherited: &InheritedPageAttrs,
        visited: &mut HashSet<u32>,
        depth: usize,
    ) -> PdfResult<()> {
        if depth > MAX_OBJECT_PARSE_DEPTH {
            return Err(PdfReadError::NestingLimitExceeded(
                "Page tree nesting depth exceeded".to_string(),
            ));
        }
        if node_ref.obj_num != 0 && !visited.insert(node_ref.obj_num) {
            return Err(PdfReadError::CyclicReference(format!(
                "Cycle in /Pages tree at object {}",
                node_ref.obj_num
            )));
        }

        let resolved = self.resolve(node_obj)?;
        let Some(dict) = resolved.as_dict() else {
            return Ok(());
        };

        let media_box = dict
            .get("MediaBox")
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_rect())
            .unwrap_or(inherited.media_box);

        let crop_box = dict
            .get("CropBox")
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_rect())
            .or(inherited.crop_box);

        let rotate = dict
            .get("Rotate")
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_int())
            .map(|r| ((r % 360) + 360) as i32 % 360)
            .unwrap_or(inherited.rotate);

        let resources = dict
            .get("Resources")
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_else(|| inherited.resources.clone());

        let next_inherited = InheritedPageAttrs {
            media_box,
            crop_box,
            rotate,
            resources: resources.clone(),
        };

        let node_type = dict.get_name("Type").unwrap_or("");
        if node_type == "Pages" || dict.contains_key("Kids") {
            if let Some(kids_obj) = dict.get("Kids") {
                let kids_resolved = self.resolve(kids_obj)?;
                if let Some(kids) = kids_resolved.as_array() {
                    for kid in kids {
                        let kid_ref = kid.as_ref().unwrap_or(PdfObjRef::new(0, 0));
                        self.walk_pages_node(kid_ref, kid, &next_inherited, visited, depth + 1)?;
                    }
                }
            }
        } else {
            let page_index = self.pages.len();
            if node_ref.obj_num != 0 {
                self.page_ref_to_index.insert(node_ref.obj_num, page_index);
            }
            self.pages.push(PdfPageNode {
                page_index,
                obj_ref: node_ref,
                media_box,
                crop_box: crop_box.unwrap_or(media_box),
                rotate,
                resources,
                contents: dict.get("Contents").cloned(),
                annots: dict.get("Annots").cloned(),
            });
        }
        Ok(())
    }

    /// Concatenates and decodes all content streams for `page_index`.
    pub fn page_content_bytes(&self, page_index: usize) -> PdfResult<Vec<u8>> {
        let page = self.page(page_index)?;
        let Some(ref contents) = page.contents else {
            return Ok(Vec::new());
        };
        let resolved = self.resolve(contents)?;
        match resolved {
            PdfObject::Stream(stm) => stm.decode(),
            PdfObject::Array(arr) => {
                let mut combined = Vec::new();
                for item in arr {
                    if let Ok(PdfObject::Stream(stm)) = self.resolve(&item) {
                        let decoded = stm.decode()?;
                        combined.extend_from_slice(&decoded);
                        combined.push(b'\n');
                    }
                }
                Ok(combined)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Resolves `/Outlines` bookmarks tree from the document catalog.
    pub fn outlines(&self) -> Vec<PdfOutlineItem> {
        let Ok(catalog) = self.catalog() else {
            return Vec::new();
        };
        let Some(outlines_obj) = catalog.get("Outlines") else {
            return Vec::new();
        };
        let Ok(resolved) = self.resolve(outlines_obj) else {
            return Vec::new();
        };
        let Some(dict) = resolved.as_dict() else {
            return Vec::new();
        };
        let Some(first) = dict.get("First") else {
            return Vec::new();
        };
        let mut visited = HashSet::new();
        self.walk_outline_siblings(first, &mut visited, 0)
    }

    fn walk_outline_siblings(
        &self,
        first_obj: &PdfObject,
        visited: &mut HashSet<u32>,
        depth: usize,
    ) -> Vec<PdfOutlineItem> {
        if depth > 32 {
            return Vec::new();
        }
        let mut items = Vec::new();
        let mut current = Some(first_obj.clone());

        while let Some(obj) = current {
            if let Some(r) = obj.as_ref()
                && !visited.insert(r.obj_num) {
                    break;
                }
            let Ok(resolved) = self.resolve(&obj) else {
                break;
            };
            let Some(dict) = resolved.as_dict() else {
                break;
            };

            let title = dict.get_text_string("Title").unwrap_or_default();
            let (page_index, uri) = self.resolve_dest_or_action(dict);
            let children = dict
                .get("First")
                .map(|child| self.walk_outline_siblings(child, visited, depth + 1))
                .unwrap_or_default();

            items.push(PdfOutlineItem {
                title,
                page_index,
                uri,
                children,
            });
            current = dict.get("Next").cloned();
        }
        items
    }

    /// Extracts link annotations from a page's `/Annots` array.
    pub fn page_links(&self, page_index: usize) -> PdfResult<Vec<PdfLinkInfo>> {
        let page = self.page(page_index)?;
        let Some(ref annots_obj) = page.annots else {
            return Ok(Vec::new());
        };
        let resolved = self.resolve(annots_obj)?;
        let Some(arr) = resolved.as_array() else {
            return Ok(Vec::new());
        };
        let mut links = Vec::new();
        for item in arr {
            let Ok(annot_obj) = self.resolve(item) else {
                continue;
            };
            let Some(dict) = annot_obj.as_dict() else {
                continue;
            };
            if dict.get_name("Subtype") != Some("Link") {
                continue;
            }
            let Some(rect) = dict.get_rect("Rect") else {
                continue;
            };
            let (dest_page, uri) = self.resolve_dest_or_action(dict);
            links.push(PdfLinkInfo {
                rect,
                uri,
                dest_page,
            });
        }
        Ok(links)
    }

    fn resolve_dest_or_action(&self, dict: &PdfDict) -> (Option<usize>, Option<String>) {
        if let Some(dest) = dict.get("Dest")
            && let Ok(resolved) = self.resolve(dest)
                && let Some(arr) = resolved.as_array()
                    && let Some(r) = arr.first().and_then(PdfObject::as_ref) {
                        return (self.page_ref_to_index.get(&r.obj_num).copied(), None);
                    }
        if let Some(action) = dict.get("A")
            && let Ok(resolved) = self.resolve(action)
                && let Some(adict) = resolved.as_dict() {
                    let s = adict.get_name("S").unwrap_or("");
                    if s == "URI" {
                        return (None, adict.get_text_string("URI"));
                    }
                    if s == "GoTo"
                        && let Some(d) = adict.get("D")
                            && let Ok(dr) = self.resolve(d)
                                && let Some(arr) = dr.as_array()
                                    && let Some(r) = arr.first().and_then(PdfObject::as_ref) {
                                        return (
                                            self.page_ref_to_index.get(&r.obj_num).copied(),
                                            None,
                                        );
                                    }
                }
        (None, None)
    }
}

#[derive(Clone)]
struct InheritedPageAttrs {
    media_box: PdfRect,
    crop_box: Option<PdfRect>,
    rotate: i32,
    resources: PdfDict,
}

fn parse_pdf_version(bytes: &[u8]) -> PdfResult<(u8, u8)> {
    let search_len = bytes.len().min(1024);
    let Some(idx) = find_subslice(&bytes[..search_len], b"%PDF-") else {
        return Err(PdfReadError::InvalidHeader(
            "Missing %PDF- header signature".to_string(),
        ));
    };
    let rest = &bytes[idx + 5..];
    if rest.len() >= 3 && rest[0].is_ascii_digit() && rest[1] == b'.' && rest[2].is_ascii_digit() {
        Ok((rest[0] - b'0', rest[2] - b'0'))
    } else {
        Ok((1, 7))
    }
}

/// Finds `startxref` near EOF and walks the `/Prev` chain of classic `xref` tables
/// and PDF 1.5+ cross-reference streams.
fn parse_xref_chain(bytes: &[u8]) -> PdfResult<PdfXrefTable> {
    let tail_start = bytes.len().saturating_sub(4096);
    let tail = &bytes[tail_start..];
    let rel_idx = rfind_subslice(tail, b"startxref")
        .ok_or_else(|| PdfReadError::InvalidXref("Missing 'startxref' marker".to_string()))?;

    let mut tok = PdfTokenizer::with_offset(bytes, tail_start + rel_idx + b"startxref".len());
    let first_offset = match tok.next_token()? {
        Some(PdfToken::Integer(n)) if n >= 0 => n as usize,
        other => {
            return Err(PdfReadError::InvalidXref(format!(
                "Invalid startxref offset {other:?}"
            )));
        }
    };

    let mut table = PdfXrefTable::new();
    let mut visited_offsets = HashSet::new();
    let mut next_offset = Some(first_offset);

    while let Some(offset) = next_offset {
        if !visited_offsets.insert(offset) {
            return Err(PdfReadError::CyclicReference(format!(
                "Cyclic /Prev xref offset at {offset}"
            )));
        }
        if offset >= bytes.len() {
            return Err(PdfReadError::InvalidXref(format!(
                "XRef offset {offset} beyond EOF"
            )));
        }

        let mut probe = PdfTokenizer::with_offset(bytes, offset);
        probe.skip_ws_and_comments();
        let section_trailer = if probe.remaining().starts_with(b"xref") {
            parse_classic_xref_section(bytes, probe.position(), &mut table)?
        } else {
            parse_xref_stream_section(bytes, probe.position(), &mut table)?
        };

        table.revisions += 1;
        table.merge_trailer(&section_trailer);

        // Hybrid-reference PDFs may include `/XRefStm` alongside classic `xref`
        if let Some(xref_stm_off) = section_trailer.get_int("XRefStm")
            && xref_stm_off >= 0 {
                let stm_off = xref_stm_off as usize;
                if stm_off < bytes.len() && visited_offsets.insert(stm_off) {
                    let _ = parse_xref_stream_section(bytes, stm_off, &mut table);
                }
            }

        next_offset = section_trailer
            .get_int("Prev")
            .and_then(|p| if p >= 0 { Some(p as usize) } else { None });
    }

    if table.is_empty() {
        return Err(PdfReadError::InvalidXref(
            "Cross-reference table contains no entries".to_string(),
        ));
    }
    Ok(table)
}

fn parse_classic_xref_section(
    bytes: &[u8],
    offset: usize,
    table: &mut PdfXrefTable,
) -> PdfResult<PdfDict> {
    let mut tok = PdfTokenizer::with_offset(bytes, offset);
    match tok.next_token()? {
        Some(PdfToken::Keyword(kw)) if kw == "xref" => {}
        other => {
            return Err(PdfReadError::InvalidXref(format!(
                "Expected 'xref', found {other:?}"
            )));
        }
    }

    loop {
        tok.skip_ws_and_comments();
        if tok.is_eof() {
            return Err(PdfReadError::InvalidXref(
                "Unexpected EOF before 'trailer'".to_string(),
            ));
        }
        if let Some(PdfToken::Keyword(kw)) = tok.peek_token()?
            && kw == "trailer" {
                let _ = tok.next_token()?;
                break;
            }

        let first_obj = match tok.next_token()? {
            Some(PdfToken::Integer(n)) if n >= 0 => n as u32,
            other => {
                return Err(PdfReadError::InvalidXref(format!(
                    "Expected xref subsection start, found {other:?}"
                )));
            }
        };
        let count = match tok.next_token()? {
            Some(PdfToken::Integer(c)) if c >= 0 => c as u32,
            other => {
                return Err(PdfReadError::InvalidXref(format!(
                    "Expected xref subsection count, found {other:?}"
                )));
            }
        };

        for i in 0..count {
            let off_val = match tok.next_token()? {
                Some(PdfToken::Integer(v)) if v >= 0 => v as usize,
                other => {
                    return Err(PdfReadError::InvalidXref(format!(
                        "Expected xref entry offset, found {other:?}"
                    )));
                }
            };
            let gen_val = match tok.next_token()? {
                Some(PdfToken::Integer(v)) if (0..=65535).contains(&v) => v as u16,
                other => {
                    return Err(PdfReadError::InvalidXref(format!(
                        "Expected xref entry generation, found {other:?}"
                    )));
                }
            };
            let flag = match tok.next_token()? {
                Some(PdfToken::Keyword(kw)) => kw,
                other => {
                    return Err(PdfReadError::InvalidXref(format!(
                        "Expected xref entry flag 'n'/'f', found {other:?}"
                    )));
                }
            };
            let obj_num = first_obj.saturating_add(i);
            let entry = if flag == "n" {
                XrefEntry::InUse {
                    offset: off_val,
                    gen_num: gen_val,
                }
            } else {
                XrefEntry::Free {
                    next_free: off_val as u32,
                    gen_num: gen_val,
                }
            };
            table.insert_if_absent(obj_num, entry);
        }
    }

    let trailer_obj = parse_pdf_object(&mut tok, false, 0)?;
    trailer_obj
        .as_dict()
        .cloned()
        .ok_or_else(|| PdfReadError::InvalidXref("Trailer is not a dictionary".to_string()))
}

/// Parses a PDF 1.5+ cross-reference stream (`/Type /XRef`, `/W [w1 w2 w3]`, `/Index`).
fn parse_xref_stream_section(
    bytes: &[u8],
    offset: usize,
    table: &mut PdfXrefTable,
) -> PdfResult<PdfDict> {
    let mut tok = PdfTokenizer::with_offset(bytes, offset);
    // `obj_num gen_num obj << ... >> stream ... endstream`
    let _obj_num = tok.next_token()?;
    let _gen_num = tok.next_token()?;
    match tok.next_token()? {
        Some(PdfToken::Keyword(kw)) if kw == "obj" => {}
        other => {
            return Err(PdfReadError::InvalidXref(format!(
                "Expected 'obj' for XRef stream, found {other:?}"
            )));
        }
    }

    let obj = parse_pdf_object(&mut tok, true, 0)?;
    let stream = obj.as_stream().ok_or_else(|| {
        PdfReadError::InvalidXref("XRef offset did not point to a stream object".to_string())
    })?;

    if stream.dict.get_name("Type") != Some("XRef") {
        return Err(PdfReadError::InvalidXref(
            "XRef stream missing /Type /XRef".to_string(),
        ));
    }

    let w_arr = stream
        .dict
        .get_array("W")
        .ok_or_else(|| PdfReadError::InvalidXref("XRef stream missing /W array".to_string()))?;
    if w_arr.len() < 3 {
        return Err(PdfReadError::InvalidXref(
            "XRef stream /W array must have 3 widths".to_string(),
        ));
    }
    let w1 = w_arr[0].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let w2 = w_arr[1].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let w3 = w_arr[2].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let entry_size = w1 + w2 + w3;
    if entry_size == 0 {
        return Err(PdfReadError::InvalidXref(
            "XRef stream /W entry width is zero".to_string(),
        ));
    }

    let size = stream.dict.get_int("Size").unwrap_or(0).max(0) as u32;
    let subsections: Vec<(u32, u32)> = if let Some(idx_arr) = stream.dict.get_array("Index") {
        let mut subs = Vec::new();
        let mut i = 0;
        while i + 1 < idx_arr.len() {
            let start = idx_arr[i].as_int().unwrap_or(0).max(0) as u32;
            let count = idx_arr[i + 1].as_int().unwrap_or(0).max(0) as u32;
            subs.push((start, count));
            i += 2;
        }
        subs
    } else {
        vec![(0, size)]
    };

    let decoded = stream.decode()?;
    let mut cursor = 0usize;

    for (start_obj, count) in subsections {
        for i in 0..count {
            if cursor + entry_size > decoded.len() {
                break;
            }
            let f1 = if w1 == 0 {
                1u64 // ISO 32000-1 §7.5.8.2: default type is 1 when w1 == 0
            } else {
                read_be_uint(&decoded[cursor..cursor + w1])
            };
            let f2 = read_be_uint(&decoded[cursor + w1..cursor + w1 + w2]);
            let f3 = read_be_uint(&decoded[cursor + w1 + w2..cursor + entry_size]);
            cursor += entry_size;

            let obj_num = start_obj.saturating_add(i);
            let entry = match f1 {
                0 => XrefEntry::Free {
                    next_free: f2 as u32,
                    gen_num: f3 as u16,
                },
                1 => XrefEntry::InUse {
                    offset: f2 as usize,
                    gen_num: f3 as u16,
                },
                2 => XrefEntry::Compressed {
                    obj_stream_num: f2 as u32,
                    index: f3 as u32,
                },
                _ => continue,
            };
            table.insert_if_absent(obj_num, entry);
        }
    }

    Ok(stream.dict.clone())
}

#[inline]
fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | u64::from(b);
    }
    v
}

/// Fallback scanner when `startxref` or `xref` is damaged: scans for `N G obj` and `trailer`.
fn recover_xref_by_scan(bytes: &[u8]) -> PdfResult<PdfXrefTable> {
    let mut table = PdfXrefTable::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_whitespace(bytes[i - 1])) {
            let mut tok = PdfTokenizer::with_offset(bytes, i);
            if let Ok(Some(PdfToken::Integer(onum))) = tok.next_token()
                && onum > 0
                    && let Ok(Some(PdfToken::Integer(gen_num))) = tok.next_token()
                        && (0..=65535).contains(&gen_num)
                            && let Ok(Some(PdfToken::Keyword(kw))) = tok.next_token()
                                && kw == "obj" {
                                    table.entries.insert(
                                        onum as u32,
                                        XrefEntry::InUse {
                                            offset: i,
                                            gen_num: gen_num as u16,
                                        },
                                    );
                                    i = tok.position();
                                    continue;
                                }
        }
        i += 1;
    }

    if let Some(t_idx) = rfind_subslice(bytes, b"trailer") {
        let mut tok = PdfTokenizer::with_offset(bytes, t_idx + b"trailer".len());
        if let Ok(obj) = parse_pdf_object(&mut tok, false, 0)
            && let Some(d) = obj.as_dict() {
                table.merge_trailer(d);
            }
    }

    if table.is_empty() {
        return Err(PdfReadError::InvalidXref(
            "Could not locate any indirect objects in PDF".to_string(),
        ));
    }
    Ok(table)
}

// ============================================================================
// Section 6: Font Metrics, ToUnicode CMap & Text Extraction (ISO 32000-1 §9)
// ============================================================================

/// Code space range defined by `begincodespacerange` .. `endcodespacerange`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CMapCodeSpaceRange {
    pub byte_len: u8,
    pub low: u32,
    pub high: u32,
}

/// Sequential range mapping from `beginbfrange` .. `endbfrange`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BfRangeEntry {
    byte_len: u8,
    start: u32,
    end: u32,
    dst_start_bytes: Vec<u8>,
}

/// Parsed `/ToUnicode` CMap table (ISO 32000-1 §9.10.3).
#[derive(Debug, Clone, Default)]
pub struct ToUnicodeCMap {
    code_spaces: Vec<CMapCodeSpaceRange>,
    /// Keyed by `(byte_len, code)` to disambiguate 1-byte vs 2-byte codes cleanly.
    bf_chars: HashMap<(u8, u32), String>,
    bf_ranges: Vec<BfRangeEntry>,
}

impl ToUnicodeCMap {
    /// Parses a PostScript CMap stream (`begincodespacerange`, `beginbfchar`, `beginbfrange`).
    pub fn parse(data: &[u8]) -> Self {
        let mut cmap = Self::default();
        let mut tok = PdfTokenizer::new(data);

        while let Ok(Some(token)) = tok.next_token() {
            let PdfToken::Keyword(kw) = token else {
                continue;
            };
            match kw.as_str() {
                "begincodespacerange" => {
                    while let Ok(Some(t1)) = tok.next_token() {
                        if matches!(&t1, PdfToken::Keyword(k) if k == "endcodespacerange") {
                            break;
                        }
                        let PdfToken::String(lo_b) = t1 else {
                            continue;
                        };
                        let Ok(Some(PdfToken::String(hi_b))) = tok.next_token() else {
                            break;
                        };
                        let byte_len = lo_b.len().clamp(1, 4) as u8;
                        let low = bytes_to_u32(&lo_b);
                        let high = bytes_to_u32(&hi_b);
                        cmap.code_spaces.push(CMapCodeSpaceRange {
                            byte_len,
                            low,
                            high,
                        });
                    }
                }
                "beginbfchar" => {
                    while let Ok(Some(t1)) = tok.next_token() {
                        if matches!(&t1, PdfToken::Keyword(k) if k == "endbfchar") {
                            break;
                        }
                        let PdfToken::String(src_b) = t1 else {
                            continue;
                        };
                        let Ok(Some(PdfToken::String(dst_b))) = tok.next_token() else {
                            break;
                        };
                        let byte_len = src_b.len().clamp(1, 4) as u8;
                        let code = bytes_to_u32(&src_b);
                        let text = decode_cmap_dst_bytes(&dst_b);
                        cmap.bf_chars.insert((byte_len, code), text);
                    }
                }
                "beginbfrange" => {
                    while let Ok(Some(t1)) = tok.next_token() {
                        if matches!(&t1, PdfToken::Keyword(k) if k == "endbfrange") {
                            break;
                        }
                        let PdfToken::String(start_b) = t1 else {
                            continue;
                        };
                        let Ok(Some(PdfToken::String(end_b))) = tok.next_token() else {
                            break;
                        };
                        let byte_len = start_b.len().clamp(1, 4) as u8;
                        let start = bytes_to_u32(&start_b);
                        let end = bytes_to_u32(&end_b);

                        match tok.next_token() {
                            Ok(Some(PdfToken::String(dst_b))) => {
                                if end >= start && (end - start) <= 65536 {
                                    cmap.bf_ranges.push(BfRangeEntry {
                                        byte_len,
                                        start,
                                        end,
                                        dst_start_bytes: dst_b,
                                    });
                                }
                            }
                            Ok(Some(PdfToken::ArrayStart)) => {
                                let mut idx = 0u32;
                                while let Ok(Some(item)) = tok.next_token() {
                                    match item {
                                        PdfToken::ArrayEnd => break,
                                        PdfToken::String(dst_b) => {
                                            if let Some(code) = start.checked_add(idx)
                                                && code <= end {
                                                    cmap.bf_chars.insert(
                                                        (byte_len, code),
                                                        decode_cmap_dst_bytes(&dst_b),
                                                    );
                                                }
                                            idx = idx.saturating_add(1);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => break,
                        }
                    }
                }
                _ => {}
            }
        }
        cmap
    }

    pub fn is_empty(&self) -> bool {
        self.bf_chars.is_empty() && self.bf_ranges.is_empty()
    }

    pub fn code_spaces(&self) -> &[CMapCodeSpaceRange] {
        &self.code_spaces
    }

    /// Looks up a single `(byte_len, code)` in `bfchar` and `bfrange` tables.
    pub fn lookup(&self, byte_len: u8, code: u32) -> Option<String> {
        if let Some(s) = self.bf_chars.get(&(byte_len, code)) {
            return Some(s.clone());
        }
        for r in &self.bf_ranges {
            if r.byte_len == byte_len && code >= r.start && code <= r.end {
                let offset = code - r.start;
                return Some(increment_utf16be_bytes(&r.dst_start_bytes, offset));
            }
        }
        None
    }

    /// Decodes a raw PDF string byte sequence into `(character_code, unicode_string)` pairs.
    pub fn decode_glyphs(&self, raw: &[u8]) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        let mut i = 0usize;

        while i < raw.len() {
            let mut matched = false;
            // Try declared codespace lengths first (preferring longer matches for 2-byte CID fonts)
            let mut candidate_lens: Vec<u8> = self
                .code_spaces
                .iter()
                .map(|cs| cs.byte_len)
                .collect();
            if candidate_lens.is_empty() {
                // Infer from bfchar/bfrange keys
                for &(bl, _) in self.bf_chars.keys() {
                    if !candidate_lens.contains(&bl) {
                        candidate_lens.push(bl);
                    }
                }
                for r in &self.bf_ranges {
                    if !candidate_lens.contains(&r.byte_len) {
                        candidate_lens.push(r.byte_len);
                    }
                }
            }
            if candidate_lens.is_empty() {
                candidate_lens.push(1);
            }
            candidate_lens.sort_unstable();
            candidate_lens.dedup();

            for &bl in candidate_lens.iter().rev() {
                let len = usize::from(bl);
                if i + len > raw.len() {
                    continue;
                }
                let code = bytes_to_u32(&raw[i..i + len]);
                let in_space = self.code_spaces.is_empty()
                    || self
                        .code_spaces
                        .iter()
                        .any(|cs| cs.byte_len == bl && code >= cs.low && code <= cs.high);
                if !in_space {
                    continue;
                }
                if let Some(text) = self.lookup(bl, code) {
                    out.push((code, text));
                    i += len;
                    matched = true;
                    break;
                }
            }

            if !matched {
                // Fallback: consume 1 byte via WinAnsi
                let b = raw[i];
                out.push((u32::from(b), win_ansi_char(b).to_string()));
                i += 1;
            }
        }
        out
    }

    /// Decodes raw PDF string bytes directly into a Unicode `String`.
    pub fn decode_bytes(&self, raw: &[u8]) -> String {
        let mut s = String::new();
        for (_, ch) in self.decode_glyphs(raw) {
            s.push_str(&ch);
        }
        s
    }
}

fn bytes_to_u32(bytes: &[u8]) -> u32 {
    let mut v = 0u32;
    for &b in bytes.iter().take(4) {
        v = (v << 8) | u32::from(b);
    }
    v
}

fn decode_cmap_dst_bytes(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        return char::from(bytes[0]).to_string();
    }
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        return decode_utf16be(bytes);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn increment_utf16be_bytes(base: &[u8], delta: u32) -> String {
    if base.is_empty() {
        return String::new();
    }
    if base.len() == 1 {
        let cp = u32::from(base[0]).saturating_add(delta);
        return char::from_u32(cp).unwrap_or('\u{FFFD}').to_string();
    }
    if base.len().is_multiple_of(2) {
        let mut units: Vec<u16> = base
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        if let Some(last) = units.last_mut() {
            *last = last.wrapping_add(delta as u16);
        }
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(base).into_owned()
}

/// Base single-byte font encoding kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfBaseEncoding {
    #[default]
    WinAnsi,
    MacRoman,
    PdfDoc,
}

/// Resolved PDF font metadata used for both text extraction and rasterization.
#[derive(Debug, Clone)]
pub struct PdfFontInfo {
    pub resource_name: String,
    pub base_font: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_monospace: bool,
    pub to_unicode: Option<ToUnicodeCMap>,
    pub base_encoding: PdfBaseEncoding,
    pub differences: HashMap<u8, String>,
    pub first_char: u32,
    pub widths: Vec<f64>,
    pub cid_widths: HashMap<u32, f64>,
    pub default_width: f64,
}

impl Default for PdfFontInfo {
    fn default() -> Self {
        Self {
            resource_name: String::new(),
            base_font: "Helvetica".to_string(),
            is_bold: false,
            is_italic: false,
            is_monospace: false,
            to_unicode: None,
            base_encoding: PdfBaseEncoding::WinAnsi,
            differences: HashMap::new(),
            first_char: 32,
            widths: Vec::new(),
            cid_widths: HashMap::new(),
            default_width: 556.0,
        }
    }
}

impl PdfFontInfo {
    /// Resolves a font dictionary from `doc`.
    pub fn from_font_dict(doc: &PdfDocument, resource_name: &str, dict: &PdfDict) -> Self {
        let base_font = dict
            .get_name("BaseFont")
            .unwrap_or("Helvetica")
            .to_string();
        let lower = base_font.to_ascii_lowercase();
        let is_bold = lower.contains("bold") || lower.contains("black") || lower.contains("heavy");
        let is_italic = lower.contains("italic") || lower.contains("oblique");
        let is_monospace = lower.contains("courier") || lower.contains("mono");

        // Parse /ToUnicode CMap stream if present
        let to_unicode = dict.get("ToUnicode").and_then(|obj| {
            let resolved = doc.resolve(obj).ok()?;
            let stm = resolved.as_stream()?;
            let decoded = stm.decode().ok()?;
            let cmap = ToUnicodeCMap::parse(&decoded);
            if cmap.is_empty() { None } else { Some(cmap) }
        });

        // Parse /Encoding (Name or Dict with /BaseEncoding + /Differences)
        let mut base_encoding = PdfBaseEncoding::WinAnsi;
        let mut differences = HashMap::new();
        if let Some(enc_obj) = dict.get("Encoding")
            && let Ok(resolved) = doc.resolve(enc_obj) {
                match resolved {
                    PdfObject::Name(name) => {
                        base_encoding = parse_base_encoding(&name);
                    }
                    PdfObject::Dict(enc_dict) => {
                        if let Some(bn) = enc_dict.get_name("BaseEncoding") {
                            base_encoding = parse_base_encoding(bn);
                        }
                        if let Some(diff_arr) = enc_dict.get_array("Differences") {
                            let mut code: u32 = 0;
                            for item in diff_arr {
                                match item {
                                    PdfObject::Int(n) if *n >= 0 => code = *n as u32,
                                    PdfObject::Name(glyph) => {
                                        if code <= 255
                                            && let Some(uni) = agl_glyph_to_unicode(glyph) {
                                                differences.insert(code as u8, uni);
                                            }
                                        code = code.saturating_add(1);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

        let first_char = dict.get_int("FirstChar").unwrap_or(0).max(0) as u32;
        let mut widths = Vec::new();
        if let Some(w_obj) = dict.get("Widths")
            && let Ok(resolved) = doc.resolve(w_obj)
                && let Some(arr) = resolved.as_array() {
                    widths.reserve(arr.len());
                    for item in arr {
                        widths.push(item.as_f64().unwrap_or(500.0));
                    }
                }

        // Parse Type0 /DescendantFonts CID widths `/W` and `/DW`
        let mut cid_widths = HashMap::new();
        let mut default_width = if is_monospace { 600.0 } else { 556.0 };
        if let Some(desc_obj) = dict.get("DescendantFonts")
            && let Ok(resolved) = doc.resolve(desc_obj)
                && let Some(arr) = resolved.as_array()
                    && let Some(first_desc) = arr.first()
                        && let Ok(desc_res) = doc.resolve(first_desc)
                            && let Some(ddict) = desc_res.as_dict() {
                                if let Some(dw) = ddict.get_f64("DW") {
                                    default_width = dw;
                                }
                                if let Some(w_entry) = ddict.get("W")
                                    && let Ok(w_res) = doc.resolve(w_entry)
                                        && let Some(w_arr) = w_res.as_array() {
                                            parse_cid_widths(w_arr, &mut cid_widths);
                                        }
                            }

        Self {
            resource_name: resource_name.to_string(),
            base_font,
            is_bold,
            is_italic,
            is_monospace,
            to_unicode,
            base_encoding,
            differences,
            first_char,
            widths,
            cid_widths,
            default_width,
        }
    }

    /// Decodes a raw PDF text string operand into `(char_code, unicode_text)` pairs.
    pub fn decode_glyphs(&self, raw: &[u8]) -> Vec<(u32, String)> {
        if let Some(ref cmap) = self.to_unicode {
            return cmap.decode_glyphs(raw);
        }
        let mut out = Vec::with_capacity(raw.len());
        for &b in raw {
            let text = if let Some(diff) = self.differences.get(&b) {
                diff.clone()
            } else {
                match self.base_encoding {
                    PdfBaseEncoding::WinAnsi => win_ansi_char(b).to_string(),
                    PdfBaseEncoding::MacRoman => mac_roman_char(b).to_string(),
                    PdfBaseEncoding::PdfDoc => pdf_doc_encoding_char(b).to_string(),
                }
            };
            out.push((u32::from(b), text));
        }
        out
    }

    /// Returns glyph advance width in 1/1000 em units.
    pub fn glyph_width_thousandths(&self, code: u32, ch: Option<char>) -> f64 {
        if let Some(&w) = self.cid_widths.get(&code) {
            return w;
        }
        if !self.widths.is_empty() && code >= self.first_char {
            let idx = (code - self.first_char) as usize;
            if let Some(&w) = self.widths.get(idx) {
                return w;
            }
        }
        if self.is_monospace {
            return 600.0;
        }
        let c = ch.unwrap_or_else(|| char::from_u32(code).unwrap_or(' '));
        standard_proportional_width(c, self.is_bold, self.default_width)
    }
}

fn parse_base_encoding(name: &str) -> PdfBaseEncoding {
    match name {
        "MacRomanEncoding" => PdfBaseEncoding::MacRoman,
        "PDFDocEncoding" => PdfBaseEncoding::PdfDoc,
        _ => PdfBaseEncoding::WinAnsi,
    }
}

fn parse_cid_widths(arr: &[PdfObject], out: &mut HashMap<u32, f64>) {
    let mut i = 0;
    while i + 1 < arr.len() {
        let Some(c_first) = arr[i].as_int() else {
            i += 1;
            continue;
        };
        if c_first < 0 {
            i += 1;
            continue;
        }
        let start = c_first as u32;
        match &arr[i + 1] {
            PdfObject::Array(w_list) => {
                for (offset, item) in w_list.iter().enumerate() {
                    if let Some(w) = item.as_f64() {
                        out.insert(start.saturating_add(offset as u32), w);
                    }
                }
                i += 2;
            }
            PdfObject::Int(c_last) if i + 2 < arr.len() => {
                if let Some(w) = arr[i + 2].as_f64() {
                    let end = (*c_last).max(c_first) as u32;
                    let clamped_end = end.min(start.saturating_add(4096));
                    for c in start..=clamped_end {
                        out.insert(c, w);
                    }
                }
                i += 3;
            }
            _ => {
                i += 1;
            }
        }
    }
}

fn standard_proportional_width(c: char, bold: bool, fallback: f64) -> f64 {
    let base = match c {
        ' ' => 278.0,
        '!' | 'i' | 'l' | 'I' | '|' | '.' | ',' | ':' | ';' | '\'' => 278.0,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '/' | '\\' => 333.0,
        '"' | '-' => 355.0,
        'a' | 'b' | 'c' | 'd' | 'e' | 'g' | 'h' | 'k' | 'n' | 'o' | 'p' | 'q' | 's' | 'u'
        | 'v' | 'x' | 'y' | 'z' | '0'..='9' => 556.0,
        'm' | 'w' => 833.0,
        'A' | 'B' | 'C' | 'D' | 'E' | 'F' | 'G' | 'H' | 'K' | 'N' | 'O' | 'P' | 'Q' | 'R'
        | 'S' | 'T' | 'U' | 'V' | 'X' | 'Y' | 'Z' => 667.0,
        'J' | 'L' => 556.0,
        'M' => 833.0,
        'W' => 944.0,
        _ => fallback,
    };
    if bold { base * 1.06 } else { base }
}

/// Positioned text span extracted from a PDF page in user-space coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedTextSpan {
    pub text: String,
    pub bbox: PdfRect,
    pub origin: PdfPoint,
    pub font_name: String,
    pub font_size: f64,
    pub page_index: usize,
    /// Fill color the text is painted with (black where only text is extracted).
    pub color: PdfRgba,
    /// Text render mode 3: present for selection and search but never painted (the
    /// text layer of a scanned page).
    pub invisible: bool,
    /// The text runs left to right along the page's horizontal axis, unrotated and
    /// unskewed.
    pub upright: bool,
}

/// Match returned by `PdfTextExtractor::search_page_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSearchMatch {
    pub page_index: usize,
    pub matched_text: String,
    pub char_offset: usize,
    pub bounding_boxes: Vec<PdfRect>,
}

/// High-level text extraction, search, and selection engine over `PdfDocument`.
pub struct PdfTextExtractor;

impl PdfTextExtractor {
    /// Extracts all positioned text spans from `page_index`.
    pub fn extract_page_spans(
        doc: &PdfDocument,
        page_index: usize,
    ) -> PdfResult<Vec<ExtractedTextSpan>> {
        let page = doc.page(page_index)?;
        let content = doc.page_content_bytes(page_index)?;
        let mut spans = Vec::new();
        let mut active_forms = HashSet::new();
        let mut interpreter = TextExtractionInterpreter::new(doc, page_index, &mut spans);
        interpreter.execute(&content, &page.resources, &mut active_forms, 0)?;
        sort_spans_reading_order(&mut spans);
        Ok(spans)
    }

    /// Extracts plain reading-order text from `page_index`.
    pub fn extract_page_text(doc: &PdfDocument, page_index: usize) -> PdfResult<String> {
        let spans = Self::extract_page_spans(doc, page_index)?;
        Ok(assemble_spans_to_text(&spans))
    }

    /// Extracts plain text across all pages, separated by `\n\n`.
    pub fn extract_document_text(doc: &PdfDocument) -> PdfResult<String> {
        let mut pages_text = Vec::with_capacity(doc.page_count());
        for idx in 0..doc.page_count() {
            pages_text.push(Self::extract_page_text(doc, idx)?);
        }
        Ok(pages_text.join("\n\n"))
    }

    /// Searches `page_index` for `query` (optionally case-insensitive), returning
    /// matches with their corresponding span bounding boxes.
    pub fn search_page_text(
        doc: &PdfDocument,
        page_index: usize,
        query: &str,
        case_sensitive: bool,
    ) -> PdfResult<Vec<TextSearchMatch>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let spans = Self::extract_page_spans(doc, page_index)?;
        let mut full_text = String::new();
        let mut span_ranges: Vec<(usize, usize, usize)> = Vec::new();

        for (idx, span) in spans.iter().enumerate() {
            if idx > 0 {
                let prev = &spans[idx - 1];
                let same_line = (prev.origin.y - span.origin.y).abs()
                    <= prev.font_size.max(span.font_size).max(6.0) * 0.6;
                if !same_line {
                    full_text.push('\n');
                } else if span.bbox.x0 - prev.bbox.x1 > span.font_size.max(6.0) * 0.18
                    && !full_text.ends_with(' ')
                    && !span.text.starts_with(' ')
                {
                    full_text.push(' ');
                }
            }
            let start = full_text.len();
            full_text.push_str(&span.text);
            let end = full_text.len();
            span_ranges.push((start, end, idx));
        }

        let haystack = if case_sensitive {
            full_text.clone()
        } else {
            full_text.to_lowercase()
        };
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };

        let mut matches = Vec::new();
        let mut search_from = 0usize;
        while let Some(rel) = haystack[search_from..].find(&needle) {
            let match_start = search_from + rel;
            let match_end = match_start + needle.len();
            let mut boxes = Vec::new();
            for &(s, e, span_idx) in &span_ranges {
                if e > match_start && s < match_end {
                    boxes.push(spans[span_idx].bbox);
                }
            }
            let matched_slice = full_text
                .get(match_start..match_end)
                .unwrap_or(query)
                .to_string();
            matches.push(TextSearchMatch {
                page_index,
                matched_text: matched_slice,
                char_offset: match_start,
                bounding_boxes: boxes,
            });
            search_from = match_start + needle.len().max(1);
        }

        Ok(matches)
    }

    /// Selects text whose span bounding boxes intersect `selection_rect` (in PDF user space).
    pub fn select_text_in_rect(
        doc: &PdfDocument,
        page_index: usize,
        selection_rect: PdfRect,
    ) -> PdfResult<String> {
        let spans = Self::extract_page_spans(doc, page_index)?;
        let selected: Vec<ExtractedTextSpan> = spans
            .into_iter()
            .filter(|s| s.bbox.intersects(selection_rect))
            .collect();
        Ok(assemble_spans_to_text(&selected))
    }
}

/// Whether text drawn with matrix `m` runs along the horizontal axis without rotation
/// or skew: positive horizontal scale, no shear, and a vertical scale pointing up the
/// page (`flipped` is device space, where up is negative).
fn is_upright(m: PdfMatrix, flipped: bool) -> bool {
    let tiny = 1e-3 * (m.a.abs() + m.d.abs()).max(1e-9);
    m.a > 0.0 && m.b.abs() <= tiny && m.c.abs() <= tiny && if flipped { m.d < 0.0 } else { m.d > 0.0 }
}

fn sort_spans_reading_order(spans: &mut [ExtractedTextSpan]) {
    spans.sort_by(|a, b| {
        let line_tol = a.font_size.max(b.font_size).max(6.0) * 0.45;
        if (a.origin.y - b.origin.y).abs() > line_tol {
            // PDF user space has Y increasing upward -> higher Y comes first
            b.origin
                .y
                .partial_cmp(&a.origin.y)
                .unwrap_or(std::cmp::Ordering::Equal)
        } else {
            a.origin
                .x
                .partial_cmp(&b.origin.x)
                .unwrap_or(std::cmp::Ordering::Equal)
        }
    });
}

fn assemble_spans_to_text(spans: &[ExtractedTextSpan]) -> String {
    let mut out = String::new();
    for (idx, span) in spans.iter().enumerate() {
        if idx > 0 {
            let prev = &spans[idx - 1];
            let line_tol = prev.font_size.max(span.font_size).max(6.0) * 0.6;
            if (prev.origin.y - span.origin.y).abs() > line_tol {
                out.push('\n');
            } else {
                let gap = span.bbox.x0 - prev.bbox.x1;
                if gap > span.font_size.max(6.0) * 0.18
                    && !out.ends_with(' ')
                    && !span.text.starts_with(' ')
                {
                    out.push(' ');
                }
            }
        }
        out.push_str(&span.text);
    }
    out
}

#[derive(Clone)]
struct TextExtractState {
    ctm: PdfMatrix,
    font_name: String,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    horiz_scale: f64,
    leading: f64,
    rise: f64,
}

impl Default for TextExtractState {
    fn default() -> Self {
        Self {
            ctm: PdfMatrix::IDENTITY,
            font_name: String::new(),
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
            horiz_scale: 100.0,
            leading: 0.0,
            rise: 0.0,
        }
    }
}

struct TextExtractionInterpreter<'a> {
    doc: &'a PdfDocument,
    page_index: usize,
    spans: &'a mut Vec<ExtractedTextSpan>,
    state: TextExtractState,
    state_stack: Vec<TextExtractState>,
    text_matrix: PdfMatrix,
    text_line_matrix: PdfMatrix,
    in_text: bool,
    font_cache: HashMap<String, PdfFontInfo>,
    ops_count: usize,
}

impl<'a> TextExtractionInterpreter<'a> {
    fn new(
        doc: &'a PdfDocument,
        page_index: usize,
        spans: &'a mut Vec<ExtractedTextSpan>,
    ) -> Self {
        Self {
            doc,
            page_index,
            spans,
            state: TextExtractState::default(),
            state_stack: Vec::new(),
            text_matrix: PdfMatrix::IDENTITY,
            text_line_matrix: PdfMatrix::IDENTITY,
            in_text: false,
            font_cache: HashMap::new(),
            ops_count: 0,
        }
    }

    fn resolve_font(&mut self, resources: &PdfDict, name: &str) -> PdfFontInfo {
        if let Some(cached) = self.font_cache.get(name) {
            return cached.clone();
        }
        let info = resources
            .get("Font")
            .and_then(|o| self.doc.resolve(o).ok())
            .and_then(|o| o.as_dict().cloned())
            .and_then(|fonts| fonts.get(name).cloned())
            .and_then(|fobj| self.doc.resolve(&fobj).ok())
            .and_then(|res| {
                res.as_dict()
                    .map(|d| PdfFontInfo::from_font_dict(self.doc, name, d))
            })
            .unwrap_or_else(|| PdfFontInfo {
                resource_name: name.to_string(),
                ..PdfFontInfo::default()
            });
        self.font_cache.insert(name.to_string(), info.clone());
        info
    }

    fn execute(
        &mut self,
        content: &[u8],
        resources: &PdfDict,
        active_forms: &mut HashSet<u32>,
        form_depth: usize,
    ) -> PdfResult<()> {
        let mut tok = PdfTokenizer::new(content);
        let mut operands: Vec<PdfObject> = Vec::with_capacity(16);

        while !tok.is_eof() {
            if self.ops_count >= DEFAULT_MAX_CONTENT_OPS {
                break;
            }
            let pos = tok.position();
            let Ok(Some(token)) = tok.next_token() else {
                break;
            };
            match token {
                PdfToken::Integer(i) => operands.push(PdfObject::Int(i)),
                PdfToken::Real(r) => operands.push(PdfObject::Real(r)),
                PdfToken::Name(n) => operands.push(PdfObject::Name(n)),
                PdfToken::String(s) => operands.push(PdfObject::String(s)),
                PdfToken::ArrayStart => {
                    tok.set_position(pos);
                    if let Ok(arr) = parse_pdf_object(&mut tok, false, 0) {
                        operands.push(arr);
                    }
                }
                PdfToken::DictStart => {
                    tok.set_position(pos);
                    if let Ok(d) = parse_pdf_object(&mut tok, false, 0) {
                        operands.push(d);
                    }
                }
                PdfToken::Keyword(op) => {
                    self.ops_count += 1;
                    match op.as_str() {
                        "true" => {
                            operands.push(PdfObject::Bool(true));
                            continue;
                        }
                        "false" => {
                            operands.push(PdfObject::Bool(false));
                            continue;
                        }
                        "null" => {
                            operands.push(PdfObject::Null);
                            continue;
                        }
                        "BI" => {
                            skip_inline_image(&mut tok);
                            operands.clear();
                            continue;
                        }
                        "q" => {
                            if self.state_stack.len() < MAX_GRAPHICS_STATE_DEPTH {
                                self.state_stack.push(self.state.clone());
                            }
                        }
                        "Q" => {
                            if let Some(prev) = self.state_stack.pop() {
                                self.state = prev;
                            }
                        }
                        "cm" if operands.len() >= 6 => {
                            let n = operands.len();
                            if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                                operands[n - 6].as_f64(),
                                operands[n - 5].as_f64(),
                                operands[n - 4].as_f64(),
                                operands[n - 3].as_f64(),
                                operands[n - 2].as_f64(),
                                operands[n - 1].as_f64(),
                            ) {
                                self.state.ctm =
                                    PdfMatrix::new(a, b, c, d, e, f).concat(self.state.ctm);
                            }
                        }
                        "BT" => {
                            self.in_text = true;
                            self.text_matrix = PdfMatrix::IDENTITY;
                            self.text_line_matrix = PdfMatrix::IDENTITY;
                        }
                        "ET" => {
                            self.in_text = false;
                        }
                        "Tf" if operands.len() >= 2 => {
                            let n = operands.len();
                            if let (Some(fname), Some(fsize)) =
                                (operands[n - 2].as_name(), operands[n - 1].as_f64())
                            {
                                self.state.font_name = fname.to_string();
                                self.state.font_size = fsize;
                            }
                        }
                        "Tc" => {
                            if let Some(v) = operands.last().and_then(PdfObject::as_f64) {
                                self.state.char_space = v;
                            }
                        }
                        "Tw" => {
                            if let Some(v) = operands.last().and_then(PdfObject::as_f64) {
                                self.state.word_space = v;
                            }
                        }
                        "Tz" => {
                            if let Some(v) = operands.last().and_then(PdfObject::as_f64) {
                                self.state.horiz_scale = v;
                            }
                        }
                        "TL" => {
                            if let Some(v) = operands.last().and_then(PdfObject::as_f64) {
                                self.state.leading = v;
                            }
                        }
                        "Ts" => {
                            if let Some(v) = operands.last().and_then(PdfObject::as_f64) {
                                self.state.rise = v;
                            }
                        }
                        "Td" if operands.len() >= 2 => {
                            let n = operands.len();
                            if let (Some(tx), Some(ty)) =
                                (operands[n - 2].as_f64(), operands[n - 1].as_f64())
                            {
                                let m = PdfMatrix::translate(tx, ty).concat(self.text_line_matrix);
                                self.text_line_matrix = m;
                                self.text_matrix = m;
                            }
                        }
                        "TD" if operands.len() >= 2 => {
                            let n = operands.len();
                            if let (Some(tx), Some(ty)) =
                                (operands[n - 2].as_f64(), operands[n - 1].as_f64())
                            {
                                self.state.leading = -ty;
                                let m = PdfMatrix::translate(tx, ty).concat(self.text_line_matrix);
                                self.text_line_matrix = m;
                                self.text_matrix = m;
                            }
                        }
                        "Tm" if operands.len() >= 6 => {
                            let n = operands.len();
                            if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                                operands[n - 6].as_f64(),
                                operands[n - 5].as_f64(),
                                operands[n - 4].as_f64(),
                                operands[n - 3].as_f64(),
                                operands[n - 2].as_f64(),
                                operands[n - 1].as_f64(),
                            ) {
                                let m = PdfMatrix::new(a, b, c, d, e, f);
                                self.text_matrix = m;
                                self.text_line_matrix = m;
                            }
                        }
                        "T*" => {
                            let m = PdfMatrix::translate(0.0, -self.state.leading)
                                .concat(self.text_line_matrix);
                            self.text_line_matrix = m;
                            self.text_matrix = m;
                        }
                        "Tj" => {
                            if let Some(raw) = operands.last().and_then(PdfObject::as_bytes) {
                                self.emit_text_bytes(resources, raw);
                            }
                        }
                        "'" => {
                            let m = PdfMatrix::translate(0.0, -self.state.leading)
                                .concat(self.text_line_matrix);
                            self.text_line_matrix = m;
                            self.text_matrix = m;
                            if let Some(raw) = operands.last().and_then(PdfObject::as_bytes) {
                                self.emit_text_bytes(resources, raw);
                            }
                        }
                        "\"" if operands.len() >= 3 => {
                            let n = operands.len();
                            if let (Some(aw), Some(ac)) =
                                (operands[n - 3].as_f64(), operands[n - 2].as_f64())
                            {
                                self.state.word_space = aw;
                                self.state.char_space = ac;
                            }
                            let m = PdfMatrix::translate(0.0, -self.state.leading)
                                .concat(self.text_line_matrix);
                            self.text_line_matrix = m;
                            self.text_matrix = m;
                            if let Some(raw) = operands[n - 1].as_bytes() {
                                self.emit_text_bytes(resources, raw);
                            }
                        }
                        "TJ" => {
                            if let Some(arr) = operands.last().and_then(PdfObject::as_array) {
                                self.emit_tj_array(resources, arr);
                            }
                        }
                        "Do" if form_depth < MAX_FORM_XOBJECT_DEPTH => {
                            if let Some(xname) = operands.last().and_then(PdfObject::as_name) {
                                self.execute_form_xobject(
                                    resources,
                                    xname,
                                    active_forms,
                                    form_depth,
                                )?;
                            }
                        }
                        _ => {}
                    }
                    operands.clear();
                }
                PdfToken::ArrayEnd | PdfToken::DictEnd => {}
            }
        }
        Ok(())
    }

    fn emit_text_bytes(&mut self, resources: &PdfDict, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let font = self.resolve_font(resources, &self.state.font_name.clone());
        let glyphs = font.decode_glyphs(raw);
        if glyphs.is_empty() {
            return;
        }

        let trm_start = self.text_matrix.concat(self.state.ctm);
        let origin = trm_start.transform_point(PdfPoint::new(0.0, self.state.rise));
        let scale_h = self.state.horiz_scale / 100.0;
        let fsize = self.state.font_size.abs().max(1.0);
        let mut text = String::new();
        let mut total_tx = 0.0;

        for (code, ch_str) in &glyphs {
            text.push_str(ch_str);
            let first_ch = ch_str.chars().next();
            let w0 = font.glyph_width_thousandths(*code, first_ch) / 1000.0;
            let mut tx = (w0 * self.state.font_size + self.state.char_space) * scale_h;
            if *code == 32 || first_ch == Some(' ') {
                tx += self.state.word_space * scale_h;
            }
            total_tx += tx;
        }

        self.text_matrix = PdfMatrix::translate(total_tx, 0.0).concat(self.text_matrix);
        let end_pt = trm_start.transform_point(PdfPoint::new(total_tx, self.state.rise));
        let eff_size = fsize * trm_start.scale_factor();
        let bbox = PdfRect::new(
            origin.x.min(end_pt.x),
            origin.y.min(end_pt.y) - eff_size * 0.2,
            origin.x.max(end_pt.x).max(origin.x + eff_size * 0.25),
            origin.y.max(end_pt.y) + eff_size * 0.85,
        );

        if !text.is_empty() {
            self.spans.push(ExtractedTextSpan {
                text,
                bbox,
                origin,
                font_name: font.base_font,
                font_size: eff_size,
                page_index: self.page_index,
                color: PdfRgba::BLACK,
                invisible: false,
                upright: is_upright(trm_start, false),
            });
        }
    }

    fn emit_tj_array(&mut self, resources: &PdfDict, arr: &[PdfObject]) {
        let scale_h = self.state.horiz_scale / 100.0;
        for item in arr {
            match item {
                PdfObject::String(raw) => self.emit_text_bytes(resources, raw),
                PdfObject::Int(_) | PdfObject::Real(_) => {
                    if let Some(adj) = item.as_f64() {
                        let tx = (-adj / 1000.0) * self.state.font_size * scale_h;
                        self.text_matrix = PdfMatrix::translate(tx, 0.0).concat(self.text_matrix);
                    }
                }
                _ => {}
            }
        }
    }

    fn execute_form_xobject(
        &mut self,
        resources: &PdfDict,
        name: &str,
        active_forms: &mut HashSet<u32>,
        form_depth: usize,
    ) -> PdfResult<()> {
        let Some(xobjs_val) = resources.get("XObject") else {
            return Ok(());
        };
        let Ok(xobjs_res) = self.doc.resolve(xobjs_val) else {
            return Ok(());
        };
        let Some(xobjs_dict) = xobjs_res.as_dict() else {
            return Ok(());
        };
        let Some(entry) = xobjs_dict.get(name) else {
            return Ok(());
        };
        let obj_num = entry.as_ref().map(|r| r.obj_num);
        if let Some(num) = obj_num
            && !active_forms.insert(num) {
                return Ok(()); // Guard against Form XObject recursion cycle
            }

        let res = (|| -> PdfResult<()> {
            let resolved = self.doc.resolve(entry)?;
            let Some(stm) = resolved.as_stream() else {
                return Ok(());
            };
            if stm.dict.get_name("Subtype") != Some("Form") {
                return Ok(());
            }
            let decoded = stm.decode()?;
            let form_matrix = stm.dict.get_matrix("Matrix").unwrap_or(PdfMatrix::IDENTITY);
            let form_resources = stm
                .dict
                .get("Resources")
                .and_then(|o| self.doc.resolve(o).ok())
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_else(|| resources.clone());

            let saved_state = self.state.clone();
            let saved_tm = self.text_matrix;
            let saved_tlm = self.text_line_matrix;
            let saved_cache = self.font_cache.clone();

            self.state.ctm = form_matrix.concat(self.state.ctm);
            self.font_cache.clear();
            let exec_res = self.execute(&decoded, &form_resources, active_forms, form_depth + 1);

            self.state = saved_state;
            self.text_matrix = saved_tm;
            self.text_line_matrix = saved_tlm;
            self.font_cache = saved_cache;
            exec_res
        })();

        if let Some(num) = obj_num {
            active_forms.remove(&num);
        }
        res
    }
}

/// Advances past an inline image `BI ... ID <data> EI` in a content stream.
fn skip_inline_image(tok: &mut PdfTokenizer<'_>) {
    while let Ok(Some(t)) = tok.next_token() {
        if matches!(&t, PdfToken::Keyword(k) if k == "ID") {
            break;
        }
    }
    let rem = tok.remaining();
    if let Some(idx) = find_inline_image_end(rem) {
        tok.set_position(tok.position() + idx + 2);
    } else {
        tok.set_position(tok.position() + rem.len());
    }
}

fn find_inline_image_end(data: &[u8]) -> Option<usize> {
    if data.len() < 3 {
        return None;
    }
    (1..data.len().saturating_sub(1)).find(|&i| {
        data[i] == b'E'
            && data[i + 1] == b'I'
            && is_pdf_whitespace(data[i - 1])
            && (i + 2 >= data.len()
                || is_pdf_whitespace(data[i + 2])
                || is_pdf_delimiter(data[i + 2]))
    })
}

// ============================================================================
// Section 7: Vector Path, Stroke Expander, ClipMask & Anti-Aliased PdfCanvas
// ============================================================================

/// Polygon fill / clip winding rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// Stroke line-cap style (`J` operator).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StrokeLineCap {
    #[default]
    Butt = 0,
    Round = 1,
    Square = 2,
}

impl StrokeLineCap {
    pub fn from_pdf_int(v: i64) -> Self {
        match v {
            1 => Self::Round,
            2 => Self::Square,
            _ => Self::Butt,
        }
    }
}

/// Stroke line-join style (`j` operator).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StrokeLineJoin {
    #[default]
    Miter = 0,
    Round = 1,
    Bevel = 2,
}

impl StrokeLineJoin {
    pub fn from_pdf_int(v: i64) -> Self {
        match v {
            1 => Self::Round,
            2 => Self::Bevel,
            _ => Self::Miter,
        }
    }
}

/// Individual segment in a PDF vector path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathSegment {
    MoveTo(PdfPoint),
    LineTo(PdfPoint),
    CubicTo {
        c1: PdfPoint,
        c2: PdfPoint,
        end: PdfPoint,
    },
    Close,
}

/// Vector path accumulated by `m`, `l`, `c`, `v`, `y`, `h`, `re` operators.
#[derive(Debug, Clone, Default)]
pub struct PdfPath {
    segments: Vec<PathSegment>,
    current: Option<PdfPoint>,
    subpath_start: Option<PdfPoint>,
}

impl PdfPath {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn clear(&mut self) {
        self.segments.clear();
        self.current = None;
        self.subpath_start = None;
    }

    pub fn current_point(&self) -> Option<PdfPoint> {
        self.current
    }

    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }

    pub fn move_to(&mut self, p: PdfPoint) {
        self.segments.push(PathSegment::MoveTo(p));
        self.current = Some(p);
        self.subpath_start = Some(p);
    }

    pub fn line_to(&mut self, p: PdfPoint) {
        if self.current.is_none() {
            self.move_to(p);
        } else {
            self.segments.push(PathSegment::LineTo(p));
            self.current = Some(p);
        }
    }

    pub fn cubic_to(&mut self, c1: PdfPoint, c2: PdfPoint, end: PdfPoint) {
        if self.current.is_none() {
            self.move_to(c1);
        }
        self.segments.push(PathSegment::CubicTo { c1, c2, end });
        self.current = Some(end);
    }

    pub fn close(&mut self) {
        if self.subpath_start.is_some() {
            self.segments.push(PathSegment::Close);
            self.current = self.subpath_start;
        }
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        self.move_to(PdfPoint::new(x, y));
        self.line_to(PdfPoint::new(x + w, y));
        self.line_to(PdfPoint::new(x + w, y + h));
        self.line_to(PdfPoint::new(x, y + h));
        self.close();
    }

    /// Transforms all path control points by `matrix` and flattens cubic Béziers
    /// into polyline subpaths `(points, is_closed)`.
    pub fn flatten(&self, matrix: PdfMatrix, tolerance: f64) -> Vec<(Vec<PdfPoint>, bool)> {
        let tol = tolerance.clamp(0.05, 4.0);
        let mut subpaths: Vec<(Vec<PdfPoint>, bool)> = Vec::new();
        let mut cur_pts: Vec<PdfPoint> = Vec::new();
        let mut cur_pt = PdfPoint::default();

        for &seg in &self.segments {
            match seg {
                PathSegment::MoveTo(p) => {
                    if cur_pts.len() >= 2 {
                        subpaths.push((std::mem::take(&mut cur_pts), false));
                    } else {
                        cur_pts.clear();
                    }
                    let tp = matrix.transform_point(p);
                    cur_pts.push(tp);
                    cur_pt = tp;
                }
                PathSegment::LineTo(p) => {
                    let tp = matrix.transform_point(p);
                    if cur_pts.is_empty() || cur_pt.distance(tp) > 1e-6 {
                        cur_pts.push(tp);
                    }
                    cur_pt = tp;
                }
                PathSegment::CubicTo { c1, c2, end } => {
                    let p0 = cur_pt;
                    let p1 = matrix.transform_point(c1);
                    let p2 = matrix.transform_point(c2);
                    let p3 = matrix.transform_point(end);
                    flatten_cubic(p0, p1, p2, p3, tol, 0, &mut cur_pts);
                    cur_pt = p3;
                }
                PathSegment::Close => {
                    if cur_pts.len() >= 2 {
                        subpaths.push((std::mem::take(&mut cur_pts), true));
                    } else {
                        cur_pts.clear();
                    }
                }
            }
        }
        if cur_pts.len() >= 2 {
            subpaths.push((cur_pts, false));
        }
        subpaths
    }
}

fn flatten_cubic(
    p0: PdfPoint,
    p1: PdfPoint,
    p2: PdfPoint,
    p3: PdfPoint,
    tol: f64,
    depth: u8,
    out: &mut Vec<PdfPoint>,
) {
    // Wang's / de Casteljau flatness metric: max distance of control points from chord
    let dx = p3.x - p0.x;
    let dy = p3.y - p0.y;
    let d1 = ((p1.x - p3.x) * dy - (p1.y - p3.y) * dx).abs();
    let d2 = ((p2.x - p3.x) * dy - (p2.y - p3.y) * dx).abs();
    let chord_sq = dx * dx + dy * dy;

    if depth >= 10 || (d1 + d2) * (d1 + d2) <= tol * tol * chord_sq.max(1.0) {
        if out.last().is_none_or(|&last| last.distance(p3) > 1e-6) {
            out.push(p3);
        }
        return;
    }

    let p01 = p0.lerp(p1, 0.5);
    let p12 = p1.lerp(p2, 0.5);
    let p23 = p2.lerp(p3, 0.5);
    let p012 = p01.lerp(p12, 0.5);
    let p123 = p12.lerp(p23, 0.5);
    let mid = p012.lerp(p123, 0.5);

    flatten_cubic(p0, p01, p012, mid, tol, depth + 1, out);
    flatten_cubic(mid, p123, p23, p3, tol, depth + 1, out);
}

/// 8-bit anti-aliased clipping mask (`255` = fully unclipped, `0` = clipped out).
#[derive(Debug, Clone)]
pub struct ClipMask {
    width: u32,
    height: u32,
    /// `None` means full-canvas unclipped (fast path with zero memory overhead).
    alpha: Option<Vec<u8>>,
}

impl ClipMask {
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            alpha: None,
        }
    }

    #[inline]
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        match self.alpha {
            None => 255,
            Some(ref buf) => buf[(y as usize) * (self.width as usize) + (x as usize)],
        }
    }

    /// Intersects this clip mask with a coverage buffer (multiplying coverage in `[0, 255]`).
    pub fn intersect_coverage(&mut self, incoming: &[u8]) {
        let len = (self.width as usize) * (self.height as usize);
        if incoming.len() < len {
            return;
        }
        match self.alpha {
            None => {
                self.alpha = Some(incoming[..len].to_vec());
            }
            Some(ref mut existing) => {
                for (dst, &src) in existing.iter_mut().zip(incoming.iter()) {
                    *dst = ((u16::from(*dst) * u16::from(src) + 127) / 255) as u8;
                }
            }
        }
    }
}

/// Anti-aliased RGBA8 rasterization canvas for PDF vector graphics, images, and text.
#[derive(Debug, Clone)]
pub struct PdfCanvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl PdfCanvas {
    /// Creates a new canvas filled with `background`.
    pub fn new(width: u32, height: u32, background: PdfRgba) -> PdfResult<Self> {
        if width == 0 || height == 0 {
            return Err(PdfReadError::InvalidRenderTarget(
                "Canvas width and height must be non-zero".to_string(),
            ));
        }
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| {
                PdfReadError::InvalidRenderTarget("Canvas dimensions overflow".to_string())
            })?;
        let bg = background.to_u8();
        let mut pixels = vec![0u8; pixel_count];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&bg);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn into_pixels(self) -> Vec<u8> {
        self.pixels
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }

    /// Composites a single source pixel with coverage `[0.0, 1.0]`, clip mask, and blend mode.
    #[inline]
    pub fn blend_pixel(
        &mut self,
        x: u32,
        y: u32,
        src: PdfRgba,
        coverage: f32,
        clip: &ClipMask,
        blend_mode: PdfBlendMode,
    ) {
        if x >= self.width || y >= self.height {
            return;
        }
        let clip_cov = f32::from(clip.coverage_at(x, y)) / 255.0;
        let sa = (src.a * coverage * clip_cov).clamp(0.0, 1.0);
        if sa <= 1e-4 {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let dr = f32::from(self.pixels[idx]) / 255.0;
        let dg = f32::from(self.pixels[idx + 1]) / 255.0;
        let db = f32::from(self.pixels[idx + 2]) / 255.0;
        let da = f32::from(self.pixels[idx + 3]) / 255.0;

        let br = blend_mode.blend_channel(dr, src.r);
        let bg = blend_mode.blend_channel(dg, src.g);
        let bb = blend_mode.blend_channel(db, src.b);

        let inv_sa = 1.0 - sa;
        let out_a = sa + da * inv_sa;
        if out_a <= 1e-5 {
            self.pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            return;
        }

        // ISO 32000-1 §11.3.3 compositing with separable blend function
        let out_r = ((1.0 - da) * sa * src.r + da * sa * br + da * inv_sa * dr) / out_a;
        let out_g = ((1.0 - da) * sa * src.g + da * sa * bg + da * inv_sa * dg) / out_a;
        let out_b = ((1.0 - da) * sa * src.b + da * sa * bb + da * inv_sa * db) / out_a;

        self.pixels[idx] = (out_r.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pixels[idx + 1] = (out_g.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pixels[idx + 2] = (out_b.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pixels[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    /// Rasterizes closed polygon subpaths onto this canvas with 4x supersampled anti-aliasing.
    pub fn fill_polygons(
        &mut self,
        subpaths: &[(Vec<PdfPoint>, bool)],
        rule: FillRule,
        color: PdfRgba,
        clip: &ClipMask,
        blend_mode: PdfBlendMode,
    ) {
        let edges = build_scanline_edges(subpaths);
        if edges.is_empty() {
            return;
        }
        let (min_y, max_y) = edges_y_bounds(&edges, self.height);
        if min_y > max_y {
            return;
        }

        const SUBSAMPLES: usize = 4;
        let w = self.width as usize;
        let mut row_cov = vec![0u16; w];
        let mut crossings: Vec<(f64, i32)> = Vec::with_capacity(64);

        for y in min_y..=max_y {
            row_cov.fill(0);
            for sub in 0..SUBSAMPLES {
                let sample_y = f64::from(y) + (sub as f64 + 0.5) / (SUBSAMPLES as f64);
                collect_scanline_crossings(&edges, sample_y, &mut crossings);
                accumulate_scanline_coverage(&crossings, rule, &mut row_cov, w);
            }
            for (x, &acc) in row_cov.iter().enumerate() {
                if acc > 0 {
                    let cov = f32::from(acc) / (255.0 * SUBSAMPLES as f32);
                    self.blend_pixel(x as u32, y, color, cov, clip, blend_mode);
                }
            }
        }
    }

    /// Computes an 8-bit coverage mask for `subpaths` (used by `W`/`W*` clipping).
    pub fn rasterize_coverage_mask(
        &self,
        subpaths: &[(Vec<PdfPoint>, bool)],
        rule: FillRule,
    ) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut mask = vec![0u8; w * h];
        let edges = build_scanline_edges(subpaths);
        if edges.is_empty() {
            return mask;
        }
        let (min_y, max_y) = edges_y_bounds(&edges, self.height);
        if min_y > max_y {
            return mask;
        }

        const SUBSAMPLES: usize = 4;
        let mut row_cov = vec![0u16; w];
        let mut crossings: Vec<(f64, i32)> = Vec::with_capacity(64);

        for y in min_y..=max_y {
            row_cov.fill(0);
            for sub in 0..SUBSAMPLES {
                let sample_y = f64::from(y) + (sub as f64 + 0.5) / (SUBSAMPLES as f64);
                collect_scanline_crossings(&edges, sample_y, &mut crossings);
                accumulate_scanline_coverage(&crossings, rule, &mut row_cov, w);
            }
            let row_offset = (y as usize) * w;
            for (x, &acc) in row_cov.iter().enumerate() {
                mask[row_offset + x] = ((u32::from(acc) + 2) / (SUBSAMPLES as u32)).min(255) as u8;
            }
        }
        mask
    }

    /// Blits an RGBA8 image `(img_w, img_h)` covering the unit square `[0,1]x[0,1]` transformed by `ctm`.
    pub fn blit_image(
        &mut self,
        dims: (u32, u32),
        rgba: &[u8],
        ctm: PdfMatrix,
        alpha_mul: f32,
        clip: &ClipMask,
        blend_mode: PdfBlendMode,
    ) {
        let (img_w, img_h) = dims;
        if img_w == 0 || img_h == 0 || rgba.len() < (img_w as usize) * (img_h as usize) * 4 {
            return;
        }
        let Some(inv) = ctm.invert() else {
            return;
        };
        let bounds = ctm.transform_rect(PdfRect::new(0.0, 0.0, 1.0, 1.0));
        let x0 = (bounds.x0.floor() as i64).clamp(0, i64::from(self.width) - 1) as u32;
        let y0 = (bounds.y0.floor() as i64).clamp(0, i64::from(self.height) - 1) as u32;
        let x1 = (bounds.x1.ceil() as i64).clamp(0, i64::from(self.width) - 1) as u32;
        let y1 = (bounds.y1.ceil() as i64).clamp(0, i64::from(self.height) - 1) as u32;

        for py in y0..=y1 {
            for px in x0..=x1 {
                let unit = inv.transform_point(PdfPoint::new(f64::from(px) + 0.5, f64::from(py) + 0.5));
                if unit.x < 0.0 || unit.x > 1.0 || unit.y < 0.0 || unit.y > 1.0 {
                    continue;
                }
                // PDF images have row 0 at top (`unit.y = 1.0`), row H-1 at bottom (`unit.y = 0.0`)
                let u = (unit.x * f64::from(img_w)).clamp(0.0, f64::from(img_w) - 1e-4);
                let v = ((1.0 - unit.y) * f64::from(img_h)).clamp(0.0, f64::from(img_h) - 1e-4);
                let sx = (u as u32).min(img_w - 1);
                let sy = (v as u32).min(img_h - 1);
                let idx = ((sy as usize) * (img_w as usize) + (sx as usize)) * 4;
                let src = PdfRgba::from_u8(
                    rgba[idx],
                    rgba[idx + 1],
                    rgba[idx + 2],
                    rgba[idx + 3],
                );
                let modulated = PdfRgba::new(src.r, src.g, src.b, src.a * alpha_mul);
                self.blend_pixel(px, py, modulated, 1.0, clip, blend_mode);
            }
        }
    }

    /// Renders a crisp scaled glyph from the built-in 5x7 bitmap font at `text_to_device`.
    pub fn draw_fallback_glyph(
        &mut self,
        ch: char,
        font_size: f64,
        text_to_device: PdfMatrix,
        color: PdfRgba,
        clip: &ClipMask,
        blend_mode: PdfBlendMode,
    ) {
        if ch.is_whitespace() {
            return;
        }
        let bitmap = glyph_5x7_bitmap(ch);
        let cell_w = font_size * 0.115;
        let cell_h = font_size * 0.115;
        let mut glyph_path = PdfPath::new();
        for (row, &bits) in bitmap.iter().enumerate() {
            if bits == 0 {
                continue;
            }
            // Row 0 is top of glyph (~0.75 * font_size above baseline)
            let y = (6 - row) as f64 * cell_h;
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    let x = col as f64 * cell_w;
                    glyph_path.rect(x, y, cell_w, cell_h);
                }
            }
        }
        if !glyph_path.is_empty() {
            let subpaths = glyph_path.flatten(text_to_device, 0.5);
            self.fill_polygons(&subpaths, FillRule::NonZero, color, clip, blend_mode);
        }
    }
}

#[derive(Clone, Copy)]
struct ScanlineEdge {
    y_min: f64,
    y_max: f64,
    x_at_ymin: f64,
    dx_dy: f64,
    dir: i32,
}

fn build_scanline_edges(subpaths: &[(Vec<PdfPoint>, bool)]) -> Vec<ScanlineEdge> {
    let mut edges = Vec::new();
    for (pts, _) in subpaths {
        if pts.len() < 2 {
            continue;
        }
        for i in 0..pts.len() {
            let p0 = pts[i];
            let p1 = pts[(i + 1) % pts.len()];
            let dy = p1.y - p0.y;
            if dy.abs() < 1e-9 {
                continue;
            }
            if dy > 0.0 {
                edges.push(ScanlineEdge {
                    y_min: p0.y,
                    y_max: p1.y,
                    x_at_ymin: p0.x,
                    dx_dy: (p1.x - p0.x) / dy,
                    dir: 1,
                });
            } else {
                edges.push(ScanlineEdge {
                    y_min: p1.y,
                    y_max: p0.y,
                    x_at_ymin: p1.x,
                    dx_dy: (p0.x - p1.x) / (-dy),
                    dir: -1,
                });
            }
        }
    }
    edges
}

fn edges_y_bounds(edges: &[ScanlineEdge], canvas_height: u32) -> (u32, u32) {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for e in edges {
        if e.y_min < min_y {
            min_y = e.y_min;
        }
        if e.y_max > max_y {
            max_y = e.y_max;
        }
    }
    let y0 = (min_y.floor() as i64).clamp(0, i64::from(canvas_height)) as u32;
    let y1 = (max_y.ceil() as i64).clamp(0, i64::from(canvas_height) - 1) as u32;
    (y0, y1)
}

fn collect_scanline_crossings(
    edges: &[ScanlineEdge],
    sample_y: f64,
    crossings: &mut Vec<(f64, i32)>,
) {
    crossings.clear();
    for e in edges {
        if sample_y >= e.y_min && sample_y < e.y_max {
            let x = e.x_at_ymin + (sample_y - e.y_min) * e.dx_dy;
            if x.is_finite() {
                crossings.push((x, e.dir));
            }
        }
    }
    crossings.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
}

fn accumulate_scanline_coverage(
    crossings: &[(f64, i32)],
    rule: FillRule,
    row_cov: &mut [u16],
    width: usize,
) {
    if crossings.len() < 2 {
        return;
    }
    let mut winding: i32 = 0;
    let mut inside = false;
    let mut span_start = 0.0;

    for &(x, dir) in crossings {
        winding += dir;
        let now_inside = match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => (winding & 1) != 0,
        };
        if !inside && now_inside {
            span_start = x;
            inside = true;
        } else if inside && !now_inside {
            fill_horizontal_span(span_start, x, row_cov, width);
            inside = false;
        }
    }
}

#[inline]
fn fill_horizontal_span(x0: f64, x1: f64, row_cov: &mut [u16], width: usize) {
    if x1 <= 0.0 || x0 >= width as f64 || x1 <= x0 {
        return;
    }
    let start = x0.max(0.0);
    let end = x1.min(width as f64);
    let ix0 = start.floor() as usize;
    let ix1 = end.floor() as usize;

    if ix0 == ix1 {
        if ix0 < width {
            let frac = ((end - start) * 255.0).round() as u16;
            row_cov[ix0] = row_cov[ix0].saturating_add(frac);
        }
        return;
    }

    if ix0 < width {
        let left_frac = ((1.0 - (start - start.floor())) * 255.0).round() as u16;
        row_cov[ix0] = row_cov[ix0].saturating_add(left_frac);
    }
    let mid_end = ix1.min(width);
    for slot in row_cov.iter_mut().take(mid_end).skip(ix0 + 1) {
        *slot = slot.saturating_add(255);
    }
    if ix1 < width {
        let right_frac = ((end - end.floor()) * 255.0).round() as u16;
        row_cov[ix1] = row_cov[ix1].saturating_add(right_frac);
    }
}

// ----------------------------------------------------------------------------
// Stroke Expansion Engine (Dash Pattern, Caps, Joins, Miter Limit)
// ----------------------------------------------------------------------------

/// Parameters controlling vector stroke expansion.
#[derive(Debug, Clone)]
pub struct StrokeStyle {
    pub line_width: f64,
    pub line_cap: StrokeLineCap,
    pub line_join: StrokeLineJoin,
    pub miter_limit: f64,
    pub dash_array: Vec<f64>,
    pub dash_phase: f64,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            line_width: 1.0,
            line_cap: StrokeLineCap::Butt,
            line_join: StrokeLineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Vec::new(),
            dash_phase: 0.0,
        }
    }
}

/// Expands flattened polylines into closed filled polygons representing the stroked outline.
pub fn expand_stroke_to_polygons(
    subpaths: &[(Vec<PdfPoint>, bool)],
    style: &StrokeStyle,
    scale: f64,
) -> Vec<(Vec<PdfPoint>, bool)> {
    let half_w = (style.line_width * scale * 0.5).max(0.35);
    let dashed = if !style.dash_array.is_empty() {
        apply_dash_pattern(subpaths, &style.dash_array, style.dash_phase, scale)
    } else {
        subpaths.to_vec()
    };

    let mut out = Vec::new();
    for (pts, closed) in &dashed {
        if pts.len() < 2 {
            continue;
        }
        let seg_count = if *closed { pts.len() } else { pts.len() - 1 };
        let mut normals: Vec<PdfPoint> = Vec::with_capacity(seg_count);

        for i in 0..seg_count {
            let p0 = pts[i];
            let p1 = pts[(i + 1) % pts.len()];
            let dir = p1.sub_pt(p0).normalize();
            let n = dir.perp().scale(half_w);
            normals.push(n);
            // Quad for this segment
            out.push((
                vec![p0.add_pt(n), p1.add_pt(n), p1.sub_pt(n), p0.sub_pt(n)],
                true,
            ));
        }

        // Line joins between consecutive segments
        let join_count = if *closed { seg_count } else { seg_count.saturating_sub(1) };
        for i in 0..join_count {
            let next_i = (i + 1) % seg_count;
            let vertex = pts[(i + 1) % pts.len()];
            let n0 = normals[i];
            let n1 = normals[next_i];
            add_stroke_join(vertex, n0, n1, half_w, style.line_join, style.miter_limit, &mut out);
        }

        // Line caps for open subpaths
        if !*closed && !normals.is_empty() {
            let start_dir = pts[1].sub_pt(pts[0]).normalize();
            let end_dir = pts[pts.len() - 1].sub_pt(pts[pts.len() - 2]).normalize();
            add_stroke_cap(pts[0], start_dir.scale(-1.0), half_w, style.line_cap, &mut out);
            add_stroke_cap(pts[pts.len() - 1], end_dir, half_w, style.line_cap, &mut out);
        }
    }
    out
}

fn add_stroke_cap(
    pt: PdfPoint,
    outward_dir: PdfPoint,
    half_w: f64,
    cap: StrokeLineCap,
    out: &mut Vec<(Vec<PdfPoint>, bool)>,
) {
    match cap {
        StrokeLineCap::Butt => {}
        StrokeLineCap::Square => {
            let n = outward_dir.perp().scale(half_w);
            let ext = outward_dir.scale(half_w);
            out.push((
                vec![
                    pt.add_pt(n),
                    pt.add_pt(n).add_pt(ext),
                    pt.sub_pt(n).add_pt(ext),
                    pt.sub_pt(n),
                ],
                true,
            ));
        }
        StrokeLineCap::Round => {
            add_circle_fan(pt, half_w, 12, out);
        }
    }
}

fn add_stroke_join(
    vertex: PdfPoint,
    n0: PdfPoint,
    n1: PdfPoint,
    half_w: f64,
    join: StrokeLineJoin,
    miter_limit: f64,
    out: &mut Vec<(Vec<PdfPoint>, bool)>,
) {
    let cross = n0.cross(n1);
    if cross.abs() < 1e-6 {
        return;
    }
    // Outer side normals
    let (a, b) = if cross > 0.0 {
        (n0.scale(-1.0), n1.scale(-1.0))
    } else {
        (n0, n1)
    };
    let pa = vertex.add_pt(a);
    let pb = vertex.add_pt(b);

    match join {
        StrokeLineJoin::Bevel => {
            out.push((vec![vertex, pa, pb], true));
        }
        StrokeLineJoin::Round => {
            add_circle_fan(vertex, half_w, 10, out);
        }
        StrokeLineJoin::Miter => {
            let sum = a.add_pt(b);
            let denom = half_w * half_w + a.dot(b);
            if denom > 1e-6 {
                let factor = (2.0 * half_w * half_w) / denom;
                let miter_vec = sum.scale(factor * 0.5);
                let miter_len = miter_vec.length();
                if miter_len <= miter_limit.max(1.0) * half_w {
                    out.push((vec![vertex, pa, vertex.add_pt(miter_vec), pb], true));
                    return;
                }
            }
            out.push((vec![vertex, pa, pb], true));
        }
    }
}

fn add_circle_fan(
    center: PdfPoint,
    radius: f64,
    segments: usize,
    out: &mut Vec<(Vec<PdfPoint>, bool)>,
) {
    let mut ring = Vec::with_capacity(segments);
    for i in 0..segments {
        let ang = (i as f64) * std::f64::consts::TAU / (segments as f64);
        let (s, c) = ang.sin_cos();
        ring.push(PdfPoint::new(center.x + radius * c, center.y + radius * s));
    }
    out.push((ring, true));
}

fn apply_dash_pattern(
    subpaths: &[(Vec<PdfPoint>, bool)],
    dash_array: &[f64],
    dash_phase: f64,
    scale: f64,
) -> Vec<(Vec<PdfPoint>, bool)> {
    let mut pattern: Vec<f64> = dash_array
        .iter()
        .map(|&v| (v * scale).max(0.0))
        .collect();
    if pattern.is_empty() || pattern.iter().all(|&v| v <= 1e-6) {
        return subpaths.to_vec();
    }
    if pattern.len() % 2 == 1 {
        let copy = pattern.clone();
        pattern.extend(copy);
    }
    let period: f64 = pattern.iter().sum();
    if !period.is_finite() || period <= 1e-6 {
        return subpaths.to_vec();
    }
    // A tiny dash on a long path would make millions of dashes (a few bytes of PDF can
    // ask for gigabytes). Past the cap the dashes are too small to see, so stroke solid.
    let total_len: f64 = subpaths
        .iter()
        .map(|(pts, closed)| {
            let open_len: f64 = pts.windows(2).map(|w| w[0].distance(w[1])).sum();
            match (closed, pts.first(), pts.last()) {
                (true, Some(f), Some(l)) => open_len + l.distance(*f),
                _ => open_len,
            }
        })
        .sum();
    let dash_count = total_len / period * pattern.len() as f64;
    if !dash_count.is_finite() || dash_count > MAX_DASH_SEGMENTS {
        return subpaths.to_vec();
    }

    let mut out = Vec::new();
    for (pts, closed) in subpaths {
        if pts.len() < 2 {
            continue;
        }
        let seg_count = if *closed { pts.len() } else { pts.len() - 1 };
        let mut phase = (dash_phase * scale).rem_euclid(period);
        let mut pat_idx = 0usize;
        while phase >= pattern[pat_idx] {
            phase -= pattern[pat_idx];
            pat_idx = (pat_idx + 1) % pattern.len();
        }
        let mut rem_in_dash = pattern[pat_idx] - phase;
        let mut draw_on = pat_idx.is_multiple_of(2);
        let mut cur_dash: Vec<PdfPoint> = Vec::new();

        for i in 0..seg_count {
            let mut a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let mut seg_rem = a.distance(b);
            if seg_rem <= 1e-9 {
                continue;
            }
            if draw_on && cur_dash.is_empty() {
                cur_dash.push(a);
            }
            while seg_rem > 1e-9 {
                if seg_rem <= rem_in_dash + 1e-9 {
                    if draw_on {
                        cur_dash.push(b);
                    }
                    rem_in_dash -= seg_rem;
                    seg_rem = 0.0;
                    if rem_in_dash <= 1e-9 {
                        if draw_on && cur_dash.len() >= 2 {
                            out.push((std::mem::take(&mut cur_dash), false));
                        } else {
                            cur_dash.clear();
                        }
                        pat_idx = (pat_idx + 1) % pattern.len();
                        rem_in_dash = pattern[pat_idx];
                        draw_on = pat_idx.is_multiple_of(2);
                    }
                } else {
                    let t = rem_in_dash / seg_rem;
                    let mid = a.lerp(b, t);
                    if draw_on {
                        cur_dash.push(mid);
                        if cur_dash.len() >= 2 {
                            out.push((std::mem::take(&mut cur_dash), false));
                        } else {
                            cur_dash.clear();
                        }
                    }
                    a = mid;
                    seg_rem -= rem_in_dash;
                    pat_idx = (pat_idx + 1) % pattern.len();
                    rem_in_dash = pattern[pat_idx];
                    draw_on = pat_idx.is_multiple_of(2);
                    if draw_on {
                        cur_dash.push(a);
                    }
                }
            }
        }
        if draw_on && cur_dash.len() >= 2 {
            out.push((cur_dash, false));
        }
    }
    out
}

/// Most dash pieces one stroke may be split into before it is drawn solid instead.
const MAX_DASH_SEGMENTS: f64 = 100_000.0;

/// Built-in 5x7 bitmap font for visible text rendering on rasterized PDF pages.
fn glyph_5x7_bitmap(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x02, 0x04, 0x04, 0x00, 0x04],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

// ============================================================================
// Section 8: PDF Content Stream Interpreter & Page Renderer
// ============================================================================

/// Full ISO 32000-1 §8.4 graphics state saved/restored by `q` and `Q`.
#[derive(Debug, Clone)]
pub struct PdfGraphicsState {
    pub ctm: PdfMatrix,
    pub stroke_color: PdfRgba,
    pub fill_color: PdfRgba,
    pub stroke_alpha: f64,
    pub fill_alpha: f64,
    pub stroke_cs: PdfColorSpace,
    pub fill_cs: PdfColorSpace,
    pub blend_mode: PdfBlendMode,
    pub stroke_style: StrokeStyle,
    pub flatness: f64,
    pub clip_mask: ClipMask,
    // Text state
    pub font_name: String,
    pub font_size: f64,
    pub char_space: f64,
    pub word_space: f64,
    pub horiz_scale: f64,
    pub leading: f64,
    pub text_render_mode: i64,
    pub text_rise: f64,
}

impl PdfGraphicsState {
    pub fn new(ctm: PdfMatrix, width: u32, height: u32) -> Self {
        Self {
            ctm,
            stroke_color: PdfRgba::BLACK,
            fill_color: PdfRgba::BLACK,
            stroke_alpha: 1.0,
            fill_alpha: 1.0,
            stroke_cs: PdfColorSpace::DeviceGray,
            fill_cs: PdfColorSpace::DeviceGray,
            blend_mode: PdfBlendMode::Normal,
            stroke_style: StrokeStyle::default(),
            flatness: 1.0,
            clip_mask: ClipMask::full(width, height),
            font_name: String::new(),
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
            horiz_scale: 100.0,
            leading: 0.0,
            text_render_mode: 0,
            text_rise: 0.0,
        }
    }

    #[inline]
    pub fn effective_fill_color(&self) -> PdfRgba {
        PdfRgba::new(
            self.fill_color.r,
            self.fill_color.g,
            self.fill_color.b,
            (self.fill_color.a as f64 * self.fill_alpha).clamp(0.0, 1.0) as f32,
        )
    }

    #[inline]
    pub fn effective_stroke_color(&self) -> PdfRgba {
        PdfRgba::new(
            self.stroke_color.r,
            self.stroke_color.g,
            self.stroke_color.b,
            (self.stroke_color.a as f64 * self.stroke_alpha).clamp(0.0, 1.0) as f32,
        )
    }
}

/// Configuration for rendering a PDF page to an RGBA8 bitmap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    /// Target resolution in dots per inch (72.0 = 1 pixel per PDF point).
    pub dpi: f64,
    /// Page background color (default opaque white).
    pub background: PdfRgba,
    /// Maximum output pixel width or height to prevent OOM on giant pages.
    pub max_dimension: u32,
    /// Maximum content-stream operations executed per page.
    pub max_ops: usize,
    /// Whether to rasterize text glyphs onto the canvas.
    pub render_text: bool,
    /// Leave upright text out of the raster, for a viewer that lays the page's
    /// `RenderedPage::text_spans` over the bitmap as real text. Rotated or skewed text
    /// is still painted.
    pub text_layer: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            dpi: 72.0,
            background: PdfRgba::WHITE,
            max_dimension: 4096,
            max_ops: DEFAULT_MAX_CONTENT_OPS,
            render_text: true,
            text_layer: false,
        }
    }
}

/// Rasterized RGBA8 output of a single PDF page.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub page_index: usize,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub ops_executed: usize,
    pub forms_executed: usize,
    pub images_drawn: usize,
    pub text_spans: Vec<ExtractedTextSpan>,
}

impl RenderedPage {
    /// Returns `[r, g, b, a]` at pixel `(x, y)` or `[0, 0, 0, 0]` if out of bounds.
    pub fn pixel_at(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }
}

/// Executes PDF content-stream operators onto a `PdfCanvas`.
pub struct PdfContentInterpreter<'a> {
    doc: &'a PdfDocument,
    page_index: usize,
    canvas: PdfCanvas,
    state: PdfGraphicsState,
    state_stack: Vec<PdfGraphicsState>,
    path: PdfPath,
    pending_clip: Option<FillRule>,
    text_matrix: PdfMatrix,
    text_line_matrix: PdfMatrix,
    font_cache: HashMap<String, PdfFontInfo>,
    active_forms: HashSet<u32>,
    options: RenderOptions,
    ops_executed: usize,
    forms_executed: usize,
    images_drawn: usize,
    text_spans: Vec<ExtractedTextSpan>,
}

impl<'a> PdfContentInterpreter<'a> {
    /// Creates a new interpreter targeting `canvas` with initial viewport transform `initial_ctm`.
    pub fn new(
        doc: &'a PdfDocument,
        page_index: usize,
        canvas: PdfCanvas,
        initial_ctm: PdfMatrix,
        options: RenderOptions,
    ) -> Self {
        let state = PdfGraphicsState::new(initial_ctm, canvas.width(), canvas.height());
        Self {
            doc,
            page_index,
            canvas,
            state,
            state_stack: Vec::new(),
            path: PdfPath::new(),
            pending_clip: None,
            text_matrix: PdfMatrix::IDENTITY,
            text_line_matrix: PdfMatrix::IDENTITY,
            font_cache: HashMap::new(),
            active_forms: HashSet::new(),
            options,
            ops_executed: 0,
            forms_executed: 0,
            images_drawn: 0,
            text_spans: Vec::new(),
        }
    }

    /// Executes a decoded PDF content stream using `resources`.
    pub fn execute(&mut self, content: &[u8], resources: &PdfDict) -> PdfResult<()> {
        self.execute_inner(content, resources, 0)
    }

    /// Consumes the interpreter and returns the final `RenderedPage`.
    pub fn finish(self) -> RenderedPage {
        let width = self.canvas.width();
        let height = self.canvas.height();
        RenderedPage {
            page_index: self.page_index,
            width,
            height,
            pixels: self.canvas.into_pixels(),
            ops_executed: self.ops_executed,
            forms_executed: self.forms_executed,
            images_drawn: self.images_drawn,
            text_spans: self.text_spans,
        }
    }

    fn execute_inner(
        &mut self,
        content: &[u8],
        resources: &PdfDict,
        form_depth: usize,
    ) -> PdfResult<()> {
        let mut tok = PdfTokenizer::new(content);
        let mut operands: Vec<PdfObject> = Vec::with_capacity(16);

        while !tok.is_eof() {
            if self.ops_executed >= self.options.max_ops {
                break;
            }
            let pos = tok.position();
            let Ok(Some(token)) = tok.next_token() else {
                break;
            };
            match token {
                PdfToken::Integer(i) => operands.push(PdfObject::Int(i)),
                PdfToken::Real(r) => operands.push(PdfObject::Real(r)),
                PdfToken::Name(n) => operands.push(PdfObject::Name(n)),
                PdfToken::String(s) => operands.push(PdfObject::String(s)),
                PdfToken::ArrayStart => {
                    tok.set_position(pos);
                    if let Ok(arr) = parse_pdf_object(&mut tok, false, 0) {
                        operands.push(arr);
                    }
                }
                PdfToken::DictStart => {
                    tok.set_position(pos);
                    if let Ok(d) = parse_pdf_object(&mut tok, false, 0) {
                        operands.push(d);
                    }
                }
                PdfToken::Keyword(op) => {
                    match op.as_str() {
                        "true" => {
                            operands.push(PdfObject::Bool(true));
                            continue;
                        }
                        "false" => {
                            operands.push(PdfObject::Bool(false));
                            continue;
                        }
                        "null" => {
                            operands.push(PdfObject::Null);
                            continue;
                        }
                        "BI" => {
                            self.ops_executed += 1;
                            self.handle_inline_image(&mut tok);
                            operands.clear();
                            continue;
                        }
                        _ => {}
                    }
                    self.ops_executed += 1;
                    self.dispatch_operator(&op, &operands, resources, form_depth)?;
                    operands.clear();
                }
                PdfToken::ArrayEnd | PdfToken::DictEnd => {}
            }
        }
        Ok(())
    }

    fn dispatch_operator(
        &mut self,
        op: &str,
        operands: &[PdfObject],
        resources: &PdfDict,
        form_depth: usize,
    ) -> PdfResult<()> {
        match op {
            // Graphics state stack
            "q" => {
                if self.state_stack.len() < MAX_GRAPHICS_STATE_DEPTH {
                    self.state_stack.push(self.state.clone());
                }
            }
            "Q" => {
                if let Some(prev) = self.state_stack.pop() {
                    self.state = prev;
                }
            }
            "cm" if operands.len() >= 6 => {
                if let Some(m) = pop_matrix(operands) {
                    self.state.ctm = m.concat(self.state.ctm);
                }
            }
            // Stroke state
            "w" => {
                if let Some(lw) = last_f64(operands) {
                    self.state.stroke_style.line_width = lw.max(0.0);
                }
            }
            "J" => {
                if let Some(cap) = last_i64(operands) {
                    self.state.stroke_style.line_cap = StrokeLineCap::from_pdf_int(cap);
                }
            }
            "j" => {
                if let Some(join) = last_i64(operands) {
                    self.state.stroke_style.line_join = StrokeLineJoin::from_pdf_int(join);
                }
            }
            "M" => {
                if let Some(ml) = last_f64(operands) {
                    self.state.stroke_style.miter_limit = ml.max(1.0);
                }
            }
            "d" if operands.len() >= 2 => {
                let n = operands.len();
                let mut pattern = Vec::new();
                if let Some(arr) = operands[n - 2].as_array() {
                    for item in arr {
                        if let Some(v) = item.as_f64() {
                            pattern.push(v.max(0.0));
                        }
                    }
                }
                self.state.stroke_style.dash_array = pattern;
                self.state.stroke_style.dash_phase = operands[n - 1].as_f64().unwrap_or(0.0);
            }
            "i" => {
                if let Some(fl) = last_f64(operands) {
                    self.state.flatness = fl.clamp(0.1, 100.0);
                }
            }
            "gs" => {
                if let Some(name) = operands.last().and_then(PdfObject::as_name) {
                    self.apply_ext_gstate(resources, name);
                }
            }

            // Color operators
            "G" => {
                if let Some(g) = last_f64(operands) {
                    self.state.stroke_cs = PdfColorSpace::DeviceGray;
                    self.state.stroke_color = PdfRgba::from_gray(g, 1.0);
                }
            }
            "g" => {
                if let Some(g) = last_f64(operands) {
                    self.state.fill_cs = PdfColorSpace::DeviceGray;
                    self.state.fill_color = PdfRgba::from_gray(g, 1.0);
                }
            }
            "RG" if operands.len() >= 3 => {
                let n = operands.len();
                let r = operands[n - 3].as_f64().unwrap_or(0.0);
                let g = operands[n - 2].as_f64().unwrap_or(0.0);
                let b = operands[n - 1].as_f64().unwrap_or(0.0);
                self.state.stroke_cs = PdfColorSpace::DeviceRGB;
                self.state.stroke_color = PdfRgba::from_rgb(r, g, b, 1.0);
            }
            "rg" if operands.len() >= 3 => {
                let n = operands.len();
                let r = operands[n - 3].as_f64().unwrap_or(0.0);
                let g = operands[n - 2].as_f64().unwrap_or(0.0);
                let b = operands[n - 1].as_f64().unwrap_or(0.0);
                self.state.fill_cs = PdfColorSpace::DeviceRGB;
                self.state.fill_color = PdfRgba::from_rgb(r, g, b, 1.0);
            }
            "K" if operands.len() >= 4 => {
                let n = operands.len();
                let c = operands[n - 4].as_f64().unwrap_or(0.0);
                let m = operands[n - 3].as_f64().unwrap_or(0.0);
                let y = operands[n - 2].as_f64().unwrap_or(0.0);
                let k = operands[n - 1].as_f64().unwrap_or(0.0);
                self.state.stroke_cs = PdfColorSpace::DeviceCMYK;
                self.state.stroke_color = PdfRgba::from_cmyk(c, m, y, k, 1.0);
            }
            "k" if operands.len() >= 4 => {
                let n = operands.len();
                let c = operands[n - 4].as_f64().unwrap_or(0.0);
                let m = operands[n - 3].as_f64().unwrap_or(0.0);
                let y = operands[n - 2].as_f64().unwrap_or(0.0);
                let k = operands[n - 1].as_f64().unwrap_or(0.0);
                self.state.fill_cs = PdfColorSpace::DeviceCMYK;
                self.state.fill_color = PdfRgba::from_cmyk(c, m, y, k, 1.0);
            }
            "CS" => {
                if let Some(name) = operands.last().and_then(PdfObject::as_name) {
                    self.state.stroke_cs = self.resolve_colorspace(resources, name);
                }
            }
            "cs" => {
                if let Some(name) = operands.last().and_then(PdfObject::as_name) {
                    self.state.fill_cs = self.resolve_colorspace(resources, name);
                }
            }
            "SC" | "SCN" => {
                let nums: Vec<f64> = operands.iter().filter_map(PdfObject::as_f64).collect();
                if !nums.is_empty() {
                    self.state.stroke_color = self.state.stroke_cs.to_rgba(&nums, 1.0);
                }
            }
            "sc" | "scn" => {
                let nums: Vec<f64> = operands.iter().filter_map(PdfObject::as_f64).collect();
                if !nums.is_empty() {
                    self.state.fill_color = self.state.fill_cs.to_rgba(&nums, 1.0);
                }
            }

            // Path construction
            "m" if operands.len() >= 2 => {
                let n = operands.len();
                if let (Some(x), Some(y)) = (operands[n - 2].as_f64(), operands[n - 1].as_f64()) {
                    self.path.move_to(PdfPoint::new(x, y));
                }
            }
            "l" if operands.len() >= 2 => {
                let n = operands.len();
                if let (Some(x), Some(y)) = (operands[n - 2].as_f64(), operands[n - 1].as_f64()) {
                    self.path.line_to(PdfPoint::new(x, y));
                }
            }
            "c" if operands.len() >= 6 => {
                let n = operands.len();
                if let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    operands[n - 6].as_f64(),
                    operands[n - 5].as_f64(),
                    operands[n - 4].as_f64(),
                    operands[n - 3].as_f64(),
                    operands[n - 2].as_f64(),
                    operands[n - 1].as_f64(),
                ) {
                    self.path.cubic_to(
                        PdfPoint::new(x1, y1),
                        PdfPoint::new(x2, y2),
                        PdfPoint::new(x3, y3),
                    );
                }
            }
            "v" if operands.len() >= 4 => {
                let n = operands.len();
                let cur = self.path.current_point().unwrap_or_default();
                if let (Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    operands[n - 4].as_f64(),
                    operands[n - 3].as_f64(),
                    operands[n - 2].as_f64(),
                    operands[n - 1].as_f64(),
                ) {
                    self.path
                        .cubic_to(cur, PdfPoint::new(x2, y2), PdfPoint::new(x3, y3));
                }
            }
            "y" if operands.len() >= 4 => {
                let n = operands.len();
                if let (Some(x1), Some(y1), Some(x3), Some(y3)) = (
                    operands[n - 4].as_f64(),
                    operands[n - 3].as_f64(),
                    operands[n - 2].as_f64(),
                    operands[n - 1].as_f64(),
                ) {
                    let end = PdfPoint::new(x3, y3);
                    self.path.cubic_to(PdfPoint::new(x1, y1), end, end);
                }
            }
            "h" => {
                self.path.close();
            }
            "re" if operands.len() >= 4 => {
                let n = operands.len();
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    operands[n - 4].as_f64(),
                    operands[n - 3].as_f64(),
                    operands[n - 2].as_f64(),
                    operands[n - 1].as_f64(),
                ) {
                    self.path.rect(x, y, w, h);
                }
            }

            // Clipping path operators (applied on next path-painting operator)
            "W" => self.pending_clip = Some(FillRule::NonZero),
            "W*" => self.pending_clip = Some(FillRule::EvenOdd),

            // Path painting operators
            "f" | "F" => self.paint_path(Some(FillRule::NonZero), false, false),
            "f*" => self.paint_path(Some(FillRule::EvenOdd), false, false),
            "S" => self.paint_path(None, true, false),
            "s" => self.paint_path(None, true, true),
            "B" => self.paint_path(Some(FillRule::NonZero), true, false),
            "B*" => self.paint_path(Some(FillRule::EvenOdd), true, false),
            "b" => self.paint_path(Some(FillRule::NonZero), true, true),
            "b*" => self.paint_path(Some(FillRule::EvenOdd), true, true),
            "n" => self.paint_path(None, false, false),

            // Text operators
            "BT" => {
                self.text_matrix = PdfMatrix::IDENTITY;
                self.text_line_matrix = PdfMatrix::IDENTITY;
            }
            "ET" => {}
            "Tf" if operands.len() >= 2 => {
                let n = operands.len();
                if let (Some(fname), Some(fsize)) =
                    (operands[n - 2].as_name(), operands[n - 1].as_f64())
                {
                    self.state.font_name = fname.to_string();
                    self.state.font_size = fsize;
                }
            }
            "Tc" => {
                if let Some(v) = last_f64(operands) {
                    self.state.char_space = v;
                }
            }
            "Tw" => {
                if let Some(v) = last_f64(operands) {
                    self.state.word_space = v;
                }
            }
            "Tz" => {
                if let Some(v) = last_f64(operands) {
                    self.state.horiz_scale = v;
                }
            }
            "TL" => {
                if let Some(v) = last_f64(operands) {
                    self.state.leading = v;
                }
            }
            "Tr" => {
                if let Some(v) = last_i64(operands) {
                    self.state.text_render_mode = v;
                }
            }
            "Ts" => {
                if let Some(v) = last_f64(operands) {
                    self.state.text_rise = v;
                }
            }
            "Td" if operands.len() >= 2 => {
                let n = operands.len();
                if let (Some(tx), Some(ty)) = (operands[n - 2].as_f64(), operands[n - 1].as_f64())
                {
                    let m = PdfMatrix::translate(tx, ty).concat(self.text_line_matrix);
                    self.text_line_matrix = m;
                    self.text_matrix = m;
                }
            }
            "TD" if operands.len() >= 2 => {
                let n = operands.len();
                if let (Some(tx), Some(ty)) = (operands[n - 2].as_f64(), operands[n - 1].as_f64())
                {
                    self.state.leading = -ty;
                    let m = PdfMatrix::translate(tx, ty).concat(self.text_line_matrix);
                    self.text_line_matrix = m;
                    self.text_matrix = m;
                }
            }
            "Tm" if operands.len() >= 6 => {
                if let Some(m) = pop_matrix(operands) {
                    self.text_matrix = m;
                    self.text_line_matrix = m;
                }
            }
            "T*" => {
                let m = PdfMatrix::translate(0.0, -self.state.leading)
                    .concat(self.text_line_matrix);
                self.text_line_matrix = m;
                self.text_matrix = m;
            }
            "Tj" => {
                if let Some(raw) = operands.last().and_then(PdfObject::as_bytes) {
                    self.render_text_bytes(resources, raw);
                }
            }
            "'" => {
                let m = PdfMatrix::translate(0.0, -self.state.leading)
                    .concat(self.text_line_matrix);
                self.text_line_matrix = m;
                self.text_matrix = m;
                if let Some(raw) = operands.last().and_then(PdfObject::as_bytes) {
                    self.render_text_bytes(resources, raw);
                }
            }
            "\"" if operands.len() >= 3 => {
                let n = operands.len();
                if let (Some(aw), Some(ac)) = (operands[n - 3].as_f64(), operands[n - 2].as_f64())
                {
                    self.state.word_space = aw;
                    self.state.char_space = ac;
                }
                let m = PdfMatrix::translate(0.0, -self.state.leading)
                    .concat(self.text_line_matrix);
                self.text_line_matrix = m;
                self.text_matrix = m;
                if let Some(raw) = operands[n - 1].as_bytes() {
                    self.render_text_bytes(resources, raw);
                }
            }
            "TJ" => {
                if let Some(arr) = operands.last().and_then(PdfObject::as_array) {
                    let scale_h = self.state.horiz_scale / 100.0;
                    for item in arr {
                        match item {
                            PdfObject::String(raw) => self.render_text_bytes(resources, raw),
                            PdfObject::Int(_) | PdfObject::Real(_) => {
                                if let Some(adj) = item.as_f64() {
                                    let tx = (-adj / 1000.0) * self.state.font_size * scale_h;
                                    self.text_matrix =
                                        PdfMatrix::translate(tx, 0.0).concat(self.text_matrix);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            // XObject (`Do`)
            "Do" => {
                if let Some(xname) = operands.last().and_then(PdfObject::as_name) {
                    self.handle_xobject(resources, xname, form_depth)?;
                }
            }

            _ => {}
        }
        Ok(())
    }

    fn paint_path(&mut self, fill: Option<FillRule>, stroke: bool, close_first: bool) {
        if close_first {
            self.path.close();
        }
        let subpaths = self.path.flatten(self.state.ctm, self.state.flatness * 0.5);

        if !subpaths.is_empty() {
            if let Some(rule) = fill {
                let color = self.state.effective_fill_color();
                self.canvas.fill_polygons(
                    &subpaths,
                    rule,
                    color,
                    &self.state.clip_mask,
                    self.state.blend_mode,
                );
            }
            if stroke {
                let color = self.state.effective_stroke_color();
                let scale = self.state.ctm.scale_factor();
                let stroke_polys =
                    expand_stroke_to_polygons(&subpaths, &self.state.stroke_style, scale);
                self.canvas.fill_polygons(
                    &stroke_polys,
                    FillRule::NonZero,
                    color,
                    &self.state.clip_mask,
                    self.state.blend_mode,
                );
            }
            if let Some(clip_rule) = self.pending_clip.take() {
                let mask = self.canvas.rasterize_coverage_mask(&subpaths, clip_rule);
                self.state.clip_mask.intersect_coverage(&mask);
            }
        } else {
            self.pending_clip = None;
        }
        self.path.clear();
    }

    fn apply_ext_gstate(&mut self, resources: &PdfDict, name: &str) {
        let Some(gs_entry) = resources.get("ExtGState") else {
            return;
        };
        let Ok(gs_res) = self.doc.resolve(gs_entry) else {
            return;
        };
        let Some(gs_map) = gs_res.as_dict() else {
            return;
        };
        let Some(item) = gs_map.get(name) else {
            return;
        };
        let Ok(resolved) = self.doc.resolve(item) else {
            return;
        };
        let Some(dict) = resolved.as_dict() else {
            return;
        };

        if let Some(ca) = dict.get_f64("ca") {
            self.state.fill_alpha = ca.clamp(0.0, 1.0);
        }
        if let Some(ca_stroke) = dict.get_f64("CA") {
            self.state.stroke_alpha = ca_stroke.clamp(0.0, 1.0);
        }
        if let Some(lw) = dict.get_f64("LW") {
            self.state.stroke_style.line_width = lw.max(0.0);
        }
        if let Some(lc) = dict.get_int("LC") {
            self.state.stroke_style.line_cap = StrokeLineCap::from_pdf_int(lc);
        }
        if let Some(lj) = dict.get_int("LJ") {
            self.state.stroke_style.line_join = StrokeLineJoin::from_pdf_int(lj);
        }
        if let Some(ml) = dict.get_f64("ML") {
            self.state.stroke_style.miter_limit = ml.max(1.0);
        }
        if let Some(bm) = dict.get_name("BM") {
            self.state.blend_mode = PdfBlendMode::from_pdf_name(bm);
        }
    }

    fn resolve_colorspace(&self, resources: &PdfDict, name: &str) -> PdfColorSpace {
        match name {
            "DeviceGray" | "G" => return PdfColorSpace::DeviceGray,
            "DeviceRGB" | "RGB" => return PdfColorSpace::DeviceRGB,
            "DeviceCMYK" | "CMYK" => return PdfColorSpace::DeviceCMYK,
            _ => {}
        }
        let Some(cs_map_obj) = resources.get("ColorSpace") else {
            return PdfColorSpace::DeviceRGB;
        };
        let Ok(cs_map_res) = self.doc.resolve(cs_map_obj) else {
            return PdfColorSpace::DeviceRGB;
        };
        let Some(cs_map) = cs_map_res.as_dict() else {
            return PdfColorSpace::DeviceRGB;
        };
        let Some(cs_obj) = cs_map.get(name) else {
            return PdfColorSpace::DeviceRGB;
        };
        let Ok(resolved) = self.doc.resolve(cs_obj) else {
            return PdfColorSpace::DeviceRGB;
        };
        self.parse_colorspace_object(&resolved)
    }

    fn parse_colorspace_object(&self, obj: &PdfObject) -> PdfColorSpace {
        if let Some(n) = obj.as_name() {
            return match n {
                "DeviceGray" | "G" => PdfColorSpace::DeviceGray,
                "DeviceCMYK" | "CMYK" => PdfColorSpace::DeviceCMYK,
                _ => PdfColorSpace::DeviceRGB,
            };
        }
        let Some(arr) = obj.as_array() else {
            return PdfColorSpace::DeviceRGB;
        };
        let family = arr.first().and_then(PdfObject::as_name).unwrap_or("");
        match family {
            "ICCBased" => {
                let comps = arr
                    .get(1)
                    .and_then(|o| self.doc.resolve(o).ok())
                    .and_then(|o| o.as_dict().and_then(|d| d.get_int("N")))
                    .unwrap_or(3)
                    .clamp(1, 4) as u8;
                PdfColorSpace::ICCBased { components: comps }
            }
            "Indexed" | "I" if arr.len() >= 4 => {
                let base_cs = self
                    .doc
                    .resolve(&arr[1])
                    .map(|o| self.parse_colorspace_object(&o))
                    .unwrap_or(PdfColorSpace::DeviceRGB);
                let hival = arr[2].as_int().unwrap_or(255).clamp(0, 255) as u8;
                let lookup = match self.doc.resolve(&arr[3]) {
                    Ok(PdfObject::String(b)) => b,
                    Ok(PdfObject::Stream(s)) => s.decode().unwrap_or_default(),
                    _ => Vec::new(),
                };
                PdfColorSpace::Indexed {
                    base_components: base_cs.components() as u8,
                    hival,
                    lookup,
                }
            }
            "Separation" if arr.len() >= 2 => {
                let colorant = arr[1].as_name().unwrap_or("All").to_string();
                PdfColorSpace::Separation { colorant }
            }
            "CalGray" => PdfColorSpace::DeviceGray,
            _ => PdfColorSpace::DeviceRGB,
        }
    }

    fn resolve_font(&mut self, resources: &PdfDict, name: &str) -> PdfFontInfo {
        if let Some(cached) = self.font_cache.get(name) {
            return cached.clone();
        }
        let info = resources
            .get("Font")
            .and_then(|o| self.doc.resolve(o).ok())
            .and_then(|o| o.as_dict().cloned())
            .and_then(|fonts| fonts.get(name).cloned())
            .and_then(|fobj| self.doc.resolve(&fobj).ok())
            .and_then(|res| {
                res.as_dict()
                    .map(|d| PdfFontInfo::from_font_dict(self.doc, name, d))
            })
            .unwrap_or_else(|| PdfFontInfo {
                resource_name: name.to_string(),
                ..PdfFontInfo::default()
            });
        self.font_cache.insert(name.to_string(), info.clone());
        info
    }

    fn render_text_bytes(&mut self, resources: &PdfDict, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let fname = self.state.font_name.clone();
        let font = self.resolve_font(resources, &fname);
        let glyphs = font.decode_glyphs(raw);
        if glyphs.is_empty() {
            return;
        }

        let scale_h = self.state.horiz_scale / 100.0;
        let fsize = self.state.font_size.abs().max(1.0);
        let fill_color = self.state.effective_fill_color();
        let trm_start = self.text_matrix.concat(self.state.ctm);
        let origin = trm_start.transform_point(PdfPoint::new(0.0, self.state.text_rise));
        // Device space runs top-down, so upright text has a negative `d`.
        let upright = is_upright(trm_start, true);
        // A text layer paints upright text as real text over the page, so the raster
        // keeps only the text it cannot lay out that way.
        let paint_glyphs = self.options.render_text
            && self.state.text_render_mode != 3
            && !(self.options.text_layer && upright);

        let mut text = String::new();
        let mut cursor_x = 0.0;

        for (code, ch_str) in &glyphs {
            text.push_str(ch_str);
            let first_ch = ch_str.chars().next();
            if paint_glyphs
                && let Some(ch) = first_ch {
                    let glyph_mat = PdfMatrix::translate(cursor_x, self.state.text_rise)
                        .concat(self.text_matrix)
                        .concat(self.state.ctm);
                    self.canvas.draw_fallback_glyph(
                        ch,
                        fsize,
                        glyph_mat,
                        fill_color,
                        &self.state.clip_mask,
                        self.state.blend_mode,
                    );
                }
            let w0 = font.glyph_width_thousandths(*code, first_ch) / 1000.0;
            let mut tx = (w0 * self.state.font_size + self.state.char_space) * scale_h;
            if *code == 32 || first_ch == Some(' ') {
                tx += self.state.word_space * scale_h;
            }
            cursor_x += tx;
        }

        self.text_matrix = PdfMatrix::translate(cursor_x, 0.0).concat(self.text_matrix);
        let end_pt = trm_start.transform_point(PdfPoint::new(cursor_x, self.state.text_rise));
        let eff_size = fsize * trm_start.scale_factor();
        let bbox = PdfRect::new(
            origin.x.min(end_pt.x),
            origin.y.min(end_pt.y) - eff_size * 0.2,
            origin.x.max(end_pt.x),
            origin.y.max(end_pt.y) + eff_size * 0.85,
        );
        self.text_spans.push(ExtractedTextSpan {
            text,
            bbox,
            origin,
            font_name: font.base_font,
            font_size: eff_size,
            page_index: self.page_index,
            color: fill_color,
            invisible: self.state.text_render_mode == 3,
            upright,
        });
    }

    fn handle_xobject(
        &mut self,
        resources: &PdfDict,
        name: &str,
        form_depth: usize,
    ) -> PdfResult<()> {
        let Some(xobjs_val) = resources.get("XObject") else {
            return Ok(());
        };
        let Ok(xobjs_res) = self.doc.resolve(xobjs_val) else {
            return Ok(());
        };
        let Some(xobjs_dict) = xobjs_res.as_dict() else {
            return Ok(());
        };
        let Some(entry) = xobjs_dict.get(name) else {
            return Ok(());
        };
        let obj_num = entry.as_ref().map(|r| r.obj_num);
        let resolved = self.doc.resolve(entry)?;
        let Some(stm) = resolved.as_stream() else {
            return Ok(());
        };

        match stm.dict.get_name("Subtype") {
            Some("Form") => {
                if form_depth >= MAX_FORM_XOBJECT_DEPTH {
                    return Ok(());
                }
                if let Some(num) = obj_num
                    && !self.active_forms.insert(num) {
                        return Ok(()); // Guard against self-referential Form XObject cycle
                    }
                let result = self.execute_form_stream(stm, resources, form_depth);
                if let Some(num) = obj_num {
                    self.active_forms.remove(&num);
                }
                result
            }
            Some("Image") => {
                self.draw_image_xobject(stm);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn execute_form_stream(
        &mut self,
        stm: &PdfStream,
        parent_resources: &PdfDict,
        form_depth: usize,
    ) -> PdfResult<()> {
        let decoded = stm.decode()?;
        let form_matrix = stm.dict.get_matrix("Matrix").unwrap_or(PdfMatrix::IDENTITY);
        let form_resources = stm
            .dict
            .get("Resources")
            .and_then(|o| self.doc.resolve(o).ok())
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_else(|| parent_resources.clone());

        let saved_state = self.state.clone();
        let saved_path = self.path.clone();
        let saved_tm = self.text_matrix;
        let saved_tlm = self.text_line_matrix;
        let saved_fonts = self.font_cache.clone();

        self.state.ctm = form_matrix.concat(self.state.ctm);
        if let Some(bbox) = stm.dict.get_rect("BBox") {
            let mut clip_path = PdfPath::new();
            clip_path.rect(bbox.x0, bbox.y0, bbox.width(), bbox.height());
            let subs = clip_path.flatten(self.state.ctm, 0.5);
            let mask = self.canvas.rasterize_coverage_mask(&subs, FillRule::NonZero);
            self.state.clip_mask.intersect_coverage(&mask);
        }

        self.path.clear();
        self.font_cache.clear();
        self.forms_executed += 1;
        let exec_res = self.execute_inner(&decoded, &form_resources, form_depth + 1);

        self.state = saved_state;
        self.path = saved_path;
        self.text_matrix = saved_tm;
        self.text_line_matrix = saved_tlm;
        self.font_cache = saved_fonts;
        exec_res
    }

    fn draw_image_xobject(&mut self, stm: &PdfStream) {
        let width = stm.dict.get_int("Width").unwrap_or(0).max(0) as u32;
        let height = stm.dict.get_int("Height").unwrap_or(0).max(0) as u32;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return;
        }
        let bpc = stm.dict.get_int("BitsPerComponent").unwrap_or(8).clamp(1, 8) as u32;
        let Ok(raw) = stm.decode() else {
            return;
        };
        let cs = stm
            .dict
            .get("ColorSpace")
            .and_then(|o| self.doc.resolve(o).ok())
            .map(|o| self.parse_colorspace_object(&o))
            .unwrap_or(PdfColorSpace::DeviceRGB);

        // Optional /SMask alpha channel
        let smask_bytes: Option<Vec<u8>> = stm.dict.get("SMask").and_then(|o| {
            let res = self.doc.resolve(o).ok()?;
            res.as_stream()?.decode().ok()
        });

        let Some((size, rgba)) =
            image_samples_to_rgba(&stm.dict, &raw, (width, height), bpc, &cs, smask_bytes.as_deref())
        else {
            return;
        };
        self.canvas.blit_image(
            size,
            &rgba,
            self.state.ctm,
            self.state.fill_alpha as f32,
            &self.state.clip_mask,
            self.state.blend_mode,
        );
        self.images_drawn += 1;
    }

    fn handle_inline_image(&mut self, tok: &mut PdfTokenizer<'_>) {
        let mut dict = PdfDict::new();
        while let Ok(Some(t)) = tok.next_token() {
            match t {
                PdfToken::Keyword(k) if k == "ID" => break,
                PdfToken::Name(k) => {
                    if let Ok(val) = parse_pdf_object(tok, false, 0) {
                        dict.insert(k, val);
                    }
                }
                _ => {}
            }
        }
        // Skip single whitespace byte after `ID`
        let rem = tok.remaining();
        let data_skip = if rem.first().is_some_and(|&b| is_pdf_whitespace(b)) {
            1
        } else {
            0
        };
        tok.set_position(tok.position() + data_skip);
        let after_id = tok.remaining();
        let Some(ei_idx) = find_inline_image_end(after_id) else {
            tok.set_position(tok.position() + after_id.len());
            return;
        };
        let payload = after_id[..ei_idx].to_vec();
        tok.set_position(tok.position() + ei_idx + 2);

        let w = dict.get_int("W").or_else(|| dict.get_int("Width")).unwrap_or(0).max(0) as u32;
        let h = dict.get_int("H").or_else(|| dict.get_int("Height")).unwrap_or(0).max(0) as u32;
        let bpc = dict
            .get_int("BPC")
            .or_else(|| dict.get_int("BitsPerComponent"))
            .unwrap_or(8)
            .clamp(1, 8) as u32;
        if w == 0 || h == 0 {
            return;
        }
        let cs = match dict
            .get_name("CS")
            .or_else(|| dict.get_name("ColorSpace"))
            .unwrap_or("RGB")
        {
            "G" | "DeviceGray" => PdfColorSpace::DeviceGray,
            "CMYK" | "DeviceCMYK" => PdfColorSpace::DeviceCMYK,
            _ => PdfColorSpace::DeviceRGB,
        };
        // The data is compressed like a stream's, named with the short keys.
        if dict.get("Filter").is_none()
            && let Some(f) = dict.get("F").cloned()
        {
            dict.insert("Filter", f);
        }
        let Ok(samples) = decode_pdf_stream(&payload, &dict, DEFAULT_MAX_STREAM_BYTES) else {
            return;
        };
        let Some((size, rgba)) = image_samples_to_rgba(&dict, &samples, (w, h), bpc, &cs, None) else {
            return;
        };
        self.canvas.blit_image(
            size,
            &rgba,
            self.state.ctm,
            self.state.fill_alpha as f32,
            &self.state.clip_mask,
            self.state.blend_mode,
        );
        self.images_drawn += 1;
    }
}

/// Turns an image's decoded stream data into RGBA8 pixels and their size. A `DCTDecode`
/// stream is still a JPEG file after its filters run, so the image codecs decode it.
fn image_samples_to_rgba(
    dict: &PdfDict,
    data: &[u8],
    size: (u32, u32),
    bpc: u32,
    cs: &PdfColorSpace,
    smask: Option<&[u8]>,
) -> Option<((u32, u32), Vec<u8>)> {
    let jpeg = matches!(
        extract_stream_filters(dict).ok().as_deref().and_then(<[_]>::last),
        Some(PdfStreamFilter::DCTDecode)
    );
    let (size, rgba) = if jpeg {
        let img = nirvana_gfx::image::decode_image(data).ok()?;
        let decoded = (img.width, img.height);
        let mut px = img.rgba_pixels;
        if let Some(mask) = smask {
            apply_soft_mask_scaled(&mut px, decoded, mask, size);
        }
        (decoded, px)
    } else {
        (size, decode_image_samples_to_rgba(size.0, size.1, bpc, cs, data, smask))
    };
    (size.0 > 0 && size.1 > 0 && rgba.len() == size.0 as usize * size.1 as usize * 4).then_some((size, rgba))
}

/// Multiplies the alpha of `rgba` (`size` pixels) by an 8-bit soft mask of `mask_size`
/// samples, taking the nearest sample where the two sizes differ.
fn apply_soft_mask_scaled(rgba: &mut [u8], size: (u32, u32), mask: &[u8], mask_size: (u32, u32)) {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let (mw, mh) = (mask_size.0 as usize, mask_size.1 as usize);
    if w == 0 || h == 0 || mw == 0 || mh == 0 || mask.len() < mw * mh {
        return;
    }
    for y in 0..h {
        let my = y * mh / h;
        for x in 0..w {
            let m = u16::from(mask[my * mw + x * mw / w]);
            let a = &mut rgba[(y * w + x) * 4 + 3];
            *a = ((u16::from(*a) * m + 127) / 255) as u8;
        }
    }
}

fn decode_image_samples_to_rgba(
    width: u32,
    height: u32,
    bpc: u32,
    cs: &PdfColorSpace,
    raw: &[u8],
    smask: Option<&[u8]>,
) -> Vec<u8> {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    let mut rgba = vec![255u8; pixel_count * 4];
    let comps = cs.components().max(1);

    if bpc == 8 {
        for i in 0..pixel_count {
            let src_idx = i * comps;
            let mut vals = [0.0f64; 4];
            for (c, val) in vals.iter_mut().enumerate().take(comps.min(4)) {
                let sample = raw.get(src_idx + c).copied().unwrap_or(0);
                *val = match cs {
                    PdfColorSpace::Indexed { .. } => f64::from(sample),
                    _ => f64::from(sample) / 255.0,
                };
            }
            let alpha = smask
                .and_then(|m| m.get(i).copied())
                .map_or(1.0, |a| f64::from(a) / 255.0);
            let px = cs.to_rgba(&vals[..comps.min(4)], alpha).to_u8();
            rgba[i * 4..i * 4 + 4].copy_from_slice(&px);
        }
    } else if bpc == 1 {
        let row_bytes = (width as usize).div_ceil(8);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let byte = raw.get(y * row_bytes + x / 8).copied().unwrap_or(0);
                let bit = (byte >> (7 - (x % 8))) & 1;
                let g = if bit != 0 { 255 } else { 0 };
                let idx = (y * width as usize + x) * 4;
                rgba[idx..idx + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
    }
    rgba
}

#[inline]
fn last_f64(operands: &[PdfObject]) -> Option<f64> {
    operands.last().and_then(PdfObject::as_f64)
}

#[inline]
fn last_i64(operands: &[PdfObject]) -> Option<i64> {
    operands.last().and_then(PdfObject::as_int)
}

fn pop_matrix(operands: &[PdfObject]) -> Option<PdfMatrix> {
    if operands.len() < 6 {
        return None;
    }
    let n = operands.len();
    Some(PdfMatrix::new(
        operands[n - 6].as_f64()?,
        operands[n - 5].as_f64()?,
        operands[n - 4].as_f64()?,
        operands[n - 3].as_f64()?,
        operands[n - 2].as_f64()?,
        operands[n - 1].as_f64()?,
    ))
}

/// High-level PDF page rasterizer producing anti-aliased RGBA8 bitmaps.
pub struct PdfPageRenderer;

impl PdfPageRenderer {
    /// Renders `page_index` of `doc` with `options` into a `RenderedPage` RGBA8 bitmap.
    pub fn render_page(
        doc: &PdfDocument,
        page_index: usize,
        options: &RenderOptions,
    ) -> PdfResult<RenderedPage> {
        let page = doc.page(page_index)?;
        let vbox = page.visible_box();
        let page_w_pt = vbox.width().max(1.0);
        let page_h_pt = vbox.height().max(1.0);

        let rot = ((page.rotate % 360) + 360) % 360;
        let (eff_w_pt, eff_h_pt) = if rot == 90 || rot == 270 {
            (page_h_pt, page_w_pt)
        } else {
            (page_w_pt, page_h_pt)
        };

        let mut scale = (options.dpi / 72.0).clamp(0.1, 16.0);
        let max_dim = f64::from(options.max_dimension.max(16));
        if eff_w_pt * scale > max_dim {
            scale = max_dim / eff_w_pt;
        }
        if eff_h_pt * scale > max_dim {
            scale = max_dim / eff_h_pt;
        }

        let px_w = (eff_w_pt * scale).round().max(1.0) as u32;
        let px_h = (eff_h_pt * scale).round().max(1.0) as u32;

        // Build viewport transform from PDF bottom-left user space to top-left device pixel space
        let to_origin = PdfMatrix::translate(-vbox.x0, -vbox.y0);
        let rot_mat = match rot {
            90 => PdfMatrix::new(0.0, -1.0, 1.0, 0.0, 0.0, page_w_pt),
            180 => PdfMatrix::new(-1.0, 0.0, 0.0, -1.0, page_w_pt, page_h_pt),
            270 => PdfMatrix::new(0.0, 1.0, -1.0, 0.0, page_h_pt, 0.0),
            _ => PdfMatrix::IDENTITY,
        };
        // Flip Y so PDF top (`y = eff_h_pt`) maps to pixel `y = 0`
        let flip_and_scale = PdfMatrix::new(scale, 0.0, 0.0, -scale, 0.0, eff_h_pt * scale);
        let initial_ctm = to_origin.concat(rot_mat).concat(flip_and_scale);

        let canvas = PdfCanvas::new(px_w, px_h, options.background)?;
        let content = doc.page_content_bytes(page_index)?;
        let mut interp =
            PdfContentInterpreter::new(doc, page_index, canvas, initial_ctm, *options);
        interp.execute(&content, &page.resources)?;
        Ok(interp.finish())
    }

    /// Renders all pages of `doc` sequentially with `options`.
    pub fn render_all_pages(
        doc: &PdfDocument,
        options: &RenderOptions,
    ) -> PdfResult<Vec<RenderedPage>> {
        let mut pages = Vec::with_capacity(doc.page_count());
        for idx in 0..doc.page_count() {
            pages.push(Self::render_page(doc, idx, options)?);
        }
        Ok(pages)
    }

    /// Computes the target pixel dimensions `(width, height)` for `page_index` under `options`
    /// without allocating or rasterizing a framebuffer.
    pub fn page_pixel_dimensions(
        doc: &PdfDocument,
        page_index: usize,
        options: &RenderOptions,
    ) -> PdfResult<(u32, u32)> {
        let page = doc.page(page_index)?;
        let vbox = page.visible_box();
        let page_w_pt = vbox.width().max(1.0);
        let page_h_pt = vbox.height().max(1.0);
        let rot = ((page.rotate % 360) + 360) % 360;
        let (eff_w_pt, eff_h_pt) = if rot == 90 || rot == 270 {
            (page_h_pt, page_w_pt)
        } else {
            (page_w_pt, page_h_pt)
        };
        let mut scale = (options.dpi / 72.0).clamp(0.1, 16.0);
        let max_dim = f64::from(options.max_dimension.max(16));
        if eff_w_pt * scale > max_dim {
            scale = max_dim / eff_w_pt;
        }
        if eff_h_pt * scale > max_dim {
            scale = max_dim / eff_h_pt;
        }
        Ok((
            (eff_w_pt * scale).round().max(1.0) as u32,
            (eff_h_pt * scale).round().max(1.0) as u32,
        ))
    }
}
