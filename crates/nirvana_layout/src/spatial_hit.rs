#![forbid(unsafe_code)]

//! Phase 2/10 Spatial Hit-Test & Coordinate Overflow Guard subsystem.
//!
//! This module provides four tightly integrated capabilities:
//!
//! - **S-06 (`SpatialHitIndex`)**: Uniform spatial hash grid combined with a CSS
//!   stacking-context Z-order resolver for `O(1)` / `O(log N)` hit-testing on
//!   10,000+ layout boxes, honoring `z-index`, `pointer-events: none`,
//!   `visibility: hidden`, and ancestor `overflow: hidden` / `clip_rect` clipping.
//! - **S-07 (`HitTransform2D`, `StickyConstraint`, `FixedAnchor`)**: Transform- and
//!   sticky/fixed-aware hit-testing with 2D affine inverse mapping from viewport
//!   or screen coordinates to local box coordinates, `position: sticky` viewport
//!   clamping, and `position: fixed` viewport locking.
//! - **C-37 (`SafeCoord`, `SafeRect`, `ScrollExtent`)**: `f64` intermediate
//!   geometry math and `NaN` / `Inf` / giant-box (`1e9 px`) overflow-safe clamping
//!   for rectangles, scroll extents, and hit-test queries.
//! - **M-01 (Iterative Traversal)**: Explicit-stack, recursion-free tree insertion,
//!   stacking-context resolution, and hit traversal so 50,000-node deep DOM trees
//!   never stack-overflow.

use crate::box_type::{BoxType, LayoutBox};
use nirvana_core::arena::Id;
use nirvana_core::geometry::{Point, Rect, Size};
use nirvana_dom::node::Node;
use nirvana_style::compute::StyleTree;
use nirvana_style::effects::{Mat4, TransformOp};
use nirvana_style::values::{ComputedValues, Length, Overflow, Position, Transform2d};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::{Add, Neg, Sub};

/// Maximum finite coordinate magnitude permitted in layout/hit-test space (`1e9 px`).
pub const MAX_SAFE_COORD: f64 = 1.0e9_f64;

/// Minimum finite coordinate magnitude permitted in layout/hit-test space (`-1e9 px`).
pub const MIN_SAFE_COORD: f64 = -1.0e9_f64;

/// Maximum finite extent (width or height) permitted for a sanitized rectangle (`2e9 px`).
pub const MAX_SAFE_EXTENT: f64 = 2.0e9_f64;

/// Default uniform spatial hash grid cell size in CSS pixels.
pub const DEFAULT_GRID_CELL_SIZE: f64 = 128.0_f64;

/// Minimum allowed spatial hash grid cell size in CSS pixels.
pub const MIN_GRID_CELL_SIZE: f64 = 16.0_f64;

/// Maximum allowed spatial hash grid cell size in CSS pixels.
pub const MAX_GRID_CELL_SIZE: f64 = 4096.0_f64;

/// Maximum number of grid cells a single box may span before being placed in
/// the oversized fallback list (prevents OOM/hang on giant `1e9 px` boxes).
pub const MAX_CELLS_PER_BOX: usize = 256;

/// General floating-point comparison tolerance for 2D geometry predicates.
pub const GEOM_EPSILON: f64 = 1.0e-6_f64;

/// Determinant threshold below which a 2D affine matrix is treated as singular.
pub const SINGULAR_DET_EPSILON: f64 = 1.0e-12_f64;

/// Hard safety limit on iterative tree depth metadata (still processes all nodes
/// without recursion; used for diagnostics and cycle/runaway guards if needed).
pub const DEFAULT_MAX_TREE_DEPTH: u32 = 1_000_000;

// ============================================================================
// C-37: Coordinate Sanitization & Audit Telemetry
// ============================================================================

/// Outcome of sanitizing a single raw floating-point coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SanitizeOutcome {
    /// Input was finite and already within `[MIN_SAFE_COORD, MAX_SAFE_COORD]`.
    Clean,
    /// Input was finite but exceeded `[-1e9, 1e9]` and was clamped.
    Clamped,
    /// Input was `NaN` or `±Inf` and was replaced with a safe fallback (`0.0` or bound).
    ReplacedNonFinite,
}

/// Summary of coordinate sanitization events during an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoordGuardStats {
    /// Number of `NaN` values encountered and neutralized.
    pub nan_count: u64,
    /// Number of `+Inf` or `-Inf` values encountered and neutralized.
    pub inf_count: u64,
    /// Number of finite values exceeding `±1e9 px` clamped to bounds.
    pub clamped_count: u64,
    /// Number of negative extents clamped to `0.0`.
    pub negative_size_count: u64,
    /// Number of singular transforms rejected during inverse mapping.
    pub singular_transform_count: u64,
}

impl CoordGuardStats {
    /// Creates an empty statistics counter.
    #[inline]
    pub const fn new() -> Self {
        Self {
            nan_count: 0,
            inf_count: 0,
            clamped_count: 0,
            negative_size_count: 0,
            singular_transform_count: 0,
        }
    }

    /// Returns `true` if any sanitization or clamping occurred.
    #[inline]
    pub const fn had_anomalies(&self) -> bool {
        self.nan_count > 0
            || self.inf_count > 0
            || self.clamped_count > 0
            || self.negative_size_count > 0
            || self.singular_transform_count > 0
    }

    /// Total number of guarded anomalies recorded.
    #[inline]
    pub const fn total_anomalies(&self) -> u64 {
        self.nan_count
            + self.inf_count
            + self.clamped_count
            + self.negative_size_count
            + self.singular_transform_count
    }

    /// Merges another `CoordGuardStats` into `self`.
    #[inline]
    pub fn merge(&mut self, other: &Self) {
        self.nan_count += other.nan_count;
        self.inf_count += other.inf_count;
        self.clamped_count += other.clamped_count;
        self.negative_size_count += other.negative_size_count;
        self.singular_transform_count += other.singular_transform_count;
    }

    /// Records a raw `f64` sanitization check and returns the sanitized value.
    #[inline]
    pub fn sanitize_f64(&mut self, value: f64, min_bound: f64, max_bound: f64) -> f64 {
        if value.is_nan() {
            self.nan_count += 1;
            return 0.0_f64.clamp(min_bound, max_bound);
        }
        if value.is_infinite() {
            self.inf_count += 1;
            return if value.is_sign_positive() {
                max_bound
            } else {
                min_bound
            };
        }
        if value < min_bound {
            self.clamped_count += 1;
            return min_bound;
        }
        if value > max_bound {
            self.clamped_count += 1;
            return max_bound;
        }
        value
    }

    /// Records a raw `f64` extent (width/height) check, clamping negative values to `0.0`.
    #[inline]
    pub fn sanitize_extent(&mut self, value: f64) -> f64 {
        if value.is_nan() {
            self.nan_count += 1;
            return 0.0;
        }
        if value.is_infinite() {
            self.inf_count += 1;
            return if value.is_sign_positive() {
                MAX_SAFE_EXTENT
            } else {
                0.0
            };
        }
        if value < 0.0 {
            self.negative_size_count += 1;
            return 0.0;
        }
        if value > MAX_SAFE_EXTENT {
            self.clamped_count += 1;
            return MAX_SAFE_EXTENT;
        }
        value
    }
}

/// Detailed audit report produced when sanitizing a single `Rect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoordAuditReport {
    pub x_outcome: SanitizeOutcome,
    pub y_outcome: SanitizeOutcome,
    pub width_outcome: SanitizeOutcome,
    pub height_outcome: SanitizeOutcome,
    pub had_negative_extent: bool,
}

impl CoordAuditReport {
    /// Returns `true` if all four components were clean and non-negative.
    #[inline]
    pub const fn is_clean(&self) -> bool {
        matches!(self.x_outcome, SanitizeOutcome::Clean)
            && matches!(self.y_outcome, SanitizeOutcome::Clean)
            && matches!(self.width_outcome, SanitizeOutcome::Clean)
            && matches!(self.height_outcome, SanitizeOutcome::Clean)
            && !self.had_negative_extent
    }
}

// ============================================================================
// C-37: SafeCoord Newtype (Guaranteed Finite, Clamped to [-1e9, 1e9])
// ============================================================================

/// A guaranteed-finite `f64` coordinate clamped to `[MIN_SAFE_COORD, MAX_SAFE_COORD]`.
///
/// Because `SafeCoord` can never be `NaN` or `±Inf`, it implements `Eq`, `Ord`,
/// and deterministic arithmetic without silent `NaN` propagation or `f32` overflow.
#[derive(Debug, Clone, Copy, Default)]
pub struct SafeCoord(f64);

impl SafeCoord {
    /// Zero coordinate (`0.0`).
    pub const ZERO: Self = Self(0.0);

    /// Minimum allowed coordinate (`-1e9`).
    pub const MIN: Self = Self(MIN_SAFE_COORD);

    /// Maximum allowed coordinate (`1e9`).
    pub const MAX: Self = Self(MAX_SAFE_COORD);

    /// Constructs a `SafeCoord` from an `f64`, neutralizing `NaN` to `0.0`
    /// and clamping `±Inf` / out-of-range values to `[-1e9, 1e9]`.
    #[inline]
    pub fn new(value: f64) -> Self {
        Self(Self::clamp_raw(value))
    }

    /// Constructs a `SafeCoord` from an `f32` via `f64` promotion.
    #[inline]
    pub fn from_f32(value: f32) -> Self {
        Self::new(f64::from(value))
    }

    /// Constructs a `SafeCoord` and reports the sanitization outcome.
    #[inline]
    pub fn new_audited(value: f64) -> (Self, SanitizeOutcome) {
        if value.is_nan() {
            return (Self::ZERO, SanitizeOutcome::ReplacedNonFinite);
        }
        if value.is_infinite() {
            let clamped = if value.is_sign_positive() {
                MAX_SAFE_COORD
            } else {
                MIN_SAFE_COORD
            };
            return (Self(clamped), SanitizeOutcome::ReplacedNonFinite);
        }
        if value < MIN_SAFE_COORD {
            return (Self(MIN_SAFE_COORD), SanitizeOutcome::Clamped);
        }
        if value > MAX_SAFE_COORD {
            return (Self(MAX_SAFE_COORD), SanitizeOutcome::Clamped);
        }
        (Self(value), SanitizeOutcome::Clean)
    }

    /// Returns `Some(SafeCoord)` if `value` is finite, or `None` if `NaN`/`Inf`.
    #[inline]
    pub fn try_finite(value: f64) -> Option<Self> {
        if value.is_finite() {
            Some(Self(value.clamp(MIN_SAFE_COORD, MAX_SAFE_COORD)))
        } else {
            None
        }
    }

    /// Clamps a raw `f64` to `[MIN_SAFE_COORD, MAX_SAFE_COORD]`, mapping `NaN` to `0.0`.
    #[inline]
    fn clamp_raw(value: f64) -> f64 {
        if value.is_nan() {
            0.0
        } else if value.is_infinite() {
            if value.is_sign_positive() {
                MAX_SAFE_COORD
            } else {
                MIN_SAFE_COORD
            }
        } else {
            value.clamp(MIN_SAFE_COORD, MAX_SAFE_COORD)
        }
    }

    /// Returns the underlying `f64` value.
    #[inline]
    pub const fn raw(self) -> f64 {
        self.0
    }

    /// Converts to `f32` (guaranteed finite).
    #[inline]
    pub fn to_f32(self) -> f32 {
        self.0 as f32
    }

    /// Checked addition in `f64` intermediate precision, clamped to safe bounds.
    #[inline]
    pub fn saturating_add(self, rhs: Self) -> Self {
        Self::new(self.0 + rhs.0)
    }

    /// Checked subtraction in `f64` intermediate precision, clamped to safe bounds.
    #[inline]
    pub fn saturating_sub(self, rhs: Self) -> Self {
        Self::new(self.0 - rhs.0)
    }

    /// Checked multiplication by an `f64` factor, clamped to safe bounds.
    #[inline]
    pub fn saturating_mul(self, factor: f64) -> Self {
        Self::new(self.0 * factor)
    }

    /// Checked division by an `f64` divisor; returns `None` if divisor is near-zero or non-finite.
    #[inline]
    pub fn checked_div(self, divisor: f64) -> Option<Self> {
        if !divisor.is_finite() || divisor.abs() <= SINGULAR_DET_EPSILON {
            None
        } else {
            Some(Self::new(self.0 / divisor))
        }
    }

    /// Clamps `self` between `min_val` and `max_val` (swapping bounds if inverted).
    #[inline]
    pub fn clamp_range(self, min_val: Self, max_val: Self) -> Self {
        let (lo, hi) = if min_val.0 <= max_val.0 {
            (min_val.0, max_val.0)
        } else {
            (max_val.0, min_val.0)
        };
        Self(self.0.clamp(lo, hi))
    }

    /// Returns the minimum of `self` and `other`.
    #[inline]
    pub fn min(self, other: Self) -> Self {
        Self(self.0.min(other.0))
    }

    /// Returns the maximum of `self` and `other`.
    #[inline]
    pub fn max(self, other: Self) -> Self {
        Self(self.0.max(other.0))
    }

    /// Returns the absolute value.
    #[inline]
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    /// Returns the floor value.
    #[inline]
    pub fn floor(self) -> Self {
        Self(self.0.floor())
    }

    /// Returns the ceiling value.
    #[inline]
    pub fn ceil(self) -> Self {
        Self(self.0.ceil())
    }

    /// Returns the rounded value.
    #[inline]
    pub fn round(self) -> Self {
        Self(self.0.round())
    }

    /// Approximate equality within `GEOM_EPSILON`.
    #[inline]
    pub fn approx_eq(self, other: Self) -> bool {
        (self.0 - other.0).abs() <= GEOM_EPSILON
    }

    /// Linearly interpolates between `self` and `other` with clamped parameter `t`.
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        let t_safe = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
        Self::new(self.0 + (other.0 - self.0) * t_safe)
    }
}

impl PartialEq for SafeCoord {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for SafeCoord {}

impl PartialOrd for SafeCoord {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SafeCoord {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Add for SafeCoord {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        self.saturating_add(rhs)
    }
}

impl Sub for SafeCoord {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        self.saturating_sub(rhs)
    }
}

impl Neg for SafeCoord {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self::Output {
        Self(-self.0)
    }
}

// ============================================================================
// C-37: SafePoint, SafeSize, SafeEdgeInsets, SafeRect, SafeQuad
// ============================================================================

/// A 2D point with overflow-guarded `SafeCoord` components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafePoint {
    pub x: SafeCoord,
    pub y: SafeCoord,
}

