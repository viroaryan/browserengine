//! Retained Per-Box Display List, Decode-at-Display-Size Downscaler, Lazy Image
//! Viewport Scheduler, Back-Forward Cache (BFCache), and `requestIdleCallback`
//! Frame-Budget Scheduler (`#![forbid(unsafe_code)]`).
//!
//! Subsystems implemented in this module:
//! - **L-18**: [`RetainedDisplayList`], [`BoxPaintFragment`], [`PaintCommand`],
//!   [`DisplayListDiff`], [`DirtyFragmentTracker`] — per-`BoxId` retained paint
//!   fragments spliced in paint order in `O(dirty)` without re-walking clean
//!   subtrees, plus `O(1)` in-place opacity/transform property patching.
//! - **L-11**: [`DisplaySizeDecoder`], [`DecodedImageCache`], [`ScaleFilter`],
//!   [`DecodedImageEntry`] — RGBA8 display-size downscaling (box-filter,
//!   bilinear, Lanczos-2) keyed by `(image_url_hash, target_w, target_h)` with
//!   a strict 64 MiB LRU byte budget and memory-savings accounting.
//! - **L-12**: [`LazyImageScheduler`], [`LazyImageEntry`], [`LazyLoadConfig`],
//!   [`LazyLoadAction`] — Chrome-aligned viewport-margin scheduler (1250px–2500px
//!   by connection type / save-data), above-the-fold priority ordering, and
//!   fast-scroll offscreen cancellation.
//! - **L-22 / L-23**: [`BfCacheStore`], [`BfCacheEntry`], [`BfCacheEligibility`],
//!   [`BfCacheBlockingReason`] — sub-millisecond back/forward page snapshot cache
//!   with Chrome-aligned eligibility rules (`Cache-Control: no-store`, `unload`,
//!   open WebSocket / WebRTC / IndexedDB locks) and LRU + TTL eviction.
//! - **L-24**: [`IdleCallbackScheduler`], [`IdleDeadline`], [`IdleTaskHandle`] —
//!   W3C-aligned `requestIdleCallback` frame-budget scheduler with 50ms slice
//!   cap, forced timeout execution, and clean budget-exhaustion yielding.
#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f32::consts::PI;
use std::fmt;
use std::time::Instant;

// ─────────────────────────────────────────────────────────────────────────────
// 1. Core Identifiers, Geometry, Affine Transforms & Color Utilities
// ─────────────────────────────────────────────────────────────────────────────

/// Unique identifier for a layout/paint box in the retained display list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BoxId(pub u64);

impl BoxId {
    /// Root document box identifier.
    pub const ROOT: Self = Self(0);

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for BoxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Box({})", self.0)
    }
}

/// Monotonically increasing revision counter for an individual box fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FragmentVersion(pub u64);

impl FragmentVersion {
    /// Initial version before any mutations.
    pub const INITIAL: Self = Self(0);

    /// Returns the next sequential version.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// Returns the raw numeric revision.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Monotonically increasing paint frame epoch for the retained display list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PaintEpoch(pub u64);

impl PaintEpoch {
    /// Initial epoch at display list creation.
    pub const INITIAL: Self = Self(0);

    /// Advances the paint epoch by one frame.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// Returns the raw epoch counter.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Deterministic 64-bit hash identifying an image resource (e.g., URL or content).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ImageHash(pub u64);

impl ImageHash {
    /// Computes a deterministic 64-bit FNV-1a hash from an image URL string.
    #[inline]
    pub fn from_url(url: &str) -> Self {
        Self::from_bytes(url.as_bytes())
    }

    /// Computes a deterministic 64-bit FNV-1a hash from arbitrary bytes.
    #[inline]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        let mut h = FNV_OFFSET;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        Self(h)
    }

    /// Returns the raw 64-bit hash value.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ImageHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "img:{:016x}", self.0)
    }
}

/// Axis-aligned 2D rectangle in CSS or device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    /// Empty zero-sized rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Constructs a new rectangle, clamping negative dimensions to zero.
    #[inline]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    /// Constructs a rectangle from opposite corner coordinates.
    #[inline]
    pub fn from_ltrb(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        let l = left.min(right);
        let t = top.min(bottom);
        let r = left.max(right);
        let b = top.max(bottom);
        Self {
            x: l,
            y: t,
            width: (r - l).max(0.0),
            height: (b - t).max(0.0),
        }
    }

    /// Right edge (`x + width`).
    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// Returns `true` when width or height is non-positive or non-finite.
    #[inline]
    pub fn is_empty(self) -> bool {
        !(self.width > 0.0 && self.height > 0.0 && self.x.is_finite() && self.y.is_finite())
    }

    /// Returns the area of the rectangle.
    #[inline]
    pub fn area(self) -> f32 {
        if self.is_empty() {
            0.0
        } else {
            self.width * self.height
        }
    }

    /// Returns the center `(cx, cy)` of the rectangle.
    #[inline]
    pub fn center(self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    /// Returns `true` if `(px, py)` lies within the half-open rectangle `[x, right) x [y, bottom)`.
    #[inline]
    pub fn contains_point(self, px: f32, py: f32) -> bool {
        !self.is_empty()
            && px >= self.x
            && px < self.right()
            && py >= self.y
            && py < self.bottom()
    }

    /// Returns `true` if `other` is completely contained inside `self`.
    #[inline]
    pub fn contains_rect(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// Returns `true` if the two rectangles have a non-empty overlap.
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    /// Computes the intersection rectangle, or `None` if disjoint.
    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        if !self.intersects(other) {
            return None;
        }
        let l = self.x.max(other.x);
        let t = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        if r > l && b > t {
            Some(Self::new(l, t, r - l, b - t))
        } else {
            None
        }
    }

    /// Computes the smallest rectangle enclosing both `self` and `other`.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let l = self.x.min(other.x);
        let t = self.y.min(other.y);
        let r = self.right().max(other.right());
        let b = self.bottom().max(other.bottom());
        Self::new(l, t, r - l, b - t)
    }

    /// Expands the rectangle outward by `(dx, dy)` on each side.
    #[inline]
    pub fn inflate(self, dx: f32, dy: f32) -> Self {
        Self::new(
            self.x - dx,
            self.y - dy,
            (self.width + dx * 2.0).max(0.0),
            (self.height + dy * 2.0).max(0.0),
        )
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    /// Scales the rectangle origin and size uniformly by `(sx, sy)`.
    #[inline]
    pub fn scale(self, sx: f32, sy: f32) -> Self {
        Self::new(self.x * sx, self.y * sy, self.width * sx, self.height * sy)
    }

    /// Computes the Euclidean distance between two axis-aligned rectangles
    /// (`0.0` when intersecting or touching).
    #[inline]
    pub fn distance_to(self, other: Self) -> f32 {
        let dx = if self.right() < other.x {
            other.x - self.right()
        } else if other.right() < self.x {
            self.x - other.right()
        } else {
            0.0
        };
        let dy = if self.bottom() < other.y {
            other.y - self.bottom()
        } else if other.bottom() < self.y {
            self.y - other.bottom()
        } else {
            0.0
        };
        (dx * dx + dy * dy).sqrt()
    }
}

/// 2D affine transformation matrix `[a, b, c, d, tx, ty]`:
/// `x' = a * x + c * y + tx`, `y' = b * x + d * y + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Affine2D {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2D {
    /// Identity 2D affine transform.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    /// Creates a pure translation matrix.
    #[inline]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx,
            ty,
        }
    }

    /// Creates a pure scale matrix.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Creates a rotation matrix for an angle in radians.
    #[inline]
    pub fn rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Creates a rotation matrix for an angle in degrees.
    #[inline]
    pub fn rotate_deg(degrees: f32) -> Self {
        Self::rotate(degrees * (PI / 180.0))
    }

    /// Composes `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn multiply(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            tx: self.a * rhs.tx + self.c * rhs.ty + self.tx,
            ty: self.b * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    /// Transforms a 2D point `(x, y)`.
    #[inline]
    pub fn transform_point(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    /// Computes the axis-aligned bounding box of a transformed rectangle.
    pub fn transform_rect(self, rect: RectF) -> RectF {
        if rect.is_empty() {
            return RectF::ZERO;
        }
        if self.is_identity() {
            return rect;
        }
        if self.is_translation_only() {
            return rect.translate(self.tx, self.ty);
        }
        let corners = [
            self.transform_point(rect.x, rect.y),
            self.transform_point(rect.right(), rect.y),
            self.transform_point(rect.right(), rect.bottom()),
            self.transform_point(rect.x, rect.bottom()),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (cx, cy) in corners {
            if cx < min_x {
                min_x = cx;
            }
            if cy < min_y {
                min_y = cy;
            }
            if cx > max_x {
                max_x = cx;
            }
            if cy > max_y {
                max_y = cy;
            }
        }
        RectF::from_ltrb(min_x, min_y, max_x, max_y)
    }

    /// Returns `true` if this matrix is equal to the identity matrix within epsilon.
    #[inline]
    pub fn is_identity(self) -> bool {
        const EPS: f32 = 1e-6;
        (self.a - 1.0).abs() <= EPS
            && self.b.abs() <= EPS
            && self.c.abs() <= EPS
            && (self.d - 1.0).abs() <= EPS
            && self.tx.abs() <= EPS
            && self.ty.abs() <= EPS
    }

    /// Returns `true` if this matrix has no rotation, scale, or skew.
    #[inline]
    pub fn is_translation_only(self) -> bool {
        const EPS: f32 = 1e-6;
        (self.a - 1.0).abs() <= EPS
            && self.b.abs() <= EPS
            && self.c.abs() <= EPS
            && (self.d - 1.0).abs() <= EPS
    }

    /// Determinant of the linear 2x2 sub-matrix.
    #[inline]
    pub fn determinant(self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    /// Computes the inverse affine matrix, or `None` if singular.
    pub fn inverse(self) -> Option<Self> {
        let det = self.determinant();
        if det.abs() < 1e-9 || !det.is_finite() {
            return None;
        }
        let inv_det = 1.0 / det;
        let a = self.d * inv_det;
        let b = -self.b * inv_det;
        let c = -self.c * inv_det;
        let d = self.a * inv_det;
        let tx = -(a * self.tx + c * self.ty);
        let ty = -(b * self.tx + d * self.ty);
        Some(Self { a, b, c, d, tx, ty })
    }
}

/// 8-bit per channel RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::new(0, 0, 0, 255);
    pub const WHITE: Self = Self::new(255, 255, 255, 255);

    /// Constructs a new RGBA color.
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Constructs an opaque RGB color (`a = 255`).
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Packs into a `0xRRGGBBAA` `u32`.
    #[inline]
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 24)
            | ((self.g as u32) << 16)
            | ((self.b as u32) << 8)
            | (self.a as u32)
    }

    /// Unpacks from a `0xRRGGBBAA` `u32`.
    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        Self {
            r: ((v >> 24) & 0xff) as u8,
            g: ((v >> 16) & 0xff) as u8,
            b: ((v >> 8) & 0xff) as u8,
            a: (v & 0xff) as u8,
        }
    }

    /// Returns `true` if alpha is 255.
    #[inline]
    pub const fn is_opaque(self) -> bool {
        self.a == 255
    }

    /// Returns `true` if alpha is 0.
    #[inline]
    pub const fn is_transparent(self) -> bool {
        self.a == 0
    }
}

/// Per-corner border radii in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CornerRadii {
    /// Zero border radius on all corners.
    pub const ZERO: Self = Self {
        top_left: 0.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };

    /// Uniform radius on all four corners.
    #[inline]
    pub fn uniform(radius: f32) -> Self {
        let r = radius.max(0.0);
        Self {
            top_left: r,
            top_right: r,
            bottom_right: r,
            bottom_left: r,
        }
    }

    /// Returns `true` if all four corner radii are zero.
    #[inline]
    pub fn is_zero(self) -> bool {
        self.top_left <= 0.0
            && self.top_right <= 0.0
            && self.bottom_right <= 0.0
            && self.bottom_left <= 0.0
    }
}

/// Four-sided edge widths (border, padding, or margin).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeInsets {
    /// Zero insets on all sides.
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Uniform width on all four edges.
    #[inline]
    pub fn uniform(w: f32) -> Self {
        let v = w.max(0.0);
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Returns `true` if all four widths are zero.
    #[inline]
    pub fn is_zero(self) -> bool {
        self.top <= 0.0 && self.right <= 0.0 && self.bottom <= 0.0 && self.left <= 0.0
    }
}

/// CSS `mix-blend-mode` subset supported by retained fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    PlusLighter,
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. L-18: Retained Per-Box Display List
// ─────────────────────────────────────────────────────────────────────────────

/// Error returned by retained display-list mutation operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetainedDlError {
    /// Target `BoxId` does not exist in the retained display list.
    UnknownBox(BoxId),
    /// Opacity value was NaN or infinite.
    InvalidOpacity,
    /// Transform contained non-finite matrix entries.
    InvalidTransform,
}

impl fmt::Display for RetainedDlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBox(id) => write!(f, "unknown box in retained display list: {id}"),
            Self::InvalidOpacity => write!(f, "opacity must be finite"),
            Self::InvalidTransform => write!(f, "affine transform entries must be finite"),
        }
    }
}

impl std::error::Error for RetainedDlError {}

/// Individual paint command stored inside a [`BoxPaintFragment`].
#[derive(Debug, Clone, PartialEq)]
pub enum PaintCommand {
    /// Fills an axis-aligned rectangle with a solid RGBA color.
    FillRect { rect: RectF, color: ColorRgba },
    /// Fills a rounded rectangle with per-corner radii.
    FillRoundedRect {
        rect: RectF,
        radii: CornerRadii,
        color: ColorRgba,
    },
    /// Strokes a rectangular or rounded border.
    StrokeBorder {
        rect: RectF,
        widths: EdgeInsets,
        radii: CornerRadii,
        color: ColorRgba,
    },
    /// Renders a shaped text run.
    DrawText {
        origin_x: f32,
        origin_y: f32,
        bounds: RectF,
        text: String,
        color: ColorRgba,
        font_size: f32,
        font_weight: u16,
        italic: bool,
        underline: bool,
        letter_spacing: f32,
    },
    /// Draws a raster image referenced by its [`ImageHash`].
    DrawImage {
        dest: RectF,
        src_rect: Option<RectF>,
        image_hash: ImageHash,
        natural_width: u32,
        natural_height: u32,
        opacity: f32,
        pixelated: bool,
    },
    /// Fills a rectangle with a linear gradient.
    LinearGradient {
        rect: RectF,
        angle_deg: f32,
        stops: Vec<(f32, ColorRgba)>,
    },
    /// Renders an outer or inset box shadow.
    BoxShadow {
        rect: RectF,
        radii: CornerRadii,
        offset_x: f32,
        offset_y: f32,
        blur_radius: f32,
        spread_radius: f32,
        color: ColorRgba,
        inset: bool,
    },
    /// Pushes a rectangular or rounded clip region.
    PushClip { rect: RectF, radii: CornerRadii },
    /// Pops the most recent clip region.
    PopClip,
    /// Pushes a group opacity multiplier (`0.0..=1.0`).
    PushOpacity { opacity: f32 },
    /// Pops the most recent opacity group.
    PopOpacity,
    /// Pushes a 2D affine transform onto the transform stack.
    PushTransform { transform: Affine2D },
    /// Pops the most recent affine transform.
    PopTransform,
    /// Pushes a blend mode onto the compositing stack.
    PushBlendMode { mode: BlendMode },
    /// Pops the most recent blend mode.
    PopBlendMode,
}

impl PaintCommand {
    /// Returns the visual bounding rectangle of a drawing command, or `None` for
    /// stack-only state commands (`Push*`/`Pop*`).
    pub fn visual_bounds(&self) -> Option<RectF> {
        match self {
            Self::FillRect { rect, .. }
            | Self::FillRoundedRect { rect, .. }
            | Self::StrokeBorder { rect, .. }
            | Self::LinearGradient { rect, .. } => Some(*rect),
            Self::DrawText { bounds, .. } => Some(*bounds),
            Self::DrawImage { dest, .. } => Some(*dest),
            Self::BoxShadow {
                rect,
                offset_x,
                offset_y,
                blur_radius,
                spread_radius,
                inset,
                ..
            } => {
                if *inset {
                    Some(*rect)
                } else {
                    let expand = blur_radius.max(0.0) * 3.0 + spread_radius.max(0.0);
                    Some(rect.translate(*offset_x, *offset_y).inflate(expand, expand))
                }
            }
            Self::PushClip { .. }
            | Self::PopClip
            | Self::PushOpacity { .. }
            | Self::PopOpacity
            | Self::PushTransform { .. }
            | Self::PopTransform
            | Self::PushBlendMode { .. }
            | Self::PopBlendMode => None,
        }
    }

