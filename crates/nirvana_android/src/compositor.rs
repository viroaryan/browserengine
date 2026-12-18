//! Decoupled compositor subsystem for `nirvana_android` (Phase 2/10).
//!
//! This module implements the off-main-thread / UI-thread-friendly compositor
//! pipeline so Android's Choreographer and render threads can sample scroll
//! offsets, visual-viewport transforms, overscroll stretch/glow, and
//! pull-to-refresh state without blocking on main-thread JS or layout locks.
//!
//! Subsystems included:
//! - `S-01`: [`CompositorSharedState`] — lock-free seqlock-backed shared state
//!   for UI/render thread reads.
//! - `S-04`: [`ScrollSnapSolver`] — CSS Scroll Snap Level 1 (`mandatory` /
//!   `proximity`, `start`/`center`/`end`, `scroll-padding`, `scroll-margin`,
//!   `scroll-snap-stop: always`).
//! - `S-05`: [`SmoothScrollAnimator`] — `scroll-behavior: smooth`,
//!   `scrollTo`/`scrollBy` animation with mid-flight retargeting.
//! - `S-08`: [`OverscrollController`] — `overscroll-behavior: auto|contain|none`
//!   and Android stretch/glow physics.
//! - `S-09`: [`TouchActionPolicy`] — CSS `touch-action` gesture filtering and
//!   ancestor-chain intersection.
//! - `S-10`: [`PassiveTouchTracker`] — compositor fast-path touch routing when
//!   no non-passive listener blocks.
//! - `S-11`: [`PinchZoomController`] — focal-point-preserving pinch zoom,
//!   visual vs. layout viewport separation, and double-tap zoom.
//! - `S-12`: [`FlingVelocityTracker`] & [`OverScroller`] — velocity estimation
//!   and Android spline/exponential deceleration physics.
//! - `S-17`: [`PullToRefreshController`] — top overscroll pull-to-refresh
//!   state machine.
//! - `S-18`: [`ScrollAnchorTracker`] — CSS Scroll Anchoring across late
//!   image/font relayouts.
//! - [`CompositorCoordinator`] — unified coordinator tying all subsystems
//!   together and publishing snapshots to [`CompositorSharedState`].

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Geometry, Timing & Transform Primitives
// ---------------------------------------------------------------------------

/// A 2D point in logical CSS pixels or surface pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CompositorPoint {
    pub x: f32,
    pub y: f32,
}

impl std::ops::Add for CompositorPoint {
    type Output = Self;
    /// Adds two points component-wise.
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self { x: self.x + rhs.x, y: self.y + rhs.y }
    }
}

impl std::ops::Sub for CompositorPoint {
    type Output = Self;
    /// Subtracts `rhs` from `self` component-wise.
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self { x: self.x - rhs.x, y: self.y - rhs.y }
    }
}

impl CompositorPoint {
    /// Creates a new point `(x, y)`.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Zero origin `(0.0, 0.0)`.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Scales both coordinates by `factor`.
    #[inline]
    pub fn scale(self, factor: f32) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
        }
    }

    /// Returns the Euclidean length of the vector from origin.
    #[inline]
    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }

    /// Returns the Euclidean distance to `other`.
    #[inline]
    pub fn distance_to(self, other: Self) -> f32 {
        (self - other).length()
    }

    /// Clamps each coordinate to `[min, max]`.
    #[inline]
    pub fn clamp(self, min: Self, max: Self) -> Self {
        Self {
            x: clamp_finite(self.x, min.x, max.x),
            y: clamp_finite(self.y, min.y, max.y),
        }
    }

    /// Linearly interpolates between `self` and `target` by `t` in `[0, 1]`.
    #[inline]
    pub fn lerp(self, target: Self, t: f32) -> Self {
        let t = clamp_finite(t, 0.0, 1.0);
        Self {
            x: self.x + (target.x - self.x) * t,
            y: self.y + (target.y - self.y) * t,
        }
    }

    /// Returns `true` if both `x` and `y` are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A 2D size in logical CSS pixels or surface pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CompositorSize {
    pub width: f32,
    pub height: f32,
}

impl CompositorSize {
    /// Creates a new size `(width, height)`, clamping negatives to `0.0`.
    #[inline]
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            width: if width.is_finite() { width.max(0.0) } else { 0.0 },
            height: if height.is_finite() { height.max(0.0) } else { 0.0 },
        }
    }

    /// Zero size `(0.0, 0.0)`.
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
    };

    /// Returns `true` if width or height is zero or non-positive.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Scales width and height by `factor`.
    #[inline]
    pub fn scale(self, factor: f32) -> Self {
        let f = if factor.is_finite() { factor.max(0.0) } else { 0.0 };
        Self {
            width: self.width * f,
            height: self.height * f,
        }
    }

    /// Divides width and height by `divisor` safely.
    #[inline]
    pub fn inv_scale(self, divisor: f32) -> Self {
        let d = if divisor.is_finite() && divisor > 1e-5 {
            divisor
        } else {
            1.0
        };
        Self {
            width: self.width / d,
            height: self.height / d,
        }
    }

    /// Returns the area `width * height`.
    #[inline]
    pub fn area(self) -> f32 {
        self.width * self.height
    }
}

/// An axis-aligned rectangle `(x, y, width, height)`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CompositorRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl CompositorRect {
    /// Creates a new rectangle.
    #[inline]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            width: if width.is_finite() { width.max(0.0) } else { 0.0 },
            height: if height.is_finite() { height.max(0.0) } else { 0.0 },
        }
    }

    /// Creates a rectangle from origin and size.
    #[inline]
    pub fn from_origin_size(origin: CompositorPoint, size: CompositorSize) -> Self {
        Self::new(origin.x, origin.y, size.width, size.height)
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

    /// Center point of the rectangle.
    #[inline]
    pub fn center(self) -> CompositorPoint {
        CompositorPoint::new(self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    /// Origin point `(x, y)`.
    #[inline]
    pub fn origin(self) -> CompositorPoint {
        CompositorPoint::new(self.x, self.y)
    }

    /// Size `(width, height)`.
    #[inline]
    pub fn size(self) -> CompositorSize {
        CompositorSize::new(self.width, self.height)
    }

    /// Returns `true` if `point` lies within `[x, right] x [y, bottom]`.
    #[inline]
    pub fn contains_point(self, point: CompositorPoint) -> bool {
        point.x >= self.x
            && point.x <= self.right()
            && point.y >= self.y
            && point.y <= self.bottom()
    }

    /// Returns `true` if `self` and `other` have a non-empty intersection.
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    /// Returns the intersection rectangle, or `None` if disjoint.
    pub fn intersection(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right > left && bottom > top {
            Some(Self::new(left, top, right - left, bottom - top))
        } else {
            None
        }
    }

    /// Expands this rectangle outward by `edges`.
    #[inline]
    pub fn inflate(self, edges: CompositorEdges) -> Self {
        Self::new(
            self.x - edges.left,
            self.y - edges.top,
            (self.width + edges.left + edges.right).max(0.0),
            (self.height + edges.top + edges.bottom).max(0.0),
        )
    }

    /// Shrinks this rectangle inward by `edges`.
    #[inline]
    pub fn deflate(self, edges: CompositorEdges) -> Self {
        Self::new(
            self.x + edges.left,
            self.y + edges.top,
            (self.width - edges.left - edges.right).max(0.0),
            (self.height - edges.top - edges.bottom).max(0.0),
        )
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }
}

/// Four-sided edge insets (padding or margin).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CompositorEdges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl CompositorEdges {
    /// Zero edges.
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Creates uniform edges on all four sides.
    #[inline]
    pub const fn uniform(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Creates edges with `(top, right, bottom, left)`.
    #[inline]
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Total horizontal inset (`left + right`).
    #[inline]
    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    /// Total vertical inset (`top + bottom`).
    #[inline]
    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

/// 2D affine transform matrix `[a, b, c, d, tx, ty]`:
/// ```text
/// | a  c  tx |
/// | b  d  ty |
/// | 0  0  1  |
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositorTransform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for CompositorTransform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl CompositorTransform2D {
    /// Identity transform.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    /// Pure translation transform `(tx, ty)`.
    #[inline]
    pub const fn translation(tx: f32, ty: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx,
            ty,
        }
    }

    /// Pure non-uniform scale transform `(sx, sy)`.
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

    /// Scale around a pivot point `(px, py)`.
    #[inline]
    pub fn scale_about(sx: f32, sy: f32, pivot: CompositorPoint) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            tx: pivot.x * (1.0 - sx),
            ty: pivot.y * (1.0 - sy),
        }
    }

    /// Multiplies `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            tx: self.a * rhs.tx + self.c * rhs.ty + self.tx,
            ty: self.b * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    /// Maps a 2D point through this transform.
    #[inline]
    pub fn map_point(self, p: CompositorPoint) -> CompositorPoint {
        CompositorPoint {
            x: self.a * p.x + self.c * p.y + self.tx,
            y: self.b * p.x + self.d * p.y + self.ty,
        }
    }

    /// Maps an axis-aligned rectangle through this transform and returns its
    /// bounding axis-aligned rectangle.
    pub fn map_rect(self, r: CompositorRect) -> CompositorRect {
        let p0 = self.map_point(CompositorPoint::new(r.x, r.y));
        let p1 = self.map_point(CompositorPoint::new(r.right(), r.y));
        let p2 = self.map_point(CompositorPoint::new(r.x, r.bottom()));
        let p3 = self.map_point(CompositorPoint::new(r.right(), r.bottom()));
        let min_x = p0.x.min(p1.x).min(p2.x).min(p3.x);
        let min_y = p0.y.min(p1.y).min(p2.y).min(p3.y);
        let max_x = p0.x.max(p1.x).max(p2.x).max(p3.x);
        let max_y = p0.y.max(p1.y).max(p2.y).max(p3.y);
        CompositorRect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }

    /// Computes the inverse transform if invertible.
    pub fn inverse(self) -> Option<Self> {
        let det = self.a * self.d - self.b * self.c;
        if !det.is_finite() || det.abs() < 1e-8 {
            return None;
        }
        let inv_det = 1.0 / det;
        Some(Self {
            a: self.d * inv_det,
            b: -self.b * inv_det,
            c: -self.c * inv_det,
            d: self.a * inv_det,
            tx: (self.c * self.ty - self.d * self.tx) * inv_det,
            ty: (self.b * self.tx - self.a * self.ty) * inv_det,
        })
    }

    /// Returns `true` if all matrix entries are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.tx.is_finite()
            && self.ty.is_finite()
    }
}

/// Scroll axis selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollAxis {
    X,
    Y,
}

/// Direction along a single scroll axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollDirection {
    /// Increasing scroll offset (right or down).
    Forward,
    /// Decreasing scroll offset (left or up).
    Backward,
}

/// Viewport edge identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Easing curve for compositor animations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EasingCurve {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier { x1: f32, y1: f32, x2: f32, y2: f32 },
}

impl Default for EasingCurve {
    fn default() -> Self {
        Self::CubicBezier {
            x1: 0.22,
            y1: 1.0,
            x2: 0.36,
            y2: 1.0,
        }
    }
}

impl EasingCurve {
    /// Evaluates the easing curve at normalized time `t` in `[0.0, 1.0]`.
    pub fn sample(self, t: f32) -> f32 {
        let t = clamp_finite(t, 0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => t,
            Self::Ease => eval_cubic_bezier(0.25, 0.1, 0.25, 1.0, t),
            Self::EaseIn => eval_cubic_bezier(0.42, 0.0, 1.0, 1.0, t),
            Self::EaseOut => eval_cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            Self::EaseInOut => eval_cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
            Self::CubicBezier { x1, y1, x2, y2 } => eval_cubic_bezier(x1, y1, x2, y2, t),
        }
    }

    /// Evaluates the normalized derivative `dy/dt` of the easing curve at `t`.
    pub fn derivative(self, t: f32) -> f32 {
        let t = clamp_finite(t, 0.0, 1.0);
        let eps = 1e-3;
        let t0 = (t - eps).max(0.0);
        let t1 = (t + eps).min(1.0);
        let dt = (t1 - t0).max(1e-6);
        (self.sample(t1) - self.sample(t0)) / dt
    }
}

/// Evaluates a 1D cubic Bezier curve with endpoints `(0,0)` and `(1,1)` at `x`.
fn eval_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x1 = clamp_finite(x1, 0.0, 1.0);
    let x2 = clamp_finite(x2, 0.0, 1.0);
    let sample_x = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
    };
    let sample_dx = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
    };
    let sample_y = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
    };

    // Newton-Raphson followed by bisection fallback for guaranteed convergence.
    let mut u = x;
    for _ in 0..6 {
        let err = sample_x(u) - x;
        if err.abs() < 1e-5 {
            return sample_y(u);
        }
        let d = sample_dx(u);
        if d.abs() < 1e-6 {
            break;
        }
        u = clamp_finite(u - err / d, 0.0, 1.0);
    }

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    u = x;
    for _ in 0..14 {
        let err = sample_x(u) - x;
        if err.abs() < 1e-5 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u)
}

/// Clamps a float to `[min, max]`, substituting `min` for non-finite inputs.
#[inline]
fn clamp_finite(v: f32, min: f32, max: f32) -> f32 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if !v.is_finite() {
        return lo;
    }
    v.clamp(lo, hi)
}

/// Returns `v` if finite, otherwise `fallback`.
#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

// ---------------------------------------------------------------------------
// S-01: CompositorSharedState (Lock-Free Seqlock Snapshot Bus)
// ---------------------------------------------------------------------------

/// Bitflags describing active compositor states in a [`CompositorSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompositorFlags(pub u32);

impl CompositorFlags {
    pub const NONE: Self = Self(0);
    pub const SCROLLING: Self = Self(1 << 0);
    pub const FLINGING: Self = Self(1 << 1);
    pub const PINCHING: Self = Self(1 << 2);
    pub const SMOOTH_SCROLLING: Self = Self(1 << 3);
    pub const SNAP_SETTLING: Self = Self(1 << 4);
    pub const OVERSCROLLING: Self = Self(1 << 5);
    pub const PTR_ACTIVE: Self = Self(1 << 6);
    pub const MAIN_THREAD_BUSY: Self = Self(1 << 7);
    pub const NEEDS_COMPOSITE: Self = Self(1 << 8);

    /// Returns `true` if all bits of `flag` are set.
    #[inline]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Sets or clears `flag` based on `enabled`.
    #[inline]
    pub fn set(&mut self, flag: Self, enabled: bool) {
        if enabled {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }

    /// Returns the union of two flag sets.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Phase of the pull-to-refresh state machine (`S-17`), stored in snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum PullToRefreshPhase {
    #[default]
    Idle = 0,
    Pulling = 1,
    ReadyToRefresh = 2,
    Refreshing = 3,
    Completing = 4,
    Cancelled = 5,
}

impl PullToRefreshPhase {
    #[inline]
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Pulling,
            2 => Self::ReadyToRefresh,
            3 => Self::Refreshing,
            4 => Self::Completing,
            5 => Self::Cancelled,
            _ => Self::Idle,
        }
    }
}

/// Lightweight, copyable snapshot of the compositor state read by the Android
/// UI/Choreographer/render thread without acquiring any main-thread mutex.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositorSnapshot {
    pub generation: u64,
    pub timestamp_ms: u64,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub max_scroll_x: f32,
    pub max_scroll_y: f32,
    pub visual_offset_x: f32,
    pub visual_offset_y: f32,
    pub zoom_scale: f32,
    pub page_zoom: f32,
    pub device_scale_factor: f32,
    pub overscroll_x: f32,
    pub overscroll_y: f32,
    pub overscroll_stretch_x: f32,
    pub overscroll_stretch_y: f32,
    pub pull_to_refresh_progress: f32,
    pub pull_to_refresh_phase: PullToRefreshPhase,
    pub flags: CompositorFlags,
    pub transform: CompositorTransform2D,
}

impl Default for CompositorSnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            timestamp_ms: 0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            max_scroll_x: 0.0,
            max_scroll_y: 0.0,
            visual_offset_x: 0.0,
            visual_offset_y: 0.0,
            zoom_scale: 1.0,
            page_zoom: 1.0,
            device_scale_factor: 1.0,
            overscroll_x: 0.0,
            overscroll_y: 0.0,
            overscroll_stretch_x: 0.0,
            overscroll_stretch_y: 0.0,
            pull_to_refresh_progress: 0.0,
            pull_to_refresh_phase: PullToRefreshPhase::Idle,
            flags: CompositorFlags::NONE,
            transform: CompositorTransform2D::IDENTITY,
        }
    }
}

impl CompositorSnapshot {
    /// Computes the total combined scroll offset `(layout + visual)` in CSS px.
    #[inline]
    pub fn total_scroll_offset(&self) -> CompositorPoint {
        CompositorPoint::new(
            self.scroll_x + self.visual_offset_x,
            self.scroll_y + self.visual_offset_y,
        )
    }

    /// Computes the effective render scale (`device_scale_factor * page_zoom * zoom_scale`).
    #[inline]
    pub fn effective_render_scale(&self) -> f32 {
        (self.device_scale_factor * self.page_zoom * self.zoom_scale).max(0.05)
    }