impl SafePoint {
    /// Origin `(0, 0)`.
    pub const ZERO: Self = Self {
        x: SafeCoord::ZERO,
        y: SafeCoord::ZERO,
    };

    /// Creates a `SafePoint` from raw `f64` coordinates.
    #[inline]
    pub fn new(x: f64, y: f64) -> Self {
        Self {
            x: SafeCoord::new(x),
            y: SafeCoord::new(y),
        }
    }

    /// Creates a `SafePoint` from `nirvana_core::geometry::Point`.
    #[inline]
    pub fn from_point(p: Point) -> Self {
        Self {
            x: SafeCoord::from_f32(p.x),
            y: SafeCoord::from_f32(p.y),
        }
    }

    /// Converts back to `nirvana_core::geometry::Point`.
    #[inline]
    pub fn to_point(self) -> Point {
        Point::new(self.x.to_f32(), self.y.to_f32())
    }

    /// Translates this point by `(dx, dy)` in `f64` precision.
    #[inline]
    pub fn translate(self, dx: SafeCoord, dy: SafeCoord) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }

    /// Returns the squared Euclidean distance to `other` in `f64`.
    #[inline]
    pub fn distance_sq(self, other: Self) -> f64 {
        let dx = self.x.raw() - other.x.raw();
        let dy = self.y.raw() - other.y.raw();
        dx * dx + dy * dy
    }

    /// Returns the Euclidean distance to `other` in `f64`.
    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        self.distance_sq(other).sqrt()
    }

    /// Clamps this point inside `rect`.
    #[inline]
    pub fn clamp_to_rect(self, rect: &SafeRect) -> Self {
        Self {
            x: self.x.clamp_range(rect.x, rect.right()),
            y: self.y.clamp_range(rect.y, rect.bottom()),
        }
    }

    /// Linearly interpolates between `self` and `other`.
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x.lerp(other.x, t),
            y: self.y.lerp(other.y, t),
        }
    }

    /// Component-wise minimum.
    #[inline]
    pub fn min(self, other: Self) -> Self {
        Self {
            x: self.x.min(other.x),
            y: self.y.min(other.y),
        }
    }

    /// Component-wise maximum.
    #[inline]
    pub fn max(self, other: Self) -> Self {
        Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
        }
    }
}

/// Non-negative 2D size clamped to `[0, MAX_SAFE_COORD]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafeSize {
    pub width: SafeCoord,
    pub height: SafeCoord,
}

impl SafeSize {
    /// Zero size `(0, 0)`.
    pub const ZERO: Self = Self {
        width: SafeCoord::ZERO,
        height: SafeCoord::ZERO,
    };

    /// Creates a non-negative `SafeSize` from raw `f64` dimensions.
    #[inline]
    pub fn new(width: f64, height: f64) -> Self {
        let w = if width.is_nan() || width < 0.0 {
            0.0
        } else if width.is_infinite() {
            MAX_SAFE_COORD
        } else {
            width.min(MAX_SAFE_COORD)
        };
        let h = if height.is_nan() || height < 0.0 {
            0.0
        } else if height.is_infinite() {
            MAX_SAFE_COORD
        } else {
            height.min(MAX_SAFE_COORD)
        };
        Self {
            width: SafeCoord(w),
            height: SafeCoord(h),
        }
    }

    /// Creates a `SafeSize` from `nirvana_core::geometry::Size`.
    #[inline]
    pub fn from_size(s: Size) -> Self {
        Self::new(f64::from(s.width), f64::from(s.height))
    }

    /// Converts back to `nirvana_core::geometry::Size`.
    #[inline]
    pub fn to_size(self) -> Size {
        Size::new(self.width.to_f32(), self.height.to_f32())
    }

    /// Returns `true` if either width or height is `<= GEOM_EPSILON`.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.width.raw() <= 0.0 || self.height.raw() <= 0.0
    }

    /// Computes area in `f64` without overflow.
    #[inline]
    pub fn area(self) -> f64 {
        self.width.raw() * self.height.raw()
    }

    /// Expands size by `(dw, dh)` clamping to non-negative safe bounds.
    #[inline]
    pub fn expand(self, dw: f64, dh: f64) -> Self {
        Self::new(self.width.raw() + dw, self.height.raw() + dh)
    }

    /// Shrinks size by `(dw, dh)` clamping to `>= 0.0`.
    #[inline]
    pub fn shrink(self, dw: f64, dh: f64) -> Self {
        Self::new(self.width.raw() - dw, self.height.raw() - dh)
    }
}

/// Safe edge insets (top, right, bottom, left) in `f64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafeEdgeInsets {
    pub top: SafeCoord,
    pub right: SafeCoord,
    pub bottom: SafeCoord,
    pub left: SafeCoord,
}

impl SafeEdgeInsets {
    /// Zero insets.
    pub const ZERO: Self = Self {
        top: SafeCoord::ZERO,
        right: SafeCoord::ZERO,
        bottom: SafeCoord::ZERO,
        left: SafeCoord::ZERO,
    };

    /// Creates uniform edge insets.
    #[inline]
    pub fn uniform(v: f64) -> Self {
        let c = SafeCoord::new(v);
        Self {
            top: c,
            right: c,
            bottom: c,
            left: c,
        }
    }

    /// Creates edge insets from explicit `(top, right, bottom, left)` values.
    #[inline]
    pub fn new(top: f64, right: f64, bottom: f64, left: f64) -> Self {
        Self {
            top: SafeCoord::new(top),
            right: SafeCoord::new(right),
            bottom: SafeCoord::new(bottom),
            left: SafeCoord::new(left),
        }
    }
}

/// Overflow-safe axis-aligned rectangle using `f64` intermediate geometry math.
///
/// Guarantees finite origin coordinates in `[-1e9, 1e9]` and non-negative
/// dimensions clamped to `[0, 1e9]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafeRect {
    pub x: SafeCoord,
    pub y: SafeCoord,
    pub width: SafeCoord,
    pub height: SafeCoord,
}

impl SafeRect {
    /// Empty zero rectangle at `(0, 0)`.
    pub const ZERO: Self = Self {
        x: SafeCoord::ZERO,
        y: SafeCoord::ZERO,
        width: SafeCoord::ZERO,
        height: SafeCoord::ZERO,
    };

    /// Constructs a `SafeRect` from `(x, y, width, height)` with `NaN`/`Inf`/`1e9` guards.
    #[inline]
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        let size = SafeSize::new(width, height);
        Self {
            x: SafeCoord::new(x),
            y: SafeCoord::new(y),
            width: size.width,
            height: size.height,
        }
    }

    /// Constructs a `SafeRect` from edge coordinates `(left, top, right, bottom)`.
    /// If `right < left` or `bottom < top`, width/height clamp to `0.0`.
    #[inline]
    pub fn from_edges(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        let l = SafeCoord::new(left);
        let t = SafeCoord::new(top);
        let r = SafeCoord::new(right);
        let b = SafeCoord::new(bottom);
        let w = (r.raw() - l.raw()).max(0.0).min(MAX_SAFE_COORD);
        let h = (b.raw() - t.raw()).max(0.0).min(MAX_SAFE_COORD);
        Self {
            x: l,
            y: t,
            width: SafeCoord(w),
            height: SafeCoord(h),
        }
    }

    /// Constructs a `SafeRect` from `nirvana_core::geometry::Rect`.
    #[inline]
    pub fn from_rect(rect: Rect) -> Self {
        Self::new(
            f64::from(rect.x()),
            f64::from(rect.y()),
            f64::from(rect.width()),
            f64::from(rect.height()),
        )
    }

    /// Constructs a `SafeRect` from `Rect` while recording sanitization stats.
    pub fn from_rect_audited(rect: Rect, stats: &mut CoordGuardStats) -> (Self, CoordAuditReport) {
        let raw_x = f64::from(rect.x());
        let raw_y = f64::from(rect.y());
        let raw_w = f64::from(rect.width());
        let raw_h = f64::from(rect.height());

        let (x, x_outcome) = SafeCoord::new_audited(raw_x);
        let (y, y_outcome) = SafeCoord::new_audited(raw_y);

        let mut record_outcome = |raw: f64, outcome: SanitizeOutcome| match outcome {
            SanitizeOutcome::Clean => {}
            SanitizeOutcome::Clamped => stats.clamped_count += 1,
            SanitizeOutcome::ReplacedNonFinite => {
                if raw.is_nan() {
                    stats.nan_count += 1;
                } else {
                    stats.inf_count += 1;
                }
            }
        };
        record_outcome(raw_x, x_outcome);
        record_outcome(raw_y, y_outcome);

        let had_negative_extent = raw_w < 0.0 || raw_h < 0.0;
        let (w_val, w_outcome) = if raw_w < 0.0 {
            stats.negative_size_count += 1;
            (SafeCoord::ZERO, SanitizeOutcome::Clamped)
        } else {
            let (c, o) = SafeCoord::new_audited(raw_w);
            record_outcome(raw_w, o);
            (c, o)
        };
        let (h_val, h_outcome) = if raw_h < 0.0 {
            stats.negative_size_count += 1;
            (SafeCoord::ZERO, SanitizeOutcome::Clamped)
        } else {
            let (c, o) = SafeCoord::new_audited(raw_h);
            record_outcome(raw_h, o);
            (c, o)
        };

        let safe = Self {
            x,
            y,
            width: w_val,
            height: h_val,
        };
        let report = CoordAuditReport {
            x_outcome,
            y_outcome,
            width_outcome: w_outcome,
            height_outcome: h_outcome,
            had_negative_extent,
        };
        (safe, report)
    }

    /// Converts back to `nirvana_core::geometry::Rect`.
    #[inline]
    pub fn to_rect(self) -> Rect {
        Rect::new(
            self.x.to_f32(),
            self.y.to_f32(),
            self.width.to_f32(),
            self.height.to_f32(),
        )
    }

    /// Returns the right edge (`x + width`), clamped to `MAX_SAFE_COORD`.
    #[inline]
    pub fn right(&self) -> SafeCoord {
        self.x + self.width
    }

    /// Returns the bottom edge (`y + height`), clamped to `MAX_SAFE_COORD`.
    #[inline]
    pub fn bottom(&self) -> SafeCoord {
        self.y + self.height
    }

    /// Returns the top-left corner.
    #[inline]
    pub fn top_left(&self) -> SafePoint {
        SafePoint {
            x: self.x,
            y: self.y,
        }
    }

    /// Returns the bottom-right corner.
    #[inline]
    pub fn bottom_right(&self) -> SafePoint {
        SafePoint {
            x: self.right(),
            y: self.bottom(),
        }
    }

    /// Returns the center point in `f64` precision.
    #[inline]
    pub fn center(&self) -> SafePoint {
        SafePoint::new(
            self.x.raw() + self.width.raw() * 0.5,
            self.y.raw() + self.height.raw() * 0.5,
        )
    }

    /// Returns the size of this rectangle.
    #[inline]
    pub fn size(&self) -> SafeSize {
        SafeSize {
            width: self.width,
            height: self.height,
        }
    }

    /// Returns `true` if width or height is `<= 0.0`.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width.raw() <= 0.0 || self.height.raw() <= 0.0
    }

    /// Closed-interval point containment check using `f64` intermediate edges.
    #[inline]
    pub fn contains_point(&self, p: SafePoint) -> bool {
        if self.is_empty() {
            return false;
        }
        let px = p.x.raw();
        let py = p.y.raw();
        let x0 = self.x.raw();
        let y0 = self.y.raw();
        let x1 = (x0 + self.width.raw()).min(MAX_SAFE_COORD);
        let y1 = (y0 + self.height.raw()).min(MAX_SAFE_COORD);
        px >= x0 && px <= x1 && py >= y0 && py <= y1
    }

    /// Half-open `[x, right) x [y, bottom)` point containment check.
    #[inline]
    pub fn contains_point_half_open(&self, p: SafePoint) -> bool {
        if self.is_empty() {
            return false;
        }
        let px = p.x.raw();
        let py = p.y.raw();
        let x0 = self.x.raw();
        let y0 = self.y.raw();
        let x1 = (x0 + self.width.raw()).min(MAX_SAFE_COORD);
        let y1 = (y0 + self.height.raw()).min(MAX_SAFE_COORD);
        px >= x0 && px < x1 && py >= y0 && py < y1
    }

    /// Returns `true` if `self` completely encloses `other`.
    #[inline]
    pub fn contains_rect(&self, other: &SafeRect) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        other.x.raw() >= self.x.raw()
            && other.y.raw() >= self.y.raw()
            && other.right().raw() <= self.right().raw()
            && other.bottom().raw() <= self.bottom().raw()
    }

    /// Returns `true` if `self` and `other` have a non-empty intersection.
    #[inline]
    pub fn intersects(&self, other: &SafeRect) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        let ax0 = self.x.raw();
        let ay0 = self.y.raw();
        let ax1 = (ax0 + self.width.raw()).min(MAX_SAFE_COORD);
        let ay1 = (ay0 + self.height.raw()).min(MAX_SAFE_COORD);

        let bx0 = other.x.raw();
        let by0 = other.y.raw();
        let bx1 = (bx0 + other.width.raw()).min(MAX_SAFE_COORD);
        let by1 = (by0 + other.height.raw()).min(MAX_SAFE_COORD);

        ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0
    }

    /// Returns the intersection of `self` and `other`, or `None` if disjoint.
    #[inline]
    pub fn intersect(&self, other: &SafeRect) -> Option<SafeRect> {
        let left = self.x.raw().max(other.x.raw());
        let top = self.y.raw().max(other.y.raw());
        let right = self.right().raw().min(other.right().raw());
        let bottom = self.bottom().raw().min(other.bottom().raw());
        if right > left && bottom > top {
            Some(Self::from_edges(left, top, right, bottom))
        } else {
            None
        }
    }

    /// Returns the bounding union of `self` and `other`.
    #[inline]
    pub fn union(&self, other: &SafeRect) -> SafeRect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let left = self.x.raw().min(other.x.raw());
        let top = self.y.raw().min(other.y.raw());
        let right = self.right().raw().max(other.right().raw());
        let bottom = self.bottom().raw().max(other.bottom().raw());
        Self::from_edges(left, top, right, bottom)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(&self, dx: SafeCoord, dy: SafeCoord) -> SafeRect {
        SafeRect {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    /// Insets the rectangle by `insets` (shrinking inward).
    #[inline]
    pub fn inset(&self, insets: SafeEdgeInsets) -> SafeRect {
        let left = self.x.raw() + insets.left.raw();
        let top = self.y.raw() + insets.top.raw();
        let right = self.right().raw() - insets.right.raw();
        let bottom = self.bottom().raw() - insets.bottom.raw();
        Self::from_edges(left, top, right, bottom)
    }

    /// Outsets the rectangle by `insets` (expanding outward).
    #[inline]
    pub fn outset(&self, insets: SafeEdgeInsets) -> SafeRect {
        let left = self.x.raw() - insets.left.raw();
        let top = self.y.raw() - insets.top.raw();
        let right = self.right().raw() + insets.right.raw();
        let bottom = self.bottom().raw() + insets.bottom.raw();
        Self::from_edges(left, top, right, bottom)
    }

    /// Scales the rectangle around `(0, 0)` by `(sx, sy)`.
    #[inline]
    pub fn scale(&self, sx: f64, sy: f64) -> SafeRect {
        let x0 = self.x.raw() * sx;
        let y0 = self.y.raw() * sy;
        let x1 = self.right().raw() * sx;
        let y1 = self.bottom().raw() * sy;
        Self::from_edges(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    /// Returns the shortest Euclidean distance from `p` to the rectangle (`0.0` if inside).
    #[inline]
    pub fn distance_to_point(&self, p: SafePoint) -> f64 {
        let clamped = p.clamp_to_rect(self);
        p.distance(clamped)
    }
}

/// A 4-corner 2D quadrilateral produced by transforming an axis-aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeQuad {
    pub corners: [SafePoint; 4],
}

impl SafeQuad {
    /// Creates a `SafeQuad` from an axis-aligned `SafeRect` in clockwise order:
    /// `[top_left, top_right, bottom_right, bottom_left]`.
    #[inline]
    pub fn from_rect(rect: &SafeRect) -> Self {
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.right();
        let y1 = rect.bottom();
        Self {
            corners: [
                SafePoint { x: x0, y: y0 },
                SafePoint { x: x1, y: y0 },
                SafePoint { x: x1, y: y1 },
                SafePoint { x: x0, y: y1 },
            ],
        }
    }

    /// Computes the tight axis-aligned bounding box of this quad, clamped to `[-1e9, 1e9]`.
    #[inline]
    pub fn bounding_rect(&self) -> SafeRect {
        let mut min_x = self.corners[0].x.raw();
        let mut max_x = min_x;
        let mut min_y = self.corners[0].y.raw();
        let mut max_y = min_y;
        for pt in &self.corners[1..] {
            min_x = min_x.min(pt.x.raw());
            max_x = max_x.max(pt.x.raw());
            min_y = min_y.min(pt.y.raw());
            max_y = max_y.max(pt.y.raw());
        }
        SafeRect::from_edges(min_x, min_y, max_x, max_y)
    }

    /// Tests whether `p` lies inside or on the boundary of this convex quad
    /// using `f64` 2D cross products (handles both CW and CCW winding).
    pub fn contains_point(&self, p: SafePoint) -> bool {
        let mut has_pos = false;
        let mut has_neg = false;
        for i in 0..4 {
            let a = self.corners[i];
            let b = self.corners[(i + 1) & 3];
            let abx = b.x.raw() - a.x.raw();
            let aby = b.y.raw() - a.y.raw();
            let apx = p.x.raw() - a.x.raw();
            let apy = p.y.raw() - a.y.raw();
            let cross = abx * apy - aby * apx;
            if cross > GEOM_EPSILON {
                has_pos = true;
            } else if cross < -GEOM_EPSILON {
                has_neg = true;
            }
            if has_pos && has_neg {
                return false;
            }
        }
        true
    }
}

// ============================================================================
// C-37: Overflow-Safe Scroll Extent Clamping
// ============================================================================

/// Overflow-safe scroll container extent and offset manager (`C-37`).
///
/// Prevents `NaN`, `±Inf`, and giant `1e9 px` scroll overflow from corrupting
/// scroll offsets, sticky clamping, or hit-test coordinate transforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollExtent {
    /// Total scrollable content bounds in the scroll container's local space.
    pub content_bounds: SafeRect,
    /// Size of the visible scrollport (padding box).
    pub viewport_size: SafeSize,
    /// Current clamped scroll offset `(scroll_x, scroll_y)`.
    pub scroll_offset: SafePoint,
}

impl ScrollExtent {
    /// Creates a new `ScrollExtent`, immediately clamping `scroll_offset` to valid bounds.
    pub fn new(content_bounds: SafeRect, viewport_size: SafeSize, scroll_offset: SafePoint) -> Self {
        let mut extent = Self {
            content_bounds,
            viewport_size,
            scroll_offset: SafePoint::ZERO,
        };
        extent.scroll_offset = extent.clamp_offset(scroll_offset);
        extent
    }

    /// Computes the maximum valid `(scroll_x, scroll_y)` offset in `f64`.
    #[inline]
    pub fn max_scroll_offset(&self) -> SafePoint {
        let max_x = (self.content_bounds.width.raw() - self.viewport_size.width.raw()).max(0.0);
        let max_y = (self.content_bounds.height.raw() - self.viewport_size.height.raw()).max(0.0);
        SafePoint::new(max_x, max_y)
    }

    /// Clamps an arbitrary `SafePoint` scroll offset into `[0, max_scroll_offset]`.
    #[inline]
    pub fn clamp_offset(&self, requested: SafePoint) -> SafePoint {
        let max = self.max_scroll_offset();
        SafePoint {
            x: requested.x.clamp_range(SafeCoord::ZERO, max.x),
            y: requested.y.clamp_range(SafeCoord::ZERO, max.y),
        }
    }

    /// Clamps a raw `(f32, f32)` or `Point` scroll offset (guarding `NaN`/`Inf`/`1e9`).
    #[inline]
    pub fn clamp_raw_offset(&self, requested: Point) -> SafePoint {
        self.clamp_offset(SafePoint::from_point(requested))
    }

    /// Applies a relative scroll delta `(dx, dy)` in `f64` and returns the new clamped offset.
    #[inline]
    pub fn scroll_by(&mut self, dx: f64, dy: f64) -> SafePoint {
        let dx_safe = if dx.is_finite() { dx } else { 0.0 };
        let dy_safe = if dy.is_finite() { dy } else { 0.0 };
        let next = SafePoint::new(
            self.scroll_offset.x.raw() + dx_safe,
            self.scroll_offset.y.raw() + dy_safe,
        );
        self.scroll_offset = self.clamp_offset(next);
        self.scroll_offset
    }

    /// Returns the currently visible scrollport rectangle in content-local coordinates.
    #[inline]
    pub fn visible_rect(&self) -> SafeRect {
        SafeRect::new(
            self.content_bounds.x.raw() + self.scroll_offset.x.raw(),
            self.content_bounds.y.raw() + self.scroll_offset.y.raw(),
            self.viewport_size.width.raw(),
            self.viewport_size.height.raw(),
        )
    }
}

// ============================================================================
// S-07: 2D Affine Transform, Sticky & Fixed Positioning
// ============================================================================

/// Decomposed 2D affine transform components for inspection and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecomposedTransform2D {
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_rad: f64,
    pub skew_x: f64,
}