    /// Estimates heap + inline memory footprint of this command in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::DrawText { text, .. } => base + text.capacity(),
            Self::LinearGradient { stops, .. } => {
                base + stops.capacity() * std::mem::size_of::<(f32, ColorRgba)>()
            }
            _ => base,
        }
    }

    /// Returns `true` if this command emits visible pixels.
    #[inline]
    pub fn is_draw_op(&self) -> bool {
        self.visual_bounds().is_some()
    }

    /// Feeds this command's deterministic structural data into an FNV-1a hasher state.
    fn feed_hash(&self, state: &mut u64) {
        #[inline]
        fn mix(state: &mut u64, v: u64) {
            const PRIME: u64 = 0x0100_0000_01b3;
            *state ^= v;
            *state = state.wrapping_mul(PRIME);
        }
        #[inline]
        fn mix_f32(state: &mut u64, v: f32) {
            mix(state, u64::from(v.to_bits()));
        }
        #[inline]
        fn mix_rect(state: &mut u64, r: RectF) {
            mix_f32(state, r.x);
            mix_f32(state, r.y);
            mix_f32(state, r.width);
            mix_f32(state, r.height);
        }
        match self {
            Self::FillRect { rect, color } => {
                mix(state, 1);
                mix_rect(state, *rect);
                mix(state, u64::from(color.to_u32()));
            }
            Self::FillRoundedRect { rect, radii, color } => {
                mix(state, 2);
                mix_rect(state, *rect);
                mix_f32(state, radii.top_left);
                mix_f32(state, radii.top_right);
                mix_f32(state, radii.bottom_right);
                mix_f32(state, radii.bottom_left);
                mix(state, u64::from(color.to_u32()));
            }
            Self::StrokeBorder {
                rect,
                widths,
                radii,
                color,
            } => {
                mix(state, 3);
                mix_rect(state, *rect);
                mix_f32(state, widths.top);
                mix_f32(state, widths.right);
                mix_f32(state, widths.bottom);
                mix_f32(state, widths.left);
                mix_f32(state, radii.top_left);
                mix(state, u64::from(color.to_u32()));
            }
            Self::DrawText {
                origin_x,
                origin_y,
                bounds,
                text,
                color,
                font_size,
                font_weight,
                italic,
                underline,
                letter_spacing,
            } => {
                mix(state, 4);
                mix_f32(state, *origin_x);
                mix_f32(state, *origin_y);
                mix_rect(state, *bounds);
                for &b in text.as_bytes() {
                    mix(state, u64::from(b));
                }
                mix(state, u64::from(color.to_u32()));
                mix_f32(state, *font_size);
                mix(state, u64::from(*font_weight));
                mix(state, u64::from(*italic));
                mix(state, u64::from(*underline));
                mix_f32(state, *letter_spacing);
            }
            Self::DrawImage {
                dest,
                src_rect,
                image_hash,
                natural_width,
                natural_height,
                opacity,
                pixelated,
            } => {
                mix(state, 5);
                mix_rect(state, *dest);
                if let Some(sr) = src_rect {
                    mix(state, 1);
                    mix_rect(state, *sr);
                } else {
                    mix(state, 0);
                }
                mix(state, image_hash.raw());
                mix(state, u64::from(*natural_width));
                mix(state, u64::from(*natural_height));
                mix_f32(state, *opacity);
                mix(state, u64::from(*pixelated));
            }
            Self::LinearGradient {
                rect,
                angle_deg,
                stops,
            } => {
                mix(state, 6);
                mix_rect(state, *rect);
                mix_f32(state, *angle_deg);
                for &(pos, col) in stops {
                    mix_f32(state, pos);
                    mix(state, u64::from(col.to_u32()));
                }
            }
            Self::BoxShadow {
                rect,
                radii,
                offset_x,
                offset_y,
                blur_radius,
                spread_radius,
                color,
                inset,
            } => {
                mix(state, 7);
                mix_rect(state, *rect);
                mix_f32(state, radii.top_left);
                mix_f32(state, *offset_x);
                mix_f32(state, *offset_y);
                mix_f32(state, *blur_radius);
                mix_f32(state, *spread_radius);
                mix(state, u64::from(color.to_u32()));
                mix(state, u64::from(*inset));
            }
            Self::PushClip { rect, radii } => {
                mix(state, 8);
                mix_rect(state, *rect);
                mix_f32(state, radii.top_left);
            }
            Self::PopClip => mix(state, 9),
            Self::PushOpacity { opacity } => {
                mix(state, 10);
                mix_f32(state, *opacity);
            }
            Self::PopOpacity => mix(state, 11),
            Self::PushTransform { transform } => {
                mix(state, 12);
                mix_f32(state, transform.a);
                mix_f32(state, transform.b);
                mix_f32(state, transform.c);
                mix_f32(state, transform.d);
                mix_f32(state, transform.tx);
                mix_f32(state, transform.ty);
            }
            Self::PopTransform => mix(state, 13),
            Self::PushBlendMode { mode } => {
                mix(state, 14);
                mix(state, *mode as u64);
            }
            Self::PopBlendMode => mix(state, 15),
        }
    }
}

/// Wrapper properties applied to a [`BoxPaintFragment`] that can often be
/// patched in-place without rebuilding the box's inner paint commands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxPaintProperties {
    pub opacity: f32,
    pub transform: Affine2D,
    pub clip_rect: Option<RectF>,
    pub clip_radii: CornerRadii,
    pub z_index: i32,
    pub blend_mode: BlendMode,
    pub visible: bool,
}

impl Default for BoxPaintProperties {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            transform: Affine2D::IDENTITY,
            clip_rect: None,
            clip_radii: CornerRadii::ZERO,
            z_index: 0,
            blend_mode: BlendMode::Normal,
            visible: true,
        }
    }
}

impl BoxPaintProperties {
    /// Classifies how `self` differs from `other` so the display list can choose
    /// an `O(1)` property patch instead of a full fragment rebuild.
    pub fn classify_diff(&self, other: &Self) -> PropertyPatchKind {
        if self.clip_rect != other.clip_rect
            || self.clip_radii != other.clip_radii
            || self.z_index != other.z_index
            || self.blend_mode != other.blend_mode
            || self.visible != other.visible
        {
            return PropertyPatchKind::FullRebuildRequired;
        }
        let op_changed = (self.opacity - other.opacity).abs() > 1e-6;
        let tf_changed = self.transform != other.transform;
        match (op_changed, tf_changed) {
            (false, false) => PropertyPatchKind::None,
            (true, false) => PropertyPatchKind::OpacityOnly,
            (false, true) => PropertyPatchKind::TransformOnly,
            (true, true) => PropertyPatchKind::OpacityAndTransform,
        }
    }
}

/// Classification of a property change on a retained box fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyPatchKind {
    /// No observable property change.
    None,
    /// Only opacity changed — patch wrapper in-place.
    OpacityOnly,
    /// Only affine transform changed — patch wrapper in-place.
    TransformOnly,
    /// Both opacity and transform changed — patch both wrappers in-place.
    OpacityAndTransform,
    /// Structural wrapper change (clip, blend mode, z-index, visibility).
    FullRebuildRequired,
}

/// Reason why a box fragment was marked dirty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirtyReason {
    /// Inner paint content (text, background, border, image) changed.
    ContentChanged,
    /// Box layout geometry changed.
    LayoutMoved,
    /// Style affecting paint commands changed.
    StyleChanged,
    /// Only opacity was patched.
    OpacityPatched,
    /// Only transform was patched.
    TransformPatched,
    /// Clip region or visibility changed.
    ClipChanged,
    /// Newly inserted box.
    Inserted,
    /// Removed box.
    Removed,
    /// Paint order / z-index changed.
    ZOrderChanged,
}

/// Tracks which boxes need fragment rebuilds, property patches, or removal
/// between frames in `O(dirty)`.
#[derive(Debug, Clone, Default)]
pub struct DirtyFragmentTracker {
    dirty_rebuilds: HashMap<BoxId, DirtyReason>,
    patched_boxes: HashSet<BoxId>,
    inserted_boxes: Vec<BoxId>,
    removed_boxes: Vec<BoxId>,
    damage_rects: Vec<RectF>,
    order_dirty: bool,
}

impl DirtyFragmentTracker {
    /// Creates an empty dirty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks `box_id` as requiring a fragment rebuild.
    pub fn mark_dirty(&mut self, box_id: BoxId, reason: DirtyReason) {
        self.dirty_rebuilds.insert(box_id, reason);
    }

    /// Records that `box_id` received an in-place property patch.
    pub fn record_property_patch(&mut self, box_id: BoxId, old_bounds: RectF, new_bounds: RectF) {
        self.patched_boxes.insert(box_id);
        if !old_bounds.is_empty() {
            self.damage_rects.push(old_bounds);
        }
        if !new_bounds.is_empty() && new_bounds != old_bounds {
            self.damage_rects.push(new_bounds);
        }
    }

    /// Records a newly inserted box and its visual damage.
    pub fn record_inserted(&mut self, box_id: BoxId, bounds: RectF) {
        self.inserted_boxes.push(box_id);
        if !bounds.is_empty() {
            self.damage_rects.push(bounds);
        }
    }

    /// Records a removed box and its prior visual bounds as damage.
    pub fn record_removed(&mut self, box_id: BoxId, prior_bounds: RectF) {
        self.dirty_rebuilds.remove(&box_id);
        self.patched_boxes.remove(&box_id);
        self.removed_boxes.push(box_id);
        if !prior_bounds.is_empty() {
            self.damage_rects.push(prior_bounds);
        }
    }

    /// Marks the global paint order as dirty.
    pub fn mark_order_dirty(&mut self) {
        self.order_dirty = true;
    }

    /// Adds an explicit damage rectangle.
    pub fn add_damage_rect(&mut self, rect: RectF) {
        if !rect.is_empty() {
            self.damage_rects.push(rect);
        }
    }

    /// Returns `true` if `box_id` is currently scheduled for a fragment rebuild.
    #[inline]
    pub fn is_dirty(&self, box_id: BoxId) -> bool {
        self.dirty_rebuilds.contains_key(&box_id)
    }

    /// Returns `true` if no rebuilds, patches, insertions, removals, or order changes are pending.
    #[inline]
    pub fn is_clean(&self) -> bool {
        self.dirty_rebuilds.is_empty()
            && self.patched_boxes.is_empty()
            && self.inserted_boxes.is_empty()
            && self.removed_boxes.is_empty()
            && !self.order_dirty
    }

    /// Number of boxes currently marked for fragment rebuild.
    #[inline]
    pub fn dirty_count(&self) -> usize {
        self.dirty_rebuilds.len()
    }

    /// Number of boxes patched in-place since the last commit.
    #[inline]
    pub fn patched_count(&self) -> usize {
        self.patched_boxes.len()
    }

    /// Computes the bounding union of all accumulated damage rectangles.
    pub fn total_damage_bounds(&self) -> Option<RectF> {
        let mut acc: Option<RectF> = None;
        for &r in &self.damage_rects {
            if r.is_empty() {
                continue;
            }
            acc = Some(match acc {
                Some(prev) => prev.union(r),
                None => r,
            });
        }
        acc
    }

    /// Clears all pending dirty state after a display-list commit.
    pub fn clear(&mut self) {
        self.dirty_rebuilds.clear();
        self.patched_boxes.clear();
        self.inserted_boxes.clear();
        self.removed_boxes.clear();
        self.damage_rects.clear();
        self.order_dirty = false;
    }
}

/// Retained paint fragment owned by a single [`BoxId`].
#[derive(Debug, Clone, PartialEq)]
pub struct BoxPaintFragment {
    pub box_id: BoxId,
    pub parent_id: Option<BoxId>,
    pub paint_order_index: usize,
    pub local_bounds: RectF,
    pub world_bounds: RectF,
    pub properties: BoxPaintProperties,
    pub commands: Vec<PaintCommand>,
    pub version: FragmentVersion,
    pub last_rebuilt_epoch: PaintEpoch,
    pub last_patched_epoch: PaintEpoch,
    pub content_hash: u64,
}

impl BoxPaintFragment {
    /// Creates a new retained fragment for `box_id`.
    pub fn new(
        box_id: BoxId,
        parent_id: Option<BoxId>,
        local_bounds: RectF,
        properties: BoxPaintProperties,
        commands: Vec<PaintCommand>,
    ) -> Self {
        let computed_local = if local_bounds.is_empty() {
            Self::compute_commands_bounds(&commands)
        } else {
            local_bounds
        };
        let world_bounds = Self::compute_world_bounds(computed_local, &properties);
        let content_hash = Self::hash_commands(&commands);
        Self {
            box_id,
            parent_id,
            paint_order_index: 0,
            local_bounds: computed_local,
            world_bounds,
            properties,
            commands,
            version: FragmentVersion::INITIAL,
            last_rebuilt_epoch: PaintEpoch::INITIAL,
            last_patched_epoch: PaintEpoch::INITIAL,
            content_hash,
        }
    }

    /// Computes the union of visual bounds across a slice of paint commands.
    pub fn compute_commands_bounds(commands: &[PaintCommand]) -> RectF {
        let mut bounds = RectF::ZERO;
        for cmd in commands {
            if let Some(r) = cmd.visual_bounds() {
                bounds = bounds.union(r);
            }
        }
        bounds
    }

    /// Computes world-space visual bounds after applying transform and clip.
    pub fn compute_world_bounds(local: RectF, props: &BoxPaintProperties) -> RectF {
        if !props.visible || local.is_empty() {
            return RectF::ZERO;
        }
        let transformed = props.transform.transform_rect(local);
        if let Some(clip) = props.clip_rect {
            transformed.intersection(clip).unwrap_or(RectF::ZERO)
        } else {
            transformed
        }
    }

    /// Computes a deterministic structural hash of `commands`.
    pub fn hash_commands(commands: &[PaintCommand]) -> u64 {
        let mut state: u64 = 0xcbf2_9ce4_8422_2325;
        for cmd in commands {
            cmd.feed_hash(&mut state);
        }
        state
    }

    /// Recomputes `world_bounds` after a property update.
    #[inline]
    pub fn recompute_world_bounds(&mut self) {
        self.world_bounds = Self::compute_world_bounds(self.local_bounds, &self.properties);
    }

    /// Returns the number of inner paint commands owned by this fragment.
    #[inline]
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    /// Estimates total memory footprint of this fragment in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>();
        for cmd in &self.commands {
            total += cmd.estimated_bytes();
        }
        total
    }

    /// Emits the wrapped command stream for this box into `out`, returning the
    /// exact relative offsets of the opacity and transform wrapper commands
    /// (so they can be patched in-place in `O(1)`).
    fn emit_wrapped(&self, out: &mut Vec<PaintCommand>) -> (Option<usize>, Option<usize>) {
        if !self.properties.visible || self.commands.is_empty() {
            return (None, None);
        }
        let start = out.len();
        let has_clip = self.properties.clip_rect.is_some();
        let has_blend = self.properties.blend_mode != BlendMode::Normal;

        if let Some(clip_rect) = self.properties.clip_rect {
            out.push(PaintCommand::PushClip {
                rect: clip_rect,
                radii: self.properties.clip_radii,
            });
        }
        if has_blend {
            out.push(PaintCommand::PushBlendMode {
                mode: self.properties.blend_mode,
            });
        }

        // Always emit PushTransform and PushOpacity slots when a fragment has
        // commands so future opacity/transform animations can patch in-place
        // in O(1) without shifting the flat command buffer.
        let transform_rel = out.len() - start;
        out.push(PaintCommand::PushTransform {
            transform: self.properties.transform,
        });

        let opacity_rel = out.len() - start;
        out.push(PaintCommand::PushOpacity {
            opacity: self.properties.opacity,
        });

        out.extend(self.commands.iter().cloned());

        out.push(PaintCommand::PopOpacity);
        out.push(PaintCommand::PopTransform);
        if has_blend {
            out.push(PaintCommand::PopBlendMode);
        }
        if has_clip {
            out.push(PaintCommand::PopClip);
        }

        (Some(opacity_rel), Some(transform_rel))
    }
}

/// Slice metadata for a box's emitted commands inside [`RetainedDisplayList`]'s
/// flattened command buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FlatCommandRange {
    start: usize,
    len: usize,
    /// Offset from `start` to `PaintCommand::PushOpacity`, if emitted.
    opacity_offset: Option<usize>,
    /// Offset from `start` to `PaintCommand::PushTransform`, if emitted.
    transform_offset: Option<usize>,
}

/// Summary of an incremental update pass on a [`RetainedDisplayList`].
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayListDiff {
    pub epoch: PaintEpoch,
    pub rebuilt_boxes: Vec<BoxId>,
    pub patched_boxes: Vec<BoxId>,
    pub inserted_boxes: Vec<BoxId>,
    pub removed_boxes: Vec<BoxId>,
    pub clean_boxes_skipped: usize,
    pub damage_rects: Vec<RectF>,
    pub total_damage_bounds: Option<RectF>,
    pub spliced_command_delta: isize,
}

impl DisplayListDiff {
    /// Returns `true` if nothing changed during this commit.
    #[inline]
    pub fn is_no_op(&self) -> bool {
        self.rebuilt_boxes.is_empty()
            && self.patched_boxes.is_empty()
            && self.inserted_boxes.is_empty()
            && self.removed_boxes.is_empty()
    }

    /// Total number of boxes touched (rebuilt + patched + inserted + removed).
    #[inline]
    pub fn touched_box_count(&self) -> usize {
        self.rebuilt_boxes.len()
            + self.patched_boxes.len()
            + self.inserted_boxes.len()
            + self.removed_boxes.len()
    }

    /// Fraction of existing boxes that were skipped without rebuilding (`0.0..=1.0`).
    pub fn reuse_ratio(&self) -> f64 {
        let total = self.clean_boxes_skipped + self.rebuilt_boxes.len();
        if total == 0 {
            1.0
        } else {
            self.clean_boxes_skipped as f64 / total as f64
        }
    }
}

/// Diagnostic counters for a [`RetainedDisplayList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetainedDisplayListStats {
    pub total_boxes: usize,
    pub total_flat_commands: usize,
    pub total_estimated_bytes: usize,
    pub cumulative_rebuilds: u64,
    pub cumulative_property_patches: u64,
    pub cumulative_clean_skips: u64,
    pub current_epoch: PaintEpoch,
}

/// Deep, self-contained snapshot of a [`RetainedDisplayList`] suitable for
/// instant restoration from [`BfCacheStore`] (`L-22`).
#[derive(Debug, Clone, PartialEq)]
pub struct RetainedDisplayListSnapshot {
    pub epoch: PaintEpoch,
    pub next_version: u64,
    pub paint_order: Vec<BoxId>,
    pub fragments: Vec<BoxPaintFragment>,
    pub flat_commands: Vec<PaintCommand>,
    pub estimated_bytes: usize,
}

/// Per-box retained display list (`L-18`) that maintains paint-order chunks
/// and splices only dirty boxes in `O(dirty)` without re-walking clean subtrees.
#[derive(Debug, Clone)]
pub struct RetainedDisplayList {
    fragments: HashMap<BoxId, BoxPaintFragment>,
    paint_order: Vec<BoxId>,
    flat_commands: Vec<PaintCommand>,
    flat_ranges: HashMap<BoxId, FlatCommandRange>,
    tracker: DirtyFragmentTracker,
    epoch: PaintEpoch,
    next_version: u64,
    cumulative_rebuilds: u64,
    cumulative_property_patches: u64,
    cumulative_clean_skips: u64,
}

impl Default for RetainedDisplayList {
    fn default() -> Self {
        Self::new()
    }
}

impl RetainedDisplayList {
    /// Creates an empty retained display list.
    pub fn new() -> Self {
        Self {
            fragments: HashMap::new(),
            paint_order: Vec::new(),
            flat_commands: Vec::new(),
            flat_ranges: HashMap::new(),
            tracker: DirtyFragmentTracker::new(),
            epoch: PaintEpoch::INITIAL,
            next_version: 1,
            cumulative_rebuilds: 0,
            cumulative_property_patches: 0,
            cumulative_clean_skips: 0,
        }
    }

    /// Creates a retained display list with pre-allocated box capacity.
    pub fn with_capacity(box_capacity: usize) -> Self {
        Self {
            fragments: HashMap::with_capacity(box_capacity),
            paint_order: Vec::with_capacity(box_capacity),
            flat_commands: Vec::with_capacity(box_capacity * 6),
            flat_ranges: HashMap::with_capacity(box_capacity),
            tracker: DirtyFragmentTracker::new(),
            epoch: PaintEpoch::INITIAL,
            next_version: 1,
            cumulative_rebuilds: 0,
            cumulative_property_patches: 0,
            cumulative_clean_skips: 0,
        }
    }