    /// Recomputes `self.transform` from the current scroll, visual offset,
    /// zoom scale, and overscroll stretch factors.
    pub fn recompute_transform(&mut self, viewport_size: CompositorSize) {
        let scale = self.zoom_scale.max(0.05);
        let total_x = self.scroll_x + self.visual_offset_x;
        let total_y = self.scroll_y + self.visual_offset_y;

        let base = CompositorTransform2D {
            a: scale,
            b: 0.0,
            c: 0.0,
            d: scale,
            tx: -total_x * scale,
            ty: -total_y * scale,
        };

        let sx = 1.0 + self.overscroll_stretch_x.abs();
        let sy = 1.0 + self.overscroll_stretch_y.abs();
        if (sx - 1.0).abs() > 1e-5 || (sy - 1.0).abs() > 1e-5 {
            let pivot_x = if self.overscroll_stretch_x < 0.0 {
                0.0
            } else {
                viewport_size.width
            };
            let pivot_y = if self.overscroll_stretch_y < 0.0 {
                0.0
            } else {
                viewport_size.height
            };
            let stretch = CompositorTransform2D::scale_about(sx, sy, CompositorPoint::new(pivot_x, pivot_y));
            self.transform = stretch.concat(base);
        } else {
            self.transform = base;
        }
    }

    /// Packs the most frequently polled fields into a flat 12-float array
    /// suitable for zero-allocation JNI transfer to Android UI.
    ///
    /// Layout:
    /// `[scroll_x, scroll_y, max_scroll_x, max_scroll_y, visual_x, visual_y,`
    /// ` zoom_scale, overscroll_x, overscroll_y, stretch_x, stretch_y, ptr_progress]`
    pub fn pack_for_jni(&self) -> [f32; 12] {
        [
            self.scroll_x,
            self.scroll_y,
            self.max_scroll_x,
            self.max_scroll_y,
            self.visual_offset_x,
            self.visual_offset_y,
            self.zoom_scale,
            self.overscroll_x,
            self.overscroll_y,
            self.overscroll_stretch_x,
            self.overscroll_stretch_y,
            self.pull_to_refresh_progress,
        ]
    }
}

/// Telemetry counters for compositor frame commits and lock-free reads.
#[derive(Debug, Default)]
pub struct CompositorFrameMetrics {
    pub snapshots_published: AtomicU64,
    pub snapshots_read: AtomicU64,
    pub seqlock_retries: AtomicU64,
    pub fast_path_scrolls: AtomicU64,
    pub main_thread_blocked_scrolls: AtomicU64,
    pub dropped_frames: AtomicU64,
}

impl CompositorFrameMetrics {
    /// Returns a point-in-time copy of the metrics counters.
    pub fn read(&self) -> CompositorMetricsSnapshot {
        CompositorMetricsSnapshot {
            snapshots_published: self.snapshots_published.load(Ordering::Relaxed),
            snapshots_read: self.snapshots_read.load(Ordering::Relaxed),
            seqlock_retries: self.seqlock_retries.load(Ordering::Relaxed),
            fast_path_scrolls: self.fast_path_scrolls.load(Ordering::Relaxed),
            main_thread_blocked_scrolls: self.main_thread_blocked_scrolls.load(Ordering::Relaxed),
            dropped_frames: self.dropped_frames.load(Ordering::Relaxed),
        }
    }
}

/// Plain-data copy of [`CompositorFrameMetrics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompositorMetricsSnapshot {
    pub snapshots_published: u64,
    pub snapshots_read: u64,
    pub seqlock_retries: u64,
    pub fast_path_scrolls: u64,
    pub main_thread_blocked_scrolls: u64,
    pub dropped_frames: u64,
}

/// Lock-free seqlock-protected shared state (`S-01`) between the compositor /
/// engine thread and the Android UI / render thread.
///
/// Writers update the `seq` counter to odd (`Release`), write all atomic scalar
/// slots, and bump `seq` to even (`Release`). Readers spin-free-retry until they
/// observe two matching even `seq` values (`Acquire`), guaranteeing a tear-free
/// [`CompositorSnapshot`] in 100% safe Rust with zero mutexes.
#[derive(Debug)]
pub struct CompositorSharedState {
    /// Even = consistent; Odd = write in progress.
    seq: AtomicU64,
    generation: AtomicU64,
    timestamp_ms: AtomicU64,
    scroll_x: AtomicU32,
    scroll_y: AtomicU32,
    max_scroll_x: AtomicU32,
    max_scroll_y: AtomicU32,
    visual_offset_x: AtomicU32,
    visual_offset_y: AtomicU32,
    zoom_scale: AtomicU32,
    page_zoom: AtomicU32,
    device_scale_factor: AtomicU32,
    overscroll_x: AtomicU32,
    overscroll_y: AtomicU32,
    overscroll_stretch_x: AtomicU32,
    overscroll_stretch_y: AtomicU32,
    pull_to_refresh_progress: AtomicU32,
    pull_to_refresh_phase: AtomicU32,
    flags: AtomicU32,
    transform_a: AtomicU32,
    transform_b: AtomicU32,
    transform_c: AtomicU32,
    transform_d: AtomicU32,
    transform_tx: AtomicU32,
    transform_ty: AtomicU32,
    metrics: CompositorFrameMetrics,
}

impl Default for CompositorSharedState {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositorSharedState {
    /// Creates a new shared compositor state initialized to [`CompositorSnapshot::default()`].
    pub fn new() -> Self {
        let def = CompositorSnapshot::default();
        Self {
            seq: AtomicU64::new(0),
            generation: AtomicU64::new(def.generation),
            timestamp_ms: AtomicU64::new(def.timestamp_ms),
            scroll_x: AtomicU32::new(def.scroll_x.to_bits()),
            scroll_y: AtomicU32::new(def.scroll_y.to_bits()),
            max_scroll_x: AtomicU32::new(def.max_scroll_x.to_bits()),
            max_scroll_y: AtomicU32::new(def.max_scroll_y.to_bits()),
            visual_offset_x: AtomicU32::new(def.visual_offset_x.to_bits()),
            visual_offset_y: AtomicU32::new(def.visual_offset_y.to_bits()),
            zoom_scale: AtomicU32::new(def.zoom_scale.to_bits()),
            page_zoom: AtomicU32::new(def.page_zoom.to_bits()),
            device_scale_factor: AtomicU32::new(def.device_scale_factor.to_bits()),
            overscroll_x: AtomicU32::new(def.overscroll_x.to_bits()),
            overscroll_y: AtomicU32::new(def.overscroll_y.to_bits()),
            overscroll_stretch_x: AtomicU32::new(def.overscroll_stretch_x.to_bits()),
            overscroll_stretch_y: AtomicU32::new(def.overscroll_stretch_y.to_bits()),
            pull_to_refresh_progress: AtomicU32::new(def.pull_to_refresh_progress.to_bits()),
            pull_to_refresh_phase: AtomicU32::new(def.pull_to_refresh_phase as u32),
            flags: AtomicU32::new(def.flags.0),
            transform_a: AtomicU32::new(def.transform.a.to_bits()),
            transform_b: AtomicU32::new(def.transform.b.to_bits()),
            transform_c: AtomicU32::new(def.transform.c.to_bits()),
            transform_d: AtomicU32::new(def.transform.d.to_bits()),
            transform_tx: AtomicU32::new(def.transform.tx.to_bits()),
            transform_ty: AtomicU32::new(def.transform.ty.to_bits()),
            metrics: CompositorFrameMetrics::default(),
        }
    }

    /// Wraps a new [`CompositorSharedState`] in an `Arc` for multi-thread sharing.
    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Publishes a complete [`CompositorSnapshot`] atomically and bumps generation.
    pub fn publish(&self, snap: &CompositorSnapshot) {
        let s = self.seq.load(Ordering::Relaxed);
        let odd = s.wrapping_add(1) | 1;
        self.seq.store(odd, Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);

        let next_gen = self.generation.load(Ordering::Relaxed).wrapping_add(1);
        self.generation.store(next_gen, Ordering::Relaxed);
        self.timestamp_ms.store(snap.timestamp_ms, Ordering::Relaxed);
        self.scroll_x.store(snap.scroll_x.to_bits(), Ordering::Relaxed);
        self.scroll_y.store(snap.scroll_y.to_bits(), Ordering::Relaxed);
        self.max_scroll_x.store(snap.max_scroll_x.to_bits(), Ordering::Relaxed);
        self.max_scroll_y.store(snap.max_scroll_y.to_bits(), Ordering::Relaxed);
        self.visual_offset_x
            .store(snap.visual_offset_x.to_bits(), Ordering::Relaxed);
        self.visual_offset_y
            .store(snap.visual_offset_y.to_bits(), Ordering::Relaxed);
        self.zoom_scale.store(snap.zoom_scale.to_bits(), Ordering::Relaxed);
        self.page_zoom.store(snap.page_zoom.to_bits(), Ordering::Relaxed);
        self.device_scale_factor
            .store(snap.device_scale_factor.to_bits(), Ordering::Relaxed);
        self.overscroll_x.store(snap.overscroll_x.to_bits(), Ordering::Relaxed);
        self.overscroll_y.store(snap.overscroll_y.to_bits(), Ordering::Relaxed);
        self.overscroll_stretch_x
            .store(snap.overscroll_stretch_x.to_bits(), Ordering::Relaxed);
        self.overscroll_stretch_y
            .store(snap.overscroll_stretch_y.to_bits(), Ordering::Relaxed);
        self.pull_to_refresh_progress
            .store(snap.pull_to_refresh_progress.to_bits(), Ordering::Relaxed);
        self.pull_to_refresh_phase
            .store(snap.pull_to_refresh_phase as u32, Ordering::Relaxed);
        self.flags.store(snap.flags.0, Ordering::Relaxed);
        self.transform_a.store(snap.transform.a.to_bits(), Ordering::Relaxed);
        self.transform_b.store(snap.transform.b.to_bits(), Ordering::Relaxed);
        self.transform_c.store(snap.transform.c.to_bits(), Ordering::Relaxed);
        self.transform_d.store(snap.transform.d.to_bits(), Ordering::Relaxed);
        self.transform_tx.store(snap.transform.tx.to_bits(), Ordering::Relaxed);
        self.transform_ty.store(snap.transform.ty.to_bits(), Ordering::Relaxed);

        std::sync::atomic::fence(Ordering::Release);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
        self.metrics.snapshots_published.fetch_add(1, Ordering::Relaxed);
    }

    /// Incrementally updates only scroll coordinates and bounds while preserving
    /// zoom, overscroll, and pull-to-refresh state.
    pub fn publish_scroll(&self, scroll_x: f32, scroll_y: f32, max_x: f32, max_y: f32) {
        let mut snap = self.snapshot();
        snap.scroll_x = finite_or(scroll_x, 0.0);
        snap.scroll_y = finite_or(scroll_y, 0.0);
        snap.max_scroll_x = finite_or(max_x, 0.0).max(0.0);
        snap.max_scroll_y = finite_or(max_y, 0.0).max(0.0);
        snap.recompute_transform(CompositorSize::ZERO);
        self.publish(&snap);
    }

    /// Incrementally updates zoom scale and visual viewport offset.
    pub fn publish_zoom(&self, zoom_scale: f32, visual_x: f32, visual_y: f32) {
        let mut snap = self.snapshot();
        snap.zoom_scale = finite_or(zoom_scale, 1.0).max(0.05);
        snap.visual_offset_x = finite_or(visual_x, 0.0);
        snap.visual_offset_y = finite_or(visual_y, 0.0);
        snap.recompute_transform(CompositorSize::ZERO);
        self.publish(&snap);
    }

    /// Incrementally updates overscroll displacement and stretch factors.
    pub fn publish_overscroll(&self, ox: f32, oy: f32, sx: f32, sy: f32, viewport: CompositorSize) {
        let mut snap = self.snapshot();
        snap.overscroll_x = finite_or(ox, 0.0);
        snap.overscroll_y = finite_or(oy, 0.0);
        snap.overscroll_stretch_x = finite_or(sx, 0.0);
        snap.overscroll_stretch_y = finite_or(sy, 0.0);
        snap.flags.set(
            CompositorFlags::OVERSCROLLING,
            ox.abs() > 1e-3 || oy.abs() > 1e-3 || sx.abs() > 1e-4 || sy.abs() > 1e-4,
        );
        snap.recompute_transform(viewport);
        self.publish(&snap);
    }

    /// Marks whether the main thread is currently busy with JS/layout work.
    pub fn set_main_thread_busy(&self, busy: bool) {
        let mut snap = self.snapshot();
        snap.flags.set(CompositorFlags::MAIN_THREAD_BUSY, busy);
        self.publish(&snap);
    }

    /// Reads a consistent, tear-free [`CompositorSnapshot`] without blocking.
    pub fn snapshot(&self) -> CompositorSnapshot {
        let mut retries = 0u64;
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                retries += 1;
                std::hint::spin_loop();
                continue;
            }
            std::sync::atomic::fence(Ordering::Acquire);

            let snap = CompositorSnapshot {
                generation: self.generation.load(Ordering::Relaxed),
                timestamp_ms: self.timestamp_ms.load(Ordering::Relaxed),
                scroll_x: f32::from_bits(self.scroll_x.load(Ordering::Relaxed)),
                scroll_y: f32::from_bits(self.scroll_y.load(Ordering::Relaxed)),
                max_scroll_x: f32::from_bits(self.max_scroll_x.load(Ordering::Relaxed)),
                max_scroll_y: f32::from_bits(self.max_scroll_y.load(Ordering::Relaxed)),
                visual_offset_x: f32::from_bits(self.visual_offset_x.load(Ordering::Relaxed)),
                visual_offset_y: f32::from_bits(self.visual_offset_y.load(Ordering::Relaxed)),
                zoom_scale: f32::from_bits(self.zoom_scale.load(Ordering::Relaxed)),
                page_zoom: f32::from_bits(self.page_zoom.load(Ordering::Relaxed)),
                device_scale_factor: f32::from_bits(self.device_scale_factor.load(Ordering::Relaxed)),
                overscroll_x: f32::from_bits(self.overscroll_x.load(Ordering::Relaxed)),
                overscroll_y: f32::from_bits(self.overscroll_y.load(Ordering::Relaxed)),
                overscroll_stretch_x: f32::from_bits(
                    self.overscroll_stretch_x.load(Ordering::Relaxed),
                ),
                overscroll_stretch_y: f32::from_bits(
                    self.overscroll_stretch_y.load(Ordering::Relaxed),
                ),
                pull_to_refresh_progress: f32::from_bits(
                    self.pull_to_refresh_progress.load(Ordering::Relaxed),
                ),
                pull_to_refresh_phase: PullToRefreshPhase::from_u32(
                    self.pull_to_refresh_phase.load(Ordering::Relaxed),
                ),
                flags: CompositorFlags(self.flags.load(Ordering::Relaxed)),
                transform: CompositorTransform2D {
                    a: f32::from_bits(self.transform_a.load(Ordering::Relaxed)),
                    b: f32::from_bits(self.transform_b.load(Ordering::Relaxed)),
                    c: f32::from_bits(self.transform_c.load(Ordering::Relaxed)),
                    d: f32::from_bits(self.transform_d.load(Ordering::Relaxed)),
                    tx: f32::from_bits(self.transform_tx.load(Ordering::Relaxed)),
                    ty: f32::from_bits(self.transform_ty.load(Ordering::Relaxed)),
                },
            };

            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                if retries > 0 {
                    self.metrics.seqlock_retries.fetch_add(retries, Ordering::Relaxed);
                }
                self.metrics.snapshots_read.fetch_add(1, Ordering::Relaxed);
                return snap;
            }
            retries += 1;
            std::hint::spin_loop();
        }
    }

    /// Fast-path read of the current scroll offset `(scroll_x, scroll_y)`.
    #[inline]
    pub fn scroll_offset(&self) -> (f32, f32) {
        let s = self.snapshot();
        (s.scroll_x, s.scroll_y)
    }

    /// Fast-path read of the current pinch-zoom scale.
    #[inline]
    pub fn zoom_scale(&self) -> f32 {
        f32::from_bits(self.zoom_scale.load(Ordering::Acquire))
    }

    /// Current monotonically increasing snapshot generation.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Records a compositor fast-path scroll event in metrics.
    #[inline]
    pub fn record_fast_path_scroll(&self) {
        self.metrics.fast_path_scrolls.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a main-thread-blocked scroll event in metrics.
    #[inline]
    pub fn record_main_thread_blocked_scroll(&self) {
        self.metrics
            .main_thread_blocked_scrolls
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Records a dropped compositor frame in metrics.
    #[inline]
    pub fn record_dropped_frame(&self) {
        self.metrics.dropped_frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns a copy of the compositor telemetry counters.
    pub fn metrics(&self) -> CompositorMetricsSnapshot {
        self.metrics.read()
    }
}

// ---------------------------------------------------------------------------
// S-04: ScrollSnapSolver (CSS Scroll Snap Module Level 1)
// ---------------------------------------------------------------------------

/// Axis on which a scroll container snaps (`scroll-snap-type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapAxis {
    #[default]
    None,
    X,
    Y,
    Block,
    Inline,
    Both,
}

impl SnapAxis {
    /// Returns `true` if horizontal snapping is active (assuming horizontal writing mode).
    #[inline]
    pub fn snaps_x(self) -> bool {
        matches!(self, Self::X | Self::Inline | Self::Both)
    }

    /// Returns `true` if vertical snapping is active (assuming horizontal writing mode).
    #[inline]
    pub fn snaps_y(self) -> bool {
        matches!(self, Self::Y | Self::Block | Self::Both)
    }
}

/// Strictness of CSS scroll snapping (`mandatory` vs `proximity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapStrictness {
    Mandatory,
    #[default]
    Proximity,
}