/// 2D affine transformation matrix `[a, b, c, d, e, f]` in `f64` precision.
///
/// Maps local point `(x, y)` to transformed point `(x', y')` via:
/// - `x' = a * x + c * y + e`
/// - `y' = b * x + d * y + f`
///
/// Supports exact `f64` inversion for mapping viewport/screen hit-test
/// coordinates back into local box coordinates (`S-07`), with singular
/// determinant protection (`C-37`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTransform2D {
    /// Column-vector matrix entries `[a, b, c, d, e, f]`.
    pub m: [f64; 6],
}

impl Default for HitTransform2D {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl HitTransform2D {
    /// Identity 2D affine matrix.
    pub const IDENTITY: Self = Self {
        m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    /// Creates a `HitTransform2D` from explicit components `[a, b, c, d, e, f]`,
    /// sanitizing non-finite entries to identity-safe defaults.
    pub fn from_matrix(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        let s = |v: f64, fallback: f64| if v.is_finite() { v } else { fallback };
        Self {
            m: [
                s(a, 1.0),
                s(b, 0.0),
                s(c, 0.0),
                s(d, 1.0),
                SafeCoord::new(e).raw(),
                SafeCoord::new(f).raw(),
            ],
        }
    }

    /// Creates a pure translation transform `(tx, ty)`.
    #[inline]
    pub fn translation(tx: f64, ty: f64) -> Self {
        Self {
            m: [
                1.0,
                0.0,
                0.0,
                1.0,
                SafeCoord::new(tx).raw(),
                SafeCoord::new(ty).raw(),
            ],
        }
    }

    /// Creates a scaling transform `(sx, sy)` around `(0, 0)`.
    #[inline]
    pub fn scale(sx: f64, sy: f64) -> Self {
        let sx_safe = if sx.is_finite() { sx } else { 1.0 };
        let sy_safe = if sy.is_finite() { sy } else { 1.0 };
        Self {
            m: [sx_safe, 0.0, 0.0, sy_safe, 0.0, 0.0],
        }
    }

    /// Creates a counter-clockwise rotation transform by `angle_rad` radians.
    #[inline]
    pub fn rotation_rad(angle_rad: f64) -> Self {
        if !angle_rad.is_finite() {
            return Self::IDENTITY;
        }
        let (sin_a, cos_a) = angle_rad.sin_cos();
        Self {
            m: [cos_a, sin_a, -sin_a, cos_a, 0.0, 0.0],
        }
    }

    /// Creates a rotation transform by `angle_deg` degrees.
    #[inline]
    pub fn rotation_deg(angle_deg: f64) -> Self {
        if !angle_deg.is_finite() {
            return Self::IDENTITY;
        }
        Self::rotation_rad(angle_deg.to_radians())
    }

    /// Creates a 2D skew transform `(ax_rad, ay_rad)` in radians.
    #[inline]
    pub fn skew_rad(ax_rad: f64, ay_rad: f64) -> Self {
        let kx = if ax_rad.is_finite() { ax_rad.tan() } else { 0.0 };
        let ky = if ay_rad.is_finite() { ay_rad.tan() } else { 0.0 };
        let kx_safe = if kx.is_finite() { kx } else { 0.0 };
        let ky_safe = if ky.is_finite() { ky } else { 0.0 };
        Self {
            m: [1.0, ky_safe, kx_safe, 1.0, 0.0, 0.0],
        }
    }

    /// Wraps `self` around `origin`: `T(origin) * self * T(-origin)`.
    #[inline]
    pub fn around_origin(&self, origin: SafePoint) -> Self {
        let ox = origin.x.raw();
        let oy = origin.y.raw();
        if ox == 0.0 && oy == 0.0 {
            return *self;
        }
        Self::translation(ox, oy)
            .then(self)
            .then(&Self::translation(-ox, -oy))
    }

    /// Converts a `nirvana_style::values::Transform2d` around `origin` into `HitTransform2D`.
    pub fn from_transform2d(t: Transform2d, origin: SafePoint) -> Self {
        let tx = f64::from(t.tx);
        let ty = f64::from(t.ty);
        let sx = f64::from(t.scale_x);
        let sy = f64::from(t.scale_y);
        let local = Self::translation(tx, ty).then(&Self::scale(sx, sy));
        local.around_origin(origin)
    }

    /// Resolves a list of `nirvana_style::effects::TransformOp` against `box_size`
    /// and `origin` into a single `HitTransform2D`.
    pub fn from_transform_ops(
        ops: &[TransformOp],
        box_size: SafeSize,
        origin: SafePoint,
    ) -> Self {
        if ops.is_empty() {
            return Self::IDENTITY;
        }
        let mut acc = Self::IDENTITY;
        let resolve_len = |len: Length, ref_dim: f64| -> f64 {
            match len {
                Length::Px(v) => f64::from(v),
                Length::Percent(p) => (f64::from(p) / 100.0) * ref_dim,
                Length::Auto => 0.0,
                _ => 0.0,
            }
        };
        for op in ops {
            let step = match *op {
                TransformOp::Translate(lx, ly, _z) => Self::translation(
                    resolve_len(lx, box_size.width.raw()),
                    resolve_len(ly, box_size.height.raw()),
                ),
                TransformOp::Scale(sx, sy, _sz) => Self::scale(f64::from(sx), f64::from(sy)),
                TransformOp::Rotate(x, y, z, angle) => {
                    // For 2D hit-testing, rotation about Z (or dominant Z axis) maps cleanly.
                    let norm_sq = f64::from(x * x + y * y + z * z);
                    if norm_sq > SINGULAR_DET_EPSILON && z.abs() > 0.0 {
                        let sign = if z >= 0.0 { 1.0 } else { -1.0 };
                        Self::rotation_rad(f64::from(angle) * sign)
                    } else {
                        Self::IDENTITY
                    }
                }
                TransformOp::Skew(ax, ay) => Self::skew_rad(f64::from(ax), f64::from(ay)),
                TransformOp::Matrix(mat) => Self::from_mat4(&mat),
                TransformOp::Perspective(_) => Self::IDENTITY,
            };
            acc = acc.then(&step);
        }
        acc.around_origin(origin)
    }

    /// Projects a row-major 4x4 `Mat4` onto the 2D affine plane.
    #[inline]
    pub fn from_mat4(mat: &Mat4) -> Self {
        Self::from_matrix(
            f64::from(mat[0]),
            f64::from(mat[4]),
            f64::from(mat[1]),
            f64::from(mat[5]),
            f64::from(mat[3]),
            f64::from(mat[7]),
        )
    }

    /// Matrix composition: returns `self * next` (apply `next` first, then `self`).
    #[inline]
    pub fn then(&self, next: &Self) -> Self {
        let [a1, b1, c1, d1, e1, f1] = self.m;
        let [a2, b2, c2, d2, e2, f2] = next.m;
        Self::from_matrix(
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        )
    }

    /// Pre-multiplies a translation: `self * T(dx, dy)`.
    #[inline]
    pub fn pre_translate(&self, dx: f64, dy: f64) -> Self {
        self.then(&Self::translation(dx, dy))
    }

    /// Post-multiplies a translation: `T(dx, dy) * self`.
    #[inline]
    pub fn post_translate(&self, dx: f64, dy: f64) -> Self {
        Self::translation(dx, dy).then(self)
    }

    /// Returns the 2x2 linear determinant `a * d - b * c`.
    #[inline]
    pub fn determinant(&self) -> f64 {
        self.m[0] * self.m[3] - self.m[1] * self.m[2]
    }

    /// Returns `true` if the matrix is invertible (determinant magnitude above `SINGULAR_DET_EPSILON`).
    #[inline]
    pub fn is_invertible(&self) -> bool {
        let det = self.determinant();
        det.is_finite() && det.abs() > SINGULAR_DET_EPSILON
    }

    /// Returns `true` if this matrix is within `GEOM_EPSILON` of `IDENTITY`.
    #[inline]
    pub fn is_identity(&self) -> bool {
        (self.m[0] - 1.0).abs() <= GEOM_EPSILON
            && self.m[1].abs() <= GEOM_EPSILON
            && self.m[2].abs() <= GEOM_EPSILON
            && (self.m[3] - 1.0).abs() <= GEOM_EPSILON
            && self.m[4].abs() <= GEOM_EPSILON
            && self.m[5].abs() <= GEOM_EPSILON
    }

    /// Returns `true` if there is no rotation or skew (`b == 0` and `c == 0`).
    #[inline]
    pub fn is_axis_aligned(&self) -> bool {
        self.m[1].abs() <= GEOM_EPSILON && self.m[2].abs() <= GEOM_EPSILON
    }

    /// Computes the exact `f64` inverse affine matrix, or `None` if singular.
    #[inline]
    pub fn inverse(&self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.m;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() <= SINGULAR_DET_EPSILON {
            return None;
        }
        let inv_det = 1.0 / det;
        let ia = d * inv_det;
        let ib = -b * inv_det;
        let ic = -c * inv_det;
        let id = a * inv_det;
        let ie = (c * f - d * e) * inv_det;
        let if_ = (b * e - a * f) * inv_det;
        if !ia.is_finite()
            || !ib.is_finite()
            || !ic.is_finite()
            || !id.is_finite()
            || !ie.is_finite()
            || !if_.is_finite()
        {
            return None;
        }
        Some(Self {
            m: [ia, ib, ic, id, ie, if_],
        })
    }

    /// Transforms a `SafePoint` from local coordinates to target/screen coordinates.
    #[inline]
    pub fn transform_point(&self, p: SafePoint) -> SafePoint {
        let px = p.x.raw();
        let py = p.y.raw();
        let x = self.m[0] * px + self.m[2] * py + self.m[4];
        let y = self.m[1] * px + self.m[3] * py + self.m[5];
        SafePoint::new(x, y)
    }

    /// Maps a screen/viewport point back into local coordinates using `inverse()`.
    #[inline]
    pub fn inverse_transform_point(&self, p: SafePoint) -> Option<SafePoint> {
        let inv = self.inverse()?;
        Some(inv.transform_point(p))
    }

    /// Transforms all 4 corners of `rect` into a `SafeQuad`.
    #[inline]
    pub fn transform_quad(&self, rect: &SafeRect) -> SafeQuad {
        let base = SafeQuad::from_rect(rect);
        SafeQuad {
            corners: [
                self.transform_point(base.corners[0]),
                self.transform_point(base.corners[1]),
                self.transform_point(base.corners[2]),
                self.transform_point(base.corners[3]),
            ],
        }
    }

    /// Computes the tight axis-aligned bounding box of `rect` after transformation.
    #[inline]
    pub fn transform_rect_aabb(&self, rect: &SafeRect) -> SafeRect {
        if self.is_identity() {
            return *rect;
        }
        self.transform_quad(rect).bounding_rect()
    }

    /// Decomposes the 2D affine matrix into translate, scale, rotation, and skew-X.
    pub fn decompose(&self) -> Option<DecomposedTransform2D> {
        let [a, b, c, d, e, f] = self.m;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() <= SINGULAR_DET_EPSILON {
            return None;
        }
        let scale_x = (a * a + b * b).sqrt();
        if scale_x <= SINGULAR_DET_EPSILON {
            return None;
        }
        let rotation_rad = b.atan2(a);
        let (sin_r, cos_r) = rotation_rad.sin_cos();
        let skew_x = (a * c + b * d) / (scale_x * scale_x);
        let scale_y = (-sin_r * c + cos_r * d).copysign(det);
        Some(DecomposedTransform2D {
            translate_x: e,
            translate_y: f,
            scale_x,
            scale_y,
            rotation_rad,
            skew_x,
        })
    }
}

/// CSS `position: sticky` constraint for clamping a box within its scrollport
/// and containing block (`S-07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StickyConstraint {
    /// Distance from scrollport top edge when stuck (`top: <length>`).
    pub top: Option<SafeCoord>,
    /// Distance from scrollport right edge when stuck (`right: <length>`).
    pub right: Option<SafeCoord>,
    /// Distance from scrollport bottom edge when stuck (`bottom: <length>`).
    pub bottom: Option<SafeCoord>,
    /// Distance from scrollport left edge when stuck (`left: <length>`).
    pub left: Option<SafeCoord>,
    /// Containing block rectangle in document/scroll-content coordinates.
    pub containing_block: SafeRect,
    /// Box's unscrolled normal-flow border box in document/scroll-content coordinates.
    pub normal_flow_rect: SafeRect,
}

impl StickyConstraint {
    /// Computes the `(dx, dy)` sticky offset to apply to `normal_flow_rect`
    /// given the current `scrollport` rectangle (in the same coordinate space).
    ///
    /// Follows CSS Positioned Layout 3 §3.5:
    /// - Sticks to the scrollport edge inset by `top`/`bottom`/`left`/`right`.
    /// - Never pushes the box outside `containing_block`.
    pub fn compute_sticky_offset(&self, scrollport: &SafeRect) -> SafePoint {
        let bx = self.normal_flow_rect.x.raw();
        let by = self.normal_flow_rect.y.raw();
        let bw = self.normal_flow_rect.width.raw();
        let bh = self.normal_flow_rect.height.raw();

        let cb_left = self.containing_block.x.raw();
        let cb_top = self.containing_block.y.raw();
        let cb_right = self.containing_block.right().raw();
        let cb_bottom = self.containing_block.bottom().raw();

        let mut dy = 0.0_f64;
        if let Some(top_inset) = self.top {
            let sticky_top = scrollport.y.raw() + top_inset.raw();
            if by < sticky_top {
                let max_y = (cb_bottom - bh).max(by);
                let target_y = sticky_top.min(max_y);
                dy = target_y - by;
            }
        } else if let Some(bottom_inset) = self.bottom {
            let sticky_bottom = scrollport.bottom().raw() - bottom_inset.raw();
            let box_bottom = by + bh;
            if box_bottom > sticky_bottom {
                let min_y = cb_top.min(by);
                let target_y = (sticky_bottom - bh).max(min_y);
                dy = target_y - by;
            }
        }

        let mut dx = 0.0_f64;
        if let Some(left_inset) = self.left {
            let sticky_left = scrollport.x.raw() + left_inset.raw();
            if bx < sticky_left {
                let max_x = (cb_right - bw).max(bx);
                let target_x = sticky_left.min(max_x);
                dx = target_x - bx;
            }
        } else if let Some(right_inset) = self.right {
            let sticky_right = scrollport.right().raw() - right_inset.raw();
            let box_right = bx + bw;
            if box_right > sticky_right {
                let min_x = cb_left.min(bx);
                let target_x = (sticky_right - bw).max(min_x);
                dx = target_x - bx;
            }
        }

        SafePoint::new(dx, dy)
    }