    /// Current paint epoch.
    #[inline]
    pub fn epoch(&self) -> PaintEpoch {
        self.epoch
    }

    /// Number of retained box fragments.
    #[inline]
    pub fn box_count(&self) -> usize {
        self.fragments.len()
    }

    /// Read-only access to the flattened, paint-ordered command stream.
    #[inline]
    pub fn flat_commands(&self) -> &[PaintCommand] {
        &self.flat_commands
    }

    /// Read-only access to the current paint order.
    #[inline]
    pub fn paint_order(&self) -> &[BoxId] {
        &self.paint_order
    }

    /// Read-only access to the dirty fragment tracker.
    #[inline]
    pub fn tracker(&self) -> &DirtyFragmentTracker {
        &self.tracker
    }

    /// Retrieves a retained fragment by `BoxId`.
    #[inline]
    pub fn fragment(&self, box_id: BoxId) -> Option<&BoxPaintFragment> {
        self.fragments.get(&box_id)
    }

    /// Returns the flattened command slice belonging to `box_id`.
    pub fn flat_commands_for_box(&self, box_id: BoxId) -> Option<&[PaintCommand]> {
        let range = self.flat_ranges.get(&box_id)?;
        self.flat_commands.get(range.start..range.start + range.len)
    }

    /// Inserts or replaces a box fragment at the end of the paint order and
    /// immediately appends its wrapped commands to the retained flat buffer.
    pub fn insert_box(&mut self, mut fragment: BoxPaintFragment) {
        let box_id = fragment.box_id;
        if self.fragments.contains_key(&box_id) {
            let _ = self.remove_box(box_id);
        }
        let order_idx = self.paint_order.len();
        fragment.paint_order_index = order_idx;
        fragment.version = FragmentVersion(self.next_version);
        self.next_version = self.next_version.wrapping_add(1);
        fragment.last_rebuilt_epoch = self.epoch;

        let start = self.flat_commands.len();
        let (opacity_offset, transform_offset) = fragment.emit_wrapped(&mut self.flat_commands);
        let len = self.flat_commands.len() - start;

        let bounds = fragment.world_bounds;
        self.paint_order.push(box_id);
        self.flat_ranges.insert(
            box_id,
            FlatCommandRange {
                start,
                len,
                opacity_offset,
                transform_offset,
            },
        );
        self.fragments.insert(box_id, fragment);
        self.tracker.record_inserted(box_id, bounds);
    }

    /// Removes a box fragment and splices its command range out of the flat buffer.
    pub fn remove_box(&mut self, box_id: BoxId) -> Option<BoxPaintFragment> {
        let removed = self.fragments.remove(&box_id)?;
        let order_idx = removed.paint_order_index;
        if order_idx < self.paint_order.len() && self.paint_order[order_idx] == box_id {
            self.paint_order.remove(order_idx);
        } else if let Some(pos) = self.paint_order.iter().position(|&id| id == box_id) {
            self.paint_order.remove(pos);
        }

        if let Some(range) = self.flat_ranges.remove(&box_id) {
            if range.len > 0 {
                self.flat_commands.drain(range.start..range.start + range.len);
                let delta = -(range.len as isize);
                self.shift_ranges_after(order_idx, delta);
            }
        }
        self.reindex_paint_order_from(order_idx);
        self.tracker.record_removed(box_id, removed.world_bounds);
        Some(removed)
    }

    /// Marks `box_id` as dirty so the next [`Self::apply_dirty_updates`] call
    /// rebuilds only its fragment.
    pub fn mark_dirty(&mut self, box_id: BoxId, reason: DirtyReason) -> bool {
        if !self.fragments.contains_key(&box_id) {
            return false;
        }
        self.tracker.mark_dirty(box_id, reason);
        true
    }

    /// Updates a box's opacity in-place in `O(1)` without rebuilding its
    /// fragment or shifting any other box's commands.
    pub fn patch_opacity(&mut self, box_id: BoxId, opacity: f32) -> Result<bool, RetainedDlError> {
        if !opacity.is_finite() {
            return Err(RetainedDlError::InvalidOpacity);
        }
        let clamped = opacity.clamp(0.0, 1.0);
        let frag = self
            .fragments
            .get_mut(&box_id)
            .ok_or(RetainedDlError::UnknownBox(box_id))?;

        if (frag.properties.opacity - clamped).abs() <= 1e-6 {
            return Ok(false);
        }

        let old_bounds = frag.world_bounds;
        frag.properties.opacity = clamped;
        frag.version = FragmentVersion(self.next_version);
        self.next_version = self.next_version.wrapping_add(1);
        frag.last_patched_epoch = self.epoch;
        let new_bounds = frag.world_bounds;

        if let Some(range) = self.flat_ranges.get(&box_id) {
            if let Some(rel) = range.opacity_offset {
                let idx = range.start + rel;
                if let Some(PaintCommand::PushOpacity { opacity: slot }) =
                    self.flat_commands.get_mut(idx)
                {
                    *slot = clamped;
                }
            }
        }

        self.cumulative_property_patches += 1;
        self.tracker
            .record_property_patch(box_id, old_bounds, new_bounds);
        Ok(true)
    }

    /// Updates a box's 2D affine transform in-place in `O(1)` without rebuilding
    /// its fragment or shifting any other box's commands.
    pub fn patch_transform(
        &mut self,
        box_id: BoxId,
        transform: Affine2D,
    ) -> Result<bool, RetainedDlError> {
        if !(transform.a.is_finite()
            && transform.b.is_finite()
            && transform.c.is_finite()
            && transform.d.is_finite()
            && transform.tx.is_finite()
            && transform.ty.is_finite())
        {
            return Err(RetainedDlError::InvalidTransform);
        }
        let frag = self
            .fragments
            .get_mut(&box_id)
            .ok_or(RetainedDlError::UnknownBox(box_id))?;

        if frag.properties.transform == transform {
            return Ok(false);
        }

        let old_bounds = frag.world_bounds;
        frag.properties.transform = transform;
        frag.recompute_world_bounds();
        frag.version = FragmentVersion(self.next_version);
        self.next_version = self.next_version.wrapping_add(1);
        frag.last_patched_epoch = self.epoch;
        let new_bounds = frag.world_bounds;

        if let Some(range) = self.flat_ranges.get(&box_id) {
            if let Some(rel) = range.transform_offset {
                let idx = range.start + rel;
                if let Some(PaintCommand::PushTransform { transform: slot }) =
                    self.flat_commands.get_mut(idx)
                {
                    *slot = transform;
                }
            }
        }

        self.cumulative_property_patches += 1;
        self.tracker
            .record_property_patch(box_id, old_bounds, new_bounds);
        Ok(true)
    }

    /// Updates paint order to `new_order` (must contain the exact set of active boxes)
    /// and rebuilds the flat command buffer in the new order.
    pub fn set_paint_order(&mut self, new_order: Vec<BoxId>) -> bool {
        if new_order.len() != self.fragments.len() {
            return false;
        }
        let mut seen = HashSet::with_capacity(new_order.len());
        for &id in &new_order {
            if !self.fragments.contains_key(&id) || !seen.insert(id) {
                return false;
            }
        }
        self.paint_order = new_order;
        self.rebuild_flat_buffer_from_fragments();
        self.tracker.mark_order_dirty();
        true
    }

    /// Incrementally rebuilds ONLY boxes currently marked dirty in the tracker,
    /// splicing their updated command ranges into the retained flat list while
    /// skipping all clean boxes (`O(dirty)` callback invocations).
    pub fn apply_dirty_updates<F>(&mut self, mut rebuild_fn: F) -> DisplayListDiff
    where
        F: FnMut(BoxId) -> Option<(RectF, BoxPaintProperties, Vec<PaintCommand>)>,
    {
        self.epoch = self.epoch.next();
        let current_epoch = self.epoch;

        // Collect dirty boxes sorted by paint_order_index so splicing is deterministic.
        let mut dirty_list: Vec<(usize, BoxId)> = self
            .tracker
            .dirty_rebuilds
            .keys()
            .filter_map(|&id| self.fragments.get(&id).map(|f| (f.paint_order_index, id)))
            .collect();
        dirty_list.sort_unstable_by_key(|&(idx, _)| idx);

        let total_existing = self.fragments.len();
        let mut rebuilt_boxes = Vec::with_capacity(dirty_list.len());
        let mut command_delta: isize = 0;
        let mut new_chunk = Vec::new();

        for (order_idx, box_id) in dirty_list {
            let Some((new_local_bounds, new_props, new_commands)) = rebuild_fn(box_id) else {
                continue;
            };

            let old_world = self
                .fragments
                .get(&box_id)
                .map(|f| f.world_bounds)
                .unwrap_or(RectF::ZERO);

            let effective_local = if new_local_bounds.is_empty() {
                BoxPaintFragment::compute_commands_bounds(&new_commands)
            } else {
                new_local_bounds
            };
            let new_world = BoxPaintFragment::compute_world_bounds(effective_local, &new_props);
            let new_hash = BoxPaintFragment::hash_commands(&new_commands);

            if let Some(frag) = self.fragments.get_mut(&box_id) {
                frag.local_bounds = effective_local;
                frag.world_bounds = new_world;
                frag.properties = new_props;
                frag.commands = new_commands;
                frag.content_hash = new_hash;
                frag.version = FragmentVersion(self.next_version);
                self.next_version = self.next_version.wrapping_add(1);
                frag.last_rebuilt_epoch = current_epoch;

                new_chunk.clear();
                let (opacity_offset, transform_offset) = frag.emit_wrapped(&mut new_chunk);
                let new_len = new_chunk.len();

                if let Some(old_range) = self.flat_ranges.get(&box_id).copied() {
                    let delta = new_len as isize - old_range.len as isize;
                    self.flat_commands.splice(
                        old_range.start..old_range.start + old_range.len,
                        new_chunk.drain(..),
                    );
                    self.flat_ranges.insert(
                        box_id,
                        FlatCommandRange {
                            start: old_range.start,
                            len: new_len,
                            opacity_offset,
                            transform_offset,
                        },
                    );
                    if delta != 0 {
                        self.shift_ranges_after(order_idx + 1, delta);
                        command_delta += delta;
                    }
                }
            }

            self.tracker.add_damage_rect(old_world);
            self.tracker.add_damage_rect(new_world);
            rebuilt_boxes.push(box_id);
        }

        let clean_boxes_skipped = total_existing.saturating_sub(rebuilt_boxes.len());
        self.cumulative_rebuilds += rebuilt_boxes.len() as u64;
        self.cumulative_clean_skips += clean_boxes_skipped as u64;

        let mut patched_boxes: Vec<BoxId> = self.tracker.patched_boxes.iter().copied().collect();
        patched_boxes.sort_unstable();
        let inserted_boxes = std::mem::take(&mut self.tracker.inserted_boxes);
        let removed_boxes = std::mem::take(&mut self.tracker.removed_boxes);
        let damage_rects = std::mem::take(&mut self.tracker.damage_rects);
        let total_damage_bounds = damage_rects
            .iter()
            .copied()
            .filter(|r| !r.is_empty())
            .reduce(|acc, r| acc.union(r));

        self.tracker.clear();

        DisplayListDiff {
            epoch: current_epoch,
            rebuilt_boxes,
            patched_boxes,
            inserted_boxes,
            removed_boxes,
            clean_boxes_skipped,
            damage_rects,
            total_damage_bounds,
            spliced_command_delta: command_delta,
        }
    }

    /// Returns all visible boxes in paint order whose `world_bounds` intersect `viewport`.
    pub fn cull_to_viewport(&self, viewport: RectF) -> Vec<BoxId> {
        let mut visible = Vec::new();
        for &box_id in &self.paint_order {
            if let Some(frag) = self.fragments.get(&box_id) {
                if frag.properties.visible && frag.world_bounds.intersects(viewport) {
                    visible.push(box_id);
                }
            }
        }
        visible
    }

    /// Collects only the flattened paint commands for boxes intersecting `viewport`.
    pub fn collect_commands_in_rect(&self, viewport: RectF) -> Vec<PaintCommand> {
        let mut out = Vec::new();
        for &box_id in &self.paint_order {
            if let Some(frag) = self.fragments.get(&box_id) {
                if frag.properties.visible && frag.world_bounds.intersects(viewport) {
                    if let Some(slice) = self.flat_commands_for_box(box_id) {
                        out.extend_from_slice(slice);
                    }
                }
            }
        }
        out
    }

    /// Reverse paint-order hit test returning the topmost visible box containing `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<BoxId> {
        for &box_id in self.paint_order.iter().rev() {
            if let Some(frag) = self.fragments.get(&box_id) {
                if frag.properties.visible
                    && frag.properties.opacity > 0.0
                    && frag.world_bounds.contains_point(x, y)
                {
                    return Some(box_id);
                }
            }
        }
        None
    }

    /// Captures a deep, self-contained snapshot of this retained display list
    /// for instant back/forward restore (`L-22`).
    pub fn snapshot(&self) -> RetainedDisplayListSnapshot {
        let mut fragments = Vec::with_capacity(self.paint_order.len());
        for &box_id in &self.paint_order {
            if let Some(frag) = self.fragments.get(&box_id) {
                fragments.push(frag.clone());
            }
        }
        let estimated_bytes = self.estimated_bytes();
        RetainedDisplayListSnapshot {
            epoch: self.epoch,
            next_version: self.next_version,
            paint_order: self.paint_order.clone(),
            fragments,
            flat_commands: self.flat_commands.clone(),
            estimated_bytes,
        }
    }

    /// Restores a [`RetainedDisplayList`] from a previously captured snapshot.
    pub fn restore_from_snapshot(snapshot: &RetainedDisplayListSnapshot) -> Self {
        let mut dl = Self::with_capacity(snapshot.fragments.len());
        dl.epoch = snapshot.epoch;
        dl.next_version = snapshot.next_version;
        dl.paint_order = snapshot.paint_order.clone();
        for (idx, frag) in snapshot.fragments.iter().enumerate() {
            let mut cloned = frag.clone();
            cloned.paint_order_index = idx;
            dl.fragments.insert(cloned.box_id, cloned);
        }
        dl.rebuild_flat_buffer_from_fragments();
        dl
    }

    /// Estimates total memory usage of the retained display list in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.paint_order.capacity() * std::mem::size_of::<BoxId>()
            + self.flat_ranges.capacity() * std::mem::size_of::<(BoxId, FlatCommandRange)>();
        for frag in self.fragments.values() {
            bytes += frag.estimated_bytes();
        }
        for cmd in &self.flat_commands {
            bytes += cmd.estimated_bytes();
        }
        bytes
    }

    /// Returns diagnostic statistics for this retained display list.
    pub fn stats(&self) -> RetainedDisplayListStats {
        RetainedDisplayListStats {
            total_boxes: self.fragments.len(),
            total_flat_commands: self.flat_commands.len(),
            total_estimated_bytes: self.estimated_bytes(),
            cumulative_rebuilds: self.cumulative_rebuilds,
            cumulative_property_patches: self.cumulative_property_patches,
            cumulative_clean_skips: self.cumulative_clean_skips,
            current_epoch: self.epoch,
        }
    }

    fn shift_ranges_after(&mut self, start_order_idx: usize, delta: isize) {
        for &box_id in self.paint_order.iter().skip(start_order_idx) {
            if let Some(range) = self.flat_ranges.get_mut(&box_id) {
                range.start = (range.start as isize + delta) as usize;
            }
        }
    }

    fn reindex_paint_order_from(&mut self, start_order_idx: usize) {
        for (offset, &box_id) in self.paint_order.iter().enumerate().skip(start_order_idx) {
            if let Some(frag) = self.fragments.get_mut(&box_id) {
                frag.paint_order_index = offset;
            }
        }
    }

    fn rebuild_flat_buffer_from_fragments(&mut self) {
        self.flat_commands.clear();
        self.flat_ranges.clear();
        for (idx, &box_id) in self.paint_order.iter().enumerate() {
            if let Some(frag) = self.fragments.get_mut(&box_id) {
                frag.paint_order_index = idx;
                let start = self.flat_commands.len();
                let (opacity_offset, transform_offset) =
                    frag.emit_wrapped(&mut self.flat_commands);
                let len = self.flat_commands.len() - start;
                self.flat_ranges.insert(
                    box_id,
                    FlatCommandRange {
                        start,
                        len,
                        opacity_offset,
                        transform_offset,
                    },
                );
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. L-11: Decode-at-Display-Size Downscaler & Strict-LRU Decoded Image Cache
// ─────────────────────────────────────────────────────────────────────────────

/// Default decoded image cache memory budget (64 MiB).
pub const DEFAULT_DECODED_BUDGET: usize = 64 * 1024 * 1024;

/// Minimum allowed decoded image cache budget (256 KiB).
pub const MIN_DECODED_BUDGET: usize = 256 * 1024;

/// Maximum target width or height supported by the display-size downscaler.
pub const MAX_TARGET_DIMENSION: u32 = 16_384;

/// Error returned by [`DisplaySizeDecoder`] or [`DecodedImageCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeScaleError {
    /// Source width or height was zero or exceeded bounds.
    InvalidSourceDimensions { width: u32, height: u32 },
    /// Target width or height was zero or exceeded [`MAX_TARGET_DIMENSION`].
    InvalidTargetDimensions { width: u32, height: u32 },
    /// Source RGBA8 buffer length did not match `width * height * 4`.
    BufferLengthMismatch { expected: usize, actual: usize },
    /// Device pixel ratio or CSS size was non-finite or non-positive.
    InvalidDisplayParameters,
    /// Decoded entry alone exceeds the configured cache byte budget.
    EntryExceedsBudget { entry_bytes: usize, budget_bytes: usize },
}

impl fmt::Display for DecodeScaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSourceDimensions { width, height } => {
                write!(f, "invalid source image dimensions: {width}x{height}")
            }
            Self::InvalidTargetDimensions { width, height } => {
                write!(f, "invalid target image dimensions: {width}x{height}")
            }
            Self::BufferLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "RGBA8 buffer length mismatch: expected {expected} bytes, got {actual}"
                )
            }
            Self::InvalidDisplayParameters => {
                write!(f, "target CSS dimensions and DPR must be finite and positive")
            }
            Self::EntryExceedsBudget {
                entry_bytes,
                budget_bytes,
            } => write!(
                f,
                "decoded image ({entry_bytes} bytes) exceeds cache budget ({budget_bytes} bytes)"
            ),
        }
    }
}

impl std::error::Error for DecodeScaleError {}

/// Resampling kernel used by [`DisplaySizeDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScaleFilter {
    /// Nearest-neighbor sampling (pixel art / `image-rendering: pixelated`).
    Nearest,
    /// Area-averaged box filter (anti-aliased downscaling for >= 2x reduction).
    BoxFilter,
    /// 2x2 bilinear interpolation (fast, smooth general scaling).
    Bilinear,
    /// Separable 2-lobe Lanczos windowed sinc resampling (sharp display-size downscale).
    Lanczos2,
    /// Automatically selects `BoxFilter` for heavy downscaling (< 0.5x),
    /// `Lanczos2` for moderate downscaling (0.5x..=1.0x), and `Bilinear` for upscaling.
    #[default]
    Auto,
}