/// Parsed `scroll-snap-type` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollSnapType {
    pub axis: SnapAxis,
    pub strictness: SnapStrictness,
}

impl ScrollSnapType {
    /// No snapping.
    pub const NONE: Self = Self {
        axis: SnapAxis::None,
        strictness: SnapStrictness::Proximity,
    };

    /// Creates a new `ScrollSnapType`.
    #[inline]
    pub const fn new(axis: SnapAxis, strictness: SnapStrictness) -> Self {
        Self { axis, strictness }
    }

    /// Parses a CSS `scroll-snap-type` string (e.g. `"y mandatory"`, `"x proximity"`, `"both mandatory"`, `"none"`).
    pub fn from_css_str(raw: &str) -> Self {
        let mut axis = SnapAxis::None;
        let mut strictness = SnapStrictness::Proximity;
        for token in raw.split_whitespace() {
            match token.to_ascii_lowercase().as_str() {
                "none" => return Self::NONE,
                "x" => axis = SnapAxis::X,
                "y" => axis = SnapAxis::Y,
                "block" => axis = SnapAxis::Block,
                "inline" => axis = SnapAxis::Inline,
                "both" => axis = SnapAxis::Both,
                "mandatory" => strictness = SnapStrictness::Mandatory,
                "proximity" => strictness = SnapStrictness::Proximity,
                _ => {}
            }
        }
        Self { axis, strictness }
    }

    /// Returns `true` if snapping is enabled on at least one axis.
    #[inline]
    pub fn is_enabled(self) -> bool {
        self.axis != SnapAxis::None
    }
}

/// Alignment of a snap area within the snapport (`scroll-snap-align`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapAlign {
    #[default]
    None,
    Start,
    Center,
    End,
}

/// Per-axis `scroll-snap-align` (`block` and `inline`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollSnapAlign {
    pub block: SnapAlign,
    pub inline: SnapAlign,
}

impl ScrollSnapAlign {
    /// No snap alignment.
    pub const NONE: Self = Self {
        block: SnapAlign::None,
        inline: SnapAlign::None,
    };

    /// Creates a `ScrollSnapAlign` with explicit `(block, inline)` alignments.
    #[inline]
    pub const fn new(block: SnapAlign, inline: SnapAlign) -> Self {
        Self { block, inline }
    }

    /// Parses CSS `scroll-snap-align` (1 or 2 tokens: `<block> [<inline>]`).
    pub fn from_css_str(raw: &str) -> Self {
        let parse_one = |s: &str| -> SnapAlign {
            match s.to_ascii_lowercase().as_str() {
                "start" => SnapAlign::Start,
                "center" => SnapAlign::Center,
                "end" => SnapAlign::End,
                _ => SnapAlign::None,
            }
        };
        let mut parts = raw.split_whitespace();
        let Some(first) = parts.next() else {
            return Self::NONE;
        };
        let block = parse_one(first);
        let inline = parts.next().map_or(block, parse_one);
        Self { block, inline }
    }
}

/// `scroll-snap-stop` behavior during directional flings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollSnapStop {
    #[default]
    Normal,
    Always,
}

impl ScrollSnapStop {
    /// Parses CSS `scroll-snap-stop`.
    pub fn from_css_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            _ => Self::Normal,
        }
    }
}

/// A snap target element's layout geometry and CSS snap properties.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapTargetArea {
    pub id: u64,
    /// Element border-box in scroll-container content coordinates.
    pub rect: CompositorRect,
    /// `scroll-margin` expanding the snap area.
    pub margin: CompositorEdges,
    pub align: ScrollSnapAlign,
    pub stop: ScrollSnapStop,
}

impl SnapTargetArea {
    /// Creates a new snap target area with zero margin and normal stop.
    pub fn new(id: u64, rect: CompositorRect, align: ScrollSnapAlign) -> Self {
        Self {
            id,
            rect,
            margin: CompositorEdges::ZERO,
            align,
            stop: ScrollSnapStop::Normal,
        }
    }

    /// Returns the effective snap area rectangle after applying `scroll-margin`.
    #[inline]
    pub fn effective_rect(&self) -> CompositorRect {
        self.rect.inflate(self.margin)
    }
}

/// Scroll container configuration for [`ScrollSnapSolver`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapContainerConfig {
    pub snap_type: ScrollSnapType,
    /// `scroll-padding` insetting the snapport from the container's viewport.
    pub padding: CompositorEdges,
    pub viewport_size: CompositorSize,
    pub content_size: CompositorSize,
    /// Distance threshold (CSS px) within which `proximity` snapping engages.
    pub proximity_threshold_px: f32,
}

impl Default for SnapContainerConfig {
    fn default() -> Self {
        Self {
            snap_type: ScrollSnapType::NONE,
            padding: CompositorEdges::ZERO,
            viewport_size: CompositorSize::new(360.0, 640.0),
            content_size: CompositorSize::new(360.0, 640.0),
            proximity_threshold_px: 48.0,
        }
    }
}

impl SnapContainerConfig {
    /// Computes the maximum valid scroll offset `(max_x, max_y)`.
    #[inline]
    pub fn max_scroll(&self) -> CompositorPoint {
        CompositorPoint::new(
            (self.content_size.width - self.viewport_size.width).max(0.0),
            (self.content_size.height - self.viewport_size.height).max(0.0),
        )
    }

    /// Computes the snapport dimensions after applying `scroll-padding`.
    #[inline]
    pub fn snapport_size(&self) -> CompositorSize {
        CompositorSize::new(
            (self.viewport_size.width - self.padding.horizontal()).max(0.0),
            (self.viewport_size.height - self.padding.vertical()).max(0.0),
        )
    }
}

/// Result of solving scroll snap positions for a container.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SnapResolution {
    pub target_x: Option<f32>,
    pub target_y: Option<f32>,
    pub snapped_x_id: Option<u64>,
    pub snapped_y_id: Option<u64>,
    pub distance_x: f32,
    pub distance_y: f32,
}

impl SnapResolution {
    /// Returns `true` if either axis produced a snap target.
    #[inline]
    pub fn has_snap(&self) -> bool {
        self.target_x.is_some() || self.target_y.is_some()
    }

    /// Applies any snapped coordinates onto `fallback`, returning the final target.
    #[inline]
    pub fn apply_to(&self, fallback: CompositorPoint) -> CompositorPoint {
        CompositorPoint::new(
            self.target_x.unwrap_or(fallback.x),
            self.target_y.unwrap_or(fallback.y),
        )
    }
}

/// Internal candidate generated along a single axis.
#[derive(Debug, Clone, Copy)]
struct AxisSnapCandidate {
    id: u64,
    offset: f32,
    stop: ScrollSnapStop,
    /// Orthogonal range `[ortho_min, ortho_max]` for 2D `both` visibility checks.
    ortho_start: f32,
    ortho_end: f32,
}

/// CSS Scroll Snap solver (`S-04`).
///
/// Supports `mandatory` and `proximity` strictness, `start`/`center`/`end`
/// alignment, `scroll-padding`, `scroll-margin`, large snap-area range
/// clamping, and `scroll-snap-stop: always` fling interception.
#[derive(Debug, Clone, Default)]
pub struct ScrollSnapSolver {
    /// Default proximity threshold if container specifies non-positive value.
    default_proximity_px: f32,
}

impl ScrollSnapSolver {
    /// Creates a new [`ScrollSnapSolver`] with default 48px proximity threshold.
    pub fn new() -> Self {
        Self {
            default_proximity_px: 48.0,
        }
    }

    /// Creates a solver with a custom fallback proximity threshold.
    pub fn with_proximity_threshold(proximity_px: f32) -> Self {
        Self {
            default_proximity_px: proximity_px.max(1.0),
        }
    }

    /// Solves the snap target given `current` scroll offset, `intended` target
    /// (e.g. predicted fling landing position or drag end), and gesture `velocity`.
    pub fn solve(
        &self,
        container: &SnapContainerConfig,
        areas: &[SnapTargetArea],
        current: CompositorPoint,
        intended: CompositorPoint,
        velocity: CompositorPoint,
    ) -> SnapResolution {
        if !container.snap_type.is_enabled() || areas.is_empty() {
            return SnapResolution::default();
        }

        let max_scroll = container.max_scroll();
        let clamped_intended = intended.clamp(CompositorPoint::ZERO, max_scroll);
        let proximity = if container.proximity_threshold_px > 0.0 {
            container.proximity_threshold_px
        } else {
            self.default_proximity_px
        };

        let mut res = SnapResolution::default();

        if container.snap_type.axis.snaps_x() {
            let candidates = Self::collect_axis_candidates(container, areas, ScrollAxis::X, max_scroll.x);
            if let Some((pos, id, dist)) = Self::pick_axis_target(
                &candidates,
                current.x,
                clamped_intended.x,
                velocity.x,
                container.snap_type.strictness,
                proximity,
                None,
            ) {
                res.target_x = Some(pos);
                res.snapped_x_id = Some(id);
                res.distance_x = dist;
            }
        }

        if container.snap_type.axis.snaps_y() {
            let candidates = Self::collect_axis_candidates(container, areas, ScrollAxis::Y, max_scroll.y);
            let ortho_filter = res.target_x.map(|tx| {
                let snapport = container.snapport_size();
                (tx + container.padding.left, tx + container.padding.left + snapport.width)
            });
            if let Some((pos, id, dist)) = Self::pick_axis_target(
                &candidates,
                current.y,
                clamped_intended.y,
                velocity.y,
                container.snap_type.strictness,
                proximity,
                ortho_filter,
            ) {
                res.target_y = Some(pos);
                res.snapped_y_id = Some(id);
                res.distance_y = dist;
            }
        }

        res
    }

    /// Solves snapping for a single axis independently.
    pub fn solve_axis(
        &self,
        container: &SnapContainerConfig,
        areas: &[SnapTargetArea],
        axis: ScrollAxis,
        current: f32,
        intended: f32,
        velocity: f32,
    ) -> Option<(f32, u64)> {
        let max_scroll = container.max_scroll();
        let max_axis = match axis {
            ScrollAxis::X => max_scroll.x,
            ScrollAxis::Y => max_scroll.y,
        };
        let proximity = if container.proximity_threshold_px > 0.0 {
            container.proximity_threshold_px
        } else {
            self.default_proximity_px
        };
        let candidates = Self::collect_axis_candidates(container, areas, axis, max_axis);
        Self::pick_axis_target(
            &candidates,
            current,
            clamp_finite(intended, 0.0, max_axis),
            velocity,
            container.snap_type.strictness,
            proximity,
            None,
        )
        .map(|(pos, id, _)| (pos, id))
    }

    fn collect_axis_candidates(
        container: &SnapContainerConfig,
        areas: &[SnapTargetArea],
        axis: ScrollAxis,
        max_axis: f32,
    ) -> Vec<AxisSnapCandidate> {
        let snapport = container.snapport_size();
        let mut out = Vec::with_capacity(areas.len());

        for area in areas {
            let eff = area.effective_rect();
            let (align, area_start, area_size, pad_start, snapport_size, ortho_start, ortho_end) =
                match axis {
                    ScrollAxis::X => (
                        area.align.inline,
                        eff.x,
                        eff.width,
                        container.padding.left,
                        snapport.width,
                        eff.y,
                        eff.bottom(),
                    ),
                    ScrollAxis::Y => (
                        area.align.block,
                        eff.y,
                        eff.height,
                        container.padding.top,
                        snapport.height,
                        eff.x,
                        eff.right(),
                    ),
                };

            let raw_offset = match align {
                SnapAlign::None => continue,
                SnapAlign::Start => area_start - pad_start,
                SnapAlign::Center => {
                    area_start + area_size * 0.5 - (pad_start + snapport_size * 0.5)
                }
                SnapAlign::End => area_start + area_size - (pad_start + snapport_size),
            };

            let clamped = clamp_finite(raw_offset, 0.0, max_axis);
            out.push(AxisSnapCandidate {
                id: area.id,
                offset: clamped,
                stop: area.stop,
                ortho_start,
                ortho_end,
            });
        }

        out
    }

    fn pick_axis_target(
        candidates: &[AxisSnapCandidate],
        current: f32,
        intended: f32,
        velocity: f32,
        strictness: SnapStrictness,
        proximity_px: f32,
        ortho_visible_range: Option<(f32, f32)>,
    ) -> Option<(f32, u64, f32)> {
        if candidates.is_empty() {
            return None;
        }

        // First, check `scroll-snap-stop: always` interception when flinging with
        // non-trivial velocity in a definite direction.
        if velocity.abs() > 15.0 {
            let dir = if velocity > 0.0 { 1.0_f32 } else { -1.0_f32 };
            let mut closest_always: Option<(f32, u64, f32)> = None;
            for c in candidates {
                if c.stop != ScrollSnapStop::Always {
                    continue;
                }
                let delta_from_current = (c.offset - current) * dir;
                let delta_to_intended = (intended - c.offset) * dir;
                // Candidate lies strictly ahead of current and before (or at) intended.
                if delta_from_current > 1.0 && delta_to_intended >= 0.0 {
                    let replace = match closest_always {
                        None => true,
                        Some((_, _, best_d)) => delta_from_current < best_d,
                    };
                    if replace {
                        closest_always = Some((c.offset, c.id, delta_from_current));
                    }
                }
            }
            if let Some((pos, id, _)) = closest_always {
                return Some((pos, id, (pos - intended).abs()));
            }
        }

        // Standard nearest-snap selection, preferring orthogonal overlap if 2D.
        let mut best: Option<(f32, u64, f32, bool)> = None;
        for c in candidates {
            let dist = (c.offset - intended).abs();
            let ortho_overlap = match ortho_visible_range {
                Some((vmin, vmax)) => c.ortho_end > vmin && c.ortho_start < vmax,
                None => true,
            };
            let replace = match best {
                None => true,
                Some((_, _, best_dist, best_overlap)) => {
                    if ortho_overlap != best_overlap {
                        ortho_overlap
                    } else {
                        dist < best_dist
                    }
                }
            };
            if replace {
                best = Some((c.offset, c.id, dist, ortho_overlap));
            }
        }

        let (best_pos, best_id, best_dist, _) = best?;
        match strictness {
            SnapStrictness::Mandatory => Some((best_pos, best_id, best_dist)),
            SnapStrictness::Proximity => {
                if best_dist <= proximity_px {
                    Some((best_pos, best_id, best_dist))
                } else {
                    None
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// S-05: SmoothScrollAnimator (scroll-behavior: smooth, scrollTo/scrollBy)
// ---------------------------------------------------------------------------

/// CSS `scroll-behavior` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollBehavior {
    #[default]
    Auto,
    Smooth,
}

impl ScrollBehavior {
    /// Parses CSS `scroll-behavior` string.
    pub fn from_css_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "smooth" => Self::Smooth,
            _ => Self::Auto,
        }
    }
}

/// Origin / category of a smooth scroll animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollAnimationKind {
    #[default]
    Programmatic,
    SnapSettling,
    KeyboardStep,
    FocusReveal,
}

/// Request payload to start or retarget a smooth scroll.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothScrollRequest {
    pub target: CompositorPoint,
    pub behavior: ScrollBehavior,
    /// Optional explicit duration; if `None`, an adaptive duration is computed
    /// from scroll distance.
    pub duration_ms: Option<f32>,
    pub kind: ScrollAnimationKind,
}

impl SmoothScrollRequest {
    /// Creates a new smooth scroll request to `(x, y)`.
    pub fn smooth(x: f32, y: f32) -> Self {
        Self {
            target: CompositorPoint::new(x, y),
            behavior: ScrollBehavior::Smooth,
            duration_ms: None,
            kind: ScrollAnimationKind::Programmatic,
        }
    }

    /// Creates a snap-settling smooth scroll request.
    pub fn snap_settle(x: f32, y: f32) -> Self {
        Self {
            target: CompositorPoint::new(x, y),
            behavior: ScrollBehavior::Smooth,
            duration_ms: Some(260.0),
            kind: ScrollAnimationKind::SnapSettling,
        }
    }
}

/// Output of advancing [`SmoothScrollAnimator`] by one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothScrollTick {
    pub position: CompositorPoint,
    pub velocity: CompositorPoint,
    pub progress: f32,
    pub finished: bool,
}

/// Smooth scroll animator (`S-05`) supporting adaptive duration, cubic-bezier
/// easing, mid-flight retargeting, and user-gesture cancellation.
#[derive(Debug, Clone)]
pub struct SmoothScrollAnimator {
    active: bool,
    start_pos: CompositorPoint,
    current_pos: CompositorPoint,
    target_pos: CompositorPoint,
    start_time_ms: f64,
    duration_ms: f32,
    curve: EasingCurve,
    kind: ScrollAnimationKind,
}

impl Default for SmoothScrollAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothScrollAnimator {
    /// Creates an idle [`SmoothScrollAnimator`].
    pub fn new() -> Self {
        Self {
            active: false,
            start_pos: CompositorPoint::ZERO,
            current_pos: CompositorPoint::ZERO,
            target_pos: CompositorPoint::ZERO,
            start_time_ms: 0.0,
            duration_ms: 300.0,
            curve: EasingCurve::default(),
            kind: ScrollAnimationKind::Programmatic,
        }
    }