    /// Returns the sticky-adjusted border box rectangle in document coordinates.
    #[inline]
    pub fn resolve_sticky_rect(&self, scrollport: &SafeRect) -> SafeRect {
        let delta = self.compute_sticky_offset(scrollport);
        self.normal_flow_rect.translate(delta.x, delta.y)
    }
}

/// CSS `position: fixed` anchor locking a box to the viewport (`S-07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedAnchor {
    /// Viewport rectangle in screen coordinates (typically `(0, 0, vw, vh)`).
    pub viewport_rect: SafeRect,
    /// Box border-box relative to the viewport origin.
    pub box_viewport_rect: SafeRect,
}

impl FixedAnchor {
    /// Resolves the box's screen-space rectangle, invariant to ancestor scroll.
    #[inline]
    pub fn resolve_screen_rect(&self) -> SafeRect {
        self.box_viewport_rect.translate(self.viewport_rect.x, self.viewport_rect.y)
    }
}

/// Resolved positioning metadata for a layout box (`S-07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionResolution {
    StaticOrRelative,
    Absolute,
    Sticky(StickyConstraint),
    Fixed(FixedAnchor),
}

/// Active scroll container state pushed onto the iterative traversal stack (`M-01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollContainerState {
    /// Scrollport (padding box) in screen coordinates.
    pub scrollport_screen: SafeRect,
    /// Scrollport in the container's unscrolled content space.
    pub scrollport_local: SafeRect,
    /// Clamped scroll offset `(scroll_x, scroll_y)`.
    pub scroll_offset: SafePoint,
}

// ============================================================================
// S-06: Iterative CSS Stacking-Context & Z-Order Resolver (M-01)
// ============================================================================

/// Dense identifier for a CSS stacking context in `StackingOrderResolver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StackingContextId(pub u32);

/// Reason a box establishes a new CSS stacking context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StackingReason {
    Root,
    PositionedZIndex(i32),
    Fixed,
    Sticky,
    Transform,
    Opacity,
    Isolation,
}

/// Raw entry registered into a stacking context before global paint-order assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StackingMember {
    box_index: u32,
    tree_order: u32,
    is_positioned_auto_or_zero: bool,
}

/// A single node in the CSS stacking context tree.
#[derive(Debug, Clone)]
struct StackingContextNode {
    z_index: i32,
    tree_order: u32,
    reason: StackingReason,
    /// Box index that owns this stacking context (if any).
    owner_box: Option<u32>,
    /// Direct child stacking contexts with `z_index < 0`.
    neg_children: Vec<StackingContextId>,
    /// Direct child stacking contexts with `z_index == 0` (includes `fixed`/`sticky`/transform).
    zero_children: Vec<StackingContextId>,
    /// Direct child stacking contexts with `z_index > 0`.
    pos_children: Vec<StackingContextId>,
    /// Direct non-stacking-context boxes belonging to this context.
    members: Vec<StackingMember>,
}

/// Iterative, recursion-free CSS stacking-context tree and paint-order resolver (`S-06`, `M-01`).
///
/// Assigns a deterministic global `paint_order: u32` to every indexed box in
/// accordance with CSS 2.1 Appendix E:
/// 1. Stacking context root background/borders
/// 2. Negative `z-index` child stacking contexts (ascending `z_index`, then `tree_order`)
/// 3. Normal-flow in-flow descendants (`tree_order`)
/// 4. Positioned `z-index: auto | 0` descendants & child contexts (`tree_order`)
/// 5. Positive `z-index` child stacking contexts (ascending `z_index`, then `tree_order`)
///
/// Higher `paint_order` means painted later (visually on top, hit-tested first).
#[derive(Debug, Clone)]
pub struct StackingOrderResolver {
    contexts: Vec<StackingContextNode>,
}

impl Default for StackingOrderResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl StackingOrderResolver {
    /// Creates a new `StackingOrderResolver` initialized with the root stacking context (`id = 0`).
    pub fn new() -> Self {
        let root = StackingContextNode {
            z_index: 0,
            tree_order: 0,
            reason: StackingReason::Root,
            owner_box: None,
            neg_children: Vec::new(),
            zero_children: Vec::new(),
            pos_children: Vec::new(),
            members: Vec::new(),
        };
        Self {
            contexts: vec![root],
        }
    }

    /// Returns the number of stacking contexts created.
    #[inline]
    pub fn context_count(&self) -> usize {
        self.contexts.len()
    }

    /// Creates a child stacking context under `parent` and returns its `StackingContextId`.
    pub fn push_child_context(
        &mut self,
        parent: StackingContextId,
        z_index: i32,
        tree_order: u32,
        reason: StackingReason,
        owner_box: Option<u32>,
    ) -> StackingContextId {
        let id = StackingContextId(self.contexts.len() as u32);
        self.contexts.push(StackingContextNode {
            z_index,
            tree_order,
            reason,
            owner_box,
            neg_children: Vec::new(),
            zero_children: Vec::new(),
            pos_children: Vec::new(),
            members: Vec::new(),
        });
        if let Some(p) = self.contexts.get_mut(parent.0 as usize) {
            if z_index < 0 {
                p.neg_children.push(id);
            } else if z_index > 0 {
                p.pos_children.push(id);
            } else {
                p.zero_children.push(id);
            }
        }
        id
    }

    /// Registers a non-stacking-context box into `context`.
    #[inline]
    pub fn add_member(
        &mut self,
        context: StackingContextId,
        box_index: u32,
        tree_order: u32,
        is_positioned_auto_or_zero: bool,
    ) {
        if let Some(ctx) = self.contexts.get_mut(context.0 as usize) {
            ctx.members.push(StackingMember {
                box_index,
                tree_order,
                is_positioned_auto_or_zero,
            });
        }
    }

    /// Returns the `StackingReason` of a given context.
    #[inline]
    pub fn reason(&self, id: StackingContextId) -> Option<StackingReason> {
        self.contexts.get(id.0 as usize).map(|c| c.reason)
    }