impl ScaleFilter {
    /// Resolves `Auto` into a concrete resampling kernel based on scale factors.
    #[inline]
    pub fn resolve(self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Self {
        match self {
            Self::Auto => {
                if src_w == 0 || src_h == 0 {
                    return Self::Bilinear;
                }
                let sx = dst_w as f32 / src_w as f32;
                let sy = dst_h as f32 / src_h as f32;
                let min_scale = sx.min(sy);
                if min_scale < 0.5 {
                    Self::BoxFilter
                } else if min_scale <= 1.0 {
                    Self::Lanczos2
                } else {
                    Self::Bilinear
                }
            }
            concrete => concrete,
        }
    }
}

/// Request describing the target display size and resampling mode for an image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySizeRequest {
    pub image_hash: ImageHash,
    pub target_css_w: f32,
    pub target_css_h: f32,
    pub dpr: f32,
    pub filter: ScaleFilter,
    pub preserve_aspect_ratio: bool,
    pub allow_upscale: bool,
}

impl DisplaySizeRequest {
    /// Creates a standard display-size decode request for CSS dimensions and DPR.
    pub fn new(image_hash: ImageHash, target_css_w: f32, target_css_h: f32, dpr: f32) -> Self {
        Self {
            image_hash,
            target_css_w,
            target_css_h,
            dpr,
            filter: ScaleFilter::Auto,
            preserve_aspect_ratio: false,
            allow_upscale: false,
        }
    }

    /// Sets the resampling filter.
    #[inline]
    pub fn with_filter(mut self, filter: ScaleFilter) -> Self {
        self.filter = filter;
        self
    }

    /// Sets whether upscaling above the source resolution is allowed.
    #[inline]
    pub fn with_allow_upscale(mut self, allow: bool) -> Self {
        self.allow_upscale = allow;
        self
    }

    /// Sets whether the target box should preserve the source aspect ratio (fit-contain).
    #[inline]
    pub fn with_preserve_aspect_ratio(mut self, preserve: bool) -> Self {
        self.preserve_aspect_ratio = preserve;
        self
    }

    /// Computes exact target pixel dimensions `(target_w, target_h)` for a source
    /// image of `(src_w, src_h)` given `(target_css_w * dpr, target_css_h * dpr)`.
    pub fn resolve_target_dimensions(
        &self,
        src_w: u32,
        src_h: u32,
    ) -> Result<(u32, u32), DecodeScaleError> {
        if src_w == 0 || src_h == 0 {
            return Err(DecodeScaleError::InvalidSourceDimensions {
                width: src_w,
                height: src_h,
            });
        }
        if !(self.target_css_w.is_finite()
            && self.target_css_h.is_finite()
            && self.dpr.is_finite()
            && self.target_css_w > 0.0
            && self.target_css_h > 0.0
            && self.dpr > 0.0)
        {
            return Err(DecodeScaleError::InvalidDisplayParameters);
        }

        let mut tw = (self.target_css_w * self.dpr).round().max(1.0);
        let mut th = (self.target_css_h * self.dpr).round().max(1.0);

        if self.preserve_aspect_ratio {
            let src_aspect = src_w as f32 / src_h as f32;
            let dst_aspect = tw / th;
            if dst_aspect > src_aspect {
                tw = (th * src_aspect).round().max(1.0);
            } else {
                th = (tw / src_aspect).round().max(1.0);
            }
        }

        let mut target_w = (tw as u32).clamp(1, MAX_TARGET_DIMENSION);
        let mut target_h = (th as u32).clamp(1, MAX_TARGET_DIMENSION);

        if !self.allow_upscale {
            target_w = target_w.min(src_w);
            target_h = target_h.min(src_h);
        }

        Ok((target_w, target_h))
    }
}

/// Cache key uniquely identifying a decoded display-size bitmap:
/// `(image_url_hash, target_w, target_h)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DecodedCacheKey {
    pub image_hash: ImageHash,
    pub target_w: u32,
    pub target_h: u32,
}

impl DecodedCacheKey {
    /// Constructs a new cache key.
    #[inline]
    pub const fn new(image_hash: ImageHash, target_w: u32, target_h: u32) -> Self {
        Self {
            image_hash,
            target_w,
            target_h,
        }
    }
}

/// Memory-savings breakdown comparing display-size decoding against full-resolution decoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemorySavingsReport {
    pub full_res_bytes: usize,
    pub decoded_bytes: usize,
    pub saved_bytes: usize,
    /// Fraction of full-resolution memory saved (`0.0..=1.0`, or `0.0` if upscaled).
    pub savings_ratio: f64,
    pub scale_x: f32,
    pub scale_y: f32,
}

/// Single decoded RGBA8 bitmap entry stored in [`DecodedImageCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImageEntry {
    pub key: DecodedCacheKey,
    pub source_width: u32,
    pub source_height: u32,
    pub width: u32,
    pub height: u32,
    pub filter_used: ScaleFilter,
    /// Tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub pixels: Vec<u8>,
    pub last_access_tick: u64,
    pub access_count: u64,
    pub pinned: bool,
}

impl DecodedImageEntry {
    /// Actual RGBA8 byte size of this decoded bitmap.
    #[inline]
    pub fn byte_size(&self) -> usize {
        self.pixels.len()
    }

    /// Byte size that a full-resolution RGBA8 decode of the source would occupy.
    #[inline]
    pub fn full_res_byte_size(&self) -> usize {
        (self.source_width as usize)
            .saturating_mul(self.source_height as usize)
            .saturating_mul(4)
    }

    /// Bytes saved compared to holding the full-resolution source bitmap in memory.
    #[inline]
    pub fn memory_saved_bytes(&self) -> usize {
        self.full_res_byte_size().saturating_sub(self.byte_size())
    }

    /// Fraction of full-resolution RGBA8 memory saved (`0.0..=1.0`).
    pub fn memory_savings_ratio(&self) -> f64 {
        let full = self.full_res_byte_size();
        if full == 0 {
            0.0
        } else {
            self.memory_saved_bytes() as f64 / full as f64
        }
    }

    /// Reads the RGBA pixel at `(x, y)`, or `None` if out of bounds.
    #[inline]
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<ColorRgba> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some(ColorRgba::new(
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ))
    }
}

/// High-quality RGBA8 display-size downscaler (`L-11`).
///
/// Supports area-exact box filtering, pixel-center bilinear interpolation,
/// nearest-neighbor sampling, and separable 2-lobe Lanczos resampling, with
/// optional premultiplied-alpha weighting to avoid dark fringes around
/// transparent edges.
#[derive(Debug, Clone, Copy)]
pub struct DisplaySizeDecoder {
    /// When `true`, RGB channels are weighted by alpha during resampling and
    /// unpremultiplied on output so transparent pixels never bleed color.
    pub premultiply_alpha: bool,
}

impl Default for DisplaySizeDecoder {
    fn default() -> Self {
        Self {
            premultiply_alpha: true,
        }
    }
}

impl DisplaySizeDecoder {
    /// Creates a decoder with default premultiplied-alpha resampling enabled.
    pub const fn new() -> Self {
        Self {
            premultiply_alpha: true,
        }
    }

    /// Creates a decoder with explicit premultiplied-alpha setting.
    pub const fn with_premultiply_alpha(premultiply_alpha: bool) -> Self {
        Self { premultiply_alpha }
    }

    /// Computes memory savings for decoding `(src_w, src_h)` directly at `(dst_w, dst_h)`.
    pub fn estimate_savings(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> MemorySavingsReport {
        let full_res_bytes = (src_w as usize)
            .saturating_mul(src_h as usize)
            .saturating_mul(4);
        let decoded_bytes = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(4);
        let saved_bytes = full_res_bytes.saturating_sub(decoded_bytes);
        let savings_ratio = if full_res_bytes == 0 {
            0.0
        } else {
            saved_bytes as f64 / full_res_bytes as f64
        };
        let scale_x = if src_w == 0 {
            0.0
        } else {
            dst_w as f32 / src_w as f32
        };
        let scale_y = if src_h == 0 {
            0.0
        } else {
            dst_h as f32 / src_h as f32
        };
        MemorySavingsReport {
            full_res_bytes,
            decoded_bytes,
            saved_bytes,
            savings_ratio,
            scale_x,
            scale_y,
        }
    }

    /// Decodes/downscales a source RGBA8 buffer according to `request` and
    /// produces a [`DecodedImageEntry`].
    pub fn decode_for_display(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        request: &DisplaySizeRequest,
    ) -> Result<DecodedImageEntry, DecodeScaleError> {
        let (dst_w, dst_h) = request.resolve_target_dimensions(src_w, src_h)?;
        let concrete_filter = request.filter.resolve(src_w, src_h, dst_w, dst_h);
        let pixels = self.downscale_rgba8(src, src_w, src_h, dst_w, dst_h, concrete_filter)?;
        Ok(DecodedImageEntry {
            key: DecodedCacheKey::new(request.image_hash, dst_w, dst_h),
            source_width: src_w,
            source_height: src_h,
            width: dst_w,
            height: dst_h,
            filter_used: concrete_filter,
            pixels,
            last_access_tick: 0,
            access_count: 0,
            pinned: false,
        })
    }

    /// Resamples a tightly packed RGBA8 buffer from `(src_w, src_h)` to `(dst_w, dst_h)`.
    pub fn downscale_rgba8(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        filter: ScaleFilter,
    ) -> Result<Vec<u8>, DecodeScaleError> {
        if src_w == 0 || src_h == 0 {
            return Err(DecodeScaleError::InvalidSourceDimensions {
                width: src_w,
                height: src_h,
            });
        }
        if dst_w == 0 || dst_h == 0 || dst_w > MAX_TARGET_DIMENSION || dst_h > MAX_TARGET_DIMENSION
        {
            return Err(DecodeScaleError::InvalidTargetDimensions {
                width: dst_w,
                height: dst_h,
            });
        }
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(DecodeScaleError::InvalidSourceDimensions {
                width: src_w,
                height: src_h,
            })?;
        if src.len() != expected {
            return Err(DecodeScaleError::BufferLengthMismatch {
                expected,
                actual: src.len(),
            });
        }

        if src_w == dst_w && src_h == dst_h {
            return Ok(src.to_vec());
        }

        let resolved = filter.resolve(src_w, src_h, dst_w, dst_h);
        let out = match resolved {
            ScaleFilter::Nearest => self.resample_nearest(src, src_w, src_h, dst_w, dst_h),
            ScaleFilter::BoxFilter => self.resample_box(src, src_w, src_h, dst_w, dst_h),
            ScaleFilter::Bilinear => self.resample_bilinear(src, src_w, src_h, dst_w, dst_h),
            ScaleFilter::Lanczos2 => self.resample_lanczos2(src, src_w, src_h, dst_w, dst_h),
            ScaleFilter::Auto => unreachable!("resolve() always returns a concrete filter"),
        };
        Ok(out)
    }

    fn resample_nearest(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let sx_step = src_w as f32 / dst_w as f32;
        let sy_step = src_h as f32 / dst_h as f32;

        for dy in 0..dst_h {
            let sy = (((dy as f32) + 0.5) * sy_step).floor() as u32;
            let sy = sy.min(src_h - 1);
            let src_row = (sy as usize) * (src_w as usize) * 4;
            let dst_row = (dy as usize) * (dst_w as usize) * 4;
            for dx in 0..dst_w {
                let sx = (((dx as f32) + 0.5) * sx_step).floor() as u32;
                let sx = sx.min(src_w - 1);
                let si = src_row + (sx as usize) * 4;
                let di = dst_row + (dx as usize) * 4;
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
        out
    }

    /// Area-exact box filter supporting arbitrary fractional scale ratios.
    fn resample_box(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let scale_x = src_w as f32 / dst_w as f32;
        let scale_y = src_h as f32 / dst_h as f32;
        let sw = src_w as usize;

        for dy in 0..dst_h {
            let y0 = dy as f32 * scale_y;
            let y1 = ((dy + 1) as f32 * scale_y).min(src_h as f32);
            let sy_start = (y0.floor() as usize).min(src_h as usize - 1);
            let sy_end = (y1.ceil() as usize).min(src_h as usize).max(sy_start + 1);

            for dx in 0..dst_w {
                let x0 = dx as f32 * scale_x;
                let x1 = ((dx + 1) as f32 * scale_x).min(src_w as f32);
                let sx_start = (x0.floor() as usize).min(src_w as usize - 1);
                let sx_end = (x1.ceil() as usize).min(src_w as usize).max(sx_start + 1);

                let mut sum_r = 0.0f32;
                let mut sum_g = 0.0f32;
                let mut sum_b = 0.0f32;
                let mut sum_a = 0.0f32;
                let mut sum_w = 0.0f32;

                for sy in sy_start..sy_end {
                    let wy = ((sy as f32 + 1.0).min(y1) - (sy as f32).max(y0)).max(0.0);
                    if wy <= 0.0 {
                        continue;
                    }
                    let row_off = sy * sw * 4;
                    for sx in sx_start..sx_end {
                        let wx = ((sx as f32 + 1.0).min(x1) - (sx as f32).max(x0)).max(0.0);
                        let w = wx * wy;
                        if w <= 0.0 {
                            continue;
                        }
                        let idx = row_off + sx * 4;
                        let r = src[idx] as f32;
                        let g = src[idx + 1] as f32;
                        let b = src[idx + 2] as f32;
                        let a = src[idx + 3] as f32;
                        if self.premultiply_alpha {
                            let af = a * (1.0 / 255.0);
                            sum_r += r * af * w;
                            sum_g += g * af * w;
                            sum_b += b * af * w;
                            sum_a += a * w;
                        } else {
                            sum_r += r * w;
                            sum_g += g * w;
                            sum_b += b * w;
                            sum_a += a * w;
                        }
                        sum_w += w;
                    }
                }

                let di = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                if sum_w > 0.0 {
                    let inv_w = 1.0 / sum_w;
                    let out_a = sum_a * inv_w;
                    if self.premultiply_alpha {
                        let af = out_a * (1.0 / 255.0);
                        if af > 1e-6 {
                            let inv_af = inv_w / af;
                            out[di] = clamp_u8(sum_r * inv_af);
                            out[di + 1] = clamp_u8(sum_g * inv_af);
                            out[di + 2] = clamp_u8(sum_b * inv_af);
                            out[di + 3] = clamp_u8(out_a);
                        } else {
                            out[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                        }
                    } else {
                        out[di] = clamp_u8(sum_r * inv_w);
                        out[di + 1] = clamp_u8(sum_g * inv_w);
                        out[di + 2] = clamp_u8(sum_b * inv_w);
                        out[di + 3] = clamp_u8(out_a);
                    }
                }
            }
        }
        out
    }

    /// Pixel-center-aligned 2x2 bilinear interpolation.
    fn resample_bilinear(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let scale_x = src_w as f32 / dst_w as f32;
        let scale_y = src_h as f32 / dst_h as f32;
        let max_x = src_w - 1;
        let max_y = src_h - 1;
        let sw = src_w as usize;

        for dy in 0..dst_h {
            let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, max_y as f32);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(max_y);
            let ty = fy - y0 as f32;
            let iy = 1.0 - ty;

            let row0 = (y0 as usize) * sw * 4;
            let row1 = (y1 as usize) * sw * 4;

            for dx in 0..dst_w {
                let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, max_x as f32);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(max_x);
                let tx = fx - x0 as f32;
                let ix = 1.0 - tx;

                let w00 = ix * iy;
                let w10 = tx * iy;
                let w01 = ix * ty;
                let w11 = tx * ty;

                let i00 = row0 + (x0 as usize) * 4;
                let i10 = row0 + (x1 as usize) * 4;
                let i01 = row1 + (x0 as usize) * 4;
                let i11 = row1 + (x1 as usize) * 4;

                let di = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                if self.premultiply_alpha {
                    let a00 = src[i00 + 3] as f32 * (1.0 / 255.0);
                    let a10 = src[i10 + 3] as f32 * (1.0 / 255.0);
                    let a01 = src[i01 + 3] as f32 * (1.0 / 255.0);
                    let a11 = src[i11 + 3] as f32 * (1.0 / 255.0);

                    let out_a = src[i00 + 3] as f32 * w00
                        + src[i10 + 3] as f32 * w10
                        + src[i01 + 3] as f32 * w01
                        + src[i11 + 3] as f32 * w11;
                    let af = out_a * (1.0 / 255.0);
                    if af > 1e-6 {
                        let inv_af = 1.0 / af;
                        for c in 0..3 {
                            let val = src[i00 + c] as f32 * a00 * w00
                                + src[i10 + c] as f32 * a10 * w10
                                + src[i01 + c] as f32 * a01 * w01
                                + src[i11 + c] as f32 * a11 * w11;
                            out[di + c] = clamp_u8(val * inv_af);
                        }
                        out[di + 3] = clamp_u8(out_a);
                    }
                } else {
                    for c in 0..4 {
                        let val = src[i00 + c] as f32 * w00
                            + src[i10 + c] as f32 * w10
                            + src[i01 + c] as f32 * w01
                            + src[i11 + c] as f32 * w11;
                        out[di + c] = clamp_u8(val);
                    }
                }
            }
        }
        out
    }

    /// Separable two-pass 2-lobe Lanczos (`a = 2`) resampler.
    fn resample_lanczos2(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let h_taps = build_lanczos2_taps(src_w, dst_w);
        let v_taps = build_lanczos2_taps(src_h, dst_h);

        // Pass 1: Horizontal resample `(src_w, src_h) -> (dst_w, src_h)` in f32 premultiplied RGBA.
        let mut temp = vec![0.0f32; (dst_w as usize) * (src_h as usize) * 4];
        let sw = src_w as usize;
        let dw = dst_w as usize;

        for sy in 0..src_h as usize {
            let src_row = sy * sw * 4;
            let tmp_row = sy * dw * 4;
            for (dx, tap) in h_taps.iter().enumerate() {
                let mut acc = [0.0f32; 4];
                for &(sx, w) in &tap.weights {
                    let si = src_row + sx * 4;
                    let a = src[si + 3] as f32;
                    if self.premultiply_alpha {
                        let af = a * (1.0 / 255.0);
                        acc[0] += src[si] as f32 * af * w;
                        acc[1] += src[si + 1] as f32 * af * w;
                        acc[2] += src[si + 2] as f32 * af * w;
                        acc[3] += a * w;
                    } else {
                        acc[0] += src[si] as f32 * w;
                        acc[1] += src[si + 1] as f32 * w;
                        acc[2] += src[si + 2] as f32 * w;
                        acc[3] += a * w;
                    }
                }
                let ti = tmp_row + dx * 4;
                temp[ti..ti + 4].copy_from_slice(&acc);
            }
        }

        // Pass 2: Vertical resample `(dst_w, src_h) -> (dst_w, dst_h)` to RGBA8.
        let mut out = vec![0u8; dw * (dst_h as usize) * 4];
        for (dy, tap) in v_taps.iter().enumerate() {
            let dst_row = dy * dw * 4;
            for dx in 0..dw {
                let mut acc = [0.0f32; 4];
                for &(sy, w) in &tap.weights {
                    let ti = (sy * dw + dx) * 4;
                    acc[0] += temp[ti] * w;
                    acc[1] += temp[ti + 1] * w;
                    acc[2] += temp[ti + 2] * w;
                    acc[3] += temp[ti + 3] * w;
                }
                let di = dst_row + dx * 4;
                if self.premultiply_alpha {
                    let out_a = acc[3].clamp(0.0, 255.0);
                    let af = out_a * (1.0 / 255.0);
                    if af > 1e-6 {
                        let inv_af = 1.0 / af;
                        out[di] = clamp_u8(acc[0] * inv_af);
                        out[di + 1] = clamp_u8(acc[1] * inv_af);
                        out[di + 2] = clamp_u8(acc[2] * inv_af);
                        out[di + 3] = clamp_u8(out_a);
                    }
                } else {
                    out[di] = clamp_u8(acc[0]);
                    out[di + 1] = clamp_u8(acc[1]);
                    out[di + 2] = clamp_u8(acc[2]);
                    out[di + 3] = clamp_u8(acc[3]);
                }
            }
        }
        out
    }
}

/// Precomputed 1D resampling weights for one destination coordinate.
struct FilterTapRow {
    weights: Vec<(usize, f32)>,
}

/// Evaluates the 2-lobe Lanczos kernel (`a = 2.0`).
#[inline]
fn lanczos2_weight(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 2.0 {
        0.0
    } else {
        let px = PI * ax;
        let px_half = px * 0.5;
        (px.sin() / px) * (px_half.sin() / px_half)
    }
}

/// Builds normalized 1D Lanczos-2 filter tap rows mapping `src_len` to `dst_len`.
fn build_lanczos2_taps(src_len: u32, dst_len: u32) -> Vec<FilterTapRow> {
    let ratio = src_len as f32 / dst_len as f32;
    let filter_scale = ratio.max(1.0);
    let support = 2.0 * filter_scale;
    let mut rows = Vec::with_capacity(dst_len as usize);

    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let left = (center - support).floor().max(0.0) as usize;
        let right = ((center + support).ceil() as usize).min(src_len as usize - 1);

        let mut weights = Vec::with_capacity(right.saturating_sub(left) + 1);
        let mut sum = 0.0f32;
        for s in left..=right {
            let dist = (s as f32 - center) / filter_scale;
            let w = lanczos2_weight(dist);
            if w.abs() > 1e-6 {
                weights.push((s, w));
                sum += w;
            }
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for (_, w) in &mut weights {
                *w *= inv;
            }
        } else {
            let nearest = (center.round().clamp(0.0, (src_len - 1) as f32)) as usize;
            weights.push((nearest, 1.0));
        }
        rows.push(FilterTapRow { weights });
    }
    rows
}

#[inline]
fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

/// Diagnostic statistics for [`DecodedImageCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecodedImageCacheStats {
    pub entry_count: usize,
    pub used_bytes: usize,
    pub budget_bytes: usize,
    pub total_full_res_equivalent_bytes: usize,
    pub total_saved_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub oversized_rejections: u64,
}