    /// Creates an animator with a custom easing curve.
    pub fn with_curve(curve: EasingCurve) -> Self {
        let mut anim = Self::new();
        anim.curve = curve;
        anim
    }

    /// Computes an adaptive duration in `[160.0, 620.0]` ms based on distance.
    pub fn adaptive_duration_ms(distance_px: f32) -> f32 {
        let d = if distance_px.is_finite() {
            distance_px.abs()
        } else {
            0.0
        };
        if d < 1.0 {
            return 0.0;
        }
        // Smooth sub-linear curve: short hops feel snappy, long jumps stay bounded.
        let ms = 160.0 + (d.sqrt() * 14.0);
        ms.clamp(160.0, 620.0)
    }

    /// Starts or retargets a smooth scroll from `from` at `now_ms`.
    ///
    /// If `request.behavior == ScrollBehavior::Auto` or the distance is < 0.5 px,
    /// the animation completes immediately at `request.target`.
    pub fn start(
        &mut self,
        from: CompositorPoint,
        request: SmoothScrollRequest,
        now_ms: f64,
    ) -> SmoothScrollTick {
        let target = CompositorPoint::new(
            finite_or(request.target.x, from.x),
            finite_or(request.target.y, from.y),
        );
        let dist = from.distance_to(target);

        if request.behavior == ScrollBehavior::Auto || dist < 0.5 {
            self.active = false;
            self.start_pos = target;
            self.current_pos = target;
            self.target_pos = target;
            self.kind = request.kind;
            return SmoothScrollTick {
                position: target,
                velocity: CompositorPoint::ZERO,
                progress: 1.0,
                finished: true,
            };
        }

        let dur = request
            .duration_ms
            .unwrap_or_else(|| Self::adaptive_duration_ms(dist))
            .clamp(50.0, 2000.0);

        self.active = true;
        self.start_pos = from;
        self.current_pos = from;
        self.target_pos = target;
        self.start_time_ms = now_ms;
        self.duration_ms = dur;
        self.kind = request.kind;

        SmoothScrollTick {
            position: from,
            velocity: CompositorPoint::ZERO,
            progress: 0.0,
            finished: false,
        }
    }

    /// Retargets an active animation (or starts a new one from `current_pos`).
    pub fn retarget(&mut self, new_target: CompositorPoint, now_ms: f64) -> SmoothScrollTick {
        let from = if self.active {
            self.step(now_ms).position
        } else {
            self.current_pos
        };
        let req = SmoothScrollRequest {
            target: new_target,
            behavior: ScrollBehavior::Smooth,
            duration_ms: None,
            kind: self.kind,
        };
        self.start(from, req, now_ms)
    }

    /// Advances the animation to `now_ms`.
    pub fn step(&mut self, now_ms: f64) -> SmoothScrollTick {
        if !self.active {
            return SmoothScrollTick {
                position: self.current_pos,
                velocity: CompositorPoint::ZERO,
                progress: 1.0,
                finished: true,
            };
        }

        let elapsed = (now_ms - self.start_time_ms).max(0.0) as f32;
        let t = (elapsed / self.duration_ms.max(1.0)).clamp(0.0, 1.0);
        let eased = self.curve.sample(t);
        let pos = self.start_pos.lerp(self.target_pos, eased);

        let deriv = self.curve.derivative(t);
        let dur_sec = (self.duration_ms / 1000.0).max(1e-4);
        let delta = self.target_pos - self.start_pos;
        let vel = delta.scale(deriv / dur_sec);

        self.current_pos = pos;
        if t >= 1.0 {
            self.active = false;
            self.current_pos = self.target_pos;
            return SmoothScrollTick {
                position: self.target_pos,
                velocity: CompositorPoint::ZERO,
                progress: 1.0,
                finished: true,
            };
        }

        SmoothScrollTick {
            position: pos,
            velocity: vel,
            progress: t,
            finished: false,
        }
    }

    /// Cancels any active smooth scroll (e.g., when the user touches the screen).
    pub fn cancel(&mut self) {
        self.active = false;
    }

    /// Returns `true` if a smooth scroll animation is currently running.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Returns the target position if active.
    #[inline]
    pub fn target(&self) -> Option<CompositorPoint> {
        if self.active {
            Some(self.target_pos)
        } else {
            None
        }
    }

    /// Returns the current animation kind.
    #[inline]
    pub fn kind(&self) -> ScrollAnimationKind {
        self.kind
    }
}

// ---------------------------------------------------------------------------
// S-08: OverscrollController (overscroll-behavior + Android Stretch/Glow)
// ---------------------------------------------------------------------------

/// CSS `overscroll-behavior` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverscrollBehavior {
    /// Local overscroll effect + scroll chaining to parent/PTR.
    #[default]
    Auto,
    /// Local overscroll effect allowed, but scroll chaining blocked.
    Contain,
    /// Both local overscroll effect and scroll chaining blocked.
    None,
}

impl OverscrollBehavior {
    /// Parses a single CSS `overscroll-behavior` token.
    pub fn from_css_token(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "contain" => Self::Contain,
            "none" => Self::None,
            _ => Self::Auto,
        }
    }

    /// Returns `true` if local overscroll visual effects (stretch/glow) are allowed.
    #[inline]
    pub fn allows_local_effect(self) -> bool {
        self != Self::None
    }

    /// Returns `true` if unconsumed scroll delta may chain to ancestor scrollers / PTR.
    #[inline]
    pub fn allows_chaining(self) -> bool {
        self == Self::Auto
    }
}

/// Per-axis `overscroll-behavior` configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverscrollAxisBehavior {
    pub x: OverscrollBehavior,
    pub y: OverscrollBehavior,
}

impl OverscrollAxisBehavior {
    /// Parses 1- or 2-value CSS `overscroll-behavior` (e.g. `"contain"`, `"none auto"`).
    pub fn from_css_str(raw: &str) -> Self {
        let mut parts = raw.split_whitespace();
        let Some(first) = parts.next() else {
            return Self::default();
        };
        let x = OverscrollBehavior::from_css_token(first);
        let y = parts.next().map_or(x, OverscrollBehavior::from_css_token);
        Self { x, y }
    }
}

/// Android overscroll visual effect mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverscrollEffectMode {
    /// Android 12+ (API 31+) rubber-band surface stretch.
    #[default]
    Stretch,
    /// Classic Android EdgeEffect translucent edge glow.
    Glow,
    /// Disabled.
    None,
}

/// State of a single viewport edge's overscroll effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverscrollEdgeState {
    pub edge: Edge,
    /// Normalized pull distance in `[0.0, 1.0]`.
    pub pull_distance: f32,
    /// Surface stretch factor (typically `[0.0, 0.14]`).
    pub stretch_factor: f32,
    /// Glow opacity `[0.0, 1.0]` for [`OverscrollEffectMode::Glow`].
    pub glow_alpha: f32,
    /// Glow radius factor `[0.0, 1.0]`.
    pub glow_radius: f32,
    /// Active release/absorb animation velocity.
    pub velocity: f32,
    /// Whether the user's finger is actively pulling this edge.
    pub active_pull: bool,
}

impl OverscrollEdgeState {
    fn new(edge: Edge) -> Self {
        Self {
            edge,
            pull_distance: 0.0,
            stretch_factor: 0.0,
            glow_alpha: 0.0,
            glow_radius: 0.0,
            velocity: 0.0,
            active_pull: false,
        }
    }

    #[inline]
    fn is_idle(&self) -> bool {
        !self.active_pull
            && self.pull_distance <= 1e-4
            && self.stretch_factor <= 1e-4
            && self.glow_alpha <= 1e-4
    }

    fn reset(&mut self) {
        self.pull_distance = 0.0;
        self.stretch_factor = 0.0;
        self.glow_alpha = 0.0;
        self.glow_radius = 0.0;
        self.velocity = 0.0;
        self.active_pull = false;
    }
}

/// Result of feeding an unconsumed scroll delta into [`OverscrollController`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OverscrollConsumeResult {
    /// Delta consumed by local overscroll stretch/glow.
    pub consumed_x: f32,
    pub consumed_y: f32,
    /// Delta that may chain to an ancestor scroll container or PTR.
    pub chained_x: f32,
    pub chained_y: f32,
    /// Signed stretch factors `(x, y)` where negative = top/left edge, positive = bottom/right.
    pub signed_stretch_x: f32,
    pub signed_stretch_y: f32,
}

/// Controls CSS `overscroll-behavior` and Android stretch/glow edge effects (`S-08`).
#[derive(Debug, Clone)]
pub struct OverscrollController {
    pub behavior: OverscrollAxisBehavior,
    pub mode: OverscrollEffectMode,
    /// Maximum surface stretch fraction (Android default ~0.12).
    pub max_stretch: f32,
    top: OverscrollEdgeState,
    bottom: OverscrollEdgeState,
    left: OverscrollEdgeState,
    right: OverscrollEdgeState,
    last_step_ms: Option<f64>,
}

impl Default for OverscrollController {
    fn default() -> Self {
        Self::new()
    }
}

impl OverscrollController {
    /// Creates a new [`OverscrollController`] with `Stretch` mode and `Auto` behavior.
    pub fn new() -> Self {
        Self {
            behavior: OverscrollAxisBehavior::default(),
            mode: OverscrollEffectMode::Stretch,
            max_stretch: 0.12,
            top: OverscrollEdgeState::new(Edge::Top),
            bottom: OverscrollEdgeState::new(Edge::Bottom),
            left: OverscrollEdgeState::new(Edge::Left),
            right: OverscrollEdgeState::new(Edge::Right),
            last_step_ms: None,
        }
    }

    /// Sets the `overscroll-behavior` policy for X and Y axes.
    pub fn set_behavior(&mut self, behavior: OverscrollAxisBehavior) {
        self.behavior = behavior;
        if behavior.x == OverscrollBehavior::None {
            self.left.reset();
            self.right.reset();
        }
        if behavior.y == OverscrollBehavior::None {
            self.top.reset();
            self.bottom.reset();
        }
    }

    /// Feeds unconsumed overscroll delta `(unconsumed_dx, unconsumed_dy)` into
    /// the controller, respecting `overscroll-behavior` and updating edge physics.
    ///
    /// Convention: negative `unconsumed_dy` means pulling past the top edge;
    /// positive `unconsumed_dy` means pulling past the bottom edge.
    pub fn on_pull(
        &mut self,
        unconsumed_dx: f32,
        unconsumed_dy: f32,
        viewport: CompositorSize,
    ) -> OverscrollConsumeResult {
        let mut res = OverscrollConsumeResult::default();
        let vw = viewport.width.max(1.0);
        let vh = viewport.height.max(1.0);

        let mode = self.mode;
        let max_stretch = self.max_stretch;

        if unconsumed_dx.abs() > 1e-4 {
            if self.behavior.x.allows_chaining() {
                res.chained_x = unconsumed_dx;
            }
            if self.behavior.x.allows_local_effect() && mode != OverscrollEffectMode::None {
                let norm = (unconsumed_dx.abs() / vw).min(0.5);
                if unconsumed_dx < 0.0 {
                    self.right.reset();
                    Self::apply_pull_to_edge(mode, max_stretch, &mut self.left, norm);
                } else {
                    self.left.reset();
                    Self::apply_pull_to_edge(mode, max_stretch, &mut self.right, norm);
                }
                res.consumed_x = unconsumed_dx;
            }
        }

        if unconsumed_dy.abs() > 1e-4 {
            if self.behavior.y.allows_chaining() {
                res.chained_y = unconsumed_dy;
            }
            if self.behavior.y.allows_local_effect() && mode != OverscrollEffectMode::None {
                let norm = (unconsumed_dy.abs() / vh).min(0.5);
                if unconsumed_dy < 0.0 {
                    self.bottom.reset();
                    Self::apply_pull_to_edge(mode, max_stretch, &mut self.top, norm);
                } else {
                    self.top.reset();
                    Self::apply_pull_to_edge(mode, max_stretch, &mut self.bottom, norm);
                }
                res.consumed_y = unconsumed_dy;
            }
        }

        let (sx, sy) = self.signed_stretch();
        res.signed_stretch_x = sx;
        res.signed_stretch_y = sy;
        res
    }

    fn apply_pull_to_edge(
        mode: OverscrollEffectMode,
        max_stretch: f32,
        edge: &mut OverscrollEdgeState,
        normalized_delta: f32,
    ) {
        edge.active_pull = true;
        edge.pull_distance = (edge.pull_distance + normalized_delta).clamp(0.0, 1.5);
        // Asymptotic rubber-band curve: smooth saturation toward `max_stretch`.
        let k = 2.6_f32;
        let eased = 1.0 - (-edge.pull_distance * k).exp();
        match mode {
            OverscrollEffectMode::Stretch => {
                edge.stretch_factor = (eased * max_stretch).clamp(0.0, max_stretch);
                edge.glow_alpha = 0.0;
                edge.glow_radius = 0.0;
            }
            OverscrollEffectMode::Glow => {
                edge.stretch_factor = 0.0;
                edge.glow_alpha = (eased * 0.55).clamp(0.0, 0.55);
                edge.glow_radius = (0.25 + eased * 0.75).clamp(0.0, 1.0);
            }
            OverscrollEffectMode::None => {
                edge.reset();
            }
        }
    }

    /// Absorbs residual fling velocity when hitting a scroll boundary.
    pub fn on_absorb(&mut self, edge: Edge, velocity_px_s: f32, viewport: CompositorSize) {
        let (behavior, dim) = match edge {
            Edge::Left | Edge::Right => (self.behavior.x, viewport.width.max(1.0)),
            Edge::Top | Edge::Bottom => (self.behavior.y, viewport.height.max(1.0)),
        };
        let mode = self.mode;
        let max_stretch = self.max_stretch;
        if !behavior.allows_local_effect() || mode == OverscrollEffectMode::None {
            return;
        }
        let norm_impulse = (velocity_px_s.abs() / (dim * 8.0)).clamp(0.0, 0.6);
        let target = self.edge_mut(edge);
        target.active_pull = false;
        target.velocity = norm_impulse;
        target.pull_distance = (target.pull_distance + norm_impulse).clamp(0.0, 1.0);
        let eased = 1.0 - (-target.pull_distance * 2.6).exp();
        match mode {
            OverscrollEffectMode::Stretch => {
                target.stretch_factor = (eased * max_stretch).clamp(0.0, max_stretch);
            }
            OverscrollEffectMode::Glow => {
                target.glow_alpha = (eased * 0.6).clamp(0.0, 0.6);
                target.glow_radius = (0.3 + eased * 0.7).clamp(0.0, 1.0);
            }
            OverscrollEffectMode::None => {}
        }
    }

    /// Releases all active edge pulls (e.g., on `TOUCH_UP`) so they spring back.
    pub fn release_all(&mut self) {
        self.top.active_pull = false;
        self.bottom.active_pull = false;
        self.left.active_pull = false;
        self.right.active_pull = false;
    }

    /// Advances overscroll spring-back / glow decay to `now_ms`.
    /// Returns `true` if any edge is still animating.
    pub fn step(&mut self, now_ms: f64) -> bool {
        let dt_ms = match self.last_step_ms {
            Some(prev) => (now_ms - prev).clamp(0.0, 64.0) as f32,
            None => 16.0,
        };
        self.last_step_ms = Some(now_ms);
        let decay = (-dt_ms / 110.0).exp();

        let max_stretch = self.max_stretch;
        let mode = self.mode;
        let mut any_active = false;

        for edge in [&mut self.top, &mut self.bottom, &mut self.left, &mut self.right] {
            if edge.active_pull {
                any_active = true;
                continue;
            }
            if edge.is_idle() {
                edge.reset();
                continue;
            }
            edge.pull_distance *= decay;
            edge.velocity *= decay;
            let eased = 1.0 - (-edge.pull_distance * 2.6).exp();
            match mode {
                OverscrollEffectMode::Stretch => {
                    edge.stretch_factor = (eased * max_stretch).clamp(0.0, max_stretch);
                }
                OverscrollEffectMode::Glow => {
                    edge.glow_alpha *= decay;
                    edge.glow_radius = (edge.glow_radius * (0.5 + 0.5 * decay)).clamp(0.0, 1.0);
                }
                OverscrollEffectMode::None => edge.reset(),
            }
            if edge.pull_distance < 1e-3 && edge.glow_alpha < 1e-3 {
                edge.reset();
            } else {
                any_active = true;
            }
        }
        any_active
    }

    /// Returns signed stretch `(sx, sy)` where negative means Top/Left and positive means Bottom/Right.
    #[inline]
    pub fn signed_stretch(&self) -> (f32, f32) {
        let sx = if self.left.stretch_factor > 0.0 {
            -self.left.stretch_factor
        } else {
            self.right.stretch_factor
        };
        let sy = if self.top.stretch_factor > 0.0 {
            -self.top.stretch_factor
        } else {
            self.bottom.stretch_factor
        };
        (sx, sy)
    }

    /// Computes the 2D stretch transform for the viewport surface.
    pub fn stretch_transform(&self, viewport: CompositorSize) -> CompositorTransform2D {
        let (sx_signed, sy_signed) = self.signed_stretch();
        let sx = 1.0 + sx_signed.abs();
        let sy = 1.0 + sy_signed.abs();
        if (sx - 1.0).abs() < 1e-5 && (sy - 1.0).abs() < 1e-5 {
            return CompositorTransform2D::IDENTITY;
        }
        let pivot_x = if sx_signed < 0.0 { 0.0 } else { viewport.width };
        let pivot_y = if sy_signed < 0.0 { 0.0 } else { viewport.height };
        CompositorTransform2D::scale_about(sx, sy, CompositorPoint::new(pivot_x, pivot_y))
    }