    /// Iteratively computes global `paint_order` for `total_boxes` boxes (`M-01`).
    ///
    /// Uses an explicit work stack — zero recursion, safe for 50,000+ deep trees.
    pub fn resolve_paint_orders(&mut self, total_boxes: usize) -> Vec<u32> {
        let mut paint_orders = vec![0u32; total_boxes];
        if total_boxes == 0 {
            return paint_orders;
        }

        // Sort each context's child buckets and member lists iteratively.
        for i in 0..self.contexts.len() {
            let mut neg = std::mem::take(&mut self.contexts[i].neg_children);
            neg.sort_by_key(|id| {
                let c = &self.contexts[id.0 as usize];
                (c.z_index, c.tree_order)
            });
            self.contexts[i].neg_children = neg;

            let mut zero = std::mem::take(&mut self.contexts[i].zero_children);
            zero.sort_by_key(|id| self.contexts[id.0 as usize].tree_order);
            self.contexts[i].zero_children = zero;

            let mut pos = std::mem::take(&mut self.contexts[i].pos_children);
            pos.sort_by_key(|id| {
                let c = &self.contexts[id.0 as usize];
                (c.z_index, c.tree_order)
            });
            self.contexts[i].pos_children = pos;

            self.contexts[i].members.sort_by_key(|m| m.tree_order);
        }

        // Explicit-stack iterative Appendix E traversal.
        enum VisitTask {
            EnterContext(StackingContextId),
            EmitBox(u32),
        }

        let mut stack: Vec<VisitTask> = Vec::with_capacity(self.contexts.len().min(4096));
        stack.push(VisitTask::EnterContext(StackingContextId(0)));
        let mut next_order: u32 = 1;

        while let Some(task) = stack.pop() {
            match task {
                VisitTask::EmitBox(box_idx) => {
                    if let Some(slot) = paint_orders.get_mut(box_idx as usize) {
                        *slot = next_order;
                        next_order = next_order.saturating_add(1);
                    }
                }
                VisitTask::EnterContext(ctx_id) => {
                    let ctx = &self.contexts[ctx_id.0 as usize];
                    // Push in reverse of desired paint order onto LIFO stack:
                    // 5. Positive z-index child contexts (push in reverse)
                    for &child_id in ctx.pos_children.iter().rev() {
                        stack.push(VisitTask::EnterContext(child_id));
                    }

                    // 4. Positioned z:auto/0 members interleaved with z==0 child contexts by tree_order
                    // Merge two sorted slices in reverse order for LIFO stack.
                    let mut p_idx = ctx
                        .members
                        .iter()
                        .filter(|m| m.is_positioned_auto_or_zero)
                        .map(|m| (m.tree_order, true, m.box_index))
                        .collect::<Vec<_>>();
                    for &child_id in &ctx.zero_children {
                        let t = self.contexts[child_id.0 as usize].tree_order;
                        p_idx.push((t, false, child_id.0));
                    }
                    p_idx.sort_by_key(|&(t, is_box, idx)| (t, !is_box, idx));
                    for &(_t, is_box, idx) in p_idx.iter().rev() {
                        if is_box {
                            stack.push(VisitTask::EmitBox(idx));
                        } else {
                            stack.push(VisitTask::EnterContext(StackingContextId(idx)));
                        }
                    }

                    // 3. Normal-flow members (non-positioned) in tree_order (push in reverse)
                    for m in ctx.members.iter().rev() {
                        if !m.is_positioned_auto_or_zero {
                            stack.push(VisitTask::EmitBox(m.box_index));
                        }
                    }

                    // 2. Negative z-index child contexts (push in reverse)
                    for &child_id in ctx.neg_children.iter().rev() {
                        stack.push(VisitTask::EnterContext(child_id));
                    }

                    // 1. Owner box background/borders (painted first within this context)
                    if let Some(owner) = ctx.owner_box {
                        stack.push(VisitTask::EmitBox(owner));
                    }
                }
            }
        }

        paint_orders
    }
}

// ============================================================================
// S-06 + M-01: Ancestor Clip Chain & Uniform Spatial Hash Grid
// ============================================================================

/// Dense identifier for a clip node in `ClipChainStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipNodeId(pub u32);

/// An ancestor clipping boundary (`overflow: hidden | clip | scroll | auto` or `clip_rect`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipNode {
    /// Clipping rectangle in screen/viewport coordinates.
    pub rect: SafeRect,
    /// Parent clip node in the ancestor chain.
    pub parent: Option<ClipNodeId>,
    /// Optional rounded corner radii `[top_left, top_right, bottom_right, bottom_left]`.
    pub corner_radii: [f64; 4],
    /// True if any corner radius is `> GEOM_EPSILON`.
    pub is_rounded: bool,
}

impl ClipNode {
    /// Creates an axis-aligned rectangular clip node.
    #[inline]
    pub fn rect_clip(rect: SafeRect, parent: Option<ClipNodeId>) -> Self {
        Self {
            rect,
            parent,
            corner_radii: [0.0; 4],
            is_rounded: false,
        }
    }

    /// Creates a rounded-rectangle clip node with corner radii clamped to half-extents.
    pub fn rounded_clip(
        rect: SafeRect,
        parent: Option<ClipNodeId>,
        radii: [f64; 4],
    ) -> Self {
        let half_w = rect.width.raw() * 0.5;
        let half_h = rect.height.raw() * 0.5;
        let max_r = half_w.min(half_h).max(0.0);
        let mut clamped = [0.0; 4];
        let mut is_rounded = false;
        for i in 0..4 {
            let r = if radii[i].is_finite() && radii[i] > 0.0 {
                radii[i].min(max_r)
            } else {
                0.0
            };
            clamped[i] = r;
            if r > GEOM_EPSILON {
                is_rounded = true;
            }
        }
        Self {
            rect,
            parent,
            corner_radii: clamped,
            is_rounded,
        }
    }

    /// Tests whether `p` lies inside this single clip node (honoring rounded corners).
    pub fn contains_point(&self, p: SafePoint) -> bool {
        if !self.rect.contains_point(p) {
            return false;
        }
        if !self.is_rounded {
            return true;
        }
        let px = p.x.raw();
        let py = p.y.raw();
        let x0 = self.rect.x.raw();
        let y0 = self.rect.y.raw();
        let x1 = self.rect.right().raw();
        let y1 = self.rect.bottom().raw();

        // Top-left corner
        let r_tl = self.corner_radii[0];
        if r_tl > GEOM_EPSILON && px < x0 + r_tl && py < y0 + r_tl {
            let dx = (x0 + r_tl) - px;
            let dy = (y0 + r_tl) - py;
            if dx * dx + dy * dy > r_tl * r_tl + GEOM_EPSILON {
                return false;
            }
        }
        // Top-right corner
        let r_tr = self.corner_radii[1];
        if r_tr > GEOM_EPSILON && px > x1 - r_tr && py < y0 + r_tr {
            let dx = px - (x1 - r_tr);
            let dy = (y0 + r_tr) - py;
            if dx * dx + dy * dy > r_tr * r_tr + GEOM_EPSILON {
                return false;
            }
        }
        // Bottom-right corner
        let r_br = self.corner_radii[2];
        if r_br > GEOM_EPSILON && px > x1 - r_br && py > y1 - r_br {
            let dx = px - (x1 - r_br);
            let dy = py - (y1 - r_br);
            if dx * dx + dy * dy > r_br * r_br + GEOM_EPSILON {
                return false;
            }
        }
        // Bottom-left corner
        let r_bl = self.corner_radii[3];
        if r_bl > GEOM_EPSILON && px < x0 + r_bl && py > y1 - r_bl {
            let dx = (x0 + r_bl) - px;
            let dy = py - (y1 - r_bl);
            if dx * dx + dy * dy > r_bl * r_bl + GEOM_EPSILON {
                return false;
            }
        }
        true
    }
}

/// Arena-backed store of ancestor clip chains (`O(1)` per node on insertion,
/// iterative non-recursive verification for rounded clips).
#[derive(Debug, Clone, Default)]
pub struct ClipChainStore {
    nodes: Vec<ClipNode>,
}

impl ClipChainStore {
    /// Creates an empty `ClipChainStore`.
    #[inline]
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Pushes a new `ClipNode` and returns its `ClipNodeId`.
    #[inline]
    pub fn push(&mut self, node: ClipNode) -> ClipNodeId {
        let id = ClipNodeId(self.nodes.len() as u32);
        self.nodes.push(node);
        id
    }

    /// Returns the number of clip nodes stored.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no clip nodes are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Retrieves a `ClipNode` by ID.
    #[inline]
    pub fn get(&self, id: ClipNodeId) -> Option<&ClipNode> {
        self.nodes.get(id.0 as usize)
    }

    /// Iteratively walks the ancestor clip chain (`M-01`) to verify rounded-rect
    /// or non-trivial clips; axis-aligned rectangular clips are already checked
    /// in `O(1)` via `effective_clip`.
    pub fn contains_point_iterative(&self, start: Option<ClipNodeId>, p: SafePoint) -> bool {
        let mut cursor = start;
        while let Some(id) = cursor {
            let Some(node) = self.nodes.get(id.0 as usize) else {
                break;
            };
            if !node.contains_point(p) {
                return false;
            }
            cursor = node.parent;
        }
        true
    }
}

/// Dense identifier for a box stored inside `SpatialHitIndex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HitBoxId(pub u32);

/// Uniform spatial hash grid (`S-06`) mapping 2D screen-space cells to `HitBoxId`s.
///
/// Uses packed `(i32, i32) -> u64` cell keys for zero-overhead hashing and routes
/// giant boxes (`> MAX_CELLS_PER_BOX` cells, e.g. `1e9 px` or full-page containers)
/// into `oversized_boxes` to guarantee `O(1)` insertion and `C-37` safety.
#[derive(Debug, Clone)]
pub struct SpatialHashGrid {
    cell_size: f64,
    inv_cell_size: f64,
    max_cells_per_box: usize,
    buckets: HashMap<u64, Vec<HitBoxId>>,
    oversized_boxes: Vec<HitBoxId>,
}

impl SpatialHashGrid {
    /// Creates a new `SpatialHashGrid` with `cell_size` clamped to `[16.0, 4096.0]`.
    pub fn new(cell_size: f64, max_cells_per_box: usize) -> Self {
        let cs = if cell_size.is_finite() {
            cell_size.clamp(MIN_GRID_CELL_SIZE, MAX_GRID_CELL_SIZE)
        } else {
            DEFAULT_GRID_CELL_SIZE
        };
        Self {
            cell_size: cs,
            inv_cell_size: 1.0 / cs,
            max_cells_per_box: max_cells_per_box.max(1),
            buckets: HashMap::new(),
            oversized_boxes: Vec::new(),
        }
    }

    /// Returns the configured cell size in CSS pixels.
    #[inline]
    pub const fn cell_size(&self) -> f64 {
        self.cell_size
    }

    /// Packs integer cell coordinates `(cx, cy)` into a `u64` hash key.
    #[inline]
    pub const fn pack_cell_key(cx: i32, cy: i32) -> u64 {
        ((cx as u32 as u64) << 32) | (cy as u32 as u64)
    }

    /// Maps a `SafeCoord` to a grid cell index, safely clamped to `i32` range.
    #[inline]
    fn coord_to_cell(&self, c: SafeCoord) -> i32 {
        let scaled = (c.raw() * self.inv_cell_size).floor();
        if !scaled.is_finite() {
            return 0;
        }
        scaled.clamp(f64::from(i32::MIN + 1), f64::from(i32::MAX - 1)) as i32
    }

    /// Returns the `(cx, cy)` cell containing `point`.
    #[inline]
    pub fn cell_for_point(&self, point: SafePoint) -> (i32, i32) {
        (self.coord_to_cell(point.x), self.coord_to_cell(point.y))
    }

    /// Computes inclusive cell coordinate range `(min_cx, min_cy, max_cx, max_cy)`
    /// covered by `rect`.
    #[inline]
    pub fn cell_range_for_rect(&self, rect: &SafeRect) -> (i32, i32, i32, i32) {
        let min_cx = self.coord_to_cell(rect.x);
        let min_cy = self.coord_to_cell(rect.y);
        let max_cx = self.coord_to_cell(rect.right());
        let max_cy = self.coord_to_cell(rect.bottom());
        (min_cx, min_cy, max_cx, max_cy)
    }