impl DecodedImageCacheStats {
    /// Cache hit rate (`0.0..=1.0`).
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }

    /// Aggregate memory savings ratio across all cached display-size bitmaps.
    pub fn memory_savings_ratio(&self) -> f64 {
        if self.total_full_res_equivalent_bytes == 0 {
            0.0
        } else {
            self.total_saved_bytes as f64 / self.total_full_res_equivalent_bytes as f64
        }
    }
}

/// Strict-LRU decoded image cache keyed by `(image_url_hash, target_w, target_h)`
/// with a configurable byte budget (default [`DEFAULT_DECODED_BUDGET`] = 64 MiB).
#[derive(Debug)]
pub struct DecodedImageCache {
    budget_bytes: usize,
    used_bytes: usize,
    full_res_equivalent_bytes: usize,
    entries: HashMap<DecodedCacheKey, DecodedImageEntry>,
    /// Ordered `(last_access_tick, key)` index for `O(log N)` LRU eviction.
    lru_index: BTreeMap<(u64, DecodedCacheKey), ()>,
    access_clock: u64,
    decoder: DisplaySizeDecoder,
    hits: u64,
    misses: u64,
    evictions: u64,
    oversized_rejections: u64,
}

impl Default for DecodedImageCache {
    fn default() -> Self {
        Self::with_default_budget()
    }
}

impl DecodedImageCache {
    /// Creates a decoded image cache with the default 64 MiB budget.
    pub fn with_default_budget() -> Self {
        Self::new(DEFAULT_DECODED_BUDGET)
    }

    /// Creates a decoded image cache with an explicit byte budget.
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes: budget_bytes.max(1),
            used_bytes: 0,
            full_res_equivalent_bytes: 0,
            entries: HashMap::new(),
            lru_index: BTreeMap::new(),
            access_clock: 0,
            decoder: DisplaySizeDecoder::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            oversized_rejections: 0,
        }
    }

    /// Returns the configured byte budget.
    #[inline]
    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// Returns currently occupied decoded pixel bytes.
    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Returns the number of cached entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no decoded images are cached.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Non-mutating lookup that does not update LRU recency or hit counters.
    #[inline]
    pub fn peek(&self, key: DecodedCacheKey) -> Option<&DecodedImageEntry> {
        self.entries.get(&key)
    }

    /// Looks up `key`, updating its LRU recency and hit/miss counters.
    pub fn get(&mut self, key: DecodedCacheKey) -> Option<&DecodedImageEntry> {
        if !self.entries.contains_key(&key) {
            self.misses += 1;
            return None;
        }
        self.hits += 1;
        self.touch(key);
        self.entries.get(&key)
    }

    /// Looks up `(request.image_hash, resolved_w, resolved_h)` in the cache; on a
    /// miss, downscales `src` to the exact display size, inserts it while
    /// enforcing the LRU budget, and returns a reference to the cached entry.
    pub fn get_or_decode(
        &mut self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        request: &DisplaySizeRequest,
    ) -> Result<&DecodedImageEntry, DecodeScaleError> {
        let (dst_w, dst_h) = request.resolve_target_dimensions(src_w, src_h)?;
        let key = DecodedCacheKey::new(request.image_hash, dst_w, dst_h);

        if self.entries.contains_key(&key) {
            self.hits += 1;
            self.touch(key);
            return Ok(&self.entries[&key]);
        }

        self.misses += 1;
        let entry = self.decoder.decode_for_display(src, src_w, src_h, request)?;
        self.insert(entry)?;
        Ok(&self.entries[&key])
    }

    /// Inserts a pre-decoded entry into the cache, evicting LRU unpinned entries
    /// until `used_bytes + entry.byte_size() <= budget_bytes`.
    /// Returns the number of evicted entries.
    pub fn insert(&mut self, mut entry: DecodedImageEntry) -> Result<usize, DecodeScaleError> {
        let entry_bytes = entry.byte_size();
        if entry_bytes > self.budget_bytes {
            self.oversized_rejections += 1;
            return Err(DecodeScaleError::EntryExceedsBudget {
                entry_bytes,
                budget_bytes: self.budget_bytes,
            });
        }

        let key = entry.key;
        if self.entries.contains_key(&key) {
            let _ = self.remove(key);
        }

        let evicted = self.evict_until_fits(entry_bytes);
        if self.used_bytes + entry_bytes > self.budget_bytes {
            // Remaining entries are pinned and cannot free enough space.
            self.oversized_rejections += 1;
            return Err(DecodeScaleError::EntryExceedsBudget {
                entry_bytes,
                budget_bytes: self.budget_bytes.saturating_sub(self.used_bytes),
            });
        }

        self.access_clock = self.access_clock.wrapping_add(1);
        entry.last_access_tick = self.access_clock;
        entry.access_count = entry.access_count.max(1);

        self.used_bytes += entry_bytes;
        self.full_res_equivalent_bytes += entry.full_res_byte_size();
        self.lru_index.insert((entry.last_access_tick, key), ());
        self.entries.insert(key, entry);
        Ok(evicted)
    }

    /// Pins or unpins an entry to protect it from LRU eviction (e.g., visible hero image).
    pub fn set_pinned(&mut self, key: DecodedCacheKey, pinned: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.pinned = pinned;
            true
        } else {
            false
        }
    }

    /// Removes a specific cached entry.
    pub fn remove(&mut self, key: DecodedCacheKey) -> Option<DecodedImageEntry> {
        let entry = self.entries.remove(&key)?;
        self.lru_index.remove(&(entry.last_access_tick, key));
        self.used_bytes = self.used_bytes.saturating_sub(entry.byte_size());
        self.full_res_equivalent_bytes = self
            .full_res_equivalent_bytes
            .saturating_sub(entry.full_res_byte_size());
        Some(entry)
    }

    /// Invalidates all cached display-size variants of a given `ImageHash`.
    pub fn invalidate_image(&mut self, image_hash: ImageHash) -> usize {
        let keys: Vec<DecodedCacheKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| k.image_hash == image_hash)
            .collect();
        let count = keys.len();
        for key in keys {
            let _ = self.remove(key);
        }
        count
    }

    /// Dynamically updates the cache byte budget and immediately evicts excess LRU entries.
    pub fn set_budget(&mut self, new_budget: usize) -> usize {
        self.budget_bytes = new_budget.max(1);
        self.evict_until_fits(0)
    }

    /// Clears all entries from the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_index.clear();
        self.used_bytes = 0;
        self.full_res_equivalent_bytes = 0;
    }

    /// Returns diagnostic statistics including memory savings vs full-res decode.
    pub fn stats(&self) -> DecodedImageCacheStats {
        let total_saved_bytes = self
            .full_res_equivalent_bytes
            .saturating_sub(self.used_bytes);
        DecodedImageCacheStats {
            entry_count: self.entries.len(),
            used_bytes: self.used_bytes,
            budget_bytes: self.budget_bytes,
            total_full_res_equivalent_bytes: self.full_res_equivalent_bytes,
            total_saved_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            oversized_rejections: self.oversized_rejections,
        }
    }

    fn touch(&mut self, key: DecodedCacheKey) {
        if let Some(entry) = self.entries.get_mut(&key) {
            let old_tick = entry.last_access_tick;
            self.lru_index.remove(&(old_tick, key));
            self.access_clock = self.access_clock.wrapping_add(1);
            entry.last_access_tick = self.access_clock;
            entry.access_count += 1;
            self.lru_index.insert((entry.last_access_tick, key), ());
        }
    }

    fn evict_until_fits(&mut self, incoming_bytes: usize) -> usize {
        let mut evicted = 0usize;
        while self.used_bytes + incoming_bytes > self.budget_bytes {
            let victim = self
                .lru_index
                .keys()
                .find(|&&(_, key)| self.entries.get(&key).map(|e| !e.pinned).unwrap_or(false))
                .copied();
            let Some((_, key)) = victim else {
                break;
            };
            if self.remove(key).is_some() {
                evicted += 1;
                self.evictions += 1;
            }
        }
        evicted
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. L-12: `loading="lazy"` Viewport Scheduler
// ─────────────────────────────────────────────────────────────────────────────

/// Effective network connection type used to determine Chrome-aligned lazy-load
/// viewport margins (`1250px` on 4G/WiFi up to `2500px` on 3G/2G).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ConnectionType {
    /// Fast broadband / Wi-Fi / Ethernet (`1250px` margin).
    #[default]
    WifiOrEthernet,
    /// 4G cellular (`1250px` margin).
    FourG,
    /// 3G cellular (`2500px` margin so images arrive before scrolling into view).
    ThreeG,
    /// 2G cellular (`2500px` margin).
    TwoG,
    /// Slow 2G cellular (`2500px` margin).
    Slow2G,
    /// User-enabled Save-Data / Lite mode (conservative `1250px` margin).
    SaveData,
    /// No network connectivity — defers new loads and cancels active low-priority fetches.
    Offline,
}

/// HTML `<img loading="...">` attribute mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageLoadingMode {
    /// Load immediately regardless of viewport distance (`loading="eager"`).
    Eager,
    /// Defer until within the expanded viewport (`loading="lazy"`).
    #[default]
    Lazy,
    /// Browser-determined heuristic (treated as eager above the fold, lazy far below).
    Auto,
}

/// HTML `<img fetchpriority="...">` hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum FetchPriority {
    Low = 0,
    #[default]
    Auto = 1,
    High = 2,
}

/// Lifecycle state of an image tracked by [`LazyImageScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LazyImageState {
    /// Waiting outside the expanded viewport.
    Deferred,
    /// Actively fetching / decoding.
    Loading,
    /// Successfully loaded and ready to paint.
    Loaded,
    /// Cancelled (e.g., due to fast scroll offscreen); eligible to restart if scrolled back.
    Cancelled,
    /// Failed to load.
    Failed,
}

/// Reason a scheduled image load was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelReason {
    /// User scrolled rapidly past this low-priority offscreen image.
    FastScrollOffscreen,
    /// Element was removed from the DOM/layout tree.
    ElementRemoved,
    /// Network transitioned to offline.
    ConnectionOffline,
    /// Preempted by a higher-priority above-the-fold image when concurrency slots were full.
    PreemptedByHighPriority,
}

/// Configuration for [`LazyImageScheduler`] (`L-12`), aligned with Chromium's
/// `LazyImageLoadingDistanceThresholdPx*` parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LazyLoadConfig {
    /// Vertical viewport expansion margin for WiFi/Ethernet/4G (default: `1250.0` px).
    pub margin_4g_px: f32,
    /// Vertical viewport expansion margin for 3G (default: `2500.0` px).
    pub margin_3g_px: f32,
    /// Vertical viewport expansion margin for 2G / Slow-2G (default: `2500.0` px).
    pub margin_2g_px: f32,
    /// Vertical viewport expansion margin under Save-Data (default: `1250.0` px).
    pub margin_save_data_px: f32,
    /// Horizontal margin multiplier relative to vertical margin (default: `0.5`).
    pub horizontal_margin_factor: f32,
    /// Maximum simultaneous in-flight image loads (default: `6`).
    pub max_concurrent_loads: usize,
    /// Scroll speed (px/s) above which offscreen low-priority loads are cancelled (default: `2500.0`).
    pub fast_scroll_velocity_threshold_px_per_sec: f32,
    /// Distance multiplier beyond effective margin at which fast-scroll cancels offscreen loads (default: `1.5`).
    pub cancel_distance_multiplier: f32,
    /// Current effective network connection type.
    pub connection_type: ConnectionType,
    /// Explicit Save-Data override (takes precedence over cellular expansion).
    pub save_data: bool,
}

impl Default for LazyLoadConfig {
    fn default() -> Self {
        Self {
            margin_4g_px: 1250.0,
            margin_3g_px: 2500.0,
            margin_2g_px: 2500.0,
            margin_save_data_px: 1250.0,
            horizontal_margin_factor: 0.5,
            max_concurrent_loads: 6,
            fast_scroll_velocity_threshold_px_per_sec: 2500.0,
            cancel_distance_multiplier: 1.5,
            connection_type: ConnectionType::FourG,
            save_data: false,
        }
    }
}

impl LazyLoadConfig {
    /// Computes the active vertical viewport margin in CSS pixels based on
    /// `connection_type` and `save_data`.
    #[inline]
    pub fn effective_vertical_margin(&self) -> f32 {
        if self.connection_type == ConnectionType::Offline {
            return 0.0;
        }
        if self.save_data || self.connection_type == ConnectionType::SaveData {
            return self.margin_save_data_px.max(0.0);
        }
        match self.connection_type {
            ConnectionType::WifiOrEthernet | ConnectionType::FourG => self.margin_4g_px.max(0.0),
            ConnectionType::ThreeG => self.margin_3g_px.max(0.0),
            ConnectionType::TwoG | ConnectionType::Slow2G => self.margin_2g_px.max(0.0),
            ConnectionType::SaveData => self.margin_save_data_px.max(0.0),
            ConnectionType::Offline => 0.0,
        }
    }

    /// Computes the active horizontal viewport margin in CSS pixels.
    #[inline]
    pub fn effective_horizontal_margin(&self) -> f32 {
        self.effective_vertical_margin() * self.horizontal_margin_factor.clamp(0.0, 2.0)
    }

    /// Returns the viewport inflated by the active horizontal and vertical margins.
    #[inline]
    pub fn expanded_viewport(&self, viewport: RectF) -> RectF {
        viewport.inflate(
            self.effective_horizontal_margin(),
            self.effective_vertical_margin(),
        )
    }
}

/// Image element tracked by [`LazyImageScheduler`].
#[derive(Debug, Clone, PartialEq)]
pub struct LazyImageEntry {
    pub id: u64,
    pub box_id: BoxId,
    pub image_hash: ImageHash,
    pub url: String,
    pub rect: RectF,
    pub loading: ImageLoadingMode,
    pub fetch_priority: FetchPriority,
    pub state: LazyImageState,
    pub estimated_bytes: usize,
    pub registered_order: u64,
    pub in_viewport: bool,
    pub distance_to_viewport: f32,
}

impl LazyImageEntry {
    /// Creates a new deferred image entry.
    pub fn new(
        id: u64,
        box_id: BoxId,
        url: impl Into<String>,
        rect: RectF,
        loading: ImageLoadingMode,
        fetch_priority: FetchPriority,
    ) -> Self {
        let url_str = url.into();
        let image_hash = ImageHash::from_url(&url_str);
        Self {
            id,
            box_id,
            image_hash,
            url: url_str,
            rect,
            loading,
            fetch_priority,
            state: LazyImageState::Deferred,
            estimated_bytes: 0,
            registered_order: 0,
            in_viewport: false,
            distance_to_viewport: f32::INFINITY,
        }
    }

    /// Returns `true` if this image is a low-priority candidate eligible for
    /// fast-scroll cancellation when far offscreen.
    #[inline]
    pub fn is_cancellable_offscreen(&self) -> bool {
        self.loading != ImageLoadingMode::Eager && self.fetch_priority != FetchPriority::High
    }