    /// Returns the state of a specific edge.
    pub fn edge_state(&self, edge: Edge) -> OverscrollEdgeState {
        match edge {
            Edge::Top => self.top,
            Edge::Bottom => self.bottom,
            Edge::Left => self.left,
            Edge::Right => self.right,
        }
    }

    fn edge_mut(&mut self, edge: Edge) -> &mut OverscrollEdgeState {
        match edge {
            Edge::Top => &mut self.top,
            Edge::Bottom => &mut self.bottom,
            Edge::Left => &mut self.left,
            Edge::Right => &mut self.right,
        }
    }
}

// ---------------------------------------------------------------------------
// S-09: TouchActionPolicy (CSS touch-action Gesture Filtering)
// ---------------------------------------------------------------------------

/// Bitflags representing permitted browser touch gestures per Pointer Events Level 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchActionFlags(pub u32);

impl Default for TouchActionFlags {
    fn default() -> Self {
        Self::AUTO
    }
}

impl TouchActionFlags {
    pub const NONE: Self = Self(0);
    pub const PAN_LEFT: Self = Self(1 << 0);
    pub const PAN_RIGHT: Self = Self(1 << 1);
    pub const PAN_UP: Self = Self(1 << 2);
    pub const PAN_DOWN: Self = Self(1 << 3);
    pub const PINCH_ZOOM: Self = Self(1 << 4);
    pub const DOUBLE_TAP_ZOOM: Self = Self(1 << 5);

    pub const PAN_X: Self = Self(Self::PAN_LEFT.0 | Self::PAN_RIGHT.0);
    pub const PAN_Y: Self = Self(Self::PAN_UP.0 | Self::PAN_DOWN.0);
    pub const MANIPULATION: Self = Self(Self::PAN_X.0 | Self::PAN_Y.0 | Self::PINCH_ZOOM.0);
    pub const AUTO: Self = Self(Self::MANIPULATION.0 | Self::DOUBLE_TAP_ZOOM.0);

    /// Parses CSS `touch-action` string (e.g. `"auto"`, `"none"`, `"pan-x pinch-zoom"`, `"manipulation"`).
    pub fn from_css_str(raw: &str) -> Self {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed == "auto" {
            return Self::AUTO;
        }
        if trimmed == "none" {
            return Self::NONE;
        }
        if trimmed == "manipulation" {
            return Self::MANIPULATION;
        }

        let mut flags = Self::NONE;
        for token in trimmed.split_whitespace() {
            match token {
                "auto" => return Self::AUTO,
                "none" => return Self::NONE,
                "manipulation" => flags.0 |= Self::MANIPULATION.0,
                "pan-x" => flags.0 |= Self::PAN_X.0,
                "pan-y" => flags.0 |= Self::PAN_Y.0,
                "pan-left" => flags.0 |= Self::PAN_LEFT.0,
                "pan-right" => flags.0 |= Self::PAN_RIGHT.0,
                "pan-up" => flags.0 |= Self::PAN_UP.0,
                "pan-down" => flags.0 |= Self::PAN_DOWN.0,
                "pinch-zoom" => flags.0 |= Self::PINCH_ZOOM.0,
                _ => {}
            }
        }
        flags
    }

    /// Returns the intersection of two permission sets.
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns `true` if `flag` is permitted.
    #[inline]
    pub const fn allows(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Decision produced by [`TouchActionPolicy`] for an incoming gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureDecision {
    pub allow_scroll_x: bool,
    pub allow_scroll_y: bool,
    pub allow_pinch_zoom: bool,
    pub allow_double_tap_zoom: bool,
    pub effective_flags: TouchActionFlags,
}

/// Evaluates CSS `touch-action` constraints along the hit-test ancestor chain (`S-09`).
#[derive(Debug, Clone, Default)]
pub struct TouchActionPolicy {
    /// Default root policy (usually `AUTO`).
    root_default: TouchActionFlags,
}

impl TouchActionPolicy {
    /// Creates a new [`TouchActionPolicy`].
    pub fn new() -> Self {
        Self {
            root_default: TouchActionFlags::AUTO,
        }
    }

    /// Intersects `touch-action` flags from the target element up to the root
    /// scroll container per Pointer Events Level 3.
    pub fn resolve_chain(&self, ancestor_flags: &[TouchActionFlags]) -> TouchActionFlags {
        let mut effective = self.root_default;
        for &f in ancestor_flags {
            effective = effective.intersect(f);
            if effective == TouchActionFlags::NONE {
                break;
            }
        }
        effective
    }

    /// Evaluates whether a gesture with delta `(dx, dy)` (content scroll direction:
    /// `dx > 0` scrolls right, `dy > 0` scrolls down) or pinch is permitted.
    ///
    /// Note: scrolling content right (`dx > 0`) corresponds to panning the finger left (`PAN_LEFT`),
    /// and scrolling content down (`dy > 0`) corresponds to panning the finger up (`PAN_UP`).
    pub fn evaluate_gesture(
        &self,
        effective: TouchActionFlags,
        dx: f32,
        dy: f32,
        is_pinch: bool,
    ) -> GestureDecision {
        let allow_x = if dx > 0.0 {
            effective.allows(TouchActionFlags::PAN_LEFT)
        } else if dx < 0.0 {
            effective.allows(TouchActionFlags::PAN_RIGHT)
        } else {
            effective.allows(TouchActionFlags::PAN_X)
        };

        let allow_y = if dy > 0.0 {
            effective.allows(TouchActionFlags::PAN_UP)
        } else if dy < 0.0 {
            effective.allows(TouchActionFlags::PAN_DOWN)
        } else {
            effective.allows(TouchActionFlags::PAN_Y)
        };

        let allow_pinch = effective.allows(TouchActionFlags::PINCH_ZOOM);
        let allow_double_tap = effective.allows(TouchActionFlags::DOUBLE_TAP_ZOOM);

        GestureDecision {
            allow_scroll_x: if is_pinch { false } else { allow_x },
            allow_scroll_y: if is_pinch { false } else { allow_y },
            allow_pinch_zoom: allow_pinch,
            allow_double_tap_zoom: allow_double_tap,
            effective_flags: effective,
        }
    }

    /// Returns `true` if the browser should wait for a double-tap before dispatching
    /// a synthetic click. `false` when `manipulation` or `none` disables double-tap zoom.
    #[inline]
    pub fn should_delay_tap_for_double_tap(&self, effective: TouchActionFlags) -> bool {
        effective.allows(TouchActionFlags::DOUBLE_TAP_ZOOM)
    }
}

// ---------------------------------------------------------------------------
// S-10: PassiveTouchTracker (Compositor Fast-Path vs Blocking Listeners)
// ---------------------------------------------------------------------------

/// Touch/wheel event category tracked for passive/non-passive listener routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TouchEventKind {
    TouchStart,
    TouchMove,
    TouchEnd,
    TouchCancel,
    Wheel,
}

/// Registered listener region on the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchListenerRegion {
    pub node_id: u64,
    pub kind: TouchEventKind,
    pub passive: bool,
    /// Bounding box in document coordinates; `None` means document/window-wide.
    pub rect: Option<CompositorRect>,
}

/// Routing decision for an incoming touch event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchDispatchPath {
    /// No non-passive listener covers this point: compositor scrolls immediately!
    CompositorFastPath,
    /// A non-passive listener may call `preventDefault()`: wait up to timeout.
    MainThreadBlocking { blocking_regions: usize },
    /// Main thread exceeded the touch-ack timeout: fall back to compositor scroll.
    MainThreadTimedOutFallback,
}

/// Tracks non-passive touch/wheel listener hit-test regions so the compositor
/// can scroll immediately on the fast path whenever no active non-passive
/// listener blocks (`S-10`).
#[derive(Debug, Clone)]
pub struct PassiveTouchTracker {
    regions: Vec<TouchListenerRegion>,
    /// Maximum time (ms) the compositor waits for main-thread `preventDefault` ack.
    ack_timeout_ms: f64,
    pending_ack_since_ms: Option<f64>,
    pending_event_kind: Option<TouchEventKind>,
    fast_path_hits: u64,
    blocking_hits: u64,
    timeout_fallbacks: u64,
}

impl Default for PassiveTouchTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PassiveTouchTracker {
    /// Creates a new [`PassiveTouchTracker`] with a 200ms main-thread ack timeout.
    pub fn new() -> Self {
        Self {
            regions: Vec::new(),
            ack_timeout_ms: 200.0,
            pending_ack_since_ms: None,
            pending_event_kind: None,
            fast_path_hits: 0,
            blocking_hits: 0,
            timeout_fallbacks: 0,
        }
    }

    /// Configures the main-thread ack timeout in milliseconds.
    pub fn set_ack_timeout_ms(&mut self, timeout_ms: f64) {
        self.ack_timeout_ms = timeout_ms.clamp(16.0, 2000.0);
    }

    /// Registers a touch/wheel listener region.
    pub fn register_listener(&mut self, region: TouchListenerRegion) {
        self.regions.push(region);
    }

    /// Removes all listener regions belonging to `node_id`.
    pub fn unregister_node(&mut self, node_id: u64) {
        self.regions.retain(|r| r.node_id != node_id);
    }

    /// Clears all registered listener regions (e.g., on navigation).
    pub fn clear(&mut self) {
        self.regions.clear();
        self.pending_ack_since_ms = None;
        self.pending_event_kind = None;
    }

    /// Classifies an incoming touch/wheel event at document-space `doc_point`.
    pub fn classify_touch(
        &mut self,
        doc_point: CompositorPoint,
        kind: TouchEventKind,
        now_ms: f64,
    ) -> TouchDispatchPath {
        // End/Cancel never block compositor scrolling.
        if matches!(kind, TouchEventKind::TouchEnd | TouchEventKind::TouchCancel) {
            self.pending_ack_since_ms = None;
            self.pending_event_kind = None;
            self.fast_path_hits += 1;
            return TouchDispatchPath::CompositorFastPath;
        }

        let blocking_count = self
            .regions
            .iter()
            .filter(|r| {
                !r.passive
                    && r.kind == kind
                    && match r.rect {
                        Some(rect) => rect.contains_point(doc_point),
                        None => true,
                    }
            })
            .count();

        if blocking_count == 0 {
            self.fast_path_hits += 1;
            return TouchDispatchPath::CompositorFastPath;
        }

        if let Some(since) = self.pending_ack_since_ms {
            if (now_ms - since) >= self.ack_timeout_ms {
                self.timeout_fallbacks += 1;
                return TouchDispatchPath::MainThreadTimedOutFallback;
            }
        } else {
            self.pending_ack_since_ms = Some(now_ms);
            self.pending_event_kind = Some(kind);
        }

        self.blocking_hits += 1;
        TouchDispatchPath::MainThreadBlocking {
            blocking_regions: blocking_count,
        }
    }

    /// Called by the main thread once it finishes running JS touch handlers.
    /// Returns `true` if the gesture should be cancelled (`preventDefault` called).
    pub fn acknowledge_main_thread(&mut self, prevented_default: bool) -> bool {
        self.pending_ack_since_ms = None;
        self.pending_event_kind = None;
        prevented_default
    }

    /// Returns `(fast_path_hits, blocking_hits, timeout_fallbacks)`.
    #[inline]
    pub fn stats(&self) -> (u64, u64, u64) {
        (self.fast_path_hits, self.blocking_hits, self.timeout_fallbacks)
    }

    /// Returns the number of registered non-passive listener regions.
    #[inline]
    pub fn blocking_region_count(&self) -> usize {
        self.regions.iter().filter(|r| !r.passive).count()
    }
}

// ---------------------------------------------------------------------------
// S-11: PinchZoomController (Visual vs Layout Viewport, Focal-Point Zoom)
// ---------------------------------------------------------------------------

/// Viewport zoom constraints derived from `<meta name="viewport">`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportConstraints {
    pub min_scale: f32,
    pub max_scale: f32,
    pub initial_scale: f32,
    pub user_scalable: bool,
}

impl Default for ViewportConstraints {
    fn default() -> Self {
        Self {
            min_scale: 1.0,
            max_scale: 5.0,
            initial_scale: 1.0,
            user_scalable: true,
        }
    }
}

/// Visual viewport geometry relative to the layout viewport (W3C VisualViewport API).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualViewportState {
    /// Offset of the visual viewport relative to the layout viewport's origin (CSS px).
    pub offset_x: f32,
    pub offset_y: f32,
    /// Size of the visual viewport in CSS px (`layout_width / scale`).
    pub width: f32,
    pub height: f32,
    /// Current pinch-zoom scale factor (`>= min_scale`).
    pub scale: f32,
    /// Combined page-relative offset (`layout_scroll_x + offset_x`).
    pub page_left: f32,
    /// Combined page-relative offset (`layout_scroll_y + offset_y`).
    pub page_top: f32,
}

/// Result of updating or panning the pinch-zoom controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinchZoomUpdate {
    pub scale: f32,
    pub visual_offset: CompositorPoint,
    pub layout_scroll: CompositorPoint,
}

/// Target plan for a double-tap zoom gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoubleTapZoomPlan {
    pub target_scale: f32,
    pub target_visual_offset: CompositorPoint,
    pub target_layout_scroll: CompositorPoint,
}

/// Focal-point-preserving pinch-zoom controller (`S-11`) managing the split
/// between the layout viewport and visual viewport, plus double-tap zoom.
#[derive(Debug, Clone)]
pub struct PinchZoomController {
    constraints: ViewportConstraints,
    layout_viewport_size: CompositorSize,
    scale: f32,
    visual_offset: CompositorPoint,
    pinch_active: bool,
    last_span_px: f32,
    last_focal_screen: CompositorPoint,
    /// Double-tap zoom target scale when zooming in from 1.0.
    default_double_tap_scale: f32,
}

impl Default for PinchZoomController {
    fn default() -> Self {
        Self::new(CompositorSize::new(360.0, 640.0))
    }
}

impl PinchZoomController {
    /// Creates a new [`PinchZoomController`] for `layout_viewport_size`.
    pub fn new(layout_viewport_size: CompositorSize) -> Self {
        Self {
            constraints: ViewportConstraints::default(),
            layout_viewport_size,
            scale: 1.0,
            visual_offset: CompositorPoint::ZERO,
            pinch_active: false,
            last_span_px: 0.0,
            last_focal_screen: CompositorPoint::ZERO,
            default_double_tap_scale: 2.0,
        }
    }

    /// Updates the layout viewport dimensions (e.g., on window resize or rotation).
    pub fn set_layout_viewport_size(&mut self, size: CompositorSize) {
        self.layout_viewport_size = size;
        self.visual_offset = self.clamp_visual_offset(self.visual_offset, self.scale);
    }

    /// Applies `<meta name="viewport">` zoom constraints.
    pub fn set_constraints(&mut self, constraints: ViewportConstraints) {
        let min_s = constraints.min_scale.clamp(0.25, 4.0);
        let max_s = constraints.max_scale.max(min_s).clamp(min_s, 10.0);
        self.constraints = ViewportConstraints {
            min_scale: min_s,
            max_scale: max_s,
            initial_scale: constraints.initial_scale.clamp(min_s, max_s),
            user_scalable: constraints.user_scalable,
        };
        self.scale = self.scale.clamp(min_s, max_s);
        self.visual_offset = self.clamp_visual_offset(self.visual_offset, self.scale);
    }

    /// Resets zoom to `constraints.initial_scale` (e.g., on navigation).
    pub fn reset(&mut self) {
        self.scale = self.constraints.initial_scale;
        self.visual_offset = CompositorPoint::ZERO;
        self.pinch_active = false;
        self.last_span_px = 0.0;
    }

    /// Current pinch-zoom scale factor.
    #[inline]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Current visual viewport offset within the layout viewport.
    #[inline]
    pub fn visual_offset(&self) -> CompositorPoint {
        self.visual_offset
    }

    /// Returns `true` if a two-finger pinch gesture is currently active.
    #[inline]
    pub fn is_pinching(&self) -> bool {
        self.pinch_active
    }

    /// Returns the current [`VisualViewportState`] given `layout_scroll`.
    pub fn visual_viewport(&self, layout_scroll: CompositorPoint) -> VisualViewportState {
        let vis_size = self.layout_viewport_size.inv_scale(self.scale);
        VisualViewportState {
            offset_x: self.visual_offset.x,
            offset_y: self.visual_offset.y,
            width: vis_size.width,
            height: vis_size.height,
            scale: self.scale,
            page_left: layout_scroll.x + self.visual_offset.x,
            page_top: layout_scroll.y + self.visual_offset.y,
        }
    }

    /// Computes maximum visual viewport offset `(max_vx, max_vy)` for `scale`.
    #[inline]
    pub fn max_visual_offset(&self, scale: f32) -> CompositorPoint {
        let s = scale.max(1.0);
        let vis_w = self.layout_viewport_size.width / s;
        let vis_h = self.layout_viewport_size.height / s;
        CompositorPoint::new(
            (self.layout_viewport_size.width - vis_w).max(0.0),
            (self.layout_viewport_size.height - vis_h).max(0.0),
        )
    }