    /// Inserts `box_id` with screen-space AABB `aabb` into the grid.
    ///
    /// If `aabb` is empty, insertion is a no-op. If `aabb` spans more than
    /// `max_cells_per_box` cells, it is placed into `oversized_boxes` (`C-37`).
    pub fn insert(&mut self, box_id: HitBoxId, aabb: &SafeRect) {
        if aabb.is_empty() {
            return;
        }
        let (min_cx, min_cy, max_cx, max_cy) = self.cell_range_for_rect(aabb);
        let span_x = (i64::from(max_cx) - i64::from(min_cx) + 1).max(0) as u128;
        let span_y = (i64::from(max_cy) - i64::from(min_cy) + 1).max(0) as u128;
        let total_cells = span_x.saturating_mul(span_y);

        if total_cells > self.max_cells_per_box as u128 {
            self.oversized_boxes.push(box_id);
            return;
        }

        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                let key = Self::pack_cell_key(cx, cy);
                self.buckets.entry(key).or_default().push(box_id);
            }
        }
    }

    /// Returns the slice of `HitBoxId`s in the cell containing `point`.
    #[inline]
    pub fn cell_candidates(&self, point: SafePoint) -> &[HitBoxId] {
        let (cx, cy) = self.cell_for_point(point);
        let key = Self::pack_cell_key(cx, cy);
        self.buckets.get(&key).map_or(&[], Vec::as_slice)
    }

    /// Returns the slice of oversized boxes (always checked alongside the local cell).
    #[inline]
    pub fn oversized_candidates(&self) -> &[HitBoxId] {
        &self.oversized_boxes
    }

    /// Sorts every cell bucket and `oversized_boxes` in descending `paint_order`
    /// (front-to-back) so hit-test queries can short-circuit on the first match!
    pub fn sort_by_paint_order(&mut self, paint_order_of: impl Fn(HitBoxId) -> u32) {
        for bucket in self.buckets.values_mut() {
            bucket.sort_unstable_by(|&a, &b| paint_order_of(b).cmp(&paint_order_of(a)));
            bucket.dedup();
        }
        self.oversized_boxes
            .sort_unstable_by(|&a, &b| paint_order_of(b).cmp(&paint_order_of(a)));
        self.oversized_boxes.dedup();
    }

    /// Returns the number of occupied grid cells.
    #[inline]
    pub fn occupied_cells(&self) -> usize {
        self.buckets.len()
    }

    /// Returns the maximum number of boxes in any single grid cell.
    pub fn max_cell_density(&self) -> usize {
        self.buckets.values().map(Vec::len).max().unwrap_or(0)
    }

    /// Collects all unique candidate `HitBoxId`s intersecting `rect`.
    pub fn query_rect_candidates(&self, rect: &SafeRect) -> Vec<HitBoxId> {
        if rect.is_empty() {
            return Vec::new();
        }
        let (min_cx, min_cy, max_cx, max_cy) = self.cell_range_for_rect(rect);
        let span_x = (i64::from(max_cx) - i64::from(min_cx) + 1).max(0) as u128;
        let span_y = (i64::from(max_cy) - i64::from(min_cy) + 1).max(0) as u128;
        let total_cells = span_x.saturating_mul(span_y);

        let mut out = Vec::new();
        out.extend_from_slice(&self.oversized_boxes);

        if total_cells > (self.buckets.len() as u128).saturating_mul(2).max(1024) {
            for bucket in self.buckets.values() {
                out.extend_from_slice(bucket);
            }
        } else {
            for cy in min_cy..=max_cy {
                for cx in min_cx..=max_cx {
                    let key = Self::pack_cell_key(cx, cy);
                    if let Some(bucket) = self.buckets.get(&key) {
                        out.extend_from_slice(bucket);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

// ============================================================================
// Style & Build Context Abstractions
// ============================================================================

/// Semantic category of a layout box inside `SpatialHitIndex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitBoxKind {
    Block,
    Inline,
    Anonymous,
    PseudoBefore,
    PseudoAfter,
    Replaced,
}

/// Resolved style properties needed by `SpatialHitIndex` for a single box.
#[derive(Debug, Clone, PartialEq)]
pub struct HitBoxStyle {
    pub z_index: Option<i32>,
    pub pointer_events_none: bool,
    pub visibility_hidden: bool,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub opacity: f32,
    pub isolation_isolate: bool,
    pub transform: HitTransform2D,
    pub has_non_identity_transform: bool,
    pub top: Option<SafeCoord>,
    pub right: Option<SafeCoord>,
    pub bottom: Option<SafeCoord>,
    pub left: Option<SafeCoord>,
    pub corner_radii: [f64; 4],
    pub explicit_clip_rect: Option<SafeRect>,
}

impl Default for HitBoxStyle {
    fn default() -> Self {
        Self {
            z_index: None,
            pointer_events_none: false,
            visibility_hidden: false,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            opacity: 1.0,
            isolation_isolate: false,
            transform: HitTransform2D::IDENTITY,
            has_non_identity_transform: false,
            top: None,
            right: None,
            bottom: None,
            left: None,
            corner_radii: [0.0; 4],
            explicit_clip_rect: None,
        }
    }
}

impl HitBoxStyle {
    /// Returns `true` if this box clips its descendants via `overflow` or `explicit_clip_rect`.
    #[inline]
    pub fn clips_descendants(&self) -> bool {
        self.explicit_clip_rect.is_some()
            || !matches!(self.overflow_x, Overflow::Visible)
            || !matches!(self.overflow_y, Overflow::Visible)
    }

    /// Extracts `HitBoxStyle` from `nirvana_style::values::ComputedValues`
    /// given the box's border-box size (for percentage `transform` / `transform-origin`).
    pub fn from_computed(cv: &ComputedValues, box_size: SafeSize) -> Self {
        let resolve_origin_len = |len: Length, dim: f64| -> f64 {
            match len {
                Length::Px(v) => f64::from(v),
                Length::Percent(p) => (f64::from(p) / 100.0) * dim,
                _ => 0.5 * dim,
            }
        };
        let origin = SafePoint::new(
            resolve_origin_len(cv.transform_origin.0, box_size.width.raw()),
            resolve_origin_len(cv.transform_origin.1, box_size.height.raw()),
        );

        let transform = if !cv.transform_ops.is_empty() {
            HitTransform2D::from_transform_ops(&cv.transform_ops, box_size, origin)
        } else if !cv.transform.is_identity() {
            HitTransform2D::from_transform2d(cv.transform, origin)
        } else {
            HitTransform2D::IDENTITY
        };

        let resolve_inset = |len: Length| -> Option<SafeCoord> {
            match len {
                Length::Px(v) => Some(SafeCoord::from_f32(v)),
                _ => None,
            }
        };

        let has_non_identity_transform = !transform.is_identity();

        Self {
            z_index: cv.z_index,
            pointer_events_none: cv.pointer_events_none,
            visibility_hidden: cv.visibility_hidden,
            overflow_x: cv.overflow_x,
            overflow_y: cv.overflow_y,
            opacity: cv.opacity,
            isolation_isolate: cv.isolation_isolate,
            transform,
            has_non_identity_transform,
            top: resolve_inset(cv.top),
            right: resolve_inset(cv.right),
            bottom: resolve_inset(cv.bottom),
            left: resolve_inset(cv.left),
            corner_radii: [0.0; 4],
            explicit_clip_rect: None,
        }
    }
}

/// Trait supplying resolved `HitBoxStyle` for DOM nodes during index construction.
pub trait HitBoxStyleProvider {
    /// Returns the `HitBoxStyle` for `node_id` given its border-box `box_size`.
    fn style_for_node(&self, node_id: Id<Node>, box_size: SafeSize) -> HitBoxStyle;
}

/// Default style provider returning `HitBoxStyle::default()` for every node.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultStyleProvider;

impl HitBoxStyleProvider for DefaultStyleProvider {
    #[inline]
    fn style_for_node(&self, _node_id: Id<Node>, _box_size: SafeSize) -> HitBoxStyle {
        HitBoxStyle::default()
    }
}

impl HitBoxStyleProvider for StyleTree {
    fn style_for_node(&self, node_id: Id<Node>, box_size: SafeSize) -> HitBoxStyle {
        match self.get_style(node_id) {
            Some(cv) => HitBoxStyle::from_computed(cv, box_size),
            None => HitBoxStyle::default(),
        }
    }
}

impl HitBoxStyleProvider for HashMap<Id<Node>, HitBoxStyle> {
    fn style_for_node(&self, node_id: Id<Node>, _box_size: SafeSize) -> HitBoxStyle {
        self.get(&node_id).cloned().unwrap_or_default()
    }
}

/// Configuration parameters for `SpatialHitIndex`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitIndexConfig {
    /// Spatial hash grid cell size in CSS pixels (default `128.0`).
    pub cell_size: f64,
    /// Maximum grid cells a box may span before using the oversized list.
    pub max_cells_per_box: usize,
    /// Viewport rectangle in screen coordinates (used for `fixed` and root `sticky`).
    pub viewport: SafeRect,
    /// Whether anonymous boxes without a DOM node are still indexed as containers.
    pub include_anonymous_boxes: bool,
    /// Hard safety cap on tree depth metadata.
    pub max_tree_depth: u32,
}

impl Default for HitIndexConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_GRID_CELL_SIZE,
            max_cells_per_box: MAX_CELLS_PER_BOX,
            viewport: SafeRect::new(0.0, 0.0, 1280.0, 720.0),
            include_anonymous_boxes: false,
            max_tree_depth: DEFAULT_MAX_TREE_DEPTH,
        }
    }
}

/// Build-time context passed to `SpatialHitIndex::from_layout_tree`.
#[derive(Debug, Clone, Default)]
pub struct HitIndexBuildContext {
    pub config: HitIndexConfig,
    /// Active scroll offsets `(scroll_x, scroll_y)` keyed by scroll-container `Id<Node>`.
    pub scroll_offsets: HashMap<Id<Node>, Point>,
    /// Root document scroll offset `(scroll_x, scroll_y)`.
    pub root_scroll_offset: Point,
}

impl HitIndexBuildContext {
    /// Creates a new `HitIndexBuildContext` with the given viewport size.
    pub fn with_viewport(width: f64, height: f64) -> Self {
        Self {
            config: HitIndexConfig {
                viewport: SafeRect::new(0.0, 0.0, width, height),
                ..HitIndexConfig::default()
            },
            scroll_offsets: HashMap::new(),
            root_scroll_offset: Point::ZERO,
        }
    }
}

// ============================================================================
// S-06 + S-07 + M-01: SpatialHitIndex & Iterative Tree Builder
// ============================================================================

/// A single indexed layout box stored inside `SpatialHitIndex`.
#[derive(Debug, Clone, PartialEq)]
pub struct HitBoxEntry {
    pub id: HitBoxId,
    pub node_id: Option<Id<Node>>,
    pub kind: HitBoxKind,
    /// Unscrolled border-box rectangle in layout coordinates (sanitized via `C-37`).
    pub local_rect: SafeRect,
    /// Transformed, sticky/fixed-resolved bounding box in screen coordinates.
    pub screen_aabb: SafeRect,
    /// Pre-intersected axis-aligned ancestor clip (`overflow: hidden` / `clip_rect`).
    pub effective_clip: Option<SafeRect>,
    /// Head of the ancestor clip chain (used for rounded-corner clip verification).
    pub clip_node: Option<ClipNodeId>,
    /// True if any ancestor clip node has non-zero corner radii.
    pub has_rounded_clip: bool,
    /// Precomputed inverse transform from screen coordinates to `local_rect` space.
    /// `None` when the net transform is identity.
    pub inverse_transform: Option<HitTransform2D>,
    /// True when the net transform had a singular determinant (`det == 0`).
    pub is_singular_transform: bool,
    /// Slice range `(start, end)` into `SpatialHitIndex::text_runs`.
    pub text_run_start: u32,
    pub text_run_end: u32,
    pub pointer_events_none: bool,
    pub visibility_hidden: bool,
    pub position_mode: Position,
    pub z_index: Option<i32>,
    /// Global CSS Appendix E paint order (higher = painted later = hit-tested first).
    pub paint_order: u32,
    pub stacking_context: StackingContextId,
    pub tree_depth: u32,
}

impl HitBoxEntry {
    /// Returns `true` if this box can receive pointer hit-tests.
    #[inline]
    pub const fn is_hit_testable(&self) -> bool {
        !self.pointer_events_none && !self.visibility_hidden && !self.is_singular_transform
    }
}

/// Successful hit-test result returned by `SpatialHitIndex` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitTestResult {
    pub box_id: HitBoxId,
    pub node_id: Option<Id<Node>>,
    /// Query point mapped into the hit box's 0-based local coordinate space `(offsetX, offsetY)`.
    pub local_point: SafePoint,
    /// Query point in layout-space coordinates `(bb.x + offsetX, bb.y + offsetY)`.
    pub layout_point: SafePoint,
    /// Sanitized screen-space query point.
    pub screen_point: SafePoint,
    pub paint_order: u32,
    pub z_index: Option<i32>,
    pub tree_depth: u32,
}

/// Reason a candidate box was rejected during hit-testing (for diagnostics/tracing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTestSkipReason {
    PointerEventsNone,
    VisibilityHidden,
    SingularTransform,
    OutsideScreenAabb,
    ClippedByAncestor,
    ClippedByRoundedCorner,
    OutsideLocalBounds,
    MissedTextRuns,
}

/// Diagnostic trace record for a single candidate evaluated during `hit_test_with_trace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitTestTraceEntry {
    pub box_id: HitBoxId,
    pub node_id: Option<Id<Node>>,
    pub paint_order: u32,
    pub accepted: bool,
    pub skip_reason: Option<HitTestSkipReason>,
}

/// Summary statistics for a constructed `SpatialHitIndex`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpatialIndexStats {
    pub total_boxes: usize,
    pub hit_testable_boxes: usize,
    pub occupied_cells: usize,
    pub oversized_boxes: usize,
    pub max_cell_density: usize,
    pub max_tree_depth: u32,
    pub stacking_contexts: usize,
    pub clip_nodes: usize,
    pub guard_stats: CoordGuardStats,
}

/// Fast `O(1)` / `O(log N)` spatial hit-testing index with CSS stacking-context
/// Z-order resolution (`S-06`), affine transform & sticky/fixed support (`S-07`),
/// `f64` overflow/NaN/Inf/`1e9` coordinate guards (`C-37`), and recursion-free
/// iterative tree construction (`M-01`).
#[derive(Debug, Clone)]
pub struct SpatialHitIndex {
    config: HitIndexConfig,
    boxes: Vec<HitBoxEntry>,
    text_runs: Vec<SafeRect>,
    clips: ClipChainStore,
    grid: SpatialHashGrid,
    stacking_contexts_count: usize,
    max_tree_depth: u32,
    guard_stats: CoordGuardStats,
}

impl SpatialHitIndex {
    /// Creates an empty `SpatialHitIndex` with the given configuration.
    pub fn empty(config: HitIndexConfig) -> Self {
        Self {
            grid: SpatialHashGrid::new(config.cell_size, config.max_cells_per_box),
            config,
            boxes: Vec::new(),
            text_runs: Vec::new(),
            clips: ClipChainStore::new(),
            stacking_contexts_count: 1,
            max_tree_depth: 0,
            guard_stats: CoordGuardStats::new(),
        }
    }

    /// Returns a `SpatialHitIndexBuilder` for incremental programmatic construction.
    pub fn builder(config: HitIndexConfig) -> SpatialHitIndexBuilder {
        SpatialHitIndexBuilder::new(config)
    }

    /// Builds a `SpatialHitIndex` from a `LayoutBox` tree using an explicit-stack
    /// iterative DFS (`M-01`) — safe for 50,000+ deep DOM trees without recursion.
    pub fn from_layout_tree(
        root: &LayoutBox,
        styles: &dyn HitBoxStyleProvider,
        ctx: &HitIndexBuildContext,
    ) -> Self {
        let mut index = Self::empty(ctx.config);
        let mut resolver = StackingOrderResolver::new();

        // Iterative DFS frame storing inherited visual/layout state per node.
        struct BuildFrame<'a> {
            layout_box: &'a LayoutBox,
            depth: u32,
            stacking_ctx: StackingContextId,
            /// Cumulative affine transform from layout-space to screen-space.
            ancestor_transform: HitTransform2D,
            /// True if any ancestor had a non-identity transform (affects `fixed`).
            has_transformed_ancestor: bool,
            /// Cumulative scroll offset `(sx, sy)` from ancestor scroll containers.
            cumulative_scroll: SafePoint,
            /// Active scrollport for `position: sticky` clamping.
            active_scrollport: SafeRect,
            /// Containing block rect for `position: sticky`.
            parent_content_rect: SafeRect,
            /// Pre-intersected axis-aligned clip rect in screen coordinates.
            effective_clip: Option<SafeRect>,
            /// Head of ancestor clip chain.
            clip_node: Option<ClipNodeId>,
            /// True if any ancestor clip has rounded corners.
            has_rounded_clip: bool,
        }

        let root_scroll = SafePoint::from_point(ctx.root_scroll_offset);
        let viewport = ctx.config.viewport;

        let mut stack: Vec<BuildFrame<'_>> = Vec::with_capacity(256);
        stack.push(BuildFrame {
            layout_box: root,
            depth: 0,
            stacking_ctx: StackingContextId(0),
            ancestor_transform: HitTransform2D::IDENTITY,
            has_transformed_ancestor: false,
            cumulative_scroll: root_scroll,
            active_scrollport: SafeRect::new(
                viewport.x.raw() + root_scroll.x.raw(),
                viewport.y.raw() + root_scroll.y.raw(),
                viewport.width.raw(),
                viewport.height.raw(),
            ),
            parent_content_rect: viewport,
            effective_clip: None,
            clip_node: None,
            has_rounded_clip: false,
        });

        let mut tree_order_counter: u32 = 0;