    /// Priority tier (higher = scheduled first):
    /// - Tier 5: Above-the-fold + (`Eager` or `FetchPriority::High`)
    /// - Tier 4: Above-the-fold + `Auto`/`Lazy` (normal priority)
    /// - Tier 3: Above-the-fold + `FetchPriority::Low`
    /// - Tier 2: Offscreen `Eager` or `FetchPriority::High`
    /// - Tier 1: Offscreen `Lazy`/`Auto` (normal priority) within expanded viewport
    /// - Tier 0: Offscreen `Lazy`/`Auto` (`FetchPriority::Low`) within expanded viewport
    pub fn priority_tier(&self) -> u8 {
        if self.in_viewport {
            if self.loading == ImageLoadingMode::Eager || self.fetch_priority == FetchPriority::High
            {
                5
            } else if self.fetch_priority == FetchPriority::Low {
                3
            } else {
                4
            }
        } else if self.loading == ImageLoadingMode::Eager
            || self.fetch_priority == FetchPriority::High
        {
            2
        } else if self.fetch_priority == FetchPriority::Low {
            0
        } else {
            1
        }
    }
}

/// Action emitted by [`LazyImageScheduler::update_viewport`].
#[derive(Debug, Clone, PartialEq)]
pub enum LazyLoadAction {
    /// Begin fetching and decoding this image.
    StartLoad {
        image_id: u64,
        image_hash: ImageHash,
        url: String,
        priority: FetchPriority,
        above_the_fold: bool,
        distance_px: f32,
    },
    /// Abort an in-flight image fetch.
    CancelLoad {
        image_id: u64,
        image_hash: ImageHash,
        reason: CancelReason,
    },
    /// Promote or demote an already in-flight image's fetch priority.
    Reprioritize {
        image_id: u64,
        new_priority: FetchPriority,
    },
}

/// Measured viewport scroll velocity in CSS pixels per second.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollVelocity {
    pub vx_px_per_sec: f32,
    pub vy_px_per_sec: f32,
}

impl ScrollVelocity {
    /// Euclidean scroll speed in CSS pixels per second.
    #[inline]
    pub fn speed(self) -> f32 {
        (self.vx_px_per_sec * self.vx_px_per_sec + self.vy_px_per_sec * self.vy_px_per_sec).sqrt()
    }
}

/// Diagnostic counters for [`LazyImageScheduler`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LazySchedulerStats {
    pub total_registered: usize,
    pub deferred_count: usize,
    pub loading_count: usize,
    pub loaded_count: usize,
    pub cancelled_count: usize,
    pub failed_count: usize,
    pub total_starts: u64,
    pub total_cancels: u64,
    pub active_margin_px: f32,
    pub scroll_speed_px_per_sec: f32,
    pub is_fast_scrolling: bool,
}

/// Viewport-aware scheduler for `<img loading="lazy">` (`L-12`).
#[derive(Debug)]
pub struct LazyImageScheduler {
    config: LazyLoadConfig,
    entries: HashMap<u64, LazyImageEntry>,
    next_order: u64,
    last_viewport: Option<RectF>,
    last_timestamp_ms: Option<f64>,
    velocity: ScrollVelocity,
    total_starts: u64,
    total_cancels: u64,
}

impl Default for LazyImageScheduler {
    fn default() -> Self {
        Self::with_default_config()
    }
}

impl LazyImageScheduler {
    /// Creates a scheduler with the default Chrome-aligned configuration.
    pub fn with_default_config() -> Self {
        Self::new(LazyLoadConfig::default())
    }

    /// Creates a scheduler with custom configuration.
    pub fn new(config: LazyLoadConfig) -> Self {
        Self {
            config,
            entries: HashMap::new(),
            next_order: 0,
            last_viewport: None,
            last_timestamp_ms: None,
            velocity: ScrollVelocity::default(),
            total_starts: 0,
            total_cancels: 0,
        }
    }

    /// Returns a copy of the active configuration.
    #[inline]
    pub fn config(&self) -> LazyLoadConfig {
        self.config
    }

    /// Updates the network connection type (dynamically adjusting viewport margin).
    #[inline]
    pub fn set_connection_type(&mut self, connection_type: ConnectionType) {
        self.config.connection_type = connection_type;
    }

    /// Toggles Save-Data mode.
    #[inline]
    pub fn set_save_data(&mut self, save_data: bool) {
        self.config.save_data = save_data;
    }

    /// Returns the most recently measured scroll velocity.
    #[inline]
    pub fn scroll_velocity(&self) -> ScrollVelocity {
        self.velocity
    }

    /// Registers an image element with the scheduler.
    pub fn register_image(&mut self, mut entry: LazyImageEntry) {
        self.next_order = self.next_order.wrapping_add(1);
        entry.registered_order = self.next_order;
        self.entries.insert(entry.id, entry);
    }

    /// Updates an image's layout rectangle (e.g., after reflow).
    pub fn update_image_rect(&mut self, image_id: u64, new_rect: RectF) -> bool {
        if let Some(entry) = self.entries.get_mut(&image_id) {
            entry.rect = new_rect;
            true
        } else {
            false
        }
    }

    /// Unregisters an image; emits a `CancelLoad` action if it was currently loading.
    pub fn unregister_image(&mut self, image_id: u64) -> Option<LazyLoadAction> {
        let entry = self.entries.remove(&image_id)?;
        if entry.state == LazyImageState::Loading {
            self.total_cancels += 1;
            Some(LazyLoadAction::CancelLoad {
                image_id: entry.id,
                image_hash: entry.image_hash,
                reason: CancelReason::ElementRemoved,
            })
        } else {
            None
        }
    }

    /// Marks an in-flight image as loaded.
    pub fn mark_loaded(&mut self, image_id: u64) -> bool {
        if let Some(entry) = self.entries.get_mut(&image_id) {
            entry.state = LazyImageState::Loaded;
            true
        } else {
            false
        }
    }

    /// Marks an in-flight image as failed.
    pub fn mark_failed(&mut self, image_id: u64) -> bool {
        if let Some(entry) = self.entries.get_mut(&image_id) {
            entry.state = LazyImageState::Failed;
            true
        } else {
            false
        }
    }

    /// Inspects a registered image entry.
    #[inline]
    pub fn entry(&self, image_id: u64) -> Option<&LazyImageEntry> {
        self.entries.get(&image_id)
    }

    /// Evaluates all registered images against `viewport` at timestamp `now_ms`,
    /// returning prioritized [`LazyLoadAction`]s (cancellations, reprioritizations,
    /// and new `StartLoad` actions).
    pub fn update_viewport(&mut self, viewport: RectF, now_ms: f64) -> Vec<LazyLoadAction> {
        // 1. Update scroll velocity estimate.
        if let (Some(prev_vp), Some(prev_ts)) = (self.last_viewport, self.last_timestamp_ms) {
            let dt_sec = ((now_ms - prev_ts) / 1000.0) as f32;
            if dt_sec > 1e-4 {
                self.velocity = ScrollVelocity {
                    vx_px_per_sec: (viewport.x - prev_vp.x) / dt_sec,
                    vy_px_per_sec: (viewport.y - prev_vp.y) / dt_sec,
                };
            } else {
                self.velocity = ScrollVelocity::default();
            }
        }
        self.last_viewport = Some(viewport);
        self.last_timestamp_ms = Some(now_ms);

        let is_fast_scrolling =
            self.velocity.speed() >= self.config.fast_scroll_velocity_threshold_px_per_sec;
        let margin = self.config.effective_vertical_margin();
        let expanded = self.config.expanded_viewport(viewport);
        let cancel_distance = margin * self.config.cancel_distance_multiplier.max(1.0);

        let mut actions = Vec::new();

        // 2. Refresh viewport intersection and distance for every registered image.
        for entry in self.entries.values_mut() {
            entry.in_viewport = entry.rect.intersects(viewport);
            entry.distance_to_viewport = if entry.in_viewport {
                0.0
            } else {
                entry.rect.distance_to(viewport)
            };
        }

        // 3. Cancel active offscreen low-priority loads on Offline or fast scroll.
        let mut active_loading_ids: Vec<u64> = self
            .entries
            .values()
            .filter(|e| e.state == LazyImageState::Loading)
            .map(|e| e.id)
            .collect();
        active_loading_ids.sort_unstable();

        for id in active_loading_ids {
            let (should_cancel, reason, image_hash, promote_to_high) = {
                let e = &self.entries[&id];
                if self.config.connection_type == ConnectionType::Offline {
                    (true, CancelReason::ConnectionOffline, e.image_hash, false)
                } else if is_fast_scrolling
                    && !e.in_viewport
                    && e.is_cancellable_offscreen()
                    && e.distance_to_viewport > cancel_distance
                {
                    (true, CancelReason::FastScrollOffscreen, e.image_hash, false)
                } else if e.in_viewport && e.fetch_priority == FetchPriority::Low {
                    (false, CancelReason::FastScrollOffscreen, e.image_hash, true)
                } else {
                    (false, CancelReason::FastScrollOffscreen, e.image_hash, false)
                }
            };

            if should_cancel {
                if let Some(e) = self.entries.get_mut(&id) {
                    e.state = LazyImageState::Cancelled;
                    self.total_cancels += 1;
                    actions.push(LazyLoadAction::CancelLoad {
                        image_id: id,
                        image_hash,
                        reason,
                    });
                }
            } else if promote_to_high {
                if let Some(e) = self.entries.get_mut(&id) {
                    e.fetch_priority = FetchPriority::Auto;
                    actions.push(LazyLoadAction::Reprioritize {
                        image_id: id,
                        new_priority: FetchPriority::Auto,
                    });
                }
            }
        }

        if self.config.connection_type == ConnectionType::Offline {
            return actions;
        }

        // 4. Gather eligible candidates to start loading.
        //    - `Eager` images are always eligible (even outside expanded viewport).
        //    - `Lazy` / `Auto` images are eligible when intersecting `expanded`.
        let mut candidates: Vec<(u8, f32, u64, u64)> = Vec::new();
        for entry in self.entries.values() {
            if !matches!(
                entry.state,
                LazyImageState::Deferred | LazyImageState::Cancelled
            ) {
                continue;
            }
            let eligible = match entry.loading {
                ImageLoadingMode::Eager => true,
                ImageLoadingMode::Lazy | ImageLoadingMode::Auto => entry.rect.intersects(expanded),
            };
            if eligible {
                candidates.push((
                    entry.priority_tier(),
                    entry.distance_to_viewport,
                    entry.registered_order,
                    entry.id,
                ));
            }
        }

        // Sort highest priority tier first, then closest distance, then DOM registration order.
        candidates.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut in_flight = self
            .entries
            .values()
            .filter(|e| e.state == LazyImageState::Loading)
            .count();
        let max_conc = self.config.max_concurrent_loads.max(1);

        for (tier, distance_px, _, id) in candidates {
            if in_flight >= max_conc {
                // Allow top-tier above-the-fold Eager/High images to preempt an offscreen
                // low-priority loading image.
                if tier >= 5 {
                    let victim = self
                        .entries
                        .values()
                        .filter(|e| {
                            e.state == LazyImageState::Loading
                                && !e.in_viewport
                                && e.is_cancellable_offscreen()
                        })
                        .max_by(|a, b| {
                            a.distance_to_viewport
                                .partial_cmp(&b.distance_to_viewport)
                                .unwrap_or(Ordering::Equal)
                        })
                        .map(|e| (e.id, e.image_hash));
                    if let Some((victim_id, victim_hash)) = victim {
                        if let Some(v) = self.entries.get_mut(&victim_id) {
                            v.state = LazyImageState::Cancelled;
                            self.total_cancels += 1;
                            in_flight = in_flight.saturating_sub(1);
                            actions.push(LazyLoadAction::CancelLoad {
                                image_id: victim_id,
                                image_hash: victim_hash,
                                reason: CancelReason::PreemptedByHighPriority,
                            });
                        }
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            if let Some(entry) = self.entries.get_mut(&id) {
                entry.state = LazyImageState::Loading;
                in_flight += 1;
                self.total_starts += 1;
                let effective_priority = if entry.in_viewport
                    && (entry.loading == ImageLoadingMode::Eager
                        || entry.fetch_priority == FetchPriority::High)
                {
                    FetchPriority::High
                } else {
                    entry.fetch_priority
                };
                actions.push(LazyLoadAction::StartLoad {
                    image_id: entry.id,
                    image_hash: entry.image_hash,
                    url: entry.url.clone(),
                    priority: effective_priority,
                    above_the_fold: entry.in_viewport,
                    distance_px,
                });
            }
        }

        actions
    }

    /// Returns diagnostic statistics for the lazy image scheduler.
    pub fn stats(&self) -> LazySchedulerStats {
        let mut deferred_count = 0;
        let mut loading_count = 0;
        let mut loaded_count = 0;
        let mut cancelled_count = 0;
        let mut failed_count = 0;
        for entry in self.entries.values() {
            match entry.state {
                LazyImageState::Deferred => deferred_count += 1,
                LazyImageState::Loading => loading_count += 1,
                LazyImageState::Loaded => loaded_count += 1,
                LazyImageState::Cancelled => cancelled_count += 1,
                LazyImageState::Failed => failed_count += 1,
            }
        }
        let speed = self.velocity.speed();
        LazySchedulerStats {
            total_registered: self.entries.len(),
            deferred_count,
            loading_count,
            loaded_count,
            cancelled_count,
            failed_count,
            total_starts: self.total_starts,
            total_cancels: self.total_cancels,
            active_margin_px: self.config.effective_vertical_margin(),
            scroll_speed_px_per_sec: speed,
            is_fast_scrolling: speed >= self.config.fast_scroll_velocity_threshold_px_per_sec,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. L-22 / L-23: Back-Forward Cache (BfCacheStore)
// ─────────────────────────────────────────────────────────────────────────────

/// Default maximum number of pages retained in the back-forward cache.
pub const DEFAULT_BFCACHE_MAX_ENTRIES: usize = 10;

/// Default maximum memory budget for the back-forward cache (64 MiB).
pub const DEFAULT_BFCACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Default BFCache entry lifetime in milliseconds (3 minutes, Chrome-aligned).
pub const DEFAULT_BFCACHE_TTL_MS: f64 = 180_000.0;

/// Chrome-aligned reason a page is ineligible for Back-Forward Cache storage
/// or could not be restored (`L-23`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BfCacheBlockingReason {
    /// Response included `Cache-Control: no-store`.
    CacheControlNoStore,
    /// Response included `Cache-Control: no-cache` alongside authenticated state.
    CacheControlNoCacheWithAuth,
    /// Page registered a legacy `window.onunload` handler.
    UnloadHandlerRegistered,
    /// Page has an open WebSocket connection.
    OpenWebSocket,
    /// Page has an active WebRTC peer connection or data channel.
    OpenWebRtcConnection,
    /// Page holds an open IndexedDB transaction or version-change lock.
    OpenIndexedDbLock,
    /// Page holds an active Web Locks API lock.
    OpenWebLock,
    /// Page has an open BroadcastChannel that cannot be frozen cleanly.
    ActiveBroadcastChannel,
    /// Page has an active camera/microphone MediaStream track.
    ActiveMediaStream,
    /// Page has an in-flight `fetch(..., { keepalive: true })` request.
    PendingKeepaliveFetch,
    /// Main document returned a non-200 HTTP status code.
    HttpErrorStatus(u16),
    /// A same-site or cross-site subframe blocked BFCache eligibility.
    SubframeBlocked { subframe_url: String },
    /// Snapshot alone exceeds the configured BFCache byte budget.
    EntryExceedsBudget {
        entry_bytes: usize,
        budget_bytes: usize,
    },
    /// Cached entry exceeded its TTL before restoration.
    Expired,
}

impl BfCacheBlockingReason {
    /// Returns a stable Chromium-aligned diagnostic reason code.
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::CacheControlNoStore => "CacheControlNoStore",
            Self::CacheControlNoCacheWithAuth => "CacheControlNoCacheWithAuth",
            Self::UnloadHandlerRegistered => "UnloadHandler",
            Self::OpenWebSocket => "WebSocket",
            Self::OpenWebRtcConnection => "WebRTC",
            Self::OpenIndexedDbLock => "IndexedDBEvent",
            Self::OpenWebLock => "WebLocks",
            Self::ActiveBroadcastChannel => "BroadcastChannel",
            Self::ActiveMediaStream => "MediaStream",
            Self::PendingKeepaliveFetch => "KeepaliveRequest",
            Self::HttpErrorStatus(_) => "HTTPStatusNotOK",
            Self::SubframeBlocked { .. } => "SubframeBlocked",
            Self::EntryExceedsBudget { .. } => "MemoryLimitExceeded",
            Self::Expired => "Timeout",
        }
    }

    /// Returns `true` if the blocking reason is a sticky page property (like
    /// `Cache-Control: no-store` or `unload` handler) rather than a transient lock.
    pub fn is_sticky(&self) -> bool {
        matches!(
            self,
            Self::CacheControlNoStore
                | Self::CacheControlNoCacheWithAuth
                | Self::UnloadHandlerRegistered
                | Self::HttpErrorStatus(_)
        )
    }
}

impl fmt::Display for BfCacheBlockingReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HttpErrorStatus(code) => write!(f, "HTTPStatusNotOK({code})"),
            Self::SubframeBlocked { subframe_url } => {
                write!(f, "SubframeBlocked({subframe_url})")
            }
            Self::EntryExceedsBudget {
                entry_bytes,
                budget_bytes,
            } => write!(
                f,
                "MemoryLimitExceeded({entry_bytes} > {budget_bytes} bytes)"
            ),
            other => write!(f, "{}", other.reason_code()),
        }
    }
}

/// Eligibility verdict returned by [`BfCachePageSignals::evaluate_eligibility`]
/// and [`BfCacheStore::evaluate_eligibility`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BfCacheEligibility {
    /// Page may be stored in BFCache for instant back/forward restore.
    Eligible,
    /// Page is blocked from BFCache for one or more Chrome-aligned reasons.
    NotEligible(Vec<BfCacheBlockingReason>),
}

impl BfCacheEligibility {
    /// Returns `true` if the page is eligible for BFCache.
    #[inline]
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }

    /// Returns the slice of blocking reasons (empty when eligible).
    #[inline]
    pub fn blocking_reasons(&self) -> &[BfCacheBlockingReason] {
        match self {
            Self::Eligible => &[],
            Self::NotEligible(reasons) => reasons.as_slice(),
        }
    }
}

/// Page-level lifecycle and HTTP signals inspected before freezing a page
/// into the Back-Forward Cache (`L-23`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BfCachePageSignals {
    pub cache_control_no_store: bool,
    pub cache_control_no_cache: bool,
    pub has_authorization_header: bool,
    pub has_unload_handler: bool,
    pub has_open_websocket: bool,
    pub has_open_webrtc: bool,
    pub has_open_indexeddb_lock: bool,
    pub has_open_web_lock: bool,
    pub has_active_broadcast_channel: bool,
    pub has_active_media_stream: bool,
    pub has_pending_keepalive_fetch: bool,
    pub http_status: u16,
    pub blocked_subframes: Vec<String>,
}