    fn clamp_visual_offset(&self, offset: CompositorPoint, scale: f32) -> CompositorPoint {
        let max_v = self.max_visual_offset(scale);
        offset.clamp(CompositorPoint::ZERO, max_v)
    }

    /// Begins a pinch-zoom gesture at screen-space `focal_screen` with initial
    /// finger separation `span_px`.
    pub fn begin_pinch(&mut self, focal_screen: CompositorPoint, span_px: f32) {
        if !self.constraints.user_scalable {
            self.pinch_active = false;
            return;
        }
        self.pinch_active = true;
        self.last_span_px = span_px.max(10.0);
        self.last_focal_screen = focal_screen;
    }

    /// Updates an active pinch gesture, preserving the document content point
    /// under the focal point across both scale changes and two-finger panning.
    ///
    /// Returns the updated scale, visual viewport offset, and layout scroll offset.
    pub fn update_pinch(
        &mut self,
        focal_screen: CompositorPoint,
        span_px: f32,
        layout_scroll: CompositorPoint,
        max_layout_scroll: CompositorPoint,
    ) -> PinchZoomUpdate {
        if !self.pinch_active || !self.constraints.user_scalable {
            return PinchZoomUpdate {
                scale: self.scale,
                visual_offset: self.visual_offset,
                layout_scroll,
            };
        }

        let new_span = span_px.max(10.0);
        let ratio = (new_span / self.last_span_px.max(10.0)).clamp(0.5, 2.0);
        let old_scale = self.scale;
        let new_scale = (old_scale * ratio).clamp(self.constraints.min_scale, self.constraints.max_scale);

        // Document-space point under the previous focal screen position.
        let focal_doc = CompositorPoint::new(
            layout_scroll.x + self.visual_offset.x + self.last_focal_screen.x / old_scale,
            layout_scroll.y + self.visual_offset.y + self.last_focal_screen.y / old_scale,
        );

        // Required total scroll so `focal_doc` sits under the new `focal_screen`.
        let desired_total = CompositorPoint::new(
            focal_doc.x - focal_screen.x / new_scale,
            focal_doc.y - focal_screen.y / new_scale,
        );

        let (new_visual, new_layout) =
            self.split_total_scroll(desired_total, layout_scroll, max_layout_scroll, new_scale);

        self.scale = new_scale;
        self.visual_offset = new_visual;
        self.last_span_px = new_span;
        self.last_focal_screen = focal_screen;

        PinchZoomUpdate {
            scale: new_scale,
            visual_offset: new_visual,
            layout_scroll: new_layout,
        }
    }

    /// Ends the current pinch-zoom gesture.
    pub fn end_pinch(&mut self) {
        self.pinch_active = false;
        self.last_span_px = 0.0;
    }

    /// Pans the visual viewport first by `(dx, dy)` in content CSS pixels,
    /// then chains any remaining delta to the layout viewport scroll offset.
    pub fn pan_visual_first(
        &mut self,
        dx: f32,
        dy: f32,
        layout_scroll: CompositorPoint,
        max_layout_scroll: CompositorPoint,
    ) -> (CompositorPoint, CompositorPoint) {
        let max_v = self.max_visual_offset(self.scale);
        let raw_vx = self.visual_offset.x + dx;
        let raw_vy = self.visual_offset.y + dy;

        let clamped_vx = clamp_finite(raw_vx, 0.0, max_v.x);
        let clamped_vy = clamp_finite(raw_vy, 0.0, max_v.y);

        let rem_x = raw_vx - clamped_vx;
        let rem_y = raw_vy - clamped_vy;

        self.visual_offset = CompositorPoint::new(clamped_vx, clamped_vy);
        let new_layout = CompositorPoint::new(
            clamp_finite(layout_scroll.x + rem_x, 0.0, max_layout_scroll.x),
            clamp_finite(layout_scroll.y + rem_y, 0.0, max_layout_scroll.y),
        );
        (self.visual_offset, new_layout)
    }

    /// Splits a desired total scroll `(layout + visual)` into clamped
    /// `(visual_offset, layout_scroll)`.
    fn split_total_scroll(
        &self,
        desired_total: CompositorPoint,
        current_layout: CompositorPoint,
        max_layout_scroll: CompositorPoint,
        scale: f32,
    ) -> (CompositorPoint, CompositorPoint) {
        // Keep layout_scroll as close as possible to `current_layout` while
        // absorbing as much as possible into `visual_offset` within [0, max_v].
        let max_v = self.max_visual_offset(scale);

        let desired_vx = desired_total.x - current_layout.x;
        let desired_vy = desired_total.y - current_layout.y;

        let clamped_vx = clamp_finite(desired_vx, 0.0, max_v.x);
        let clamped_vy = clamp_finite(desired_vy, 0.0, max_v.y);

        let overflow_x = desired_vx - clamped_vx;
        let overflow_y = desired_vy - clamped_vy;

        let new_lx = clamp_finite(current_layout.x + overflow_x, 0.0, max_layout_scroll.x);
        let new_ly = clamp_finite(current_layout.y + overflow_y, 0.0, max_layout_scroll.y);

        // If layout scroll itself clamped, try absorbing remaining delta into visual_offset.
        let final_vx = clamp_finite(desired_total.x - new_lx, 0.0, max_v.x);
        let final_vy = clamp_finite(desired_total.y - new_ly, 0.0, max_v.y);

        (
            CompositorPoint::new(final_vx, final_vy),
            CompositorPoint::new(new_lx, new_ly),
        )
    }

    /// Computes a double-tap zoom plan for `tap_screen`, optionally fitting `target_element`.
    ///
    /// If currently zoomed in (`scale > min_scale + 0.1`), zooms back out to `min_scale`.
    /// Otherwise zooms in to fit `target_element` (or `default_double_tap_scale`) centered
    /// around the tap point.
    pub fn plan_double_tap_zoom(
        &self,
        tap_screen: CompositorPoint,
        target_element: Option<CompositorRect>,
        layout_scroll: CompositorPoint,
        max_layout_scroll: CompositorPoint,
    ) -> DoubleTapZoomPlan {
        if !self.constraints.user_scalable {
            return DoubleTapZoomPlan {
                target_scale: self.scale,
                target_visual_offset: self.visual_offset,
                target_layout_scroll: layout_scroll,
            };
        }

        let zooming_out = self.scale > self.constraints.min_scale + 0.1;
        let target_scale = if zooming_out {
            self.constraints.min_scale
        } else if let Some(elem) = target_element {
            let fit_scale = if elem.width > 16.0 {
                (self.layout_viewport_size.width * 0.92) / elem.width
            } else {
                self.default_double_tap_scale
            };
            fit_scale.clamp(
                (self.constraints.min_scale + 0.5).min(self.constraints.max_scale),
                self.constraints.max_scale,
            )
        } else {
            self.default_double_tap_scale
                .clamp(self.constraints.min_scale, self.constraints.max_scale)
        };

        let tap_doc = CompositorPoint::new(
            layout_scroll.x + self.visual_offset.x + tap_screen.x / self.scale,
            layout_scroll.y + self.visual_offset.y + tap_screen.y / self.scale,
        );

        let vis_w = self.layout_viewport_size.width / target_scale;
        let vis_h = self.layout_viewport_size.height / target_scale;
        let desired_center_x = if let Some(elem) = target_element {
            if !zooming_out && elem.width <= vis_w {
                elem.center().x
            } else {
                tap_doc.x
            }
        } else {
            tap_doc.x
        };

        let desired_total = CompositorPoint::new(
            desired_center_x - vis_w * 0.5,
            tap_doc.y - vis_h * 0.5,
        );
        let (target_visual_offset, target_layout_scroll) = self.split_total_scroll(
            desired_total,
            layout_scroll,
            max_layout_scroll,
            target_scale,
        );

        DoubleTapZoomPlan {
            target_scale,
            target_visual_offset,
            target_layout_scroll,
        }
    }

    /// Directly sets scale and visual offset (e.g., at the end of a double-tap animation).
    pub fn apply_zoom_state(&mut self, scale: f32, visual_offset: CompositorPoint) {
        self.scale = scale.clamp(self.constraints.min_scale, self.constraints.max_scale);
        self.visual_offset = self.clamp_visual_offset(visual_offset, self.scale);
    }
}

// ---------------------------------------------------------------------------
// S-12: FlingVelocityTracker & OverScroller (Android Spline Physics)
// ---------------------------------------------------------------------------

/// A single timestamped touch position sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VelocitySample {
    pub x: f32,
    pub y: f32,
    pub timestamp_ms: f64,
}

/// Configuration for [`FlingVelocityTracker`] and [`OverScroller`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlingConfig {
    /// Minimum velocity (px/s) required to trigger a fling.
    pub min_velocity_px_s: f32,
    /// Maximum velocity (px/s) clamp.
    pub max_velocity_px_s: f32,
    /// Android `ViewConfiguration.getScrollFriction()` default (`0.015`).
    pub scroll_friction: f32,
    /// Display density in PPI (used to compute physical deceleration coefficient).
    pub ppi: f32,
}

impl Default for FlingConfig {
    fn default() -> Self {
        Self {
            min_velocity_px_s: 50.0,
            max_velocity_px_s: 24_000.0,
            scroll_friction: 0.015,
            ppi: 420.0,
        }
    }
}

/// Touch velocity estimator using a sliding 100ms window and weighted
/// linear/polynomial regression (`S-12`).
#[derive(Debug, Clone)]
pub struct FlingVelocityTracker {
    config: FlingConfig,
    samples: Vec<VelocitySample>,
    max_samples: usize,
    horizon_ms: f64,
}

impl Default for FlingVelocityTracker {
    fn default() -> Self {
        Self::new(FlingConfig::default())
    }
}

impl FlingVelocityTracker {
    /// Creates a new [`FlingVelocityTracker`].
    pub fn new(config: FlingConfig) -> Self {
        Self {
            config,
            samples: Vec::with_capacity(20),
            max_samples: 20,
            horizon_ms: 100.0,
        }
    }

    /// Clears all recorded touch samples.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Adds a new touch position sample `(x, y)` at `timestamp_ms`.
    pub fn add_sample(&mut self, x: f32, y: f32, timestamp_ms: f64) {
        if !(x.is_finite() && y.is_finite() && timestamp_ms.is_finite()) {
            return;
        }
        // Ignore out-of-order timestamps; coalesce identical timestamps.
        if let Some(last) = self.samples.last_mut() {
            if timestamp_ms < last.timestamp_ms {
                return;
            }
            if (timestamp_ms - last.timestamp_ms).abs() < 0.01 {
                last.x = x;
                last.y = y;
                return;
            }
        }
        if self.samples.len() >= self.max_samples {
            self.samples.remove(0);
        }
        self.samples.push(VelocitySample { x, y, timestamp_ms });
    }

    /// Computes the estimated velocity `(vx, vy)` in px/s at `now_ms`.
    pub fn compute_velocity(&self, now_ms: f64) -> CompositorPoint {
        let cutoff = now_ms - self.horizon_ms;
        let recent: Vec<VelocitySample> = self
            .samples
            .iter()
            .copied()
            .filter(|s| s.timestamp_ms >= cutoff)
            .collect();

        if recent.len() < 2 {
            return CompositorPoint::ZERO;
        }

        // Stop gap check: if the finger paused > 40ms before lift, zero velocity.
        if let Some(last) = recent.last()
            && (now_ms - last.timestamp_ms) > 45.0
        {
            return CompositorPoint::ZERO;
        }

        let vx = Self::estimate_axis_velocity(&recent, |s| s.x);
        let vy = Self::estimate_axis_velocity(&recent, |s| s.y);

        let clamp_v = |v: f32| -> f32 {
            if v.abs() < self.config.min_velocity_px_s {
                0.0
            } else {
                v.clamp(
                    -self.config.max_velocity_px_s,
                    self.config.max_velocity_px_s,
                )
            }
        };

        CompositorPoint::new(clamp_v(vx), clamp_v(vy))
    }

    /// Weighted least-squares linear fit over recent samples (more weight on newer samples).
    fn estimate_axis_velocity<F: Fn(&VelocitySample) -> f32>(
        samples: &[VelocitySample],
        coord: F,
    ) -> f32 {
        let t_ref = samples.last().map_or(0.0, |s| s.timestamp_ms);
        let mut sum_w = 0.0_f64;
        let mut sum_wt = 0.0_f64;
        let mut sum_wt2 = 0.0_f64;
        let mut sum_wx = 0.0_f64;
        let mut sum_wtx = 0.0_f64;

        let n = samples.len();
        for (i, s) in samples.iter().enumerate() {
            // Linearly increasing weight toward the latest sample.
            let w = (i + 1) as f64 / n as f64;
            let t_sec = (s.timestamp_ms - t_ref) / 1000.0;
            let x = coord(s) as f64;
            sum_w += w;
            sum_wt += w * t_sec;
            sum_wt2 += w * t_sec * t_sec;
            sum_wx += w * x;
            sum_wtx += w * t_sec * x;
        }

        let denom = sum_w * sum_wt2 - sum_wt * sum_wt;
        if denom.abs() < 1e-9 {
            return 0.0;
        }
        let slope = (sum_w * sum_wtx - sum_wt * sum_wx) / denom;
        slope as f32
    }
}

/// Active state of a single axis in [`OverScroller`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollerAxisMode {
    Idle,
    Fling,
    SpringBack,
}

/// Single-axis Android `SplineOverScroller` state.
#[derive(Debug, Clone)]
struct AxisScroller {
    mode: ScrollerAxisMode,
    start: f32,
    current: f32,
    final_pos: f32,
    velocity: f32,
    curr_velocity: f32,
    start_time_ms: f64,
    duration_ms: f64,
    spline_distance: f32,
    physical_coeff: f32,
    friction: f32,
}

impl AxisScroller {
    const DECELERATION_RATE: f32 = 2.358_201_7; // ln(0.78) / ln(0.9)
    const INFLEXION: f32 = 0.35;
    const GRAVITY_EARTH: f32 = 9.80665;

    fn new(config: FlingConfig) -> Self {
        let physical_coeff = Self::GRAVITY_EARTH * 39.37 * config.ppi * 0.84;
        Self {
            mode: ScrollerAxisMode::Idle,
            start: 0.0,
            current: 0.0,
            final_pos: 0.0,
            velocity: 0.0,
            curr_velocity: 0.0,
            start_time_ms: 0.0,
            duration_ms: 0.0,
            spline_distance: 0.0,
            physical_coeff,
            friction: config.scroll_friction.max(0.001),
        }
    }

    fn spline_deceleration(&self, velocity: f32) -> f64 {
        let num = (Self::INFLEXION * velocity.abs()) as f64;
        let den = (self.friction * self.physical_coeff) as f64;
        (num / den.max(1e-6)).ln()
    }

    fn spline_fling_distance(&self, velocity: f32) -> f32 {
        let l = self.spline_deceleration(velocity);
        let decel_minus_one = (Self::DECELERATION_RATE - 1.0) as f64;
        let dist = (self.friction * self.physical_coeff) as f64
            * ((Self::DECELERATION_RATE as f64 / decel_minus_one) * l).exp();
        dist as f32 * velocity.signum()
    }

    fn spline_fling_duration_ms(&self, velocity: f32) -> f64 {
        let l = self.spline_deceleration(velocity);
        let decel_minus_one = (Self::DECELERATION_RATE - 1.0) as f64;
        1000.0 * (l / decel_minus_one).exp()
    }

    fn start_fling(&mut self, start: f32, velocity: f32, min_b: f32, max_b: f32, now_ms: f64) {
        if velocity.abs() < 1.0 {
            self.mode = ScrollerAxisMode::Idle;
            self.current = start.clamp(min_b, max_b);
            self.final_pos = self.current;
            self.curr_velocity = 0.0;
            return;
        }

        let total_dist = self.spline_fling_distance(velocity);
        let duration = self.spline_fling_duration_ms(velocity).clamp(50.0, 5000.0);
        let target = (start + total_dist).clamp(min_b, max_b);

        self.mode = ScrollerAxisMode::Fling;
        self.start = start;
        self.current = start;
        self.velocity = velocity;
        self.curr_velocity = velocity;
        self.start_time_ms = now_ms;
        self.duration_ms = duration;
        self.spline_distance = total_dist;
        self.final_pos = target;
    }

    fn start_spring_back(&mut self, start: f32, min_b: f32, max_b: f32, now_ms: f64) {
        let target = start.clamp(min_b, max_b);
        if (start - target).abs() < 0.5 {
            self.mode = ScrollerAxisMode::Idle;
            self.current = target;
            self.final_pos = target;
            return;
        }
        self.mode = ScrollerAxisMode::SpringBack;
        self.start = start;
        self.current = start;
        self.final_pos = target;
        self.start_time_ms = now_ms;
        self.duration_ms = 240.0;
        self.curr_velocity = 0.0;
    }