        while let Some(frame) = stack.pop() {
            let b = frame.layout_box;
            let tree_order = tree_order_counter;
            tree_order_counter = tree_order_counter.saturating_add(1);

            if frame.depth > index.max_tree_depth {
                index.max_tree_depth = frame.depth;
            }

            let raw_bb = b.dimensions.border_box();
            let (local_rect, _) = SafeRect::from_rect_audited(raw_bb, &mut index.guard_stats);
            let (content_rect, _) =
                SafeRect::from_rect_audited(b.dimensions.content, &mut index.guard_stats);
            let (padding_rect, _) =
                SafeRect::from_rect_audited(b.dimensions.padding_box(), &mut index.guard_stats);

            let node_id = b.node_id();
            let style = match node_id {
                Some(nid) => styles.style_for_node(nid, local_rect.size()),
                None => {
                    if let Some(ref ps) = b.pseudo_style {
                        HitBoxStyle::from_computed(ps, local_rect.size())
                    } else {
                        HitBoxStyle::default()
                    }
                }
            };

            let kind = match b.box_type {
                BoxType::BlockNode(_) => {
                    if b.is_replaced() {
                        HitBoxKind::Replaced
                    } else {
                        HitBoxKind::Block
                    }
                }
                BoxType::InlineNode(_) => {
                    if b.is_replaced() {
                        HitBoxKind::Replaced
                    } else {
                        HitBoxKind::Inline
                    }
                }
                BoxType::AnonymousBlock => HitBoxKind::Anonymous,
                BoxType::PseudoElement { after, .. } => {
                    if after {
                        HitBoxKind::PseudoAfter
                    } else {
                        HitBoxKind::PseudoBefore
                    }
                }
            };

            // Determine scroll & sticky/fixed offset for this box (S-07).
            let is_fixed = b.position_mode == Position::Fixed && !frame.has_transformed_ancestor;
            let base_scroll = if is_fixed {
                SafePoint::ZERO
            } else {
                frame.cumulative_scroll
            };

            let sticky_delta = if b.position_mode == Position::Sticky {
                let constraint = StickyConstraint {
                    top: style.top,
                    right: style.right,
                    bottom: style.bottom,
                    left: style.left,
                    containing_block: frame.parent_content_rect,
                    normal_flow_rect: local_rect,
                };
                constraint.compute_sticky_offset(&frame.active_scrollport)
            } else {
                SafePoint::ZERO
            };

            // Compose box transform around its layout border-box origin.
            let scroll_and_sticky = HitTransform2D::translation(
                -base_scroll.x.raw() + sticky_delta.x.raw(),
                -base_scroll.y.raw() + sticky_delta.y.raw(),
            );

            let local_transform_world = if style.has_non_identity_transform {
                let bx = local_rect.x.raw();
                let by = local_rect.y.raw();
                HitTransform2D::translation(bx, by)
                    .then(&style.transform)
                    .then(&HitTransform2D::translation(-bx, -by))
            } else {
                HitTransform2D::IDENTITY
            };

            let net_transform = if is_fixed {
                scroll_and_sticky.then(&local_transform_world)
            } else {
                frame
                    .ancestor_transform
                    .then(&scroll_and_sticky)
                    .then(&local_transform_world)
            };

            let is_identity_net = net_transform.is_identity();
            let (inverse_transform, is_singular_transform) = if is_identity_net {
                (None, false)
            } else {
                match net_transform.inverse() {
                    Some(inv) => (Some(inv), false),
                    None => {
                        index.guard_stats.singular_transform_count += 1;
                        (None, true)
                    }
                }
            };

            let screen_aabb = if is_singular_transform {
                SafeRect::ZERO
            } else {
                net_transform.transform_rect_aabb(&local_rect)
            };

            // Determine whether this box establishes a new stacking context (S-06).
            let is_positioned = b.position_mode != Position::Static;
            let stacking_reason = if frame.depth == 0 {
                Some(StackingReason::Root)
            } else if b.position_mode == Position::Fixed {
                Some(StackingReason::Fixed)
            } else if b.position_mode == Position::Sticky {
                Some(StackingReason::Sticky)
            } else if is_positioned && style.z_index.is_some() {
                style.z_index.map(StackingReason::PositionedZIndex)
            } else if style.has_non_identity_transform {
                Some(StackingReason::Transform)
            } else if style.opacity < 1.0 {
                Some(StackingReason::Opacity)
            } else if style.isolation_isolate {
                Some(StackingReason::Isolation)
            } else {
                None
            };

            let should_index_box =
                node_id.is_some() || ctx.config.include_anonymous_boxes || !b.text_runs.is_empty();

            let box_index_opt = if should_index_box {
                let box_idx = index.boxes.len() as u32;
                let tr_start = index.text_runs.len() as u32;
                for tr in &b.text_runs {
                    let (safe_tr, _) =
                        SafeRect::from_rect_audited(tr.rect, &mut index.guard_stats);
                    index.text_runs.push(safe_tr);
                }
                let tr_end = index.text_runs.len() as u32;

                let child_stacking_ctx = if let Some(reason) = stacking_reason {
                    if frame.depth == 0 {
                        // Root context already exists at id 0; register root box as member.
                        resolver.add_member(StackingContextId(0), box_idx, tree_order, false);
                        StackingContextId(0)
                    } else {
                        let z = style.z_index.unwrap_or(0);
                        resolver.push_child_context(
                            frame.stacking_ctx,
                            z,
                            tree_order,
                            reason,
                            Some(box_idx),
                        )
                    }
                } else {
                    resolver.add_member(frame.stacking_ctx, box_idx, tree_order, is_positioned);
                    frame.stacking_ctx
                };

                let has_self_radii =
                    !is_singular_transform && style.corner_radii.iter().any(|&r| r > GEOM_EPSILON);
                let (self_clip_node, self_has_rounded) = if has_self_radii {
                    let c = ClipNode::rounded_clip(
                        screen_aabb,
                        frame.clip_node,
                        style.corner_radii,
                    );
                    (Some(index.clips.push(c)), true)
                } else {
                    (frame.clip_node, frame.has_rounded_clip)
                };

                index.boxes.push(HitBoxEntry {
                    id: HitBoxId(box_idx),
                    node_id,
                    kind,
                    local_rect,
                    screen_aabb,
                    effective_clip: frame.effective_clip,
                    clip_node: self_clip_node,
                    has_rounded_clip: self_has_rounded,
                    inverse_transform,
                    is_singular_transform,
                    text_run_start: tr_start,
                    text_run_end: tr_end,
                    pointer_events_none: style.pointer_events_none,
                    visibility_hidden: style.visibility_hidden,
                    position_mode: b.position_mode,
                    z_index: style.z_index,
                    paint_order: 0, // Populated after iterative stacking resolution.
                    stacking_context: child_stacking_ctx,
                    tree_depth: frame.depth,
                });

                Some((box_idx, child_stacking_ctx))
            } else {
                None
            };

            let next_stacking_ctx = box_index_opt
                .map(|(_, sc)| sc)
                .unwrap_or(frame.stacking_ctx);

            // Update clip chain and scroll state for children.
            let mut next_effective_clip = frame.effective_clip;
            let mut next_clip_node = frame.clip_node;
            let mut next_has_rounded = frame.has_rounded_clip;

            if style.clips_descendants() && !is_singular_transform {
                let clip_local = style.explicit_clip_rect.unwrap_or(padding_rect);
                let clip_screen = net_transform.transform_rect_aabb(&clip_local);
                next_effective_clip = Some(match next_effective_clip {
                    Some(prev) => prev.intersect(&clip_screen).unwrap_or(SafeRect::ZERO),
                    None => clip_screen,
                });
                let has_radii = style.corner_radii.iter().any(|&r| r > GEOM_EPSILON);
                let cnode = if has_radii {
                    next_has_rounded = true;
                    ClipNode::rounded_clip(clip_screen, next_clip_node, style.corner_radii)
                } else {
                    ClipNode::rect_clip(clip_screen, next_clip_node)
                };
                next_clip_node = Some(index.clips.push(cnode));
            }

            // Check if this box is a scroll container with an active scroll offset.
            let own_scroll = node_id
                .and_then(|nid| ctx.scroll_offsets.get(&nid).copied())
                .map(SafePoint::from_point)
                .unwrap_or(SafePoint::ZERO);

            let child_scroll = SafePoint::new(
                base_scroll.x.raw() + own_scroll.x.raw(),
                base_scroll.y.raw() + own_scroll.y.raw(),
            );

            let child_scrollport = if style.clips_descendants() {
                padding_rect.translate(own_scroll.x, own_scroll.y)
            } else {
                frame.active_scrollport
            };

            let child_ancestor_transform = if is_fixed {
                local_transform_world
            } else {
                frame.ancestor_transform.then(&local_transform_world)
            };

            let child_has_transformed_ancestor =
                frame.has_transformed_ancestor || style.has_non_identity_transform;

            // Push children in reverse order so LIFO stack pops them in document order.
            if frame.depth < ctx.config.max_tree_depth {
                let next_depth = frame.depth + 1;
                for child in b.children.iter().rev() {
                    stack.push(BuildFrame {
                        layout_box: child,
                        depth: next_depth,
                        stacking_ctx: next_stacking_ctx,
                        ancestor_transform: child_ancestor_transform,
                        has_transformed_ancestor: child_has_transformed_ancestor,
                        cumulative_scroll: child_scroll,
                        active_scrollport: child_scrollport,
                        parent_content_rect: content_rect,
                        effective_clip: next_effective_clip,
                        clip_node: next_clip_node,
                        has_rounded_clip: next_has_rounded,
                    });
                }
            }
        }

        // Resolve global Appendix E paint orders iteratively and populate spatial grid.
        index.stacking_contexts_count = resolver.context_count();
        let paint_orders = resolver.resolve_paint_orders(index.boxes.len());
        for (i, entry) in index.boxes.iter_mut().enumerate() {
            entry.paint_order = paint_orders[i];
        }

        for entry in &index.boxes {
            if entry.is_hit_testable() {
                index.grid.insert(entry.id, &entry.screen_aabb);
            }
        }
        let boxes_ref = &index.boxes;
        index
            .grid
            .sort_by_paint_order(|id| boxes_ref[id.0 as usize].paint_order);