impl Default for BfCachePageSignals {
    fn default() -> Self {
        Self {
            cache_control_no_store: false,
            cache_control_no_cache: false,
            has_authorization_header: false,
            has_unload_handler: false,
            has_open_websocket: false,
            has_open_webrtc: false,
            has_open_indexeddb_lock: false,
            has_open_web_lock: false,
            has_active_broadcast_channel: false,
            has_active_media_stream: false,
            has_pending_keepalive_fetch: false,
            http_status: 200,
            blocked_subframes: Vec::new(),
        }
    }
}

impl BfCachePageSignals {
    /// Parses a raw HTTP `Cache-Control` header string (case-insensitive) and
    /// sets `cache_control_no_store` / `cache_control_no_cache`.
    pub fn with_cache_control_header(mut self, header: &str) -> Self {
        for directive in header.split(',') {
            let token = directive.trim().to_ascii_lowercase();
            if token == "no-store" {
                self.cache_control_no_store = true;
            } else if token == "no-cache" {
                self.cache_control_no_cache = true;
            }
        }
        self
    }

    /// Evaluates Chrome-aligned BFCache eligibility rules, collecting all
    /// blocking reasons rather than stopping at the first.
    pub fn evaluate_eligibility(&self) -> BfCacheEligibility {
        let mut reasons = Vec::new();
        if self.cache_control_no_store {
            reasons.push(BfCacheBlockingReason::CacheControlNoStore);
        }
        if self.cache_control_no_cache && self.has_authorization_header {
            reasons.push(BfCacheBlockingReason::CacheControlNoCacheWithAuth);
        }
        if self.has_unload_handler {
            reasons.push(BfCacheBlockingReason::UnloadHandlerRegistered);
        }
        if self.has_open_websocket {
            reasons.push(BfCacheBlockingReason::OpenWebSocket);
        }
        if self.has_open_webrtc {
            reasons.push(BfCacheBlockingReason::OpenWebRtcConnection);
        }
        if self.has_open_indexeddb_lock {
            reasons.push(BfCacheBlockingReason::OpenIndexedDbLock);
        }
        if self.has_open_web_lock {
            reasons.push(BfCacheBlockingReason::OpenWebLock);
        }
        if self.has_active_broadcast_channel {
            reasons.push(BfCacheBlockingReason::ActiveBroadcastChannel);
        }
        if self.has_active_media_stream {
            reasons.push(BfCacheBlockingReason::ActiveMediaStream);
        }
        if self.has_pending_keepalive_fetch {
            reasons.push(BfCacheBlockingReason::PendingKeepaliveFetch);
        }
        if self.http_status != 200 {
            reasons.push(BfCacheBlockingReason::HttpErrorStatus(self.http_status));
        }
        for sub in &self.blocked_subframes {
            reasons.push(BfCacheBlockingReason::SubframeBlocked {
                subframe_url: sub.clone(),
            });
        }
        if reasons.is_empty() {
            BfCacheEligibility::Eligible
        } else {
            BfCacheEligibility::NotEligible(reasons)
        }
    }
}

/// Configuration for [`BfCacheStore`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BfCacheConfig {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub ttl_ms: f64,
    pub enforce_no_store: bool,
}

impl Default for BfCacheConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_BFCACHE_MAX_ENTRIES,
            max_bytes: DEFAULT_BFCACHE_MAX_BYTES,
            ttl_ms: DEFAULT_BFCACHE_TTL_MS,
            enforce_no_store: true,
        }
    }
}

/// Committed page state snapshot stored in [`BfCacheStore`] (`L-22`).
#[derive(Debug, Clone, PartialEq)]
pub struct BfCacheEntry {
    pub navigation_id: u64,
    pub url: String,
    pub origin: String,
    pub title: String,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub viewport: RectF,
    pub display_list_snapshot: RetainedDisplayListSnapshot,
    /// Additional page memory estimate (DOM, style, JS heap) accounted against the BFCache byte budget.
    pub extra_state_bytes: usize,
    pub committed_at_ms: f64,
    pub last_accessed_tick: u64,
    pub restore_count: u32,
}

impl BfCacheEntry {
    /// Captures a new BFCache entry from a live [`RetainedDisplayList`] and page state.
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        navigation_id: u64,
        url: impl Into<String>,
        title: impl Into<String>,
        scroll_x: f32,
        scroll_y: f32,
        zoom: f32,
        viewport: RectF,
        display_list: &RetainedDisplayList,
        extra_state_bytes: usize,
        committed_at_ms: f64,
    ) -> Self {
        let url_str = url.into();
        let origin = extract_origin(&url_str);
        Self {
            navigation_id,
            url: url_str,
            origin,
            title: title.into(),
            scroll_x,
            scroll_y,
            zoom: if zoom.is_finite() && zoom > 0.0 {
                zoom
            } else {
                1.0
            },
            viewport,
            display_list_snapshot: display_list.snapshot(),
            extra_state_bytes,
            committed_at_ms,
            last_accessed_tick: 0,
            restore_count: 0,
        }
    }

    /// Total estimated memory footprint of this BFCache entry in bytes.
    #[inline]
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.url.capacity()
            + self.origin.capacity()
            + self.title.capacity()
            + self.display_list_snapshot.estimated_bytes
            + self.extra_state_bytes
    }

    /// Reconstructs a live [`RetainedDisplayList`] from this entry's snapshot.
    pub fn restore_display_list(&self) -> RetainedDisplayList {
        RetainedDisplayList::restore_from_snapshot(&self.display_list_snapshot)
    }
}

/// Result returned when a page is successfully restored from [`BfCacheStore`].
#[derive(Debug, Clone)]
pub struct BfCacheRestoreResult {
    pub entry: BfCacheEntry,
    pub display_list: RetainedDisplayList,
    /// Measured wall-clock restore duration in microseconds (target: `< 1000 us` / `< 1 ms`).
    pub restore_duration_us: u64,
    /// Age of the cached entry at restore time in milliseconds.
    pub age_ms: f64,
}

/// Outcome of attempting to store a page in [`BfCacheStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BfCacheStoreOutcome {
    /// Entry was stored; reports how many older LRU entries were evicted.
    Stored { evicted_count: usize },
    /// Entry was rejected due to eligibility or budget rules.
    Rejected(Vec<BfCacheBlockingReason>),
}

impl BfCacheStoreOutcome {
    /// Returns `true` if the page was accepted into BFCache.
    #[inline]
    pub fn is_stored(&self) -> bool {
        matches!(self, Self::Stored { .. })
    }
}

/// Diagnostic statistics for [`BfCacheStore`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BfCacheStoreStats {
    pub cached_entries: usize,
    pub used_bytes: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub store_attempts: u64,
    pub store_successes: u64,
    pub store_rejections: u64,
    pub restore_hits: u64,
    pub restore_misses: u64,
    pub evictions_lru: u64,
    pub evictions_ttl: u64,
    pub invalidations: u64,
    pub blocking_reason_counts: BTreeMap<&'static str, u64>,
}

/// Back-Forward Cache store (`L-22` / `L-23`) for instant `<1ms` back/forward
/// page restoration with Chrome-aligned eligibility enforcement and LRU + TTL eviction.
#[derive(Debug)]
pub struct BfCacheStore {
    config: BfCacheConfig,
    entries: HashMap<u64, BfCacheEntry>,
    /// Ordered `(last_accessed_tick, navigation_id)` index for `O(log N)` LRU eviction.
    lru_index: BTreeMap<(u64, u64), ()>,
    access_clock: u64,
    used_bytes: usize,
    store_attempts: u64,
    store_successes: u64,
    store_rejections: u64,
    restore_hits: u64,
    restore_misses: u64,
    evictions_lru: u64,
    evictions_ttl: u64,
    invalidations: u64,
    blocking_reason_counts: BTreeMap<&'static str, u64>,
}

impl Default for BfCacheStore {
    fn default() -> Self {
        Self::new(BfCacheConfig::default())
    }
}

impl BfCacheStore {
    /// Creates a new BFCache store with the provided configuration.
    pub fn new(config: BfCacheConfig) -> Self {
        Self {
            config: BfCacheConfig {
                max_entries: config.max_entries.max(1),
                max_bytes: config.max_bytes.max(1),
                ttl_ms: config.ttl_ms.max(0.0),
                enforce_no_store: config.enforce_no_store,
            },
            entries: HashMap::new(),
            lru_index: BTreeMap::new(),
            access_clock: 0,
            used_bytes: 0,
            store_attempts: 0,
            store_successes: 0,
            store_rejections: 0,
            restore_hits: 0,
            restore_misses: 0,
            evictions_lru: 0,
            evictions_ttl: 0,
            invalidations: 0,
            blocking_reason_counts: BTreeMap::new(),
        }
    }

    /// Returns the active BFCache configuration.
    #[inline]
    pub fn config(&self) -> BfCacheConfig {
        self.config
    }

    /// Number of pages currently cached.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no pages are currently cached.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Current total estimated bytes occupied by cached entries.
    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Evaluates whether a page with `signals` and `entry_bytes` is eligible under
    /// this store's policy.
    pub fn evaluate_eligibility(
        &self,
        signals: &BfCachePageSignals,
        entry_bytes: usize,
    ) -> BfCacheEligibility {
        let mut reasons = match signals.evaluate_eligibility() {
            BfCacheEligibility::Eligible => Vec::new(),
            BfCacheEligibility::NotEligible(r) => r,
        };
        if !self.config.enforce_no_store {
            reasons.retain(|r| !matches!(r, BfCacheBlockingReason::CacheControlNoStore));
        }
        if entry_bytes > self.config.max_bytes {
            reasons.push(BfCacheBlockingReason::EntryExceedsBudget {
                entry_bytes,
                budget_bytes: self.config.max_bytes,
            });
        }
        if reasons.is_empty() {
            BfCacheEligibility::Eligible
        } else {
            BfCacheEligibility::NotEligible(reasons)
        }
    }

    /// Stores a committed page snapshot if it satisfies all Chrome-aligned
    /// eligibility rules and memory budgets, evicting expired and LRU entries as needed.
    pub fn store(
        &mut self,
        mut entry: BfCacheEntry,
        signals: &BfCachePageSignals,
        now_ms: f64,
    ) -> BfCacheStoreOutcome {
        self.store_attempts += 1;
        let _ = self.evict_expired(now_ms);

        let entry_bytes = entry.estimated_bytes();
        if let BfCacheEligibility::NotEligible(reasons) =
            self.evaluate_eligibility(signals, entry_bytes)
        {
            self.store_rejections += 1;
            for reason in &reasons {
                *self
                    .blocking_reason_counts
                    .entry(reason.reason_code())
                    .or_insert(0) += 1;
            }
            return BfCacheStoreOutcome::Rejected(reasons);
        }

        let nav_id = entry.navigation_id;
        if self.entries.contains_key(&nav_id) {
            let _ = self.remove_internal(nav_id);
        }

        let evicted_count = self.evict_lru_for(entry_bytes);

        self.access_clock = self.access_clock.wrapping_add(1);
        entry.last_accessed_tick = self.access_clock;
        self.used_bytes += entry_bytes;
        self.lru_index.insert((entry.last_accessed_tick, nav_id), ());
        self.entries.insert(nav_id, entry);
        self.store_successes += 1;

        BfCacheStoreOutcome::Stored { evicted_count }
    }

    /// Restores a cached page by `navigation_id` (popping it from BFCache just
    /// like a browser activating a frozen document) and measures restore latency.
    pub fn restore_by_navigation_id(
        &mut self,
        navigation_id: u64,
        now_ms: f64,
    ) -> Option<BfCacheRestoreResult> {
        let _ = self.evict_expired(now_ms);
        let start = Instant::now();
        let mut entry = match self.remove_internal(navigation_id) {
            Some(e) => e,
            None => {
                self.restore_misses += 1;
                return None;
            }
        };
        let age_ms = (now_ms - entry.committed_at_ms).max(0.0);
        if self.config.ttl_ms > 0.0 && age_ms > self.config.ttl_ms {
            self.evictions_ttl += 1;
            self.restore_misses += 1;
            return None;
        }
        entry.restore_count += 1;
        let display_list = entry.restore_display_list();
        let restore_duration_us = start.elapsed().as_micros() as u64;
        self.restore_hits += 1;
        Some(BfCacheRestoreResult {
            entry,
            display_list,
            restore_duration_us,
            age_ms,
        })
    }

    /// Restores the most recently committed cached page matching `url`.
    pub fn restore_by_url(&mut self, url: &str, now_ms: f64) -> Option<BfCacheRestoreResult> {
        let _ = self.evict_expired(now_ms);
        let nav_id = self
            .entries
            .values()
            .filter(|e| e.url == url)
            .max_by_key(|e| e.last_accessed_tick)
            .map(|e| e.navigation_id);
        match nav_id {
            Some(id) => self.restore_by_navigation_id(id, now_ms),
            None => {
                self.restore_misses += 1;
                None
            }
        }
    }

    /// Non-destructively inspects a cached entry by `navigation_id`.
    #[inline]
    pub fn peek(&self, navigation_id: u64) -> Option<&BfCacheEntry> {
        self.entries.get(&navigation_id)
    }

    /// Evicts all entries older than `config.ttl_ms` at `now_ms`.
    pub fn evict_expired(&mut self, now_ms: f64) -> usize {
        if self.config.ttl_ms <= 0.0 {
            return 0;
        }
        let expired: Vec<u64> = self
            .entries
            .values()
            .filter(|e| (now_ms - e.committed_at_ms) > self.config.ttl_ms)
            .map(|e| e.navigation_id)
            .collect();
        let count = expired.len();
        for id in expired {
            if self.remove_internal(id).is_some() {
                self.evictions_ttl += 1;
            }
        }
        count
    }

    /// Invalidates all cached entries belonging to `origin` (e.g., on `Clear-Site-Data`).
    pub fn invalidate_origin(&mut self, origin: &str) -> usize {
        let ids: Vec<u64> = self
            .entries
            .values()
            .filter(|e| e.origin == origin)
            .map(|e| e.navigation_id)
            .collect();
        let count = ids.len();
        for id in ids {
            if self.remove_internal(id).is_some() {
                self.invalidations += 1;
            }
        }
        count
    }

    /// Clears all entries from the BFCache store.
    pub fn clear(&mut self) {
        let count = self.entries.len() as u64;
        self.entries.clear();
        self.lru_index.clear();
        self.used_bytes = 0;
        self.invalidations += count;
    }

    /// Returns diagnostic statistics for this BFCache store.
    pub fn stats(&self) -> BfCacheStoreStats {
        BfCacheStoreStats {
            cached_entries: self.entries.len(),
            used_bytes: self.used_bytes,
            max_entries: self.config.max_entries,
            max_bytes: self.config.max_bytes,
            store_attempts: self.store_attempts,
            store_successes: self.store_successes,
            store_rejections: self.store_rejections,
            restore_hits: self.restore_hits,
            restore_misses: self.restore_misses,
            evictions_lru: self.evictions_lru,
            evictions_ttl: self.evictions_ttl,
            invalidations: self.invalidations,
            blocking_reason_counts: self.blocking_reason_counts.clone(),
        }
    }

    fn remove_internal(&mut self, navigation_id: u64) -> Option<BfCacheEntry> {
        let entry = self.entries.remove(&navigation_id)?;
        self.lru_index
            .remove(&(entry.last_accessed_tick, navigation_id));
        self.used_bytes = self.used_bytes.saturating_sub(entry.estimated_bytes());
        Some(entry)
    }

    fn evict_lru_for(&mut self, incoming_bytes: usize) -> usize {
        let mut evicted = 0usize;
        while self.entries.len() >= self.config.max_entries
            || self.used_bytes + incoming_bytes > self.config.max_bytes
        {
            let Some(&(_, victim_id)) = self.lru_index.keys().next() else {
                break;
            };
            if self.remove_internal(victim_id).is_some() {
                evicted += 1;
                self.evictions_lru += 1;
            } else {
                break;
            }
        }
        evicted
    }
}

/// Extracts `scheme://host[:port]` origin from a URL string.
fn extract_origin(url: &str) -> String {
    if let Some(scheme_end) = url.find("://") {
        let after_scheme = &url[scheme_end + 3..];
        let authority_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        format!("{}://{}", &url[..scheme_end], &after_scheme[..authority_end])
    } else {
        "null".to_string()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. L-24: `requestIdleCallback` Frame-Budget Scheduler
// ─────────────────────────────────────────────────────────────────────────────

/// Standard 60 Hz frame budget in milliseconds.
pub const DEFAULT_FRAME_BUDGET_MS: f64 = 1000.0 / 60.0;

/// W3C `requestIdleCallback` maximum idle slice cap (`50ms`) so input latency
/// remains responsive even when no frames are scheduled.
pub const MAX_IDLE_SLICE_MS: f64 = 50.0;

/// Minimum remaining frame slack (in ms) required to start a non-timed-out idle task.
pub const DEFAULT_MIN_RUNNABLE_SLACK_MS: f64 = 0.5;

/// Opaque handle returned when scheduling an idle callback, usable for cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IdleTaskHandle(pub u64);

impl IdleTaskHandle {
    /// Returns the raw numeric handle ID.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for IdleTaskHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdleTask({})", self.0)
    }
}

/// Priority hint for cooperative idle tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum IdlePriority {
    Low = 0,
    #[default]
    Normal = 1,
    High = 2,
}

/// Scheduling options mirroring W3C `IdleRequestOptions` plus diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleTaskOptions {
    /// Optional timeout in milliseconds after which the task MUST execute
    /// with `did_timeout == true`, even when frame slack is zero.
    pub timeout_ms: Option<f64>,
    /// Relative priority among non-expired idle tasks.
    pub priority: IdlePriority,
    /// Optional diagnostic label for profiling and telemetry.
    pub label: String,
}

impl Default for IdleTaskOptions {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            priority: IdlePriority::Normal,
            label: String::new(),
        }
    }
}

impl IdleTaskOptions {
    /// Creates options with an explicit `timeout_ms` deadline.
    pub fn with_timeout(timeout_ms: f64) -> Self {
        Self {
            timeout_ms: Some(timeout_ms.max(0.0)),
            ..Self::default()
        }
    }

    /// Sets the task priority.
    pub fn priority(mut self, priority: IdlePriority) -> Self {
        self.priority = priority;
        self
    }

    /// Sets a diagnostic label for the task.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }
}

/// W3C-aligned `IdleDeadline` passed to an executing idle callback (`L-24`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdleDeadline {
    frame_deadline_ms: f64,
    current_time_ms: f64,
    did_timeout: bool,
    max_slice_ms: f64,
}