    /// Advances this axis to `now_ms`. Returns `(finished, hit_boundary)`.
    fn step(&mut self, now_ms: f64, min_b: f32, max_b: f32) -> (bool, Option<bool>) {
        match self.mode {
            ScrollerAxisMode::Idle => (true, None),
            ScrollerAxisMode::Fling => {
                let elapsed = (now_ms - self.start_time_ms).max(0.0);
                if elapsed >= self.duration_ms {
                    self.current = self.final_pos;
                    self.curr_velocity = 0.0;
                    self.mode = ScrollerAxisMode::Idle;
                    return (true, None);
                }

                let t = (elapsed / self.duration_ms) as f32;
                // Exponential deceleration spline approximation matching Android's lookup table.
                let coef = 1.0 - (1.0 - t).powf(2.4);
                let raw_pos = self.start + self.spline_distance * coef;
                let dur_sec = (self.duration_ms / 1000.0) as f32;
                let dcoef = 2.4 * (1.0 - t).powf(1.4);
                self.curr_velocity = (self.spline_distance * dcoef) / dur_sec.max(1e-4);

                if raw_pos <= min_b && self.velocity < 0.0 {
                    self.current = min_b;
                    self.mode = ScrollerAxisMode::Idle;
                    return (true, Some(false)); // hit min boundary
                }
                if raw_pos >= max_b && self.velocity > 0.0 {
                    self.current = max_b;
                    self.mode = ScrollerAxisMode::Idle;
                    return (true, Some(true)); // hit max boundary
                }

                self.current = raw_pos;
                (false, None)
            }
            ScrollerAxisMode::SpringBack => {
                let elapsed = (now_ms - self.start_time_ms).max(0.0);
                let t = (elapsed / self.duration_ms).clamp(0.0, 1.0) as f32;
                let eased = EasingCurve::EaseOut.sample(t);
                self.current = self.start + (self.final_pos - self.start) * eased;
                if t >= 1.0 {
                    self.current = self.final_pos;
                    self.curr_velocity = 0.0;
                    self.mode = ScrollerAxisMode::Idle;
                    return (true, None);
                }
                (false, None)
            }
        }
    }
}

/// Output of advancing [`OverScroller`] by one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlingStepResult {
    pub position: CompositorPoint,
    pub velocity: CompositorPoint,
    pub finished: bool,
    pub hit_edge: Option<Edge>,
}

/// Android `OverScroller`-compatible 2D fling & spring-back physics engine (`S-12`).
#[derive(Debug, Clone)]
pub struct OverScroller {
    x: AxisScroller,
    y: AxisScroller,
    min_bound: CompositorPoint,
    max_bound: CompositorPoint,
}

impl Default for OverScroller {
    fn default() -> Self {
        Self::new(FlingConfig::default())
    }
}

impl OverScroller {
    /// Creates a new idle [`OverScroller`].
    pub fn new(config: FlingConfig) -> Self {
        Self {
            x: AxisScroller::new(config),
            y: AxisScroller::new(config),
            min_bound: CompositorPoint::ZERO,
            max_bound: CompositorPoint::ZERO,
        }
    }

    /// Predicts where a fling from `start` with `velocity` would naturally land
    /// (clamped to `[min_bound, max_bound]`), used by [`ScrollSnapSolver`]!
    pub fn predict_landing(
        &self,
        start: CompositorPoint,
        velocity: CompositorPoint,
        min_bound: CompositorPoint,
        max_bound: CompositorPoint,
    ) -> CompositorPoint {
        let dx = if velocity.x.abs() >= 1.0 {
            self.x.spline_fling_distance(velocity.x)
        } else {
            0.0
        };
        let dy = if velocity.y.abs() >= 1.0 {
            self.y.spline_fling_distance(velocity.y)
        } else {
            0.0
        };
        CompositorPoint::new(start.x + dx, start.y + dy).clamp(min_bound, max_bound)
    }

    /// Starts a 2D fling from `start` with `velocity` (px/s) within `[min_bound, max_bound]`.
    pub fn start_fling(
        &mut self,
        start: CompositorPoint,
        velocity: CompositorPoint,
        min_bound: CompositorPoint,
        max_bound: CompositorPoint,
        now_ms: f64,
    ) {
        self.min_bound = min_bound;
        self.max_bound = max_bound;
        self.x.start_fling(start.x, velocity.x, min_bound.x, max_bound.x, now_ms);
        self.y.start_fling(start.y, velocity.y, min_bound.y, max_bound.y, now_ms);
    }

    /// Starts a spring-back animation if `start` is outside `[min_bound, max_bound]`.
    pub fn start_spring_back(
        &mut self,
        start: CompositorPoint,
        min_bound: CompositorPoint,
        max_bound: CompositorPoint,
        now_ms: f64,
    ) {
        self.min_bound = min_bound;
        self.max_bound = max_bound;
        self.x.start_spring_back(start.x, min_bound.x, max_bound.x, now_ms);
        self.y.start_spring_back(start.y, min_bound.y, max_bound.y, now_ms);
    }

    /// Advances the fling/spring-back simulation to `now_ms`.
    pub fn step(&mut self, now_ms: f64) -> FlingStepResult {
        let (fx, hit_x) = self.x.step(now_ms, self.min_bound.x, self.max_bound.x);
        let (fy, hit_y) = self.y.step(now_ms, self.min_bound.y, self.max_bound.y);

        let hit_edge = match (hit_x, hit_y) {
            (_, Some(false)) => Some(Edge::Top),
            (_, Some(true)) => Some(Edge::Bottom),
            (Some(false), _) => Some(Edge::Left),
            (Some(true), _) => Some(Edge::Right),
            (None, None) => None,
        };

        FlingStepResult {
            position: CompositorPoint::new(self.x.current, self.y.current),
            velocity: CompositorPoint::new(self.x.curr_velocity, self.y.curr_velocity),
            finished: fx && fy,
            hit_edge,
        }
    }

    /// Immediately aborts any active fling.
    pub fn abort(&mut self) {
        self.x.mode = ScrollerAxisMode::Idle;
        self.y.mode = ScrollerAxisMode::Idle;
        self.x.curr_velocity = 0.0;
        self.y.curr_velocity = 0.0;
    }

    /// Returns `true` if either axis is still flinging or springing back.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.x.mode != ScrollerAxisMode::Idle || self.y.mode != ScrollerAxisMode::Idle
    }
}

// ---------------------------------------------------------------------------
// S-17: PullToRefreshController (Top Overscroll State Machine)
// ---------------------------------------------------------------------------

/// Configuration for [`PullToRefreshController`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PullToRefreshConfig {
    pub enabled: bool,
    /// Pull distance (CSS/dp px) at which releasing triggers a reload.
    pub trigger_distance_px: f32,
    /// Maximum asymptotic pull distance.
    pub max_pull_px: f32,
    /// Resistance factor (`> 0.0`); higher means stiffer pull.
    pub resistance: f32,
    /// Duration (ms) for settle/cancel animation.
    pub settle_duration_ms: f32,
    /// Minimum time (ms) spinner stays visible in `Refreshing` state.
    pub min_refresh_duration_ms: f32,
}

impl Default for PullToRefreshConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger_distance_px: 88.0,
            max_pull_px: 160.0,
            resistance: 1.8,
            settle_duration_ms: 220.0,
            min_refresh_duration_ms: 450.0,
        }
    }
}

/// Snapshot emitted by [`PullToRefreshController`] on each interaction or tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PullToRefreshSnapshot {
    pub phase: PullToRefreshPhase,
    pub pull_offset_px: f32,
    /// Normalized progress in `[0.0, 1.0]` toward `trigger_distance_px`.
    pub progress: f32,
    pub spinner_angle_rad: f32,
    /// Edge-triggered flag: `true` on the single transition into `Refreshing`.
    pub should_trigger_reload: bool,
}

/// Top-edge overscroll pull-to-refresh state machine (`S-17`).
#[derive(Debug, Clone)]
pub struct PullToRefreshController {
    config: PullToRefreshConfig,
    phase: PullToRefreshPhase,
    raw_pull_px: f32,
    visual_pull_px: f32,
    spinner_angle_rad: f32,
    phase_start_ms: f64,
    last_step_ms: f64,
    settle_start_pull_px: f32,
    pending_finish: bool,
}

impl Default for PullToRefreshController {
    fn default() -> Self {
        Self::new(PullToRefreshConfig::default())
    }
}

impl PullToRefreshController {
    /// Creates a new [`PullToRefreshController`].
    pub fn new(config: PullToRefreshConfig) -> Self {
        Self {
            config,
            phase: PullToRefreshPhase::Idle,
            raw_pull_px: 0.0,
            visual_pull_px: 0.0,
            spinner_angle_rad: 0.0,
            phase_start_ms: 0.0,
            last_step_ms: 0.0,
            settle_start_pull_px: 0.0,
            pending_finish: false,
        }
    }

    /// Enables or disables pull-to-refresh (cancels any active pull if disabled).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.config.enabled = enabled;
        if !enabled && self.phase != PullToRefreshPhase::Idle {
            self.reset();
        }
    }

    /// Immediately resets the controller to `Idle`.
    pub fn reset(&mut self) {
        self.phase = PullToRefreshPhase::Idle;
        self.raw_pull_px = 0.0;
        self.visual_pull_px = 0.0;
        self.spinner_angle_rad = 0.0;
        self.pending_finish = false;
    }

    /// Current phase.
    #[inline]
    pub fn phase(&self) -> PullToRefreshPhase {
        self.phase
    }

    /// Feeds downward top-overscroll delta (`> 0` pulls down, `< 0` pushes back up).
    ///
    /// Must only be called when `scroll_y <= 0.0`, `overscroll-behavior-y == Auto`,
    /// and not currently pinch-zoomed.
    pub fn on_pull(&mut self, pull_delta_px: f32, can_activate: bool, now_ms: f64) -> PullToRefreshSnapshot {
        if !self.config.enabled || !can_activate {
            return self.current_snapshot(false);
        }
        if matches!(
            self.phase,
            PullToRefreshPhase::Refreshing | PullToRefreshPhase::Completing
        ) {
            return self.current_snapshot(false);
        }

        self.raw_pull_px = (self.raw_pull_px + pull_delta_px).max(0.0);
        if self.raw_pull_px <= 0.5 {
            self.phase = PullToRefreshPhase::Idle;
            self.visual_pull_px = 0.0;
            self.spinner_angle_rad = 0.0;
            return self.current_snapshot(false);
        }

        let max_p = self.config.max_pull_px.max(1.0);
        let res = self.config.resistance.max(0.1);
        self.visual_pull_px = max_p * (1.0 - (-self.raw_pull_px / (max_p * res)).exp());
        self.spinner_angle_rad = (self.visual_pull_px / self.config.trigger_distance_px.max(1.0))
            * std::f32::consts::PI
            * 1.5;

        self.phase = if self.visual_pull_px >= self.config.trigger_distance_px {
            PullToRefreshPhase::ReadyToRefresh
        } else {
            PullToRefreshPhase::Pulling
        };
        self.phase_start_ms = now_ms;
        self.last_step_ms = now_ms;

        self.current_snapshot(false)
    }

    /// Releases the pull gesture (e.g., on `TOUCH_UP`).
    /// Transitions to `Refreshing` if past trigger threshold, else `Cancelled`.
    pub fn on_release(&mut self, now_ms: f64) -> PullToRefreshSnapshot {
        match self.phase {
            PullToRefreshPhase::ReadyToRefresh => {
                self.phase = PullToRefreshPhase::Refreshing;
                self.phase_start_ms = now_ms;
                self.last_step_ms = now_ms;
                self.settle_start_pull_px = self.visual_pull_px;
                self.visual_pull_px = self.config.trigger_distance_px * 0.8;
                self.pending_finish = false;
                self.current_snapshot(true)
            }
            PullToRefreshPhase::Pulling => {
                self.phase = PullToRefreshPhase::Cancelled;
                self.phase_start_ms = now_ms;
                self.last_step_ms = now_ms;
                self.settle_start_pull_px = self.visual_pull_px;
                self.current_snapshot(false)
            }
            _ => self.current_snapshot(false),
        }
    }

    /// Signals that the page navigation/reload has completed.
    pub fn finish_refresh(&mut self, now_ms: f64) {
        if self.phase == PullToRefreshPhase::Refreshing {
            let elapsed = (now_ms - self.phase_start_ms).max(0.0) as f32;
            if elapsed >= self.config.min_refresh_duration_ms {
                self.phase = PullToRefreshPhase::Completing;
                self.phase_start_ms = now_ms;
                self.settle_start_pull_px = self.visual_pull_px;
                self.pending_finish = false;
            } else {
                self.pending_finish = true;
            }
        }
    }

    /// Advances the spinner rotation and settle animations to `now_ms`.
    pub fn step(&mut self, now_ms: f64) -> PullToRefreshSnapshot {
        let dt_sec = ((now_ms - self.last_step_ms).clamp(0.0, 64.0) / 1000.0) as f32;
        self.last_step_ms = now_ms;

        match self.phase {
            PullToRefreshPhase::Refreshing => {
                self.spinner_angle_rad =
                    (self.spinner_angle_rad + dt_sec * 6.5) % (std::f32::consts::PI * 2.0);
                if self.pending_finish {
                    let elapsed = (now_ms - self.phase_start_ms).max(0.0) as f32;
                    if elapsed >= self.config.min_refresh_duration_ms {
                        self.phase = PullToRefreshPhase::Completing;
                        self.phase_start_ms = now_ms;
                        self.settle_start_pull_px = self.visual_pull_px;
                        self.pending_finish = false;
                    }
                }
            }
            PullToRefreshPhase::Completing | PullToRefreshPhase::Cancelled => {
                let elapsed = (now_ms - self.phase_start_ms).max(0.0) as f32;
                let dur = self.config.settle_duration_ms.max(1.0);
                let t = (elapsed / dur).clamp(0.0, 1.0);
                let eased = EasingCurve::EaseOut.sample(t);
                self.visual_pull_px = self.settle_start_pull_px * (1.0 - eased);
                if t >= 1.0 {
                    self.reset();
                }
            }
            _ => {}
        }

        self.current_snapshot(false)
    }

    /// Returns the current snapshot without advancing time.
    pub fn current_snapshot(&self, should_trigger_reload: bool) -> PullToRefreshSnapshot {
        let progress = (self.visual_pull_px / self.config.trigger_distance_px.max(1.0)).clamp(0.0, 1.0);
        PullToRefreshSnapshot {
            phase: self.phase,
            pull_offset_px: self.visual_pull_px,
            progress,
            spinner_angle_rad: self.spinner_angle_rad,
            should_trigger_reload,
        }
    }
}

// ---------------------------------------------------------------------------
// S-18: ScrollAnchorTracker (CSS Scroll Anchoring Level 1)
// ---------------------------------------------------------------------------

/// A layout element candidate considered for CSS Scroll Anchoring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorCandidate {
    pub node_id: u64,
    /// Element border-box in document coordinates before relayout.
    pub rect: CompositorRect,
    pub is_visible: bool,
    /// `true` if `overflow-anchor: none` applies to this node or an ancestor.
    pub is_excluded: bool,
    /// Tree depth (deeper nodes are preferred when a parent is partially clipped).
    pub depth: u32,
    /// Whether this node has non-zero text or media content.
    pub has_content: bool,
}

/// Captured pre-relayout scroll anchor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectedAnchor {
    pub node_id: u64,
    pub saved_rect: CompositorRect,
    pub saved_scroll: CompositorPoint,
}

/// Scroll offset adjustment computed after relayout to keep the anchor stationary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorAdjustment {
    pub delta_x: f32,
    pub delta_y: f32,
    pub anchor_node_id: u64,
}

/// Preserves scroll position across late image/font/DOM relayouts (`S-18`).
#[derive(Debug, Clone, Default)]
pub struct ScrollAnchorTracker {
    active_anchor: Option<SelectedAnchor>,
    suppressed: bool,
    applied_adjustments: u64,
    suppressed_count: u64,
}

impl ScrollAnchorTracker {
    /// Creates a new [`ScrollAnchorTracker`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears the current anchor (e.g., on navigation or explicit scroll to top).
    pub fn clear(&mut self) {
        self.active_anchor = None;
        self.suppressed = false;
    }

    /// Suppresses anchoring for the current layout pass (e.g., user actively dragging).
    pub fn set_suppressed(&mut self, suppressed: bool) {
        self.suppressed = suppressed;
    }

    /// Selects and stores the best visible anchor element before a relayout.
    ///
    /// Per CSS Scroll Anchoring Level 1:
    /// - If `scroll_offset.y <= 0.0` (at the top of the page), anchoring is
    ///   suppressed so late banners/headers appear naturally without scrolling down.
    /// - Nodes with `is_excluded` (`overflow-anchor: none`) or `!is_visible` are skipped.
    /// - Prefers the first/topmost visible element intersecting the viewport; if
    ///   multiple candidates intersect, prefers partially-clipped-at-top deepest
    ///   content nodes, otherwise the topmost fully visible content node.
    pub fn select_anchor(
        &mut self,
        scroll_offset: CompositorPoint,
        viewport_size: CompositorSize,
        candidates: &[AnchorCandidate],
    ) -> Option<SelectedAnchor> {
        if self.suppressed || scroll_offset.y <= 0.5 || viewport_size.is_empty() {
            self.active_anchor = None;
            if scroll_offset.y <= 0.5 && !candidates.is_empty() {
                self.suppressed_count += 1;
            }
            return None;
        }

        let viewport_rect = CompositorRect::from_origin_size(scroll_offset, viewport_size);
        let mut best: Option<&AnchorCandidate> = None;

        for c in candidates {
            if c.is_excluded || !c.is_visible || c.rect.width <= 0.0 || c.rect.height <= 0.0 {
                continue;
            }
            if !c.rect.intersects(viewport_rect) {
                continue;
            }

            let replace = match best {
                None => true,
                Some(cur) => {
                    // Prefer candidates closer to the top of the viewport, breaking
                    // ties by deeper content nodes.
                    let c_top_dist = (c.rect.y - viewport_rect.y).max(-c.rect.height);
                    let cur_top_dist = (cur.rect.y - viewport_rect.y).max(-cur.rect.height);

                    let c_clipped_top = c.rect.y < viewport_rect.y && c.rect.bottom() > viewport_rect.y;
                    let cur_clipped_top =
                        cur.rect.y < viewport_rect.y && cur.rect.bottom() > viewport_rect.y;

                    if c_clipped_top && cur_clipped_top {
                        c.depth > cur.depth || (c.depth == cur.depth && c.has_content && !cur.has_content)
                    } else if (c_top_dist - cur_top_dist).abs() > 2.0 {
                        c.rect.y < cur.rect.y
                    } else {
                        c.depth > cur.depth || (c.depth == cur.depth && c.has_content && !cur.has_content)
                    }
                }
            };
            if replace {
                best = Some(c);
            }
        }

        let selected = best.map(|c| SelectedAnchor {
            node_id: c.node_id,
            saved_rect: c.rect,
            saved_scroll: scroll_offset,
        });
        self.active_anchor = selected;
        selected
    }