        index
    }

    /// Returns the total number of boxes in the index.
    #[inline]
    pub fn box_count(&self) -> usize {
        self.boxes.len()
    }

    /// Retrieves a `HitBoxEntry` by `HitBoxId`.
    #[inline]
    pub fn get_box(&self, id: HitBoxId) -> Option<&HitBoxEntry> {
        self.boxes.get(id.0 as usize)
    }

    /// Returns index telemetry and `C-37` coordinate guard statistics.
    pub fn stats(&self) -> SpatialIndexStats {
        let hit_testable_boxes = self.boxes.iter().filter(|b| b.is_hit_testable()).count();
        SpatialIndexStats {
            total_boxes: self.boxes.len(),
            hit_testable_boxes,
            occupied_cells: self.grid.occupied_cells(),
            oversized_boxes: self.grid.oversized_candidates().len(),
            max_cell_density: self.grid.max_cell_density(),
            max_tree_depth: self.max_tree_depth,
            stacking_contexts: self.stacking_contexts_count,
            clip_nodes: self.clips.len(),
            guard_stats: self.guard_stats,
        }
    }

    /// Performs front-to-back hit-testing at screen/viewport coordinate `point`.
    ///
    /// Guards `NaN`/`Inf`/`1e9` query coordinates via `SafePoint::from_point`.
    #[inline]
    pub fn hit_test(&self, point: Point) -> Option<HitTestResult> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return None;
        }
        self.hit_test_safe(SafePoint::from_point(point))
    }

    /// Performs front-to-back hit-testing at a `SafePoint`.
    pub fn hit_test_safe(&self, screen_point: SafePoint) -> Option<HitTestResult> {
        let cell = self.grid.cell_candidates(screen_point);
        let oversized = self.grid.oversized_candidates();

        // Two-way merge over two pre-sorted (descending paint_order) slices!
        let mut i = 0usize;
        let mut j = 0usize;
        while i < cell.len() || j < oversized.len() {
            let candidate_id = match (cell.get(i), oversized.get(j)) {
                (Some(&c), Some(&o)) => {
                    let pc = self.boxes[c.0 as usize].paint_order;
                    let po = self.boxes[o.0 as usize].paint_order;
                    if pc >= po {
                        i += 1;
                        c
                    } else {
                        j += 1;
                        o
                    }
                }
                (Some(&c), None) => {
                    i += 1;
                    c
                }
                (None, Some(&o)) => {
                    j += 1;
                    o
                }
                (None, None) => break,
            };

            if let Some(hit) = self.evaluate_candidate(candidate_id, screen_point).0 {
                return Some(hit);
            }
        }
        None
    }

    /// Returns all hit-testable boxes under `point` in front-to-back paint order.
    pub fn hit_test_all(&self, point: Point) -> Vec<HitTestResult> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Vec::new();
        }
        let screen_point = SafePoint::from_point(point);
        let cell = self.grid.cell_candidates(screen_point);
        let oversized = self.grid.oversized_candidates();

        let mut results = Vec::new();
        let mut i = 0usize;
        let mut j = 0usize;
        let mut last_id: Option<HitBoxId> = None;

        while i < cell.len() || j < oversized.len() {
            let candidate_id = match (cell.get(i), oversized.get(j)) {
                (Some(&c), Some(&o)) => {
                    let pc = self.boxes[c.0 as usize].paint_order;
                    let po = self.boxes[o.0 as usize].paint_order;
                    if pc >= po {
                        i += 1;
                        c
                    } else {
                        j += 1;
                        o
                    }
                }
                (Some(&c), None) => {
                    i += 1;
                    c
                }
                (None, Some(&o)) => {
                    j += 1;
                    o
                }
                (None, None) => break,
            };

            if last_id == Some(candidate_id) {
                continue;
            }
            last_id = Some(candidate_id);

            if let Some(hit) = self.evaluate_candidate(candidate_id, screen_point).0 {
                results.push(hit);
            }
        }
        results
    }

    /// Returns all hit-testable boxes whose screen AABB intersects `region`,
    /// sorted in front-to-back paint order.
    pub fn hit_test_rect(&self, region: Rect) -> Vec<HitTestResult> {
        if !region.x().is_finite()
            || !region.y().is_finite()
            || !region.width().is_finite()
            || !region.height().is_finite()
        {
            return Vec::new();
        }
        let safe_region = SafeRect::from_rect(region);
        if safe_region.is_empty() {
            return Vec::new();
        }
        let candidates = self.grid.query_rect_candidates(&safe_region);
        let mut hits = Vec::new();
        let region_center = safe_region.center();

        for id in candidates {
            let entry = &self.boxes[id.0 as usize];
            if !entry.is_hit_testable() {
                continue;
            }
            if !entry.screen_aabb.intersects(&safe_region) {
                continue;
            }
            if let Some(clip) = entry.effective_clip {
                if !clip.intersects(&safe_region) {
                    continue;
                }
            }
            let layout_pt = match entry.inverse_transform {
                Some(inv) => inv.transform_point(region_center),
                None => region_center,
            };
            let local_pt = SafePoint {
                x: layout_pt.x - entry.local_rect.x,
                y: layout_pt.y - entry.local_rect.y,
            };
            hits.push(HitTestResult {
                box_id: entry.id,
                node_id: entry.node_id,
                local_point: local_pt,
                layout_point: layout_pt,
                screen_point: region_center,
                paint_order: entry.paint_order,
                z_index: entry.z_index,
                tree_depth: entry.tree_depth,
            });
        }

        hits.sort_unstable_by(|a, b| b.paint_order.cmp(&a.paint_order));
        hits
    }

    /// Performs hit-testing and records a diagnostic trace of all evaluated candidates.
    pub fn hit_test_with_trace(
        &self,
        point: Point,
    ) -> (Option<HitTestResult>, Vec<HitTestTraceEntry>) {
        if !point.x.is_finite() || !point.y.is_finite() {
            return (None, Vec::new());
        }
        let screen_point = SafePoint::from_point(point);
        let cell = self.grid.cell_candidates(screen_point);
        let oversized = self.grid.oversized_candidates();

        let mut trace = Vec::new();
        let mut winner: Option<HitTestResult> = None;
        let mut i = 0usize;
        let mut j = 0usize;

        while i < cell.len() || j < oversized.len() {
            let candidate_id = match (cell.get(i), oversized.get(j)) {
                (Some(&c), Some(&o)) => {
                    let pc = self.boxes[c.0 as usize].paint_order;
                    let po = self.boxes[o.0 as usize].paint_order;
                    if pc >= po {
                        i += 1;
                        c
                    } else {
                        j += 1;
                        o
                    }
                }
                (Some(&c), None) => {
                    i += 1;
                    c
                }
                (None, Some(&o)) => {
                    j += 1;
                    o
                }
                (None, None) => break,
            };

            let entry = &self.boxes[candidate_id.0 as usize];
            let (hit_opt, skip_reason) = self.evaluate_candidate(candidate_id, screen_point);
            let accepted = hit_opt.is_some();
            trace.push(HitTestTraceEntry {
                box_id: entry.id,
                node_id: entry.node_id,
                paint_order: entry.paint_order,
                accepted,
                skip_reason,
            });
            if winner.is_none() && accepted {
                winner = hit_opt;
                break;
            }
        }

        (winner, trace)
    }

    /// Evaluates a single candidate box against `screen_point`.
    fn evaluate_candidate(
        &self,
        id: HitBoxId,
        screen_point: SafePoint,
    ) -> (Option<HitTestResult>, Option<HitTestSkipReason>) {
        let entry = &self.boxes[id.0 as usize];

        if entry.pointer_events_none {
            return (None, Some(HitTestSkipReason::PointerEventsNone));
        }
        if entry.visibility_hidden {
            return (None, Some(HitTestSkipReason::VisibilityHidden));
        }
        if entry.is_singular_transform {
            return (None, Some(HitTestSkipReason::SingularTransform));
        }
        if !entry.screen_aabb.contains_point(screen_point) {
            return (None, Some(HitTestSkipReason::OutsideScreenAabb));
        }
        if let Some(clip) = entry.effective_clip {
            if !clip.contains_point(screen_point) {
                return (None, Some(HitTestSkipReason::ClippedByAncestor));
            }
        }
        if entry.has_rounded_clip
            && !self
                .clips
                .contains_point_iterative(entry.clip_node, screen_point)
        {
            return (None, Some(HitTestSkipReason::ClippedByRoundedCorner));
        }

        // Map screen_point back to layout_point using precomputed inverse affine matrix (S-07).
        let layout_point = match entry.inverse_transform {
            Some(inv) => inv.transform_point(screen_point),
            None => screen_point,
        };

        let tr_start = entry.text_run_start as usize;
        let tr_end = entry.text_run_end as usize;
        if tr_start < tr_end {
            let runs = &self.text_runs[tr_start..tr_end];
            if !runs.iter().any(|r| r.contains_point(layout_point)) {
                return (None, Some(HitTestSkipReason::MissedTextRuns));
            }
        } else if !entry.local_rect.contains_point(layout_point) {
            return (None, Some(HitTestSkipReason::OutsideLocalBounds));
        }

        let local_point = SafePoint {
            x: layout_point.x - entry.local_rect.x,
            y: layout_point.y - entry.local_rect.y,
        };

        (
            Some(HitTestResult {
                box_id: entry.id,
                node_id: entry.node_id,
                local_point,
                layout_point,
                screen_point,
                paint_order: entry.paint_order,
                z_index: entry.z_index,
                tree_depth: entry.tree_depth,
            }),
            None,
        )
    }

    /// Returns the configured `HitIndexConfig`.
    #[inline]
    pub const fn config(&self) -> &HitIndexConfig {
        &self.config
    }
}

/// Descriptor for inserting a box into `SpatialHitIndexBuilder`.
#[derive(Debug, Clone)]
pub struct HitBoxDescriptor {
    pub node_id: Option<Id<Node>>,
    pub kind: HitBoxKind,
    pub rect: Rect,
    pub position_mode: Position,
    pub z_index: Option<i32>,
    pub pointer_events_none: bool,
    pub visibility_hidden: bool,
    pub transform: HitTransform2D,
    pub sticky: Option<StickyConstraint>,
    pub fixed: Option<FixedAnchor>,
    pub clip_rect: Option<Rect>,
    pub clip_corner_radii: [f64; 4],
    pub parent_clip: Option<ClipNodeId>,
    pub parent_stacking_context: StackingContextId,
    pub creates_stacking_context: bool,
    pub tree_depth: u32,
    pub text_runs: Vec<Rect>,
}

impl HitBoxDescriptor {
    /// Creates a basic `HitBoxDescriptor` for a static block box.
    pub fn new(node_id: Option<Id<Node>>, rect: Rect) -> Self {
        Self {
            node_id,
            kind: HitBoxKind::Block,
            rect,
            position_mode: Position::Static,
            z_index: None,
            pointer_events_none: false,
            visibility_hidden: false,
            transform: HitTransform2D::IDENTITY,
            sticky: None,
            fixed: None,
            clip_rect: None,
            clip_corner_radii: [0.0; 4],
            parent_clip: None,
            parent_stacking_context: StackingContextId(0),
            creates_stacking_context: false,
            tree_depth: 0,
            text_runs: Vec::new(),
        }
    }
}

/// Incremental builder for constructing a `SpatialHitIndex` from flat or
/// programmatically generated boxes (e.g. 10,000+ benchmark/stress scenes).
#[derive(Debug, Clone)]
pub struct SpatialHitIndexBuilder {
    config: HitIndexConfig,
    boxes: Vec<HitBoxEntry>,
    text_runs: Vec<SafeRect>,
    clips: ClipChainStore,
    resolver: StackingOrderResolver,
    guard_stats: CoordGuardStats,
    max_tree_depth: u32,
    tree_order_counter: u32,
}

impl SpatialHitIndexBuilder {
    /// Creates a new `SpatialHitIndexBuilder`.
    pub fn new(config: HitIndexConfig) -> Self {
        Self {
            config,
            boxes: Vec::new(),
            text_runs: Vec::new(),
            clips: ClipChainStore::new(),
            resolver: StackingOrderResolver::new(),
            guard_stats: CoordGuardStats::new(),
            max_tree_depth: 0,
            tree_order_counter: 0,
        }
    }

    /// Registers a clip node and returns its `ClipNodeId`.
    pub fn push_clip(
        &mut self,
        rect: Rect,
        parent: Option<ClipNodeId>,
        radii: [f64; 4],
    ) -> ClipNodeId {
        let (safe_rect, _) = SafeRect::from_rect_audited(rect, &mut self.guard_stats);
        let has_radii = radii.iter().any(|&r| r > GEOM_EPSILON);
        let node = if has_radii {
            ClipNode::rounded_clip(safe_rect, parent, radii)
        } else {
            ClipNode::rect_clip(safe_rect, parent)
        };
        self.clips.push(node)
    }

    /// Inserts a box into the builder and returns `(HitBoxId, StackingContextId)`.
    pub fn push_box(&mut self, desc: HitBoxDescriptor) -> (HitBoxId, StackingContextId) {
        let box_idx = self.boxes.len() as u32;
        let tree_order = self.tree_order_counter;
        self.tree_order_counter = self.tree_order_counter.saturating_add(1);
        if desc.tree_depth > self.max_tree_depth {
            self.max_tree_depth = desc.tree_depth;
        }

        let (mut local_rect, _) = SafeRect::from_rect_audited(desc.rect, &mut self.guard_stats);

        let mut net_transform = desc.transform;
        if let Some(sticky) = desc.sticky {
            let delta = sticky.compute_sticky_offset(&self.config.viewport);
            net_transform = HitTransform2D::translation(delta.x.raw(), delta.y.raw())
                .then(&net_transform);
        } else if let Some(fixed) = desc.fixed {
            local_rect = fixed.resolve_screen_rect();
        }

        let is_identity = net_transform.is_identity();
        let (inverse_transform, is_singular_transform) = if is_identity {
            (None, false)
        } else {
            match net_transform.inverse() {
                Some(inv) => (Some(inv), false),
                None => {
                    self.guard_stats.singular_transform_count += 1;
                    (None, true)
                }
            }
        };

        let screen_aabb = if is_singular_transform {
            SafeRect::ZERO
        } else {
            net_transform.transform_rect_aabb(&local_rect)
        };

        let mut clip_node = desc.parent_clip;
        let mut effective_clip = clip_node.and_then(|cid| {
            let mut acc: Option<SafeRect> = None;
            let mut cur = Some(cid);
            while let Some(id) = cur {
                let c = self.clips.get(id)?;
                acc = Some(match acc {
                    Some(prev) => prev.intersect(&c.rect).unwrap_or(SafeRect::ZERO),
                    None => c.rect,
                });
                cur = c.parent;
            }
            acc
        });
        let mut has_rounded_clip = clip_node.is_some_and(|cid| {
            let mut cur = Some(cid);
            while let Some(id) = cur {
                if let Some(c) = self.clips.get(id) {
                    if c.is_rounded {
                        return true;
                    }
                    cur = c.parent;
                } else {
                    break;
                }
            }
            false
        });

        if let Some(cr) = desc.clip_rect {
            let (safe_cr, _) = SafeRect::from_rect_audited(cr, &mut self.guard_stats);
            effective_clip = Some(match effective_clip {
                Some(prev) => prev.intersect(&safe_cr).unwrap_or(SafeRect::ZERO),
                None => safe_cr,
            });
            let has_radii = desc.clip_corner_radii.iter().any(|&r| r > GEOM_EPSILON);
            if has_radii {
                has_rounded_clip = true;
                clip_node = Some(self.clips.push(ClipNode::rounded_clip(
                    safe_cr,
                    clip_node,
                    desc.clip_corner_radii,
                )));
            } else {
                clip_node = Some(self.clips.push(ClipNode::rect_clip(safe_cr, clip_node)));
            }
        }

        let tr_start = self.text_runs.len() as u32;
        for tr in &desc.text_runs {
            let (safe_tr, _) = SafeRect::from_rect_audited(*tr, &mut self.guard_stats);
            self.text_runs.push(safe_tr);
        }
        let tr_end = self.text_runs.len() as u32;

        let is_positioned = desc.position_mode != Position::Static;
        let stacking_ctx = if desc.creates_stacking_context || (is_positioned && desc.z_index.is_some()) {
            let z = desc.z_index.unwrap_or(0);
            let reason = if desc.z_index.is_some() {
                StackingReason::PositionedZIndex(z)
            } else if desc.position_mode == Position::Fixed {
                StackingReason::Fixed
            } else if desc.position_mode == Position::Sticky {
                StackingReason::Sticky
            } else {
                StackingReason::Transform
            };
            self.resolver.push_child_context(
                desc.parent_stacking_context,
                z,
                tree_order,
                reason,
                Some(box_idx),
            )
        } else {
            self.resolver.add_member(
                desc.parent_stacking_context,
                box_idx,
                tree_order,
                is_positioned,
            );
            desc.parent_stacking_context
        };

        let id = HitBoxId(box_idx);
        self.boxes.push(HitBoxEntry {
            id,
            node_id: desc.node_id,
            kind: desc.kind,
            local_rect,
            screen_aabb,
            effective_clip,
            clip_node,
            has_rounded_clip,
            inverse_transform,
            is_singular_transform,
            text_run_start: tr_start,
            text_run_end: tr_end,
            pointer_events_none: desc.pointer_events_none,
            visibility_hidden: desc.visibility_hidden,
            position_mode: desc.position_mode,
            z_index: desc.z_index,
            paint_order: 0,
            stacking_context: stacking_ctx,
            tree_depth: desc.tree_depth,
        });

        (id, stacking_ctx)
    }

    /// Finalizes stacking-context paint orders, builds the spatial hash grid,
    /// and returns the immutable `SpatialHitIndex`.
    pub fn build(mut self) -> SpatialHitIndex {
        let stacking_contexts_count = self.resolver.context_count();
        let paint_orders = self.resolver.resolve_paint_orders(self.boxes.len());
        for (i, entry) in self.boxes.iter_mut().enumerate() {
            entry.paint_order = paint_orders[i];
        }

        let mut grid = SpatialHashGrid::new(self.config.cell_size, self.config.max_cells_per_box);
        for entry in &self.boxes {
            if entry.is_hit_testable() {
                grid.insert(entry.id, &entry.screen_aabb);
            }
        }
        let boxes_ref = &self.boxes;
        grid.sort_by_paint_order(|id| boxes_ref[id.0 as usize].paint_order);

        SpatialHitIndex {
            config: self.config,
            boxes: self.boxes,
            text_runs: self.text_runs,
            clips: self.clips,
            grid,
            stacking_contexts_count,
            max_tree_depth: self.max_tree_depth,
            guard_stats: self.guard_stats,
        }
    }
}