impl IdleDeadline {
    /// Constructs a new `IdleDeadline`.
    pub fn new(
        current_time_ms: f64,
        frame_deadline_ms: f64,
        did_timeout: bool,
        max_slice_ms: f64,
    ) -> Self {
        Self {
            frame_deadline_ms,
            current_time_ms,
            did_timeout,
            max_slice_ms: max_slice_ms.max(0.0),
        }
    }

    /// Returns remaining milliseconds in the current idle period, clamped to
    /// `[0.0, MAX_IDLE_SLICE_MS]`. Returns `0.0` when `did_timeout` is `true`
    /// or the frame deadline has already passed.
    #[inline]
    pub fn time_remaining(&self) -> f64 {
        if self.did_timeout {
            return 0.0;
        }
        (self.frame_deadline_ms - self.current_time_ms).clamp(0.0, self.max_slice_ms)
    }

    /// Returns `true` if this task was forced to run because its `timeout` expired.
    #[inline]
    pub fn did_timeout(&self) -> bool {
        self.did_timeout
    }

    /// Returns `true` if no idle time remains in the current frame slice.
    #[inline]
    pub fn is_exhausted(&self) -> bool {
        self.time_remaining() <= 0.0
    }
}

/// Outcome returned by an idle callback closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleTaskOutcome {
    /// Task finished its work and should be removed from the queue.
    Completed,
    /// Task yielded cooperatively before finishing and should be re-queued for
    /// a future idle slice.
    Yielded,
}

/// Execution trace record for one task invocation inside an idle slice.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleExecutionRecord {
    pub handle: IdleTaskHandle,
    pub label: String,
    pub did_timeout: bool,
    pub started_at_ms: f64,
    pub duration_ms: f64,
    pub outcome: IdleTaskOutcome,
}

/// Summary of one VSync frame's idle-callback execution slice.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleSliceReport {
    pub frame_start_ms: f64,
    pub frame_deadline_ms: f64,
    pub initial_slack_ms: f64,
    pub remaining_slack_ms: f64,
    pub executed: Vec<IdleExecutionRecord>,
    pub forced_timeout_count: usize,
    pub yielded_due_to_budget: bool,
    pub pending_remaining: usize,
}

/// Diagnostic counters for [`IdleCallbackScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct IdleSchedulerStats {
    pub pending_tasks: usize,
    pub total_scheduled: u64,
    pub total_completed: u64,
    pub total_cancelled: u64,
    pub total_forced_timeouts: u64,
    pub total_yields: u64,
    pub total_idle_time_used_ms: f64,
    pub frames_processed: u64,
}

type IdleCallbackFn = Box<dyn FnMut(IdleDeadline) -> (IdleTaskOutcome, f64)>;

struct QueuedIdleTask {
    handle: IdleTaskHandle,
    registered_at_ms: f64,
    timeout_deadline_ms: Option<f64>,
    priority: IdlePriority,
    label: String,
    callback: Option<IdleCallbackFn>,
}

/// Frame-budget `requestIdleCallback` scheduler (`L-24`).
///
/// Runs background tasks inside the remaining VSync frame slack, enforces
/// `timeout` deadlines by forcing execution when expired, caps `time_remaining()`
/// at 50ms per W3C spec, and yields cleanly when frame budget is exhausted.
pub struct IdleCallbackScheduler {
    tasks: VecDeque<QueuedIdleTask>,
    next_handle: u64,
    min_runnable_slack_ms: f64,
    max_slice_ms: f64,
    total_scheduled: u64,
    total_completed: u64,
    total_cancelled: u64,
    total_forced_timeouts: u64,
    total_yields: u64,
    total_idle_time_used_ms: f64,
    frames_processed: u64,
}

impl fmt::Debug for IdleCallbackScheduler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdleCallbackScheduler")
            .field("pending_tasks", &self.tasks.len())
            .field("min_runnable_slack_ms", &self.min_runnable_slack_ms)
            .field("max_slice_ms", &self.max_slice_ms)
            .field("total_scheduled", &self.total_scheduled)
            .field("total_completed", &self.total_completed)
            .field("total_forced_timeouts", &self.total_forced_timeouts)
            .finish()
    }
}

impl Default for IdleCallbackScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleCallbackScheduler {
    /// Creates a new idle callback scheduler with W3C-aligned defaults.
    pub fn new() -> Self {
        Self {
            tasks: VecDeque::new(),
            next_handle: 1,
            min_runnable_slack_ms: DEFAULT_MIN_RUNNABLE_SLACK_MS,
            max_slice_ms: MAX_IDLE_SLICE_MS,
            total_scheduled: 0,
            total_completed: 0,
            total_cancelled: 0,
            total_forced_timeouts: 0,
            total_yields: 0,
            total_idle_time_used_ms: 0.0,
            frames_processed: 0,
        }
    }

    /// Configures the minimum slack threshold (in ms) required to start a
    /// non-timed-out idle task.
    pub fn with_min_runnable_slack_ms(mut self, min_slack_ms: f64) -> Self {
        self.min_runnable_slack_ms = min_slack_ms.max(0.0);
        self
    }

    /// Number of currently queued idle tasks.
    #[inline]
    pub fn pending_count(&self) -> usize {
        self.tasks.len()
    }

    /// Returns `true` if no idle tasks are queued.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Schedules an idle callback closure that receives an [`IdleDeadline`] and
    /// returns `(IdleTaskOutcome, simulated_or_measured_duration_ms)`.
    pub fn request_idle_callback<F>(
        &mut self,
        now_ms: f64,
        options: IdleTaskOptions,
        callback: F,
    ) -> IdleTaskHandle
    where
        F: FnMut(IdleDeadline) -> (IdleTaskOutcome, f64) + 'static,
    {
        let handle = IdleTaskHandle(self.next_handle);
        self.next_handle = self.next_handle.wrapping_add(1);
        let timeout_deadline_ms = options.timeout_ms.map(|t| now_ms + t.max(0.0));
        self.tasks.push_back(QueuedIdleTask {
            handle,
            registered_at_ms: now_ms,
            timeout_deadline_ms,
            priority: options.priority,
            label: options.label,
            callback: Some(Box::new(callback)),
        });
        self.total_scheduled += 1;
        handle
    }

    /// Schedules a pull-based idle task (without a closure) to be driven via
    /// [`Self::poll_next_task`].
    pub fn schedule_task(&mut self, now_ms: f64, options: IdleTaskOptions) -> IdleTaskHandle {
        let handle = IdleTaskHandle(self.next_handle);
        self.next_handle = self.next_handle.wrapping_add(1);
        let timeout_deadline_ms = options.timeout_ms.map(|t| now_ms + t.max(0.0));
        self.tasks.push_back(QueuedIdleTask {
            handle,
            registered_at_ms: now_ms,
            timeout_deadline_ms,
            priority: options.priority,
            label: options.label,
            callback: None,
        });
        self.total_scheduled += 1;
        handle
    }

    /// Cancels a pending idle callback by handle (`cancelIdleCallback`).
    pub fn cancel_idle_callback(&mut self, handle: IdleTaskHandle) -> bool {
        if let Some(pos) = self.tasks.iter().position(|t| t.handle == handle) {
            self.tasks.remove(pos);
            self.total_cancelled += 1;
            true
        } else {
            false
        }
    }

    /// Polls the highest-priority runnable task for a pull-based runner at
    /// `now_ms` with `frame_deadline_ms`.
    ///
    /// Expired timeout tasks are returned even if `frame_deadline_ms <= now_ms`.
    /// Non-expired tasks are returned only while remaining slack >= `min_runnable_slack_ms`.
    pub fn poll_next_task(
        &mut self,
        now_ms: f64,
        frame_deadline_ms: f64,
    ) -> Option<(IdleTaskHandle, String, IdleDeadline)> {
        let (idx, did_timeout) = self.select_next_task_index(now_ms, frame_deadline_ms)?;
        let task = self.tasks.remove(idx)?;
        let deadline = IdleDeadline::new(now_ms, frame_deadline_ms, did_timeout, self.max_slice_ms);
        if did_timeout {
            self.total_forced_timeouts += 1;
        }
        self.total_completed += 1;
        Some((task.handle, task.label, deadline))
    }

    /// Executes eligible idle callbacks within `[idle_start_ms, frame_deadline_ms]`.
    ///
    /// - Tasks whose `timeout` has expired (`current_ms >= timeout_deadline_ms`)
    ///   are executed immediately with `did_timeout == true` even if slack is `0.0`.
    /// - Non-expired tasks execute in `(priority DESC, handle ASC)` order while
    ///   remaining frame slack >= `min_runnable_slack_ms`.
    /// - Tasks that return [`IdleTaskOutcome::Yielded`] are re-queued at the back
    ///   for the next frame (never re-run in the same exhausted slice).
    pub fn run_idle_slice(&mut self, idle_start_ms: f64, frame_deadline_ms: f64) -> IdleSliceReport {
        self.frames_processed += 1;
        let initial_slack_ms = (frame_deadline_ms - idle_start_ms).clamp(0.0, self.max_slice_ms);
        let mut current_ms = idle_start_ms;
        let mut executed = Vec::new();
        let mut forced_timeout_count = 0usize;
        let mut deferred_yields: Vec<QueuedIdleTask> = Vec::new();

        while let Some((idx, did_timeout)) = self.select_next_task_index(current_ms, frame_deadline_ms)
        {
            let Some(mut task) = self.tasks.remove(idx) else {
                break;
            };
            let deadline =
                IdleDeadline::new(current_ms, frame_deadline_ms, did_timeout, self.max_slice_ms);
            let started_at_ms = current_ms;

            let (outcome, raw_duration) = if let Some(ref mut cb) = task.callback {
                cb(deadline)
            } else {
                (IdleTaskOutcome::Completed, 0.0)
            };
            let duration_ms = if raw_duration.is_finite() && raw_duration >= 0.0 {
                raw_duration
            } else {
                0.0
            };

            current_ms += duration_ms;
            self.total_idle_time_used_ms += duration_ms;
            if did_timeout {
                forced_timeout_count += 1;
                self.total_forced_timeouts += 1;
            }

            executed.push(IdleExecutionRecord {
                handle: task.handle,
                label: task.label.clone(),
                did_timeout,
                started_at_ms,
                duration_ms,
                outcome,
            });

            match outcome {
                IdleTaskOutcome::Completed => {
                    self.total_completed += 1;
                }
                IdleTaskOutcome::Yielded => {
                    self.total_yields += 1;
                    // Clear expired timeout on yielded task if it already fired,
                    // or keep remaining timeout for next slice.
                    if did_timeout {
                        task.timeout_deadline_ms = None;
                    }
                    deferred_yields.push(task);
                }
            }
        }

        // Re-enqueue tasks that cooperatively yielded so they resume on the next frame.
        for task in deferred_yields {
            self.tasks.push_back(task);
        }

        let remaining_slack_ms = (frame_deadline_ms - current_ms).clamp(0.0, self.max_slice_ms);
        let yielded_due_to_budget =
            !self.tasks.is_empty() && remaining_slack_ms < self.min_runnable_slack_ms;

        IdleSliceReport {
            frame_start_ms: idle_start_ms,
            frame_deadline_ms,
            initial_slack_ms,
            remaining_slack_ms,
            executed,
            forced_timeout_count,
            yielded_due_to_budget,
            pending_remaining: self.tasks.len(),
        }
    }

    /// Returns diagnostic statistics for the idle callback scheduler.
    pub fn stats(&self) -> IdleSchedulerStats {
        IdleSchedulerStats {
            pending_tasks: self.tasks.len(),
            total_scheduled: self.total_scheduled,
            total_completed: self.total_completed,
            total_cancelled: self.total_cancelled,
            total_forced_timeouts: self.total_forced_timeouts,
            total_yields: self.total_yields,
            total_idle_time_used_ms: self.total_idle_time_used_ms,
            frames_processed: self.frames_processed,
        }
    }

    /// Selects the next runnable task index and whether it is running due to timeout.
    fn select_next_task_index(
        &self,
        current_ms: f64,
        frame_deadline_ms: f64,
    ) -> Option<(usize, bool)> {
        if self.tasks.is_empty() {
            return None;
        }

        // 1. Check for expired timeout tasks first (earliest deadline wins).
        let mut best_expired: Option<(usize, f64, u64)> = None;
        for (idx, task) in self.tasks.iter().enumerate() {
            if let Some(deadline) = task.timeout_deadline_ms {
                if current_ms >= deadline {
                    let replace = match best_expired {
                        None => true,
                        Some((_, best_dl, best_handle)) => {
                            deadline < best_dl
                                || ((deadline - best_dl).abs() <= 1e-9
                                    && task.handle.raw() < best_handle)
                        }
                    };
                    if replace {
                        best_expired = Some((idx, deadline, task.handle.raw()));
                    }
                }
            }
        }
        if let Some((idx, _, _)) = best_expired {
            return Some((idx, true));
        }

        // 2. Otherwise, require remaining frame slack >= min_runnable_slack_ms.
        let remaining = (frame_deadline_ms - current_ms).clamp(0.0, self.max_slice_ms);
        if remaining < self.min_runnable_slack_ms {
            return None;
        }

        // Pick highest priority, breaking ties by earliest registration / handle.
        let mut best_idx: Option<(usize, IdlePriority, f64, u64)> = None;
        for (idx, task) in self.tasks.iter().enumerate() {
            let replace = match best_idx {
                None => true,
                Some((_, best_prio, best_reg, best_handle)) => {
                    task.priority > best_prio
                        || (task.priority == best_prio
                            && (task.registered_at_ms < best_reg
                                || ((task.registered_at_ms - best_reg).abs() <= 1e-9
                                    && task.handle.raw() < best_handle)))
                }
            };
            if replace {
                best_idx = Some((idx, task.priority, task.registered_at_ms, task.handle.raw()));
            }
        }
        best_idx.map(|(idx, _, _, _)| (idx, false))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. Unified Retained Frame Coordinator
// ─────────────────────────────────────────────────────────────────────────────

/// Aggregate snapshot of all five subsystems in [`RetainedFrameCoordinator`].
#[derive(Debug, Clone)]
pub struct FrameCoordinatorSummary {
    pub display_list: RetainedDisplayListStats,
    pub decoded_images: DecodedImageCacheStats,
    pub lazy_images: LazySchedulerStats,
    pub bfcache: BfCacheStoreStats,
    pub idle_scheduler: IdleSchedulerStats,
}

/// Cohesive frame-pipeline facade combining:
/// - `L-18` [`RetainedDisplayList`]
/// - `L-11` [`DecodedImageCache`]
/// - `L-12` [`LazyImageScheduler`]
/// - `L-22`/`L-23` [`BfCacheStore`]
/// - `L-24` [`IdleCallbackScheduler`]
#[derive(Debug)]
pub struct RetainedFrameCoordinator {
    pub display_list: RetainedDisplayList,
    pub image_cache: DecodedImageCache,
    pub lazy_scheduler: LazyImageScheduler,
    pub bfcache: BfCacheStore,
    pub idle_scheduler: IdleCallbackScheduler,
    current_url: String,
    current_title: String,
    current_scroll: (f32, f32),
    current_zoom: f32,
    current_viewport: RectF,
}

impl Default for RetainedFrameCoordinator {
    fn default() -> Self {
        Self::new(RectF::new(0.0, 0.0, 1280.0, 720.0))
    }
}

impl RetainedFrameCoordinator {
    /// Creates a new coordinator initialized for `viewport`.
    pub fn new(viewport: RectF) -> Self {
        Self {
            display_list: RetainedDisplayList::new(),
            image_cache: DecodedImageCache::with_default_budget(),
            lazy_scheduler: LazyImageScheduler::with_default_config(),
            bfcache: BfCacheStore::default(),
            idle_scheduler: IdleCallbackScheduler::new(),
            current_url: String::new(),
            current_title: String::new(),
            current_scroll: (0.0, 0.0),
            current_zoom: 1.0,
            current_viewport: viewport,
        }
    }

    /// Sets the active page metadata (URL, title, zoom).
    pub fn set_active_document(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
        zoom: f32,
    ) {
        self.current_url = url.into();
        self.current_title = title.into();
        self.current_zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
    }

    /// Updates scroll offset and evaluates lazy-image viewport scheduling.
    pub fn on_scroll(
        &mut self,
        scroll_x: f32,
        scroll_y: f32,
        now_ms: f64,
    ) -> Vec<LazyLoadAction> {
        self.current_scroll = (scroll_x, scroll_y);
        let vp = RectF::new(
            scroll_x,
            scroll_y,
            self.current_viewport.width,
            self.current_viewport.height,
        );
        self.lazy_scheduler.update_viewport(vp, now_ms)
    }

    /// Commits the current page into BFCache before navigating away.
    pub fn commit_current_page_to_bfcache(
        &mut self,
        navigation_id: u64,
        signals: &BfCachePageSignals,
        extra_state_bytes: usize,
        now_ms: f64,
    ) -> BfCacheStoreOutcome {
        let entry = BfCacheEntry::capture(
            navigation_id,
            self.current_url.clone(),
            self.current_title.clone(),
            self.current_scroll.0,
            self.current_scroll.1,
            self.current_zoom,
            self.current_viewport,
            &self.display_list,
            extra_state_bytes,
            now_ms,
        );
        self.bfcache.store(entry, signals, now_ms)
    }

    /// Restores a previously cached page from BFCache into the active coordinator
    /// state (URL, title, scroll offset, zoom, viewport, and retained display list).
    pub fn restore_page_from_bfcache(
        &mut self,
        navigation_id: u64,
        now_ms: f64,
    ) -> Option<BfCacheRestoreResult> {
        let restored = self
            .bfcache
            .restore_by_navigation_id(navigation_id, now_ms)?;
        self.current_url = restored.entry.url.clone();
        self.current_title = restored.entry.title.clone();
        self.current_scroll = (restored.entry.scroll_x, restored.entry.scroll_y);
        self.current_zoom = restored.entry.zoom;
        self.current_viewport = restored.entry.viewport;
        self.display_list = restored.display_list.clone();
        Some(restored)
    }

    /// Runs idle callbacks in the remaining slack of the current VSync frame.
    pub fn run_frame_idle_work(
        &mut self,
        idle_start_ms: f64,
        frame_deadline_ms: f64,
    ) -> IdleSliceReport {
        self.idle_scheduler
            .run_idle_slice(idle_start_ms, frame_deadline_ms)
    }

    /// Returns a unified telemetry summary across all five subsystems.
    pub fn summary(&self) -> FrameCoordinatorSummary {
        FrameCoordinatorSummary {
            display_list: self.display_list.stats(),
            decoded_images: self.image_cache.stats(),
            lazy_images: self.lazy_scheduler.stats(),
            bfcache: self.bfcache.stats(),
            idle_scheduler: self.idle_scheduler.stats(),
        }
    }
}