    /// Computes the scroll adjustment needed after relayout so the anchored node
    /// remains at the same viewport-relative position.
    pub fn compute_adjustment(
        &mut self,
        post_layout_rects: &[(u64, CompositorRect)],
        current_scroll: CompositorPoint,
        max_scroll: CompositorPoint,
    ) -> Option<AnchorAdjustment> {
        if self.suppressed {
            self.suppressed_count += 1;
            return None;
        }
        let anchor = self.active_anchor?;
        let new_rect = post_layout_rects
            .iter()
            .find(|(id, _)| *id == anchor.node_id)
            .map(|(_, r)| *r)?;

        if new_rect.width <= 0.0 || new_rect.height <= 0.0 {
            return None;
        }

        let raw_dx = new_rect.x - anchor.saved_rect.x;
        let raw_dy = new_rect.y - anchor.saved_rect.y;
        if raw_dx.abs() < 0.5 && raw_dy.abs() < 0.5 {
            return None;
        }

        let target_x = clamp_finite(current_scroll.x + raw_dx, 0.0, max_scroll.x);
        let target_y = clamp_finite(current_scroll.y + raw_dy, 0.0, max_scroll.y);
        let delta_x = target_x - current_scroll.x;
        let delta_y = target_y - current_scroll.y;

        if delta_x.abs() < 0.5 && delta_y.abs() < 0.5 {
            return None;
        }

        self.applied_adjustments += 1;
        // Update saved_rect for consecutive incremental relayouts.
        self.active_anchor = Some(SelectedAnchor {
            node_id: anchor.node_id,
            saved_rect: new_rect,
            saved_scroll: CompositorPoint::new(target_x, target_y),
        });

        Some(AnchorAdjustment {
            delta_x,
            delta_y,
            anchor_node_id: anchor.node_id,
        })
    }

    /// Returns the currently selected anchor, if any.
    #[inline]
    pub fn active_anchor(&self) -> Option<SelectedAnchor> {
        self.active_anchor
    }

    /// Returns `(applied_adjustments, suppressed_count)`.
    #[inline]
    pub fn stats(&self) -> (u64, u64) {
        (self.applied_adjustments, self.suppressed_count)
    }
}

// ---------------------------------------------------------------------------
// Unified CompositorCoordinator
// ---------------------------------------------------------------------------

/// Frame output produced by [`CompositorCoordinator::tick_frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositorFrameOutput {
    pub layout_scroll: CompositorPoint,
    pub visual_offset: CompositorPoint,
    pub zoom_scale: f32,
    pub overscroll_stretch: (f32, f32),
    pub pull_to_refresh: PullToRefreshSnapshot,
    pub needs_another_frame: bool,
}

/// Unified decoupled compositor coordinator owning all Phase 2/10 subsystems
/// and publishing tear-free snapshots into [`CompositorSharedState`].
#[derive(Debug)]
pub struct CompositorCoordinator {
    pub shared: Arc<CompositorSharedState>,
    pub snap_solver: ScrollSnapSolver,
    pub smooth_animator: SmoothScrollAnimator,
    pub overscroll: OverscrollController,
    pub touch_action: TouchActionPolicy,
    pub passive_touch: PassiveTouchTracker,
    pub pinch_zoom: PinchZoomController,
    pub velocity_tracker: FlingVelocityTracker,
    pub over_scroller: OverScroller,
    pub pull_to_refresh: PullToRefreshController,
    pub scroll_anchor: ScrollAnchorTracker,
    viewport_size: CompositorSize,
    max_scroll: CompositorPoint,
    layout_scroll: CompositorPoint,
    page_zoom: f32,
    device_scale_factor: f32,
    dragging: bool,
    last_touch_screen: CompositorPoint,
    snap_config: SnapContainerConfig,
    snap_areas: Vec<SnapTargetArea>,
}

impl CompositorCoordinator {
    /// Creates a new [`CompositorCoordinator`] for `viewport_size`.
    pub fn new(viewport_size: CompositorSize) -> Self {
        let shared = CompositorSharedState::new_shared();
        let coord = Self {
            shared,
            snap_solver: ScrollSnapSolver::new(),
            smooth_animator: SmoothScrollAnimator::new(),
            overscroll: OverscrollController::new(),
            touch_action: TouchActionPolicy::new(),
            passive_touch: PassiveTouchTracker::new(),
            pinch_zoom: PinchZoomController::new(viewport_size),
            velocity_tracker: FlingVelocityTracker::default(),
            over_scroller: OverScroller::default(),
            pull_to_refresh: PullToRefreshController::default(),
            scroll_anchor: ScrollAnchorTracker::new(),
            viewport_size,
            max_scroll: CompositorPoint::ZERO,
            layout_scroll: CompositorPoint::ZERO,
            page_zoom: 1.0,
            device_scale_factor: 1.0,
            dragging: false,
            last_touch_screen: CompositorPoint::ZERO,
            snap_config: SnapContainerConfig {
                viewport_size,
                ..SnapContainerConfig::default()
            },
            snap_areas: Vec::new(),
        };
        coord.publish_snapshot(0, false);
        coord
    }

    /// Updates viewport dimensions, scale factors, and max scroll bounds.
    pub fn set_viewport_metrics(
        &mut self,
        viewport_size: CompositorSize,
        max_scroll: CompositorPoint,
        page_zoom: f32,
        device_scale_factor: f32,
    ) {
        self.viewport_size = viewport_size;
        self.max_scroll = CompositorPoint::new(max_scroll.x.max(0.0), max_scroll.y.max(0.0));
        self.page_zoom = page_zoom.max(0.05);
        self.device_scale_factor = device_scale_factor.max(0.25);
        self.pinch_zoom.set_layout_viewport_size(viewport_size);
        self.snap_config.viewport_size = viewport_size;
        self.snap_config.content_size = CompositorSize::new(
            viewport_size.width + self.max_scroll.x,
            viewport_size.height + self.max_scroll.y,
        );
        self.layout_scroll = self.layout_scroll.clamp(CompositorPoint::ZERO, self.max_scroll);
        self.publish_snapshot(0, false);
    }

    /// Synchronizes an external layout scroll offset (e.g., from JS `window.scrollTo`).
    pub fn sync_layout_scroll(&mut self, scroll: CompositorPoint, max_scroll: CompositorPoint) {
        self.max_scroll = CompositorPoint::new(max_scroll.x.max(0.0), max_scroll.y.max(0.0));
        self.layout_scroll = scroll.clamp(CompositorPoint::ZERO, self.max_scroll);
        self.publish_snapshot(0, false);
    }

    /// Configures CSS scroll-snap container & target areas.
    pub fn set_snap_targets(&mut self, config: SnapContainerConfig, areas: Vec<SnapTargetArea>) {
        self.snap_config = config;
        self.snap_areas = areas;
    }

    /// Begins a single-finger touch gesture at `screen_pt`.
    pub fn on_touch_down(
        &mut self,
        screen_pt: CompositorPoint,
        now_ms: f64,
    ) -> TouchDispatchPath {
        self.smooth_animator.cancel();
        self.over_scroller.abort();
        self.velocity_tracker.clear();
        self.velocity_tracker.add_sample(screen_pt.x, screen_pt.y, now_ms);
        self.dragging = true;
        self.last_touch_screen = screen_pt;
        self.scroll_anchor.set_suppressed(true);

        let doc_pt = CompositorPoint::new(
            self.layout_scroll.x + self.pinch_zoom.visual_offset().x + screen_pt.x / self.pinch_zoom.scale(),
            self.layout_scroll.y + self.pinch_zoom.visual_offset().y + screen_pt.y / self.pinch_zoom.scale(),
        );
        let path = self.passive_touch.classify_touch(doc_pt, TouchEventKind::TouchStart, now_ms);
        match path {
            TouchDispatchPath::CompositorFastPath | TouchDispatchPath::MainThreadTimedOutFallback => {
                self.shared.record_fast_path_scroll();
            }
            TouchDispatchPath::MainThreadBlocking { .. } => {
                self.shared.record_main_thread_blocked_scroll();
            }
        }
        self.publish_snapshot(now_ms as u64, false);
        path
    }

    /// Handles a single-finger touch move to `screen_pt`, respecting `touch_action`.
    pub fn on_touch_move(
        &mut self,
        screen_pt: CompositorPoint,
        effective_touch_action: TouchActionFlags,
        now_ms: f64,
    ) {
        if !self.dragging {
            return;
        }
        self.velocity_tracker.add_sample(screen_pt.x, screen_pt.y, now_ms);

        let scale = self.pinch_zoom.scale().max(0.05);
        // Finger moving up/left scrolls content down/right.
        let raw_dx = (self.last_touch_screen.x - screen_pt.x) / scale;
        let raw_dy = (self.last_touch_screen.y - screen_pt.y) / scale;
        self.last_touch_screen = screen_pt;

        let decision = self
            .touch_action
            .evaluate_gesture(effective_touch_action, raw_dx, raw_dy, false);
        let dx = if decision.allow_scroll_x { raw_dx } else { 0.0 };
        let dy = if decision.allow_scroll_y { raw_dy } else { 0.0 };

        let prev_layout = self.layout_scroll;
        let (_, new_layout) = self.pinch_zoom.pan_visual_first(
            dx,
            dy,
            self.layout_scroll,
            self.max_scroll,
        );
        self.layout_scroll = new_layout;

        let consumed_dx = new_layout.x - prev_layout.x;
        let consumed_dy = new_layout.y - prev_layout.y;
        let unconsumed_dx = dx - consumed_dx;
        let unconsumed_dy = dy - consumed_dy;

        if unconsumed_dx.abs() > 0.05 || unconsumed_dy.abs() > 0.05 {
            let overscroll_res =
                self.overscroll
                    .on_pull(unconsumed_dx, unconsumed_dy, self.viewport_size);
            let can_ptr = self.layout_scroll.y <= 0.5
                && self.pinch_zoom.scale() <= 1.05
                && self.overscroll.behavior.y.allows_chaining();
            if overscroll_res.chained_y < 0.0 && can_ptr {
                self.pull_to_refresh
                    .on_pull(-overscroll_res.chained_y, true, now_ms);
            }
        }

        self.publish_snapshot(now_ms as u64, false);
    }

    /// Ends a single-finger touch gesture, launching a fling, snap settle, or PTR release.
    pub fn on_touch_up(&mut self, now_ms: f64) -> PullToRefreshSnapshot {
        self.dragging = false;
        self.scroll_anchor.set_suppressed(false);
        self.overscroll.release_all();
        let ptr = self.pull_to_refresh.on_release(now_ms);

        let screen_vel = self.velocity_tracker.compute_velocity(now_ms);
        let scale = self.pinch_zoom.scale().max(0.05);
        // Negate finger velocity to get content scroll velocity.
        let content_vel = CompositorPoint::new(-screen_vel.x / scale, -screen_vel.y / scale);

        if ptr.phase == PullToRefreshPhase::Idle || ptr.phase == PullToRefreshPhase::Cancelled {
            if self.snap_config.snap_type.is_enabled() && !self.snap_areas.is_empty() {
                let predicted = self.over_scroller.predict_landing(
                    self.layout_scroll,
                    content_vel,
                    CompositorPoint::ZERO,
                    self.max_scroll,
                );
                let snap = self.snap_solver.solve(
                    &self.snap_config,
                    &self.snap_areas,
                    self.layout_scroll,
                    predicted,
                    content_vel,
                );
                if snap.has_snap() {
                    let target = snap.apply_to(predicted);
                    self.smooth_animator.start(
                        self.layout_scroll,
                        SmoothScrollRequest::snap_settle(target.x, target.y),
                        now_ms,
                    );
                    self.publish_snapshot(now_ms as u64, ptr.should_trigger_reload);
                    return ptr;
                }
            }

            if content_vel.length() > 10.0 {
                self.over_scroller.start_fling(
                    self.layout_scroll,
                    content_vel,
                    CompositorPoint::ZERO,
                    self.max_scroll,
                    now_ms,
                );
            }
        }

        self.publish_snapshot(now_ms as u64, ptr.should_trigger_reload);
        ptr
    }

    /// Advances all active compositor animations (fling, smooth scroll, overscroll, PTR) to `now_ms`.
    pub fn tick_frame(&mut self, now_ms: f64) -> CompositorFrameOutput {
        let mut active = false;

        if self.over_scroller.is_active() {
            let step = self.over_scroller.step(now_ms);
            self.layout_scroll = step.position.clamp(CompositorPoint::ZERO, self.max_scroll);
            if let Some(edge) = step.hit_edge {
                let vel_mag = match edge {
                    Edge::Left | Edge::Right => step.velocity.x,
                    Edge::Top | Edge::Bottom => step.velocity.y,
                };
                self.overscroll.on_absorb(edge, vel_mag, self.viewport_size);
            }
            if !step.finished {
                active = true;
            }
        }

        if self.smooth_animator.is_active() {
            let tick = self.smooth_animator.step(now_ms);
            self.layout_scroll = tick.position.clamp(CompositorPoint::ZERO, self.max_scroll);
            if !tick.finished {
                active = true;
            }
        }

        if self.overscroll.step(now_ms) {
            active = true;
        }

        let ptr = self.pull_to_refresh.step(now_ms);
        if !matches!(ptr.phase, PullToRefreshPhase::Idle) {
            active = true;
        }

        self.publish_snapshot(now_ms as u64, ptr.should_trigger_reload);

        CompositorFrameOutput {
            layout_scroll: self.layout_scroll,
            visual_offset: self.pinch_zoom.visual_offset(),
            zoom_scale: self.pinch_zoom.scale(),
            overscroll_stretch: self.overscroll.signed_stretch(),
            pull_to_refresh: ptr,
            needs_another_frame: active,
        }
    }

    /// Returns the current layout scroll offset.
    #[inline]
    pub fn layout_scroll(&self) -> CompositorPoint {
        self.layout_scroll
    }

    fn publish_snapshot(&self, timestamp_ms: u64, _ptr_triggered: bool) {
        let (sx, sy) = self.overscroll.signed_stretch();
        let ptr = self.pull_to_refresh.current_snapshot(false);
        let mut flags = CompositorFlags::NONE;
        flags.set(CompositorFlags::SCROLLING, self.dragging);
        flags.set(CompositorFlags::FLINGING, self.over_scroller.is_active());
        flags.set(CompositorFlags::PINCHING, self.pinch_zoom.is_pinching());
        flags.set(
            CompositorFlags::SMOOTH_SCROLLING,
            self.smooth_animator.is_active()
                && self.smooth_animator.kind() != ScrollAnimationKind::SnapSettling,
        );
        flags.set(
            CompositorFlags::SNAP_SETTLING,
            self.smooth_animator.is_active()
                && self.smooth_animator.kind() == ScrollAnimationKind::SnapSettling,
        );
        flags.set(
            CompositorFlags::OVERSCROLLING,
            sx.abs() > 1e-4 || sy.abs() > 1e-4,
        );
        flags.set(
            CompositorFlags::PTR_ACTIVE,
            ptr.phase != PullToRefreshPhase::Idle,
        );
        flags.set(
            CompositorFlags::NEEDS_COMPOSITE,
            self.dragging
                || self.over_scroller.is_active()
                || self.smooth_animator.is_active()
                || self.pinch_zoom.is_pinching(),
        );

        let mut snap = CompositorSnapshot {
            generation: 0,
            timestamp_ms,
            scroll_x: self.layout_scroll.x,
            scroll_y: self.layout_scroll.y,
            max_scroll_x: self.max_scroll.x,
            max_scroll_y: self.max_scroll.y,
            visual_offset_x: self.pinch_zoom.visual_offset().x,
            visual_offset_y: self.pinch_zoom.visual_offset().y,
            zoom_scale: self.pinch_zoom.scale(),
            page_zoom: self.page_zoom,
            device_scale_factor: self.device_scale_factor,
            overscroll_x: 0.0,
            overscroll_y: ptr.pull_offset_px,
            overscroll_stretch_x: sx,
            overscroll_stretch_y: sy,
            pull_to_refresh_progress: ptr.progress,
            pull_to_refresh_phase: ptr.phase,
            flags,
            transform: CompositorTransform2D::IDENTITY,
        };
        snap.recompute_transform(self.viewport_size);
        self.shared.publish(&snap);
    }
}
