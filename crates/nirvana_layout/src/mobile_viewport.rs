#![forbid(unsafe_code)]

//! Mobile Screen Boundary Containment, Horizontal Overflow Clamping,
//! Axis-Locked Scroll Arbitration & Meta-Viewport Responsive Solver.
//!
//! This module implements three tightly coupled subsystems required to keep
//! real-world web pages cleanly contained inside mobile screens:
//!
//! 1. **Meta-Viewport & Responsive Scale Solver** ([`ResponsiveViewportResolver`],
//!    [`MetaViewportSpec`], [`ViewportFit`], [`ResolvedViewportMetrics`]):
//!    Parses, validates, and resolves `<meta name="viewport">` directives from
//!    DOM `<head>` elements or raw content strings according to WHATWG / CSS
//!    Device Adaptation rules, computing bounded layout/visual viewports,
//!    safe-area insets, dynamic viewport units (`svh`/`lvh`/`dvh`), and
//!    pathological-value clamping.
//! 2. **Mobile Viewport Boundary & Horizontal Overflow Containment**
//!    ([`MobileViewportGuard`], [`ViewportContainmentConfig`],
//!    [`ContainmentReport`], [`BoxOverflowClass`], [`ContainedExtent`]):
//!    Iteratively audits and enforces mobile screen boundaries across real
//!    `LayoutBox` + `StyleTree` + `DomTree` trees. Distinguishes explicit
//!    `overflow-x: auto | scroll` inner scrollers from document-level blowout;
//!    excludes `sr-only`, `clip`, and offscreen decorative nodes from document
//!    scroll extent; fixes `100vw` + padding/border bloat; clamps unconstrained
//!    replaced media (`<img>`, `<video>`, `<iframe>`, `<svg>`) preserving aspect
//!    ratio; wraps/contains wide `<pre>`/`<code>`, `<button>`/`<a>`, wide tables,
//!    and unwrapped flex/grid rows; and snaps subpixel bleed (`<= bleed_tolerance_px`)
//!    so `max_scroll_x == 0.0`.
//! 3. **Axis-Locked Scroll & Boundary Arbiter** ([`AxisLockGestureArbiter`],
//!    [`AxisLockState`], [`ScrollInputDelta`], [`BoundaryClampedScroll`]):
//!    Implements Chrome Android dominant-axis touch gesture locking with
//!    slop hysteresis, diagonal wobble immunity, `max_scroll_x == 0` horizontal
//!    lock, LTR `[0, max_x]` and RTL `[min_x, 0]` boundary clamping, inertial
//!    fling projection, and nested inner-scroller handoff.

use crate::box_type::{BoxType, LayoutBox, TextRun};
use crate::tree_builder::wrap_text_into_lines;
use nirvana_core::geometry::{Point, Rect, Size};
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_font::measure_run_directed;
use nirvana_style::compute::StyleTree;
use nirvana_style::effects::ClipShape;
use nirvana_style::values::{
    ComputedValues, Direction, Display, Length, Overflow, Position, TextOverflow, WhiteSpace,
};
use std::collections::{HashMap, HashSet};
use std::fmt;

// ============================================================================
// Constants & Safety Bounds
// ============================================================================

/// Default desktop fallback layout viewport width when no `<meta name="viewport">`
/// is present and mobile-first default is disabled (standard 980 CSS px).
pub const DEFAULT_LEGACY_LAYOUT_WIDTH_PX: f32 = 980.0;

/// Minimum allowable layout viewport width in CSS pixels.
pub const MIN_SAFE_LAYOUT_WIDTH_PX: f32 = 120.0;

/// Maximum allowable layout viewport width in CSS pixels.
pub const MAX_SAFE_LAYOUT_WIDTH_PX: f32 = 10_000.0;

/// Minimum allowable layout viewport height in CSS pixels.
pub const MIN_SAFE_LAYOUT_HEIGHT_PX: f32 = 120.0;

/// Maximum allowable layout viewport height in CSS pixels.
pub const MAX_SAFE_LAYOUT_HEIGHT_PX: f32 = 20_000.0;

/// Hard minimum page zoom scale factor per CSS Device Adaptation / Chromium.
pub const HARD_MIN_SCALE: f32 = 0.1;

/// Hard maximum page zoom scale factor per CSS Device Adaptation / Chromium.
pub const HARD_MAX_SCALE: f32 = 10.0;

/// Default user-agent minimum scale floor for mobile viewports.
pub const DEFAULT_MIN_SCALE_FLOOR: f32 = 0.25;

/// Default user-agent maximum scale ceiling for mobile viewports.
pub const DEFAULT_MAX_SCALE_CEILING: f32 = 5.0;

/// Default subpixel bleed tolerance (in CSS px) snapped to `0.0` horizontal scroll.
pub const DEFAULT_BLEED_TOLERANCE_PX: f32 = 1.0;

/// Default minimum readable content width floor when clamping boxes with large padding.
pub const DEFAULT_MIN_READABLE_CONTENT_WIDTH_PX: f32 = 24.0;

/// Default maximum node count processed in iterative containment passes.
pub const DEFAULT_MAX_TRAVERSAL_NODES: usize = 250_000;

/// Default Chrome Android touch slop threshold in CSS pixels (dp).
pub const DEFAULT_TOUCH_SLOP_PX: f32 = 8.0;

/// Default dominant-axis ratio required to lock onto the horizontal axis when
/// vertical scrolling is also available (bi-directional vertical bias).
pub const DEFAULT_HORIZONTAL_LOCK_RATIO: f32 = 1.35;

/// Default ratio required to lock onto the vertical axis.
pub const DEFAULT_VERTICAL_LOCK_RATIO: f32 = 0.85;

/// Distance threshold beyond viewport bounds at which a positioned element is
/// considered offscreen decorative (e.g. `left: -9999px` or `left: -500px`).
pub const OFFSCREEN_SENTINEL_PX: f32 = 300.0;

/// Maximum magnitude allowed for sanitized finite geometry coordinates (`f64`).
pub const MAX_SAFE_GEOM_COORD_F64: f64 = 1.0e8;

/// Epsilon for floating-point geometry comparisons.
pub const VIEWPORT_GEOM_EPSILON: f32 = 1.0e-4;

// ============================================================================
// Errors & Safe Sanitization Primitives
// ============================================================================

/// Errors surfaced by mobile viewport resolution, containment, or scroll operations.
#[derive(Debug, Clone, PartialEq)]
pub enum MobileViewportError {
    /// Provided viewport dimensions were non-positive or non-finite.
    InvalidViewportDimensions { width: f32, height: f32 },
    /// Traversal exceeded configured maximum node count safety guard.
    TraversalLimitExceeded { visited: usize, limit: usize },
    /// Scroll target index did not exist in the scroll chain registry.
    InvalidScrollerIndex { index: usize, count: usize },
    /// Layout box tree contained invalid or non-finite root dimensions.
    NonFiniteRootGeometry,
}

impl fmt::Display for MobileViewportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidViewportDimensions { width, height } => {
                write!(
                    f,
                    "invalid viewport dimensions: width={width}, height={height}"
                )
            }
            Self::TraversalLimitExceeded { visited, limit } => {
                write!(
                    f,
                    "layout traversal visited {visited} boxes, exceeding limit {limit}"
                )
            }
            Self::InvalidScrollerIndex { index, count } => {
                write!(
                    f,
                    "scroll target index {index} out of bounds for {count} registered scrollers"
                )
            }
            Self::NonFiniteRootGeometry => {
                write!(f, "root layout box contains non-finite geometry")
            }
        }
    }
}

impl std::error::Error for MobileViewportError {}

/// Sanitizes an `f32` value, replacing `NaN` or `±Inf` with `fallback`.
#[inline]
pub fn sanitize_finite_f32(val: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val
    } else if fallback.is_finite() {
        fallback
    } else {
        0.0
    }
}

/// Sanitizes an `f32` into a finite non-negative value.
#[inline]
pub fn sanitize_nonneg_f32(val: f32, fallback: f32) -> f32 {
    let clean = sanitize_finite_f32(val, fallback);
    if clean > 0.0 {
        clean
    } else {
        0.0
    }
}

/// Sanitizes and clamps an `f64` coordinate into `[-MAX_SAFE_GEOM_COORD_F64, MAX_SAFE_GEOM_COORD_F64]`.
#[inline]
pub fn sanitize_finite_f64(val: f64, fallback: f64) -> f64 {
    let base = if val.is_finite() {
        val
    } else if fallback.is_finite() {
        fallback
    } else {
        0.0
    };
    base.clamp(-MAX_SAFE_GEOM_COORD_F64, MAX_SAFE_GEOM_COORD_F64)
}

/// Snaps small accidental subpixel bleed `delta <= tolerance` down to `0.0`.
#[inline]
pub fn snap_bleed_delta(delta: f32, tolerance: f32) -> f32 {
    let clean_delta = sanitize_nonneg_f32(delta, 0.0);
    let clean_tol = sanitize_nonneg_f32(tolerance, DEFAULT_BLEED_TOLERANCE_PX);
    if clean_delta <= clean_tol {
        0.0
    } else {
        clean_delta
    }
}

/// Safely converts an `f64` extent into a finite `f32`.
#[inline]
fn f64_to_safe_f32(val: f64) -> f32 {
    let clamped = sanitize_finite_f64(val, 0.0);
    let as_f32 = clamped as f32;
    if as_f32.is_finite() {
        as_f32
    } else {
        0.0
    }
}

/// High-precision `f64` rectangle used during tree-wide extent accumulation so
/// deeply nested fractional coordinates never drift or overflow `f32`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MobileExtentRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl MobileExtentRect {
    /// Creates an empty extent initialized to zero at the origin.
    pub const ZERO: Self = Self {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };

    /// Constructs a sanitized extent rectangle from edge coordinates.
    pub fn from_edges(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        let l = sanitize_finite_f64(left, 0.0);
        let t = sanitize_finite_f64(top, 0.0);
        let r = sanitize_finite_f64(right, l).max(l);
        let b = sanitize_finite_f64(bottom, t).max(t);
        Self {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    /// Constructs a sanitized extent rectangle from a layout `Rect`.
    pub fn from_rect(rect: Rect) -> Self {
        let x = sanitize_finite_f64(f64::from(rect.x()), 0.0);
        let y = sanitize_finite_f64(f64::from(rect.y()), 0.0);
        let w = sanitize_finite_f64(f64::from(rect.width()), 0.0).max(0.0);
        let h = sanitize_finite_f64(f64::from(rect.height()), 0.0).max(0.0);
        Self::from_edges(x, y, x + w, y + h)
    }

    /// Converts back to a sanitized `Rect`.
    pub fn to_rect(self) -> Rect {
        Rect::new(
            f64_to_safe_f32(self.left),
            f64_to_safe_f32(self.top),
            f64_to_safe_f32((self.right - self.left).max(0.0)),
            f64_to_safe_f32((self.bottom - self.top).max(0.0)),
        )
    }

    /// Returns the horizontal span in CSS pixels.
    #[inline]
    pub fn width(&self) -> f64 {
        (self.right - self.left).max(0.0)
    }

    /// Returns the vertical span in CSS pixels.
    #[inline]
    pub fn height(&self) -> f64 {
        (self.bottom - self.top).max(0.0)
    }

    /// Returns `true` when the rectangle has zero area (width == 0 and height == 0).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width() <= 0.0 && self.height() <= 0.0
    }

    /// Unions `self` with `other`.
    pub fn union(&self, other: &Self) -> Self {
        Self::from_edges(
            self.left.min(other.left),
            self.top.min(other.top),
            self.right.max(other.right),
            self.bottom.max(other.bottom),
        )
    }

    /// Intersects `self` with `other`, clamping empty intersections to zero size.
    pub fn intersect(&self, other: &Self) -> Self {
        let l = self.left.max(other.left);
        let t = self.top.max(other.top);
        let r = self.right.min(other.right).max(l);
        let b = self.bottom.min(other.bottom).max(t);
        Self::from_edges(l, t, r, b)
    }

    /// Translates the extent by `(dx, dy)`.
    pub fn translate(&self, dx: f64, dy: f64) -> Self {
        let sdx = sanitize_finite_f64(dx, 0.0);
        let sdy = sanitize_finite_f64(dy, 0.0);
        Self::from_edges(
            self.left + sdx,
            self.top + sdy,
            self.right + sdx,
            self.bottom + sdy,
        )
    }
}

/// Captures complete geometry of a `LayoutBox` (including its laid-out text runs)
/// before or after mobile containment enforcement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxGeometrySnapshot {
    pub content: Rect,
    pub padding_box: Rect,
    pub border_box: Rect,
    pub margin_box: Rect,
    pub text_runs_bounds: Option<Rect>,
    pub effective_visual_bounds: Rect,
}

impl BoxGeometrySnapshot {
    /// Captures a snapshot directly from a `LayoutBox`.
    pub fn capture(lbox: &LayoutBox) -> Self {
        let content = sanitize_rect(lbox.dimensions.content);
        let padding_box = sanitize_rect(lbox.dimensions.padding_box());
        let border_box = sanitize_rect(lbox.dimensions.border_box());
        let margin_box = sanitize_rect(lbox.dimensions.margin_box());

        let text_runs_bounds = compute_text_runs_bounds(&lbox.text_runs);
        let effective_visual_bounds = match text_runs_bounds {
            Some(tb) => MobileExtentRect::from_rect(border_box)
                .union(&MobileExtentRect::from_rect(tb))
                .to_rect(),
            None => border_box,
        };

        Self {
            content,
            padding_box,
            border_box,
            margin_box,
            text_runs_bounds,
            effective_visual_bounds,
        }
    }
}

/// Sanitizes all components of a `Rect` to finite, non-negative dimensions.
#[inline]
pub fn sanitize_rect(r: Rect) -> Rect {
    Rect::new(
        sanitize_finite_f32(r.x(), 0.0),
        sanitize_finite_f32(r.y(), 0.0),
        sanitize_nonneg_f32(r.width(), 0.0),
        sanitize_nonneg_f32(r.height(), 0.0),
    )
}

/// Computes the union bounding rectangle of all laid-out `TextRun` entries in a box.
pub fn compute_text_runs_bounds(runs: &[TextRun]) -> Option<Rect> {
    let mut acc: Option<MobileExtentRect> = None;
    for run in runs {
        let clean = sanitize_rect(run.rect);
        if clean.width() <= 0.0 && clean.height() <= 0.0 {
            continue;
        }
        let ext = MobileExtentRect::from_rect(clean);
        acc = Some(match acc {
            Some(prev) => prev.union(&ext),
            None => ext,
        });
    }
    acc.map(MobileExtentRect::to_rect)
}

/// Standard mobile device form factor profiles for testing and preset environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileDeviceProfile {
    /// Compact Android portrait (360 x 800 DIP, DPR 2.0).
    CompactPhonePortrait,
    /// Modern flagship portrait (390 x 844 DIP, DPR 3.0, top notch safe area).
    StandardPhonePortrait,
    /// Large flagship portrait (430 x 932 DIP, DPR 3.0, Dynamic Island + home indicator).
    LargePhonePortrait,
    /// Phone rotated to landscape (844 x 390 DIP, DPR 3.0, horizontal cutouts).
    PhoneLandscape,
    /// Foldable inner display unfolded (717 x 512 DIP, DPR 2.5).
    FoldableInner,
    /// Tablet portrait (768 x 1024 DIP, DPR 2.0).
    TabletPortrait,
}

impl MobileDeviceProfile {
    /// Builds a [`DeviceViewportEnvironment`] matching this device profile.
    pub fn to_environment(self) -> DeviceViewportEnvironment {
        match self {
            Self::CompactPhonePortrait => DeviceViewportEnvironment {
                physical_width_px: 720.0,
                physical_height_px: 1600.0,
                device_pixel_ratio: 2.0,
                safe_area: SafeAreaInsets::new(24.0, 0.0, 16.0, 0.0),
                chrome: BrowserChromeInsets::new(56.0, 1.0, 0.0, 0.0),
                ..DeviceViewportEnvironment::default()
            },
            Self::StandardPhonePortrait => DeviceViewportEnvironment {
                physical_width_px: 1170.0,
                physical_height_px: 2532.0,
                device_pixel_ratio: 3.0,
                safe_area: SafeAreaInsets::new(47.0, 0.0, 34.0, 0.0),
                chrome: BrowserChromeInsets::new(56.0, 1.0, 48.0, 1.0),
                ..DeviceViewportEnvironment::default()
            },
            Self::LargePhonePortrait => DeviceViewportEnvironment {
                physical_width_px: 1290.0,
                physical_height_px: 2796.0,
                device_pixel_ratio: 3.0,
                safe_area: SafeAreaInsets::new(59.0, 0.0, 34.0, 0.0),
                chrome: BrowserChromeInsets::new(56.0, 1.0, 48.0, 1.0),
                ..DeviceViewportEnvironment::default()
            },
            Self::PhoneLandscape => DeviceViewportEnvironment {
                physical_width_px: 2532.0,
                physical_height_px: 1170.0,
                device_pixel_ratio: 3.0,
                safe_area: SafeAreaInsets::new(0.0, 47.0, 21.0, 47.0),
                chrome: BrowserChromeInsets::new(48.0, 0.0, 0.0, 0.0),
                ..DeviceViewportEnvironment::default()
            },
            Self::FoldableInner => DeviceViewportEnvironment {
                physical_width_px: 1792.5,
                physical_height_px: 1280.0,
                device_pixel_ratio: 2.5,
                safe_area: SafeAreaInsets::new(24.0, 0.0, 16.0, 0.0),
                chrome: BrowserChromeInsets::new(52.0, 1.0, 0.0, 0.0),
                ..DeviceViewportEnvironment::default()
            },
            Self::TabletPortrait => DeviceViewportEnvironment {
                physical_width_px: 1536.0,
                physical_height_px: 2048.0,
                device_pixel_ratio: 2.0,
                safe_area: SafeAreaInsets::new(24.0, 0.0, 20.0, 0.0),
                chrome: BrowserChromeInsets::new(64.0, 1.0, 0.0, 0.0),
                ..DeviceViewportEnvironment::default()
            },
        }
    }
}

// ============================================================================
// Section 2: Meta-Viewport & Responsive Scale Solver
// ============================================================================

/// CSS Device Adaptation / WHATWG `viewport-fit` directive governing display
/// cutout and safe-area presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ViewportFit {
    /// User-agent default; behaves like `Contain` on rectangular screens or adjusts
    /// safe-area margins so content is not obscured by cutouts.
    #[default]
    Auto,
    /// Layout viewport is inscribed inside the largest safe rectangle avoiding
    /// hardware cutouts/notches (`safe-area-inset-*` effectively absorbed into frame).
    Contain,
    /// Layout viewport fills the entire physical display including under cutouts;
    /// pages use `env(safe-area-inset-*)` to pad interactive content.
    Cover,
}

/// WHATWG `<meta name="viewport">` `interactive-widget` directive specifying how
/// on-screen virtual keyboards / IME widgets resize the viewports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InteractiveWidgetMode {
    /// Virtual keyboard resizes only the visual viewport, leaving the layout
    /// viewport height unchanged (modern mobile browser default).
    #[default]
    ResizesVisual,
    /// Virtual keyboard resizes both the layout viewport and the visual viewport
    /// (legacy Android adjustResize behavior).
    ResizesContent,
    /// Virtual keyboard overlays content without resizing either layout or visual
    /// viewport; pages inspect `navigator.virtualKeyboard.boundingRect`.
    OverlaysContent,
}

/// Parsed length value for `width` or `height` in `<meta name="viewport">`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ViewportLengthSpec {
    /// `auto` or omitted.
    #[default]
    Auto,
    /// `device-width` keyword.
    DeviceWidth,
    /// `device-height` keyword.
    DeviceHeight,
    /// Explicit positive CSS pixel length.
    Px(f32),
    /// Syntactically invalid, negative, zero, or non-finite value rejected during validation.
    Invalid,
}

/// Parsed scale value for `initial-scale`, `minimum-scale`, or `maximum-scale`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ViewportScaleSpec {
    /// `auto` or omitted.
    #[default]
    Auto,
    /// Explicit positive scale factor.
    Value(f32),
    /// Syntactically invalid, non-positive, or non-finite value.
    Invalid,
}

/// Classification of parser or validation warnings encountered while reading
/// `<meta name="viewport">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewportWarningKind {
    EmptyContent,
    UnknownDirective,
    MissingValue,
    InvalidDelimiter,
    NonFiniteOrNegativeWidth,
    NonFiniteOrNegativeHeight,
    ExtremeWidthClamped,
    ExtremeHeightClamped,
    InvalidScaleToken,
    ScaleClampedToSafeBounds,
    InvertedMinMaxScale,
    InitialScaleOutsideMinMax,
    UserScalableInvalidToken,
    AccessibilityZoomLocked,
    UnknownInteractiveWidget,
    UnknownViewportFit,
}

/// Diagnostic entry produced during `<meta name="viewport">` parsing and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportParseDiagnostic {
    pub kind: ViewportWarningKind,
    pub key: String,
    pub raw_value: String,
    pub detail: String,
}

/// Parsed and sanitized representation of one or more `<meta name="viewport">` tags.
#[derive(Debug, Clone, PartialEq)]
pub struct MetaViewportSpec {
    pub width: ViewportLengthSpec,
    pub height: ViewportLengthSpec,
    pub initial_scale: ViewportScaleSpec,
    pub minimum_scale: ViewportScaleSpec,
    pub maximum_scale: ViewportScaleSpec,
    pub user_scalable: Option<bool>,
    pub interactive_widget: Option<InteractiveWidgetMode>,
    pub viewport_fit: ViewportFit,
    pub shrink_to_fit: Option<bool>,
    pub has_explicit_viewport_meta: bool,
    pub raw_content: String,
    pub diagnostics: Vec<ViewportParseDiagnostic>,
}

impl Default for MetaViewportSpec {
    fn default() -> Self {
        Self {
            width: ViewportLengthSpec::Auto,
            height: ViewportLengthSpec::Auto,
            initial_scale: ViewportScaleSpec::Auto,
            minimum_scale: ViewportScaleSpec::Auto,
            maximum_scale: ViewportScaleSpec::Auto,
            user_scalable: None,
            interactive_widget: None,
            viewport_fit: ViewportFit::Auto,
            shrink_to_fit: None,
            has_explicit_viewport_meta: false,
            raw_content: String::new(),
            diagnostics: Vec::new(),
        }
    }
}

impl MetaViewportSpec {
    /// Returns the canonical mobile-responsive spec: `width=device-width, initial-scale=1.0`.
    pub fn mobile_default() -> Self {
        Self {
            width: ViewportLengthSpec::DeviceWidth,
            height: ViewportLengthSpec::Auto,
            initial_scale: ViewportScaleSpec::Value(1.0),
            minimum_scale: ViewportScaleSpec::Auto,
            maximum_scale: ViewportScaleSpec::Auto,
            user_scalable: Some(true),
            interactive_widget: Some(InteractiveWidgetMode::ResizesVisual),
            viewport_fit: ViewportFit::Auto,
            shrink_to_fit: None,
            has_explicit_viewport_meta: true,
            raw_content: "width=device-width, initial-scale=1.0".to_string(),
            diagnostics: Vec::new(),
        }
    }

    /// Parses a `<meta name="viewport" content="...">` attribute string using
    /// WHATWG HTML / CSS Device Adaptation tokenization rules.
    pub fn parse(content: &str) -> Self {
        let mut spec = Self {
            has_explicit_viewport_meta: true,
            raw_content: content.to_string(),
            ..Self::default()
        };
        spec.merge_content_str(content);
        spec
    }

    /// Extracts and merges all `<meta name="viewport">` tags from a `DomTree`
    /// iteratively (preserving document order so later tags override earlier ones).
    pub fn from_dom(dom: &DomTree) -> Self {
        let mut spec = Self::default();
        let mut stack = vec![dom.root_id()];
        let mut raw_parts: Vec<String> = Vec::new();
        let mut visited = 0usize;

        while let Some(node_id) = stack.pop() {
            visited += 1;
            if visited > DEFAULT_MAX_TRAVERSAL_NODES {
                break;
            }
            if dom.node_type(node_id) == Some(NodeType::Element)
                && let Some(tag) = dom.tag_name(node_id)
                && tag.eq_ignore_ascii_case("meta")
                && dom
                    .get_attribute(node_id, "name")
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case("viewport"))
            {
                let content = dom.get_attribute(node_id, "content").unwrap_or("");
                spec.has_explicit_viewport_meta = true;
                if !content.trim().is_empty() {
                    raw_parts.push(content.to_string());
                }
                spec.merge_content_str(content);
            }
            // Push children in reverse so document preorder traversal processes
            // earlier `<meta>` tags before later ones.
            let children = dom.children(node_id);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        spec.raw_content = raw_parts.join(", ");
        spec
    }

    /// Merges a single `content` string into this spec.
    pub fn merge_content_str(&mut self, content: &str) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            self.diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::EmptyContent,
                key: String::new(),
                raw_value: String::new(),
                detail: "viewport meta content attribute is empty".to_string(),
            });
            return;
        }

        let tokens = tokenize_viewport_directives(trimmed);
        for token in tokens {
            if token.had_semicolon_sep {
                self.diagnostics.push(ViewportParseDiagnostic {
                    kind: ViewportWarningKind::InvalidDelimiter,
                    key: token.key.clone(),
                    raw_value: token.value.clone(),
                    detail: "semicolon delimiter used instead of comma; parsed per WHATWG quirk"
                        .to_string(),
                });
            }
            self.apply_directive(&token.key, &token.value, token.has_equals);
        }
    }

    fn apply_directive(&mut self, raw_key: &str, raw_val: &str, has_equals: bool) {
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();

        if key.is_empty() {
            return;
        }
        if !has_equals || val.is_empty() {
            self.diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::MissingValue,
                key,
                raw_value: raw_val.to_string(),
                detail: "viewport directive missing `=value`".to_string(),
            });
            return;
        }

        match key.as_str() {
            "width" => {
                let parsed = parse_viewport_length_value(val, true, &mut self.diagnostics);
                if parsed != ViewportLengthSpec::Invalid {
                    self.width = parsed;
                }
            }
            "height" => {
                let parsed = parse_viewport_length_value(val, false, &mut self.diagnostics);
                if parsed != ViewportLengthSpec::Invalid {
                    self.height = parsed;
                }
            }
            "initial-scale" => {
                let parsed = parse_viewport_scale_value("initial-scale", val, &mut self.diagnostics);
                if parsed != ViewportScaleSpec::Invalid {
                    self.initial_scale = parsed;
                }
            }
            "minimum-scale" => {
                let parsed = parse_viewport_scale_value("minimum-scale", val, &mut self.diagnostics);
                if parsed != ViewportScaleSpec::Invalid {
                    self.minimum_scale = parsed;
                }
            }
            "maximum-scale" => {
                let parsed = parse_viewport_scale_value("maximum-scale", val, &mut self.diagnostics);
                if parsed != ViewportScaleSpec::Invalid {
                    self.maximum_scale = parsed;
                }
            }
            "user-scalable" => {
                if let Some(flag) = parse_viewport_bool(val) {
                    self.user_scalable = Some(flag);
                    if !flag {
                        self.diagnostics.push(ViewportParseDiagnostic {
                            kind: ViewportWarningKind::AccessibilityZoomLocked,
                            key,
                            raw_value: val.to_string(),
                            detail: "user-scalable=no disables pinch zoom unless overridden for accessibility".to_string(),
                        });
                    }
                } else {
                    self.diagnostics.push(ViewportParseDiagnostic {
                        kind: ViewportWarningKind::UserScalableInvalidToken,
                        key,
                        raw_value: val.to_string(),
                        detail: "unrecognized user-scalable value; expected yes/no/1/0/true/false"
                            .to_string(),
                    });
                }
            }
            "interactive-widget" => {
                match val.to_ascii_lowercase().as_str() {
                    "resizes-visual" => {
                        self.interactive_widget = Some(InteractiveWidgetMode::ResizesVisual);
                    }
                    "resizes-content" => {
                        self.interactive_widget = Some(InteractiveWidgetMode::ResizesContent);
                    }
                    "overlays-content" => {
                        self.interactive_widget = Some(InteractiveWidgetMode::OverlaysContent);
                    }
                    _ => {
                        self.diagnostics.push(ViewportParseDiagnostic {
                            kind: ViewportWarningKind::UnknownInteractiveWidget,
                            key,
                            raw_value: val.to_string(),
                            detail: "unknown interactive-widget keyword".to_string(),
                        });
                    }
                }
            }
            "viewport-fit" => match val.to_ascii_lowercase().as_str() {
                "auto" => self.viewport_fit = ViewportFit::Auto,
                "contain" => self.viewport_fit = ViewportFit::Contain,
                "cover" => self.viewport_fit = ViewportFit::Cover,
                _ => {
                    self.diagnostics.push(ViewportParseDiagnostic {
                        kind: ViewportWarningKind::UnknownViewportFit,
                        key,
                        raw_value: val.to_string(),
                        detail: "unknown viewport-fit keyword; defaulting to auto".to_string(),
                    });
                }
            },
            "shrink-to-fit" => {
                if let Some(flag) = parse_viewport_bool(val) {
                    self.shrink_to_fit = Some(flag);
                }
            }
            _ => {
                self.diagnostics.push(ViewportParseDiagnostic {
                    kind: ViewportWarningKind::UnknownDirective,
                    key,
                    raw_value: val.to_string(),
                    detail: "unknown viewport meta directive ignored".to_string(),
                });
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ViewportToken {
    key: String,
    value: String,
    has_equals: bool,
    had_semicolon_sep: bool,
}

/// WHATWG / Chromium `HTMLMetaElement::ProcessViewportContent` style tokenizer.
/// Splits on `,`, `;`, and whitespace boundaries around `key=value` pairs while
/// tolerating missing commas between numeric/keyword pairs like `width=320 initial-scale=1`.
fn tokenize_viewport_directives(content: &str) -> Vec<ViewportToken> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        // Skip separators and whitespace.
        while i < len && is_viewport_separator(bytes[i]) {
            i += 1;
        }
        if i >= len {
            break;
        }

        // Read property name up to `=`, separator, or whitespace.
        let key_start = i;
        while i < len && bytes[i] != b'=' && !is_viewport_separator(bytes[i]) && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = content[key_start..i].to_string();

        // Skip whitespace before `=`.
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        if i < len && bytes[i] == b'=' {
            i += 1;
            // Skip whitespace after `=`.
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val_start = i;
            let mut in_quote: Option<u8> = None;
            while i < len {
                let b = bytes[i];
                if let Some(q) = in_quote {
                    if b == q {
                        in_quote = None;
                    }
                    i += 1;
                } else if b == b'"' || b == b'\'' {
                    in_quote = Some(b);
                    i += 1;
                } else if is_viewport_separator(b) || b.is_ascii_whitespace() {
                    break;
                } else {
                    i += 1;
                }
            }
            let value = content[val_start..i].to_string();
            let mut had_semi = false;
            while i < len && (bytes[i].is_ascii_whitespace() || is_viewport_separator(bytes[i])) {
                if bytes[i] == b';' {
                    had_semi = true;
                }
                i += 1;
            }
            tokens.push(ViewportToken {
                key,
                value,
                has_equals: true,
                had_semicolon_sep: had_semi,
            });
        } else {
            let mut had_semi = false;
            while i < len && (bytes[i].is_ascii_whitespace() || is_viewport_separator(bytes[i])) {
                if bytes[i] == b';' {
                    had_semi = true;
                }
                i += 1;
            }
            tokens.push(ViewportToken {
                key,
                value: String::new(),
                has_equals: false,
                had_semicolon_sep: had_semi,
            });
        }
    }
    tokens
}

#[inline]
fn is_viewport_separator(b: u8) -> bool {
    b == b',' || b == b';'
}

fn parse_viewport_bool(raw: &str) -> Option<bool> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => {
            if let Ok(n) = low.parse::<f32>()
                && n.is_finite()
            {
                return Some(n >= 1.0);
            }
            None
        }
    }
}

fn parse_viewport_length_value(
    raw: &str,
    is_width: bool,
    diagnostics: &mut Vec<ViewportParseDiagnostic>,
) -> ViewportLengthSpec {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "auto" => return ViewportLengthSpec::Auto,
        "device-width" => return ViewportLengthSpec::DeviceWidth,
        "device-height" => return ViewportLengthSpec::DeviceHeight,
        _ => {}
    }

    let stripped = low.strip_suffix("px").unwrap_or(&low).trim();
    // Accept standard CSS/HTML leading numeric prefix (WHATWG number prefix parsing).
    let numeric_str = extract_leading_number_token(stripped);
    if let Ok(parsed) = numeric_str.parse::<f32>() {
        if !parsed.is_finite() || parsed <= 0.0 {
            diagnostics.push(ViewportParseDiagnostic {
                kind: if is_width {
                    ViewportWarningKind::NonFiniteOrNegativeWidth
                } else {
                    ViewportWarningKind::NonFiniteOrNegativeHeight
                },
                key: if is_width { "width" } else { "height" }.to_string(),
                raw_value: raw.to_string(),
                detail: "non-positive or non-finite viewport dimension ignored".to_string(),
            });
            return ViewportLengthSpec::Invalid;
        }
        let max_allowed = if is_width {
            MAX_SAFE_LAYOUT_WIDTH_PX
        } else {
            MAX_SAFE_LAYOUT_HEIGHT_PX
        };
        let min_allowed = if is_width {
            MIN_SAFE_LAYOUT_WIDTH_PX
        } else {
            MIN_SAFE_LAYOUT_HEIGHT_PX
        };
        if parsed < min_allowed || parsed > max_allowed {
            diagnostics.push(ViewportParseDiagnostic {
                kind: if is_width {
                    ViewportWarningKind::ExtremeWidthClamped
                } else {
                    ViewportWarningKind::ExtremeHeightClamped
                },
                key: if is_width { "width" } else { "height" }.to_string(),
                raw_value: raw.to_string(),
                detail: format!(
                    "viewport length {parsed} clamped to safe bounds [{min_allowed}, {max_allowed}]"
                ),
            });
            return ViewportLengthSpec::Px(parsed.clamp(min_allowed, max_allowed));
        }
        return ViewportLengthSpec::Px(parsed);
    }

    diagnostics.push(ViewportParseDiagnostic {
        kind: if is_width {
            ViewportWarningKind::NonFiniteOrNegativeWidth
        } else {
            ViewportWarningKind::NonFiniteOrNegativeHeight
        },
        key: if is_width { "width" } else { "height" }.to_string(),
        raw_value: raw.to_string(),
        detail: "unparseable viewport length token".to_string(),
    });
    ViewportLengthSpec::Invalid
}

fn parse_viewport_scale_value(
    key: &str,
    raw: &str,
    diagnostics: &mut Vec<ViewportParseDiagnostic>,
) -> ViewportScaleSpec {
    let low = raw.trim().to_ascii_lowercase();
    if low == "auto" {
        return ViewportScaleSpec::Auto;
    }
    if low == "yes" {
        return ViewportScaleSpec::Value(1.0);
    }
    if low == "no" {
        return ViewportScaleSpec::Value(0.1);
    }
    let numeric_str = extract_leading_number_token(&low);
    if let Ok(parsed) = numeric_str.parse::<f32>() {
        if !parsed.is_finite() || parsed <= 0.0 {
            diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::InvalidScaleToken,
                key: key.to_string(),
                raw_value: raw.to_string(),
                detail: "non-positive or non-finite scale ignored".to_string(),
            });
            return ViewportScaleSpec::Invalid;
        }
        if !(HARD_MIN_SCALE..=HARD_MAX_SCALE).contains(&parsed) {
            diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::ScaleClampedToSafeBounds,
                key: key.to_string(),
                raw_value: raw.to_string(),
                detail: format!(
                    "scale {parsed} clamped to engine limits [{HARD_MIN_SCALE}, {HARD_MAX_SCALE}]"
                ),
            });
            return ViewportScaleSpec::Value(parsed.clamp(HARD_MIN_SCALE, HARD_MAX_SCALE));
        }
        return ViewportScaleSpec::Value(parsed);
    }

    diagnostics.push(ViewportParseDiagnostic {
        kind: ViewportWarningKind::InvalidScaleToken,
        key: key.to_string(),
        raw_value: raw.to_string(),
        detail: "unparseable scale token".to_string(),
    });
    ViewportScaleSpec::Invalid
}

fn extract_leading_number_token(s: &str) -> &str {
    let mut end = 0usize;
    let mut seen_dot = false;
    let mut seen_exp = false;
    let bytes = s.as_bytes();
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_digit()
            || ((b == b'+' || b == b'-') && (end == 0 || bytes[end - 1].eq_ignore_ascii_case(&b'e')))
        {
            end += 1;
        } else if b == b'.' && !seen_dot && !seen_exp {
            seen_dot = true;
            end += 1;
        } else if (b == b'e' || b == b'E') && !seen_exp && end > 0 {
            seen_exp = true;
            end += 1;
        } else {
            break;
        }
    }
    if end == 0 { s } else { &s[..end] }
}

/// Hardware display safe-area insets in CSS pixels (`env(safe-area-inset-*)`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SafeAreaInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl SafeAreaInsets {
    /// Creates sanitized non-negative safe-area insets.
    pub fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top: sanitize_nonneg_f32(top, 0.0),
            right: sanitize_nonneg_f32(right, 0.0),
            bottom: sanitize_nonneg_f32(bottom, 0.0),
            left: sanitize_nonneg_f32(left, 0.0),
        }
    }

    /// Computes effective CSS `env(safe-area-inset-*)` and screen reduction based on `ViewportFit`.
    /// Returns `(usable_screen_width, usable_screen_height, exposed_env_insets)`.
    pub fn resolve_with_fit(
        self,
        screen_w: f32,
        screen_h: f32,
        fit: ViewportFit,
    ) -> (f32, f32, Self) {
        let clean_w = sanitize_nonneg_f32(screen_w, 390.0).max(1.0);
        let clean_h = sanitize_nonneg_f32(screen_h, 844.0).max(1.0);
        let top = sanitize_nonneg_f32(self.top, 0.0).min(clean_h * 0.4);
        let bottom = sanitize_nonneg_f32(self.bottom, 0.0).min((clean_h - top) * 0.5);
        let left = sanitize_nonneg_f32(self.left, 0.0).min(clean_w * 0.4);
        let right = sanitize_nonneg_f32(self.right, 0.0).min((clean_w - left) * 0.5);

        match fit {
            ViewportFit::Cover => (
                clean_w,
                clean_h,
                Self::new(top, right, bottom, left),
            ),
            ViewportFit::Contain | ViewportFit::Auto => (
                (clean_w - left - right).max(MIN_SAFE_LAYOUT_WIDTH_PX.min(clean_w)),
                (clean_h - top - bottom).max(MIN_SAFE_LAYOUT_HEIGHT_PX.min(clean_h)),
                Self::default(),
            ),
        }
    }
}

/// On-screen virtual keyboard / IME occlusion state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ImeOcclusionState {
    pub visible: bool,
    pub keyboard_height_px: f32,
    pub floating: bool,
}

impl ImeOcclusionState {
    /// Returns the effective vertical occlusion height in DIPs (`0.0` when hidden or floating).
    pub fn effective_occlusion_px(&self, max_height: f32) -> f32 {
        if !self.visible || self.floating {
            return 0.0;
        }
        sanitize_nonneg_f32(self.keyboard_height_px, 0.0).min((max_height - 80.0).max(0.0))
    }
}

/// Browser top/bottom toolbar chrome heights and animation visibility ratios `[0.0..=1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BrowserChromeInsets {
    pub top_controls_height_px: f32,
    pub top_controls_shown_ratio: f32,
    pub bottom_controls_height_px: f32,
    pub bottom_controls_shown_ratio: f32,
}

impl BrowserChromeInsets {
    /// Constructs sanitized browser chrome inset dimensions.
    pub fn new(
        top_controls_height_px: f32,
        top_controls_shown_ratio: f32,
        bottom_controls_height_px: f32,
        bottom_controls_shown_ratio: f32,
    ) -> Self {
        Self {
            top_controls_height_px: sanitize_nonneg_f32(top_controls_height_px, 0.0),
            top_controls_shown_ratio: sanitize_finite_f32(top_controls_shown_ratio, 0.0)
                .clamp(0.0, 1.0),
            bottom_controls_height_px: sanitize_nonneg_f32(bottom_controls_height_px, 0.0),
            bottom_controls_shown_ratio: sanitize_finite_f32(bottom_controls_shown_ratio, 0.0)
                .clamp(0.0, 1.0),
        }
    }

    /// Total maximum toolbar height (`lvh - svh`).
    pub fn max_total_height(&self) -> f32 {
        self.top_controls_height_px + self.bottom_controls_height_px
    }

    /// Currently visible toolbar height (`lvh - dvh`).
    pub fn current_shown_height(&self) -> f32 {
        self.top_controls_height_px * self.top_controls_shown_ratio
            + self.bottom_controls_height_px * self.bottom_controls_shown_ratio
    }
}

/// Physical device & browser environment inputs supplied to [`ResponsiveViewportResolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceViewportEnvironment {
    pub physical_width_px: f32,
    pub physical_height_px: f32,
    pub device_pixel_ratio: f32,
    pub default_layout_width_px: f32,
    pub min_scale_floor: f32,
    pub max_scale_ceiling: f32,
    pub min_layout_width_px: f32,
    pub max_layout_width_px: f32,
    pub safe_area: SafeAreaInsets,
    pub ime: ImeOcclusionState,
    pub chrome: BrowserChromeInsets,
    /// When `true`, accessibility "force enable zoom" overrides `user-scalable=no`.
    pub allow_accessibility_zoom_override: bool,
    /// When `true`, omits mobile `device-width` auto-sizing and forces desktop layout width.
    pub desktop_site_mode: bool,
    /// When `true`, pages with no `<meta name="viewport">` default to `device-width`
    /// rather than `980px` desktop fallback (e.g., mobile-first reader or strict containment).
    pub mobile_first_without_meta: bool,
}

impl Default for DeviceViewportEnvironment {
    fn default() -> Self {
        Self {
            physical_width_px: 1170.0,
            physical_height_px: 2532.0,
            device_pixel_ratio: 3.0,
            default_layout_width_px: DEFAULT_LEGACY_LAYOUT_WIDTH_PX,
            min_scale_floor: DEFAULT_MIN_SCALE_FLOOR,
            max_scale_ceiling: DEFAULT_MAX_SCALE_CEILING,
            min_layout_width_px: MIN_SAFE_LAYOUT_WIDTH_PX,
            max_layout_width_px: MAX_SAFE_LAYOUT_WIDTH_PX,
            safe_area: SafeAreaInsets::default(),
            ime: ImeOcclusionState::default(),
            chrome: BrowserChromeInsets::default(),
            allow_accessibility_zoom_override: false,
            desktop_site_mode: false,
            mobile_first_without_meta: false,
        }
    }
}

impl DeviceViewportEnvironment {
    /// Creates an environment from DIP screen dimensions directly (`dpr = 1.0`).
    pub fn from_dip_size(width_dip: f32, height_dip: f32) -> Self {
        Self {
            physical_width_px: sanitize_nonneg_f32(width_dip, 390.0).max(1.0),
            physical_height_px: sanitize_nonneg_f32(height_dip, 844.0).max(1.0),
            device_pixel_ratio: 1.0,
            ..Self::default()
        }
    }

    /// Computes sanitized DIP screen dimensions `(width_dip, height_dip)`.
    pub fn dip_screen_size(&self) -> Size {
        let dpr = sanitize_finite_f32(self.device_pixel_ratio, 1.0).clamp(0.25, 8.0);
        let w = (sanitize_nonneg_f32(self.physical_width_px, 390.0) / dpr)
            .clamp(MIN_SAFE_LAYOUT_WIDTH_PX, MAX_SAFE_LAYOUT_WIDTH_PX);
        let h = (sanitize_nonneg_f32(self.physical_height_px, 844.0) / dpr)
            .clamp(MIN_SAFE_LAYOUT_HEIGHT_PX, MAX_SAFE_LAYOUT_HEIGHT_PX);
        Size::new(w, h)
    }
}

/// Complete resolved viewport metrics returned by [`ResponsiveViewportResolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedViewportMetrics {
    pub dip_screen_size: Size,
    pub layout_viewport_width: f32,
    pub layout_viewport_height: f32,
    pub visual_viewport_width: f32,
    pub visual_viewport_height: f32,
    pub initial_scale: f32,
    pub min_scale: f32,
    pub max_scale: f32,
    pub effective_scale: f32,
    pub user_scalable: bool,
    pub viewport_fit: ViewportFit,
    pub interactive_widget: InteractiveWidgetMode,
    pub effective_safe_area: SafeAreaInsets,
    pub css_vw_px: f32,
    pub css_vh_px: f32,
    pub css_svh_px: f32,
    pub css_lvh_px: f32,
    pub css_dvh_px: f32,
    pub clamped_by_guard: bool,
    pub requires_horizontal_shrink: bool,
    pub diagnostics: Vec<ViewportParseDiagnostic>,
}

impl ResolvedViewportMetrics {
    /// Returns the layout viewport size for passing into `layout_document` /
    /// `compute_styles_with_viewport`.
    pub fn layout_size(&self) -> Size {
        Size::new(self.layout_viewport_width, self.layout_viewport_height)
    }

    /// Returns the visual viewport size (after scale & IME `resizes-visual`).
    pub fn visual_size(&self) -> Size {
        Size::new(self.visual_viewport_width, self.visual_viewport_height)
    }

    /// Clamps a user pinch-zoom scale factor against `[min_scale, max_scale]` and
    /// respects `user_scalable`.
    pub fn clamp_zoom_scale(&self, requested_scale: f32) -> f32 {
        if !self.user_scalable {
            return self.initial_scale;
        }
        let s = sanitize_finite_f32(requested_scale, self.initial_scale);
        s.clamp(self.min_scale, self.max_scale)
    }

    /// Computes visual viewport size at a specific `scale` factor.
    pub fn visual_size_at_scale(&self, scale: f32) -> Size {
        let s = self.clamp_zoom_scale(scale).max(HARD_MIN_SCALE);
        let vw = (self.dip_screen_size.width / s).min(self.layout_viewport_width);
        let vh = (self.visual_viewport_height * (self.effective_scale / s))
            .min(self.layout_viewport_height)
            .max(1.0);
        Size::new(vw.max(1.0), vh)
    }

    /// Clamps a visual viewport scroll offset inside the layout viewport bounds.
    pub fn clamp_visual_viewport_offset(&self, offset: Point, scale: f32) -> Point {
        let vis = self.visual_size_at_scale(scale);
        let max_x = (self.layout_viewport_width - vis.width).max(0.0);
        let max_y = (self.layout_viewport_height - vis.height).max(0.0);
        Point::new(
            sanitize_finite_f32(offset.x, 0.0).clamp(0.0, max_x),
            sanitize_finite_f32(offset.y, 0.0).clamp(0.0, max_y),
        )
    }
}

/// Interactive pinch-zoom & visual-viewport pan tracker built atop [`ResolvedViewportMetrics`].
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportZoomState {
    pub scale: f32,
    pub visual_offset: Point,
}

impl ViewportZoomState {
    /// Initializes zoom state at the resolved `initial_scale` and origin `(0, 0)`.
    pub fn from_metrics(metrics: &ResolvedViewportMetrics) -> Self {
        Self {
            scale: metrics.effective_scale,
            visual_offset: Point::ZERO,
        }
    }

    /// Applies a pinch-zoom delta around focal point `(focal_x, focal_y)` in DIPs,
    /// maintaining boundary containment inside `metrics.layout_viewport_*`.
    pub fn apply_pinch(
        &mut self,
        scale_factor: f32,
        focal_dip: Point,
        metrics: &ResolvedViewportMetrics,
    ) {
        if !metrics.user_scalable || !scale_factor.is_finite() || scale_factor <= 0.0 {
            return;
        }
        let prev_scale = self.scale.max(HARD_MIN_SCALE);
        let next_scale = metrics.clamp_zoom_scale(prev_scale * scale_factor);
        let fx = sanitize_finite_f32(focal_dip.x, 0.0).max(0.0);
        let fy = sanitize_finite_f32(focal_dip.y, 0.0).max(0.0);

        let doc_fx = self.visual_offset.x + fx / prev_scale;
        let doc_fy = self.visual_offset.y + fy / prev_scale;

        let raw_offset = Point::new(doc_fx - fx / next_scale, doc_fy - fy / next_scale);
        self.scale = next_scale;
        self.visual_offset = metrics.clamp_visual_viewport_offset(raw_offset, next_scale);
    }
}

/// WHATWG / CSS Device Adaptation `<meta name="viewport">` solver.
#[derive(Debug, Clone, Default)]
pub struct ResponsiveViewportResolver;

impl ResponsiveViewportResolver {
    /// Creates a new [`ResponsiveViewportResolver`].
    pub const fn new() -> Self {
        Self
    }

    /// Resolves viewport metrics directly from a `DomTree` and `DeviceViewportEnvironment`.
    pub fn resolve_from_dom(
        &self,
        dom: &DomTree,
        env: &DeviceViewportEnvironment,
    ) -> ResolvedViewportMetrics {
        let spec = MetaViewportSpec::from_dom(dom);
        self.resolve(&spec, env)
    }

    /// Resolves viewport metrics from a raw `<meta name="viewport">` content string.
    pub fn resolve_from_content(
        &self,
        content: &str,
        env: &DeviceViewportEnvironment,
    ) -> ResolvedViewportMetrics {
        let spec = MetaViewportSpec::parse(content);
        self.resolve(&spec, env)
    }

    /// Solves final layout/visual viewport dimensions, scale bounds, safe-area insets,
    /// and dynamic viewport units from a [`MetaViewportSpec`] and [`DeviceViewportEnvironment`].
    pub fn resolve(
        &self,
        spec: &MetaViewportSpec,
        env: &DeviceViewportEnvironment,
    ) -> ResolvedViewportMetrics {
        let mut diagnostics = spec.diagnostics.clone();
        let mut clamped_by_guard = !diagnostics.is_empty();

        let dip_screen = env.dip_screen_size();
        let (safe_screen_w, safe_screen_h, effective_safe_area) =
            env.safe_area
                .resolve_with_fit(dip_screen.width, dip_screen.height, spec.viewport_fit);

        let chrome_max = env
            .chrome
            .max_total_height()
            .min((safe_screen_h - 80.0).max(0.0));
        let chrome_cur = env
            .chrome
            .current_shown_height()
            .min((safe_screen_h - 80.0).max(0.0));

        let svh_total = (safe_screen_h - chrome_max).max(MIN_SAFE_LAYOUT_HEIGHT_PX.min(safe_screen_h));
        let lvh_total = safe_screen_h;
        let dvh_total = (safe_screen_h - chrome_cur).max(svh_total);

        let min_layout_w = sanitize_finite_f32(env.min_layout_width_px, MIN_SAFE_LAYOUT_WIDTH_PX)
            .clamp(60.0, 2000.0);
        let max_layout_w = sanitize_finite_f32(env.max_layout_width_px, MAX_SAFE_LAYOUT_WIDTH_PX)
            .max(min_layout_w);
        let legacy_w = sanitize_finite_f32(env.default_layout_width_px, DEFAULT_LEGACY_LAYOUT_WIDTH_PX)
            .clamp(min_layout_w, max_layout_w);

        let floor_scale = sanitize_finite_f32(env.min_scale_floor, DEFAULT_MIN_SCALE_FLOOR)
            .clamp(HARD_MIN_SCALE, 1.0);
        let ceil_scale = sanitize_finite_f32(env.max_scale_ceiling, DEFAULT_MAX_SCALE_CEILING)
            .clamp(1.0, HARD_MAX_SCALE);

        // 1. Resolve scale constraints (minimum-scale, maximum-scale, initial-scale).
        let mut min_scale = match spec.minimum_scale {
            ViewportScaleSpec::Value(v) => v.clamp(floor_scale, ceil_scale),
            ViewportScaleSpec::Auto | ViewportScaleSpec::Invalid => floor_scale,
        };
        let mut max_scale = match spec.maximum_scale {
            ViewportScaleSpec::Value(v) => v.clamp(floor_scale, ceil_scale),
            ViewportScaleSpec::Auto | ViewportScaleSpec::Invalid => ceil_scale,
        };
        if min_scale > max_scale {
            clamped_by_guard = true;
            diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::InvertedMinMaxScale,
                key: "minimum-scale".to_string(),
                raw_value: format!("{min_scale} > {max_scale}"),
                detail: "minimum-scale exceeded maximum-scale; clamped maximum-scale up"
                    .to_string(),
            });
            max_scale = min_scale;
        }

        let explicit_initial_scale = match spec.initial_scale {
            ViewportScaleSpec::Value(v) => Some(v.clamp(floor_scale, ceil_scale)),
            ViewportScaleSpec::Auto | ViewportScaleSpec::Invalid => None,
        };

        // 2. Resolve layout viewport width per CSS Device Adaptation §5.
        let mut layout_w = if env.desktop_site_mode {
            legacy_w
        } else if !spec.has_explicit_viewport_meta {
            if env.mobile_first_without_meta {
                safe_screen_w
            } else {
                legacy_w
            }
        } else {
            match (spec.width, explicit_initial_scale) {
                (ViewportLengthSpec::DeviceWidth, _) => safe_screen_w,
                (ViewportLengthSpec::DeviceHeight, _) => dvh_total,
                (ViewportLengthSpec::Px(px), _) => px,
                (ViewportLengthSpec::Auto | ViewportLengthSpec::Invalid, Some(scale)) => {
                    (safe_screen_w / scale.max(HARD_MIN_SCALE)).max(safe_screen_w)
                }
                (ViewportLengthSpec::Auto | ViewportLengthSpec::Invalid, None) => {
                    if spec.height != ViewportLengthSpec::Auto {
                        let aspect = safe_screen_w / dvh_total.max(1.0);
                        let h = resolve_explicit_height(spec.height, safe_screen_w, dvh_total);
                        (h * aspect).max(safe_screen_w)
                    } else {
                        legacy_w
                    }
                }
            }
        };

        let clamped_layout_w = layout_w.clamp(min_layout_w, max_layout_w);
        if (clamped_layout_w - layout_w).abs() > VIEWPORT_GEOM_EPSILON {
            clamped_by_guard = true;
        }
        layout_w = clamped_layout_w;

        // 3. Resolve initial scale from resolved layout width if omitted.
        let fit_width_scale = (safe_screen_w / layout_w.max(1.0)).clamp(floor_scale, ceil_scale);
        let mut initial_scale = match explicit_initial_scale {
            Some(s) if !env.desktop_site_mode => {
                // If width=device-width AND initial-scale=2.0, CSS Device Adaptation uses
                // max(extend-to-zoom(width), initial-scale) -> layout_w shrinks or stays bounded.
                if matches!(spec.width, ViewportLengthSpec::DeviceWidth) && s > 1.0 {
                    layout_w = (safe_screen_w / s).clamp(min_layout_w, max_layout_w);
                }
                s
            }
            _ => fit_width_scale,
        };

        // Clamp initial_scale into [min_scale, max_scale].
        let bounded_initial = initial_scale.clamp(min_scale, max_scale);
        if (bounded_initial - initial_scale).abs() > VIEWPORT_GEOM_EPSILON {
            clamped_by_guard = true;
            diagnostics.push(ViewportParseDiagnostic {
                kind: ViewportWarningKind::InitialScaleOutsideMinMax,
                key: "initial-scale".to_string(),
                raw_value: format!("{initial_scale}"),
                detail: format!(
                    "initial-scale clamped into [{min_scale}, {max_scale}]"
                ),
            });
            initial_scale = bounded_initial;
        }

        // Prevent layout viewport width from being narrower than scaled screen width
        // when `shrink-to-fit` is not forcing overflow.
        let min_scaled_layout_w = (safe_screen_w / initial_scale.max(HARD_MIN_SCALE))
            .clamp(min_layout_w, max_layout_w);
        if layout_w < min_scaled_layout_w && !env.desktop_site_mode {
            layout_w = min_scaled_layout_w;
        }

        // 4. Resolve height & interactive-widget IME occlusion.
        let interactive_widget = spec
            .interactive_widget
            .unwrap_or(InteractiveWidgetMode::ResizesVisual);
        let ime_px = env.ime.effective_occlusion_px(dvh_total);

        let base_layout_h = match spec.height {
            ViewportLengthSpec::Auto | ViewportLengthSpec::Invalid => {
                let aspect_h = dvh_total * (layout_w / safe_screen_w.max(1.0));
                aspect_h.max(dvh_total)
            }
            other => resolve_explicit_height(other, safe_screen_w, dvh_total),
        };

        let (layout_h, visual_h) = match interactive_widget {
            InteractiveWidgetMode::ResizesVisual => {
                let vh = ((dvh_total - ime_px).max(80.0)) / initial_scale.max(HARD_MIN_SCALE);
                (base_layout_h, vh.min(base_layout_h))
            }
            InteractiveWidgetMode::ResizesContent => {
                let adj_dvh = (dvh_total - ime_px).max(80.0);
                let lh = (base_layout_h - ime_px).max(80.0);
                let vh = (adj_dvh / initial_scale.max(HARD_MIN_SCALE)).min(lh);
                (lh, vh)
            }
            InteractiveWidgetMode::OverlaysContent => {
                let vh = (dvh_total / initial_scale.max(HARD_MIN_SCALE)).min(base_layout_h);
                (base_layout_h, vh)
            }
        };

        let visual_w = (safe_screen_w / initial_scale.max(HARD_MIN_SCALE))
            .min(layout_w)
            .max(1.0);

        let user_scalable = if env.allow_accessibility_zoom_override {
            true
        } else {
            spec.user_scalable.unwrap_or(true)
        };
        if !user_scalable {
            min_scale = initial_scale;
            max_scale = initial_scale;
        }

        let effective_scale = initial_scale;
        let requires_horizontal_shrink = layout_w > safe_screen_w + VIEWPORT_GEOM_EPSILON;

        ResolvedViewportMetrics {
            dip_screen_size: Size::new(safe_screen_w, safe_screen_h),
            layout_viewport_width: layout_w,
            layout_viewport_height: layout_h.clamp(MIN_SAFE_LAYOUT_HEIGHT_PX.min(layout_h), MAX_SAFE_LAYOUT_HEIGHT_PX),
            visual_viewport_width: visual_w,
            visual_viewport_height: visual_h.max(1.0),
            initial_scale,
            min_scale,
            max_scale,
            effective_scale,
            user_scalable,
            viewport_fit: spec.viewport_fit,
            interactive_widget,
            effective_safe_area,
            css_vw_px: layout_w / 100.0,
            css_vh_px: layout_h / 100.0,
            css_svh_px: svh_total / 100.0,
            css_lvh_px: lvh_total / 100.0,
            css_dvh_px: dvh_total / 100.0,
            clamped_by_guard,
            requires_horizontal_shrink,
            diagnostics,
        }
    }
}

fn resolve_explicit_height(
    spec: ViewportLengthSpec,
    device_w: f32,
    device_h: f32,
) -> f32 {
    match spec {
        ViewportLengthSpec::DeviceWidth => device_w,
        ViewportLengthSpec::DeviceHeight | ViewportLengthSpec::Auto | ViewportLengthSpec::Invalid => {
            device_h
        }
        ViewportLengthSpec::Px(px) => px.clamp(MIN_SAFE_LAYOUT_HEIGHT_PX, MAX_SAFE_LAYOUT_HEIGHT_PX),
    }
}

// ============================================================================
// Section 3: DOM Semantic Roles, Offscreen/SR-Only & Overflow Classification
// ============================================================================

/// Semantic HTML tag category relevant to mobile viewport overflow containment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DomTagCategory {
    Html,
    Body,
    ReplacedImage,
    ReplacedVideo,
    ReplacedIframe,
    ReplacedSvg,
    ReplacedCanvasOrEmbed,
    Preformatted,
    CodeInline,
    TableRoot,
    TableSectionOrRow,
    TableCell,
    ButtonControl,
    AnchorLink,
    FormInput,
    TextNode,
    GenericContainer,
}

impl DomTagCategory {
    /// Classifies a lowercase or mixed-case HTML tag name.
    pub fn from_tag(tag: &str) -> Self {
        match tag.to_ascii_lowercase().as_str() {
            "html" => Self::Html,
            "body" => Self::Body,
            "img" | "picture" => Self::ReplacedImage,
            "video" => Self::ReplacedVideo,
            "iframe" => Self::ReplacedIframe,
            "svg" => Self::ReplacedSvg,
            "canvas" | "embed" | "object" => Self::ReplacedCanvasOrEmbed,
            "pre" | "xmp" | "listing" => Self::Preformatted,
            "code" | "kbd" | "samp" | "tt" => Self::CodeInline,
            "table" => Self::TableRoot,
            "thead" | "tbody" | "tfoot" | "tr" | "colgroup" => Self::TableSectionOrRow,
            "td" | "th" => Self::TableCell,
            "button" => Self::ButtonControl,
            "a" => Self::AnchorLink,
            "input" | "select" | "textarea" => Self::FormInput,
            _ => Self::GenericContainer,
        }
    }

    /// True for replaced media / embedded elements that must scale proportionally
    /// inside a mobile viewport when unconstrained.
    #[inline]
    pub const fn is_replaced_media(self) -> bool {
        matches!(
            self,
            Self::ReplacedImage
                | Self::ReplacedVideo
                | Self::ReplacedIframe
                | Self::ReplacedSvg
                | Self::ReplacedCanvasOrEmbed
        )
    }

    /// True for preformatted or monospace code containers.
    #[inline]
    pub const fn is_pre_or_code(self) -> bool {
        matches!(self, Self::Preformatted | Self::CodeInline)
    }

    /// True for interactive inline controls (`<button>`, `<a>`, `<input>`).
    #[inline]
    pub const fn is_inline_control(self) -> bool {
        matches!(
            self,
            Self::ButtonControl | Self::AnchorLink | Self::FormInput
        )
    }
}

/// Cached per-node DOM metadata extracted iteratively without recursion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomSemanticRole {
    pub tag_category: DomTagCategory,
    pub tag_name: Option<String>,
    pub has_sr_only_class: bool,
    pub has_aria_hidden_true: bool,
    pub has_nowrap_attr: bool,
    pub has_explicit_width_attr: bool,
    pub is_skip_link: bool,
}

impl Default for DomSemanticRole {
    fn default() -> Self {
        Self {
            tag_category: DomTagCategory::GenericContainer,
            tag_name: None,
            has_sr_only_class: false,
            has_aria_hidden_true: false,
            has_nowrap_attr: false,
            has_explicit_width_attr: false,
            is_skip_link: false,
        }
    }
}

/// Iterative DOM index mapping `NodeId` to [`DomSemanticRole`] in `O(N)`.
#[derive(Debug, Clone, Default)]
pub struct DomSemanticCache {
    roles: HashMap<NodeId, DomSemanticRole>,
    root_direction_rtl: bool,
}

impl DomSemanticCache {
    /// Builds a [`DomSemanticCache`] iteratively across the full `DomTree`.
    pub fn build(dom: &DomTree, max_nodes: usize) -> Self {
        let mut roles = HashMap::new();
        let mut root_direction_rtl = false;
        let mut stack = vec![dom.root_id()];
        let mut visited = 0usize;

        while let Some(node_id) = stack.pop() {
            visited += 1;
            if visited > max_nodes {
                break;
            }
            match dom.node_type(node_id) {
                Some(NodeType::Element) => {
                    let tag = dom.tag_name(node_id).unwrap_or("");
                    let tag_category = DomTagCategory::from_tag(tag);
                    let class_attr = dom.get_attribute(node_id, "class").unwrap_or("");
                    let has_sr_only_class = class_indicates_sr_only(class_attr);
                    let has_aria_hidden_true = dom
                        .get_attribute(node_id, "aria-hidden")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
                    let has_nowrap_attr = dom.get_attribute(node_id, "nowrap").is_some();
                    let has_explicit_width_attr = dom.get_attribute(node_id, "width").is_some();
                    let is_skip_link = tag_category == DomTagCategory::AnchorLink
                        && (has_sr_only_class || class_indicates_skip_link(class_attr));

                    if matches!(tag_category, DomTagCategory::Html | DomTagCategory::Body)
                        && dom
                            .get_attribute(node_id, "dir")
                            .is_some_and(|d| d.trim().eq_ignore_ascii_case("rtl"))
                    {
                        root_direction_rtl = true;
                    }

                    roles.insert(
                        node_id,
                        DomSemanticRole {
                            tag_category,
                            tag_name: Some(tag.to_ascii_lowercase()),
                            has_sr_only_class,
                            has_aria_hidden_true,
                            has_nowrap_attr,
                            has_explicit_width_attr,
                            is_skip_link,
                        },
                    );
                }
                Some(NodeType::Text) => {
                    roles.insert(
                        node_id,
                        DomSemanticRole {
                            tag_category: DomTagCategory::TextNode,
                            ..DomSemanticRole::default()
                        },
                    );
                }
                _ => {}
            }
            for child in dom.composed_children(node_id).into_iter().rev() {
                stack.push(child);
            }
        }

        Self {
            roles,
            root_direction_rtl,
        }
    }

    /// Returns cached role for `id` if known.
    #[inline]
    pub fn get(&self, id: NodeId) -> Option<&DomSemanticRole> {
        self.roles.get(&id)
    }

    /// True if `html` or `body` declared `dir="rtl"`.
    #[inline]
    pub const fn root_direction_rtl(&self) -> bool {
        self.root_direction_rtl
    }
}

fn class_indicates_sr_only(class_attr: &str) -> bool {
    for cls in class_attr.split_whitespace() {
        let low = cls.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "sr-only"
                | "sr_only"
                | "visually-hidden"
                | "visuallyhidden"
                | "screen-reader-text"
                | "screen-reader-only"
                | "u-visually-hidden"
                | "a11y-hidden"
                | "offscreen"
                | "cdk-visually-hidden"
        ) {
            return true;
        }
    }
    false
}

fn class_indicates_skip_link(class_attr: &str) -> bool {
    for cls in class_attr.split_whitespace() {
        let low = cls.to_ascii_lowercase();
        if low.contains("skip-link") || low.contains("skiplink") || low.contains("skip-to") {
            return true;
        }
    }
    false
}

/// Specific signal indicating a box is an offscreen, `sr-only`, `clip`, or
/// decorative non-scrollable element rather than visible horizontal content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SrOnlySignal {
    /// Computed style explicitly flagged `offscreen_hidden`.
    StyleOffscreenHidden,
    /// Fixed drawer/panel translated offscreen via CSS transform.
    TransformOffscreen,
    /// `clip-path` collapses the painted area (`inset(50%)`, `circle(0)`, etc.).
    CollapsedClipPath,
    /// `1px x 1px` or `<= 2px` box with `overflow: hidden | clip`.
    TinyClippedBox,
    /// Positioned far outside left/right viewport edge without symmetric centering.
    ExtremeNegativeOrOffscreenPosition,
    /// Negative `text-indent` (`<= -500px`) hiding text visually.
    NegativeTextIndent,
    /// Element carries canonical `.sr-only` / `.visually-hidden` class + positioning/clip.
    SrOnlyClassWithHidingStyle,
    /// Zero-opacity or `visibility: hidden` decorative element placed offscreen.
    HiddenDecorativeOffscreen,
}

/// Result of evaluating whether a box is an offscreen / `sr-only` / `clip` decorative node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SrOnlyAssessment {
    pub is_offscreen_decorative: bool,
    pub signals: Vec<SrOnlySignal>,
}

/// Evaluates whether `lbox` is an offscreen decorative, `sr-only`, or `clip` node
/// whose dimensions or child text runs must NOT expand document horizontal scroll bounds.
pub fn assess_offscreen_decorative(
    lbox: &LayoutBox,
    style: Option<&ComputedValues>,
    role: Option<&DomSemanticRole>,
    viewport_w: f32,
) -> SrOnlyAssessment {
    let mut signals = Vec::new();
    let bb = sanitize_rect(lbox.dimensions.border_box());

    if let Some(s) = style {
        if s.offscreen_hidden {
            signals.push(SrOnlySignal::StyleOffscreenHidden);
        }
        if s.transform_offscreen {
            signals.push(SrOnlySignal::TransformOffscreen);
        }
        if let Some(ref clip) = s.clip_path
            && is_collapsed_clip_shape(clip)
        {
            signals.push(SrOnlySignal::CollapsedClipPath);
        }

        // 1px x 1px (or <= 2px) with overflow hidden/clip is classic .sr-only pattern.
        let tiny_dims = bb.width() <= 2.1 && bb.height() <= 2.1;
        let clips = s.overflow_hidden
            || matches!(s.overflow_x, Overflow::Hidden | Overflow::Clip)
            || matches!(s.overflow_y, Overflow::Hidden | Overflow::Clip);
        if tiny_dims && clips && (lbox.position_mode != Position::Static || !lbox.text_runs.is_empty() || !lbox.children.is_empty()) {
            signals.push(SrOnlySignal::TinyClippedBox);
        }

        // Check extreme negative text-indent combined with overflow clipping.
        if matches!(s.text_indent, Length::Px(ti) if ti <= -500.0) && clips {
            signals.push(SrOnlySignal::NegativeTextIndent);
        }

        // Check extreme negative positioning (`left: -9999px` without symmetric `right`).
        let neg_left_style = matches!(s.left, Length::Px(px) if px <= -OFFSCREEN_SENTINEL_PX)
            && matches!(s.right, Length::Auto);
        let neg_margin_style = matches!(s.margin_left, Length::Px(px) if px <= -OFFSCREEN_SENTINEL_PX);
        let far_right_offscreen = lbox.is_out_of_flow()
            && (bb.right() <= -OFFSCREEN_SENTINEL_PX
                || bb.x() >= viewport_w + OFFSCREEN_SENTINEL_PX * 2.0);
        if neg_left_style || neg_margin_style || far_right_offscreen {
            signals.push(SrOnlySignal::ExtremeNegativeOrOffscreenPosition);
        }

        if role.is_some_and(|r| r.has_sr_only_class)
            && (clips || lbox.position_mode != Position::Static || tiny_dims)
        {
            signals.push(SrOnlySignal::SrOnlyClassWithHidingStyle);
        }

        if (s.visibility_hidden || s.opacity <= 0.001)
            && (bb.right() <= 0.0 || bb.x() >= viewport_w + 16.0 || lbox.is_out_of_flow())
        {
            signals.push(SrOnlySignal::HiddenDecorativeOffscreen);
        }
    } else if role.is_some_and(|r| r.has_sr_only_class)
        && (bb.width() <= 2.1 || bb.right() <= -100.0)
    {
        signals.push(SrOnlySignal::SrOnlyClassWithHidingStyle);
    }

    // Even when `style` is absent (e.g. direct LayoutBox unit construction), detect
    // explicitly out-of-flow elements placed far offscreen left (`right <= -300px`).
    if signals.is_empty()
        && lbox.is_out_of_flow()
        && bb.right() <= -OFFSCREEN_SENTINEL_PX
    {
        signals.push(SrOnlySignal::ExtremeNegativeOrOffscreenPosition);
    }

    SrOnlyAssessment {
        is_offscreen_decorative: !signals.is_empty(),
        signals,
    }
}

fn is_collapsed_clip_shape(shape: &ClipShape) -> bool {
    match shape {
        ClipShape::Inset {
            top,
            right,
            bottom,
            left,
            ..
        } => {
            let pct50 = |l: &Length| matches!(l, Length::Percent(p) if *p >= 49.5);
            (pct50(top) && pct50(bottom)) || (pct50(left) && pct50(right))
        }
        ClipShape::Circle { r, .. } => matches!(r, Length::Px(px) if *px <= 0.5),
        ClipShape::Ellipse { rx, ry, .. } => {
            matches!(rx, Length::Px(px) if *px <= 0.5)
                || matches!(ry, Length::Px(px) if *px <= 0.5)
        }
        ClipShape::Polygon(pts) => {
            pts.len() <= 2
                || pts
                    .iter()
                    .all(|(x, y)| matches!((x, y), (Length::Px(a), Length::Px(b)) if *a <= 1.0 && *b <= 1.0))
        }
    }
}

/// Primary classification of how a `LayoutBox` behaves relative to mobile screen boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoxOverflowClass {
    /// Box fits cleanly inside mobile viewport / container bounds.
    Contained,
    /// Box exceeds boundary only by rounding/anti-aliasing bleed (`<= bleed_tolerance_px`).
    SubpixelBleed,
    /// Explicit inner horizontal scroll container (`overflow-x: auto | scroll`) whose
    /// contents are intentionally horizontally scrollable inside its clamped frame.
    ExplicitInnerScroller,
    /// Container with `overflow-x: hidden | clip` or `contain: paint` that clips overflow.
    ClippedContainer,
    /// Offscreen `sr-only`, `clip`, or decorative node excluded from document scroll extent.
    OffscreenDecorative,
    /// `100vw` (or full-width) combined with padding/border/margin under `content-box`
    /// pushing border/margin box beyond viewport width.
    ViewportUnitPaddingBloat,
    /// Unconstrained replaced media (`<img>`, `<video>`, `<iframe>`, `<svg>`, `<canvas>`)
    /// exceeding container/viewport width.
    UnconstrainedReplaced,
    /// Wide `<pre>` / `<code>` / preformatted text block overflowing horizontally.
    WidePreformattedCode,
    /// Non-wrapping `<button>`, `<a>`, `<input>`, or `white-space: nowrap` inline control.
    NonWrappingInlineControl,
    /// Wide `<table>` / `display: table` overflowing viewport width.
    WideTableOverflow,
    /// Unwrapped `display: flex | inline-flex` row overflowing horizontally.
    UnwrappedFlexRow,
    /// Wide `display: grid | inline-grid` with fixed tracks exceeding viewport width.
    WideGridTrackOverflow,
    /// Box shifted negatively past the LTR left boundary (`x < 0`) or RTL right boundary.
    NegativeOriginShift,
    /// Any other box or text run exceeding mobile screen horizontal bounds.
    GenericHorizontalBlowout,
}

impl BoxOverflowClass {
    /// True when this class represents an actionable horizontal overflow that should
    /// be clamped, wrapped, or contained inside the mobile viewport.
    #[inline]
    pub const fn requires_containment(self) -> bool {
        !matches!(
            self,
            Self::Contained | Self::ClippedContainer | Self::OffscreenDecorative
        )
    }

    /// True when the box represents an intentional horizontal scroll container whose
    /// inner scroll extent must be preserved.
    #[inline]
    pub const fn is_inner_scroller(self) -> bool {
        matches!(self, Self::ExplicitInnerScroller)
    }
}

/// Per-class counter histogram reported in [`ContainmentReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverflowClassHistogram {
    pub contained: usize,
    pub subpixel_bleed: usize,
    pub explicit_inner_scroller: usize,
    pub clipped_container: usize,
    pub offscreen_decorative: usize,
    pub viewport_unit_padding_bloat: usize,
    pub unconstrained_replaced: usize,
    pub wide_preformatted_code: usize,
    pub non_wrapping_inline_control: usize,
    pub wide_table_overflow: usize,
    pub unwrapped_flex_row: usize,
    pub wide_grid_track_overflow: usize,
    pub negative_origin_shift: usize,
    pub generic_horizontal_blowout: usize,
}

impl OverflowClassHistogram {
    /// Increments the counter corresponding to `class`.
    pub fn record(&mut self, class: BoxOverflowClass) {
        match class {
            BoxOverflowClass::Contained => self.contained += 1,
            BoxOverflowClass::SubpixelBleed => self.subpixel_bleed += 1,
            BoxOverflowClass::ExplicitInnerScroller => self.explicit_inner_scroller += 1,
            BoxOverflowClass::ClippedContainer => self.clipped_container += 1,
            BoxOverflowClass::OffscreenDecorative => self.offscreen_decorative += 1,
            BoxOverflowClass::ViewportUnitPaddingBloat => self.viewport_unit_padding_bloat += 1,
            BoxOverflowClass::UnconstrainedReplaced => self.unconstrained_replaced += 1,
            BoxOverflowClass::WidePreformattedCode => self.wide_preformatted_code += 1,
            BoxOverflowClass::NonWrappingInlineControl => self.non_wrapping_inline_control += 1,
            BoxOverflowClass::WideTableOverflow => self.wide_table_overflow += 1,
            BoxOverflowClass::UnwrappedFlexRow => self.unwrapped_flex_row += 1,
            BoxOverflowClass::WideGridTrackOverflow => self.wide_grid_track_overflow += 1,
            BoxOverflowClass::NegativeOriginShift => self.negative_origin_shift += 1,
            BoxOverflowClass::GenericHorizontalBlowout => self.generic_horizontal_blowout += 1,
        }
    }

    /// Total number of boxes showing any form of horizontal overflow (excluding
    /// `Contained`, `ClippedContainer`, and `OffscreenDecorative`).
    pub const fn total_overflow_boxes(&self) -> usize {
        self.subpixel_bleed
            + self.viewport_unit_padding_bloat
            + self.unconstrained_replaced
            + self.wide_preformatted_code
            + self.non_wrapping_inline_control
            + self.wide_table_overflow
            + self.unwrapped_flex_row
            + self.wide_grid_track_overflow
            + self.negative_origin_shift
            + self.generic_horizontal_blowout
    }
}

/// Tracks active ancestor clipping, scrolling, available width, and direction during
/// iterative preorder containment traversal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainmentContext {
    pub allowed_left: f32,
    pub allowed_right: f32,
    pub clipped_by_ancestor: bool,
    pub inside_inner_scroller: bool,
    pub inside_offscreen_decorative: bool,
    pub direction: Direction,
    pub depth: usize,
}

impl ContainmentContext {
    /// Creates the root viewport containment context.
    pub fn root(viewport_w: f32, direction: Direction) -> Self {
        Self {
            allowed_left: 0.0,
            allowed_right: viewport_w.max(1.0),
            clipped_by_ancestor: false,
            inside_inner_scroller: false,
            inside_offscreen_decorative: false,
            direction,
            depth: 0,
        }
    }

    /// Available horizontal span inside this context.
    #[inline]
    pub fn available_width(&self) -> f32 {
        (self.allowed_right - self.allowed_left).max(0.0)
    }
}

/// Checks if computed style defines `overflow-x: auto | scroll`.
#[inline]
pub fn is_explicit_horizontal_scroller_style(style: &ComputedValues) -> bool {
    let (used_x, _) = style.used_overflow();
    used_x.user_scrollable() || style.overflow_x_scroll
}

/// Checks if computed style clips overflowing descendants on X (`hidden`, `clip`, or `contain: paint`).
#[inline]
pub fn is_horizontal_clip_style(style: &ComputedValues) -> bool {
    let (used_x, _) = style.used_overflow();
    matches!(used_x, Overflow::Hidden | Overflow::Clip)
        || style.contain_paint
        || (style.overflow_hidden && !is_explicit_horizontal_scroller_style(style))
}

/// Checks whether a style's `width` was authored at or above 100% / 100vw (`>= 0.99 * viewport_w`)
/// and combined with horizontal padding or borders that push the border box past `viewport_w`.
pub fn is_viewport_unit_padding_bloat(
    lbox: &LayoutBox,
    style: Option<&ComputedValues>,
    viewport_w: f32,
) -> bool {
    let Some(s) = style else {
        return false;
    };
    let bb = sanitize_rect(lbox.dimensions.border_box());
    let horiz_chrome = lbox.dimensions.padding.left
        + lbox.dimensions.padding.right
        + lbox.dimensions.border.left
        + lbox.dimensions.border.right;
    if horiz_chrome <= 0.5 || bb.width() <= viewport_w + 0.5 {
        return false;
    }

    let width_fills_vp = match s.width {
        Length::Px(w) => (w - viewport_w).abs() <= 2.0 || w >= viewport_w - 0.5,
        Length::Percent(p) => p >= 99.5,
        Length::Calc(c) => c.resolve(viewport_w) >= viewport_w - 0.5,
        Length::Auto => false,
    };
    width_fills_vp && !s.box_sizing_border_box
}

/// Classifies a single `LayoutBox` under the current [`ContainmentContext`].
pub fn classify_layout_box(
    lbox: &LayoutBox,
    style: Option<&ComputedValues>,
    role: Option<&DomSemanticRole>,
    ctx: &ContainmentContext,
    viewport_w: f32,
    bleed_tolerance_px: f32,
) -> BoxOverflowClass {
    let is_root = role.is_some_and(|r| {
        matches!(r.tag_category, DomTagCategory::Html | DomTagCategory::Body)
    }) || ctx.depth == 0;

    // 1. Offscreen / sr-only / clip decorative nodes never count as document overflow.
    if ctx.inside_offscreen_decorative
        || (!is_root && assess_offscreen_decorative(lbox, style, role, viewport_w).is_offscreen_decorative)
    {
        return BoxOverflowClass::OffscreenDecorative;
    }

    let snap = BoxGeometrySnapshot::capture(lbox);
    let vis = snap.effective_visual_bounds;

    // 2. Explicit horizontal scroll container (`overflow-x: auto | scroll`) below root.
    if !is_root && style.is_some_and(is_explicit_horizontal_scroller_style) {
        return BoxOverflowClass::ExplicitInnerScroller;
    }

    // 3. Root or non-root `overflow-x: hidden | clip` container (if its own frame fits, or
    // even if it clips descendants). If the container's own border box exceeds viewport_w,
    // it still needs frame clamping unless it's clipped by an ancestor.
    let self_clips = style.is_some_and(is_horizontal_clip_style);

    let left_over = (ctx.allowed_left - vis.x()).max(0.0);
    let right_over = (vis.right() - ctx.allowed_right).max(0.0);
    let max_over = left_over.max(right_over);

    // A flex row or grid container with `width: auto` may fit inside the viewport
    // while its unwrapped children overflow past `allowed_right` / `allowed_left`.
    let child_overflow_present = !self_clips
        && !ctx.inside_inner_scroller
        && !ctx.clipped_by_ancestor
        && lbox.children.iter().any(|c| {
            !c.is_out_of_flow() && {
                let cbb = sanitize_rect(c.dimensions.border_box());
                cbb.right() > ctx.allowed_right + bleed_tolerance_px
                    || (cbb.x() < ctx.allowed_left - bleed_tolerance_px
                        && (lbox.children.len() > 1
                            || cbb.width() > ctx.available_width() + bleed_tolerance_px))
            }
        });

    if child_overflow_present {
        if matches!(lbox.display_mode, Display::Flex | Display::InlineFlex)
            && style.is_some_and(|s| !s.flex_direction_column && !s.is_grid)
        {
            return BoxOverflowClass::UnwrappedFlexRow;
        }
        if matches!(lbox.display_mode, Display::Grid | Display::InlineGrid)
            || style.is_some_and(|s| s.is_grid)
        {
            return BoxOverflowClass::WideGridTrackOverflow;
        }
    }

    if max_over <= VIEWPORT_GEOM_EPSILON {
        if self_clips {
            return BoxOverflowClass::ClippedContainer;
        }
        return BoxOverflowClass::Contained;
    }

    // Inside an explicit inner scroller, children are expected to extend horizontally.
    if ctx.inside_inner_scroller || ctx.clipped_by_ancestor {
        return if self_clips {
            BoxOverflowClass::ClippedContainer
        } else {
            BoxOverflowClass::Contained
        };
    }

    // 4. Tiny subpixel rounding bleed (`<= bleed_tolerance_px`).
    if max_over <= bleed_tolerance_px {
        return BoxOverflowClass::SubpixelBleed;
    }

    // 5. `100vw` / 100% + padding/border bloat under `content-box`.
    if is_viewport_unit_padding_bloat(lbox, style, viewport_w) {
        return BoxOverflowClass::ViewportUnitPaddingBloat;
    }

    // 6. Replaced media (`<img>`, `<video>`, `<iframe>`, `<svg>`, `<canvas>`).
    let is_replaced_tag = role.is_some_and(|r| r.tag_category.is_replaced_media());
    if lbox.is_replaced() || is_replaced_tag {
        return BoxOverflowClass::UnconstrainedReplaced;
    }

    // 7. Wide `<pre>` / `<code>` / preformatted blocks.
    let is_pre = role.is_some_and(|r| r.tag_category.is_pre_or_code())
        || style.is_some_and(|s| matches!(s.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap));
    if is_pre {
        return BoxOverflowClass::WidePreformattedCode;
    }

    // 8. Tables (`<table>` or `Display::Table`).
    if lbox.display_mode == Display::Table
        || role.is_some_and(|r| r.tag_category == DomTagCategory::TableRoot)
    {
        return BoxOverflowClass::WideTableOverflow;
    }

    // 9. Non-wrapping `<button>` / `<a>` / `<input>` / `white-space: nowrap`.
    let is_nowrap = style.is_some_and(|s| s.white_space == WhiteSpace::Nowrap)
        || role.is_some_and(|r| r.has_nowrap_attr || r.tag_category.is_inline_control());
    if is_nowrap {
        return BoxOverflowClass::NonWrappingInlineControl;
    }

    // 10. Unwrapped flex row (`display: flex | inline-flex` in row direction).
    if matches!(lbox.display_mode, Display::Flex | Display::InlineFlex)
        && style.is_some_and(|s| !s.flex_direction_column && !s.is_grid)
    {
        return BoxOverflowClass::UnwrappedFlexRow;
    }

    // 11. Wide grid container.
    if matches!(lbox.display_mode, Display::Grid | Display::InlineGrid)
        || style.is_some_and(|s| s.is_grid)
    {
        return BoxOverflowClass::WideGridTrackOverflow;
    }

    // 12. Negative origin shift (LTR `x < allowed_left`, or RTL positive right bleed).
    if (ctx.direction == Direction::Ltr && left_over > bleed_tolerance_px)
        || (ctx.direction == Direction::Rtl && right_over > bleed_tolerance_px)
    {
        return BoxOverflowClass::NegativeOriginShift;
    }

    if self_clips && !is_root && max_over <= viewport_w * 0.01 {
        return BoxOverflowClass::ClippedContainer;
    }

    BoxOverflowClass::GenericHorizontalBlowout
}

// ============================================================================
// Section 4: Mobile Viewport Containment Configuration & Report Structures
// ============================================================================

/// Configuration governing [`MobileViewportGuard`] boundary enforcement and reflow.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportContainmentConfig {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub bleed_tolerance_px: f32,
    pub direction: Direction,
    pub clamp_replaced_elements: bool,
    pub contain_wide_tables: bool,
    pub contain_pre_code: bool,
    pub wrap_non_wrapping_controls: bool,
    pub fix_100vw_padding_bloat: bool,
    pub unwrap_flex_rows_on_overflow: bool,
    pub clamp_wide_grids: bool,
    pub ignore_offscreen_decorative_in_doc_extent: bool,
    pub preserve_explicit_inner_scrollers: bool,
    pub enforce_root_overflow_clip: bool,
    pub clamp_negative_origin_shifts: bool,
    pub min_readable_content_width_px: f32,
    pub max_traversal_nodes: usize,
}

impl Default for ViewportContainmentConfig {
    fn default() -> Self {
        Self {
            viewport_width: 390.0,
            viewport_height: 844.0,
            bleed_tolerance_px: DEFAULT_BLEED_TOLERANCE_PX,
            direction: Direction::Ltr,
            clamp_replaced_elements: true,
            contain_wide_tables: true,
            contain_pre_code: true,
            wrap_non_wrapping_controls: true,
            fix_100vw_padding_bloat: true,
            unwrap_flex_rows_on_overflow: true,
            clamp_wide_grids: true,
            ignore_offscreen_decorative_in_doc_extent: true,
            preserve_explicit_inner_scrollers: true,
            enforce_root_overflow_clip: true,
            clamp_negative_origin_shifts: true,
            min_readable_content_width_px: DEFAULT_MIN_READABLE_CONTENT_WIDTH_PX,
            max_traversal_nodes: DEFAULT_MAX_TRAVERSAL_NODES,
        }
    }
}

impl ViewportContainmentConfig {
    /// Creates a config tailored to a specific mobile viewport `(width, height)`.
    pub fn for_viewport(width: f32, height: f32) -> Self {
        Self {
            viewport_width: sanitize_nonneg_f32(width, 390.0).max(1.0),
            viewport_height: sanitize_nonneg_f32(height, 844.0).max(1.0),
            ..Self::default()
        }
    }

    /// Creates a config directly from [`ResolvedViewportMetrics`].
    pub fn from_resolved_metrics(metrics: &ResolvedViewportMetrics) -> Self {
        Self::for_viewport(metrics.layout_viewport_width, metrics.layout_viewport_height)
    }
}

/// Specific remediation action applied to a box during mobile containment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainmentAction {
    None,
    SnappedSubpixelBleed,
    ClampedWidthAndAspectRatio,
    ConvertedToBorderBoxFit,
    ShiftedIntoViewportBounds,
    WrappedInlineOrTextRuns,
    ContainedInnerScrollerFrame,
    ReflowedFlexOrGridRow,
    TableScrollContained,
    ExcludedOffscreenDecorative,
    ClampedGenericBoxWidth,
}

/// Per-box audit and remediation record captured during mobile containment.
#[derive(Debug, Clone, PartialEq)]
pub struct ClampedBoxRecord {
    pub box_index: usize,
    pub node_id: Option<NodeId>,
    pub tag_name: Option<String>,
    pub class: BoxOverflowClass,
    pub original_border_box: Rect,
    pub clamped_border_box: Rect,
    pub original_scroll_width: f32,
    pub preserved_inner_scroll: bool,
    pub action_taken: ContainmentAction,
    pub overflow_px_before: f32,
    pub overflow_px_after: f32,
}

/// Descriptor for an intentional horizontal or bidirectional inner scroll container
/// (`overflow-x: auto | scroll` or contained `<pre>` / `<table>`).
#[derive(Debug, Clone, PartialEq)]
pub struct InnerScrollerDescriptor {
    pub box_index: usize,
    pub node_id: Option<NodeId>,
    pub tag_name: Option<String>,
    /// Outer clamped scrollport frame on screen.
    pub viewport_frame: Rect,
    /// Full internal scrollable width of children inside this container.
    pub content_scroll_width: f32,
    /// Full internal scrollable height of children inside this container.
    pub content_scroll_height: f32,
    /// Maximum positive horizontal scroll offset (LTR, `>= 0.0`).
    pub max_scroll_x: f32,
    /// Minimum negative horizontal scroll offset (RTL, `<= 0.0`).
    pub min_scroll_x: f32,
    /// Maximum vertical scroll offset (`>= 0.0`).
    pub max_scroll_y: f32,
    pub direction: Direction,
    pub allows_x_scroll: bool,
    pub allows_y_scroll: bool,
}

/// Final measured and bounded document extent produced by [`MobileViewportGuard`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainedExtent {
    /// Final document width (`<= viewport_w` when contained or snapped).
    pub doc_w: f32,
    /// Final document height (`>= viewport_h` or content height).
    pub doc_h: f32,
    /// Maximum LTR horizontal scroll offset (`0.0` when page does not overflow horizontally).
    pub max_scroll_x: f32,
    /// Minimum RTL horizontal scroll offset (`0.0` when page does not overflow horizontally; `<= 0.0`).
    pub min_scroll_x: f32,
    /// Maximum vertical scroll offset (`(doc_h - viewport_h).max(0.0)`).
    pub max_scroll_y: f32,
    /// Number of boxes modified/clamped during containment.
    pub clamped_boxes: usize,
    /// Raw right-most extent before bleed snapping.
    pub raw_uncontained_right: f32,
    /// Raw left-most extent before bleed snapping.
    pub raw_uncontained_left: f32,
    /// Amount of subpixel bleed snapped to zero (if any).
    pub snapped_bleed_px: f32,
    /// Active document writing direction.
    pub direction: Direction,
}

impl ContainedExtent {
    /// True when horizontal scrolling at the root document level is locked (`max_scroll_x == 0 && min_scroll_x == 0`).
    #[inline]
    pub fn is_horizontally_locked(&self) -> bool {
        self.max_scroll_x <= 0.0 && self.min_scroll_x >= 0.0
    }
}

/// Complete containment diagnostics, inner scrollers, and extent returned by [`MobileViewportGuard`].
#[derive(Debug, Clone, PartialEq)]
pub struct ContainmentReport {
    pub extent: ContainedExtent,
    pub total_boxes_visited: usize,
    pub max_depth_reached: usize,
    pub offscreen_decorative_ignored: usize,
    pub inner_scrollers: Vec<InnerScrollerDescriptor>,
    pub records: Vec<ClampedBoxRecord>,
    pub class_histogram: OverflowClassHistogram,
    pub horizontal_locked_to_viewport: bool,
    pub summary_diagnostics: Vec<String>,
}

// ============================================================================
// Iterative Layout Tree Helpers (Zero Recursion — Safe for 50,000+ Deep Trees)
// ============================================================================

/// Iteratively translates `root` and its descendants by `(dx, dy)` using an
/// explicit heap stack (never recurses on the call stack).
pub fn shift_box_subtree_iterative(
    root: &mut LayoutBox,
    dx: f32,
    dy: f32,
    include_fixed: bool,
) {
    let sdx = sanitize_finite_f32(dx, 0.0);
    let sdy = sanitize_finite_f32(dy, 0.0);
    if sdx == 0.0 && sdy == 0.0 {
        return;
    }

    let mut stack: Vec<&mut LayoutBox> = vec![root];
    while let Some(node) = stack.pop() {
        node.dimensions.content.origin.x += sdx;
        node.dimensions.content.origin.y += sdy;
        for run in &mut node.text_runs {
            run.rect.origin.x += sdx;
            run.rect.origin.y += sdy;
        }
        for child in node.children.iter_mut().rev() {
            if include_fixed || child.position_mode != Position::Fixed {
                stack.push(child);
            }
        }
    }
}

/// Iteratively drops a deeply nested `LayoutBox` tree so `Drop::drop` never
/// overflows the OS thread stack on 5,000–50,000 deep chains.
pub fn dismantle_layout_tree_iterative(root: LayoutBox) {
    let mut stack = vec![root];
    while let Some(mut node) = stack.pop() {
        while let Some(child) = node.children.pop() {
            stack.push(child);
        }
    }
}

/// Iteratively measures the horizontal & vertical scrollable overflow bounds
/// inside a single box `container` without mutating it, stopping at nested
/// clipping/scroll containers.
pub fn measure_box_internal_scroll_bounds(
    container: &LayoutBox,
    style_tree: &StyleTree,
    dom_cache: &DomSemanticCache,
    viewport_w: f32,
) -> (f32, f32, f32, f32) {
    let pad_box = sanitize_rect(container.dimensions.padding_box());
    let mut min_x = f64::from(pad_box.x());
    let mut max_right = f64::from(pad_box.right());
    let mut max_bottom = f64::from(pad_box.bottom());
    let mut min_y = f64::from(pad_box.y());

    for run in &container.text_runs {
        let r = sanitize_rect(run.rect);
        if r.width() > 0.0 || r.height() > 0.0 {
            min_x = min_x.min(f64::from(r.x()));
            max_right = max_right.max(f64::from(r.right()));
            min_y = min_y.min(f64::from(r.y()));
            max_bottom = max_bottom.max(f64::from(r.bottom()));
        }
    }

    let mut stack: Vec<&LayoutBox> = container.children.iter().rev().collect();
    while let Some(child) = stack.pop() {
        if child.position_mode == Position::Fixed {
            continue;
        }
        let c_style = child.effective_style(style_tree);
        let c_role = child.node_id().and_then(|id| dom_cache.get(id));
        if assess_offscreen_decorative(child, c_style, c_role, viewport_w).is_offscreen_decorative {
            continue;
        }
        let bb = sanitize_rect(child.dimensions.border_box());
        if bb.width() > 0.0 || bb.height() > 0.0 {
            min_x = min_x.min(f64::from(bb.x()));
            max_right = max_right.max(f64::from(bb.right()));
            min_y = min_y.min(f64::from(bb.y()));
            max_bottom = max_bottom.max(f64::from(bb.bottom()));
        }
        for run in &child.text_runs {
            let r = sanitize_rect(run.rect);
            if r.width() > 0.0 || r.height() > 0.0 {
                min_x = min_x.min(f64::from(r.x()));
                max_right = max_right.max(f64::from(r.right()));
                min_y = min_y.min(f64::from(r.y()));
                max_bottom = max_bottom.max(f64::from(r.bottom()));
            }
        }
        let child_clips = c_style.is_some_and(|s| {
            is_horizontal_clip_style(s) || is_explicit_horizontal_scroller_style(s)
        });
        if !child_clips {
            for gc in child.children.iter().rev() {
                stack.push(gc);
            }
        }
    }

    (
        f64_to_safe_f32(min_x),
        f64_to_safe_f32(max_right),
        f64_to_safe_f32(min_y),
        f64_to_safe_f32(max_bottom),
    )
}

// ============================================================================
// Section 4B: MobileViewportGuard — Iterative Containment & Reflow Engine
// ============================================================================

/// Iterative stack frame used during zero-recursion preorder + postorder
/// mobile containment traversal on `&mut LayoutBox`.
struct ContainmentFrame {
    node: LayoutBox,
    remaining_children: std::vec::IntoIter<LayoutBox>,
    processed_children: Vec<LayoutBox>,
    self_ctx: ContainmentContext,
    child_ctx: ContainmentContext,
    height_delta_from_self: f32,
    child_height_expanded: bool,
}

/// Mobile Viewport Boundary & Horizontal Overflow Containment Guard.
///
/// Audits and enforces mobile screen boundaries across real [`LayoutBox`],
/// [`StyleTree`], and [`DomTree`] trees using purely iterative (stack-safe)
/// traversals.
#[derive(Debug, Clone)]
pub struct MobileViewportGuard {
    config: ViewportContainmentConfig,
}

impl Default for MobileViewportGuard {
    fn default() -> Self {
        Self::new(ViewportContainmentConfig::default())
    }
}

impl MobileViewportGuard {
    /// Creates a new [`MobileViewportGuard`] with the given configuration.
    pub fn new(config: ViewportContainmentConfig) -> Self {
        Self { config }
    }

    /// Creates a guard configured for `(viewport_width, viewport_height)`.
    pub fn for_viewport(viewport_width: f32, viewport_height: f32) -> Self {
        Self::new(ViewportContainmentConfig::for_viewport(
            viewport_width,
            viewport_height,
        ))
    }

    /// Returns a reference to the active containment configuration.
    #[inline]
    pub const fn config(&self) -> &ViewportContainmentConfig {
        &self.config
    }

    /// Updates the guard configuration.
    pub fn set_config(&mut self, config: ViewportContainmentConfig) {
        self.config = config;
    }

    /// Audits the layout tree without mutating any boxes, returning classified
    /// overflow diagnostics, detected inner scrollers, and uncontained extent.
    pub fn analyze(
        &self,
        dom: &DomTree,
        style_tree: &StyleTree,
        layout_root: &LayoutBox,
    ) -> Result<ContainmentReport, MobileViewportError> {
        let viewport_w = self.validated_viewport_width()?;
        let viewport_h = self.validated_viewport_height()?;
        let dom_cache = DomSemanticCache::build(dom, self.config.max_traversal_nodes);
        let effective_dir = self.resolve_root_direction(layout_root, style_tree, &dom_cache);

        let mut histogram = OverflowClassHistogram::default();
        let mut records = Vec::new();
        let mut inner_scrollers = Vec::new();
        let mut summary_diagnostics = Vec::new();
        let mut offscreen_decorative_ignored = 0usize;
        let mut total_boxes_visited = 0usize;
        let mut max_depth_reached = 0usize;

        let root_ctx = ContainmentContext::root(viewport_w, effective_dir);
        let mut stack: Vec<(&LayoutBox, ContainmentContext)> = vec![(layout_root, root_ctx)];

        while let Some((node, ctx)) = stack.pop() {
            if total_boxes_visited >= self.config.max_traversal_nodes {
                return Err(MobileViewportError::TraversalLimitExceeded {
                    visited: total_boxes_visited,
                    limit: self.config.max_traversal_nodes,
                });
            }
            let box_index = total_boxes_visited;
            total_boxes_visited += 1;
            max_depth_reached = max_depth_reached.max(ctx.depth);

            let style = node.effective_style(style_tree);
            let role = node.node_id().and_then(|id| dom_cache.get(id));
            let class = classify_layout_box(
                node,
                style,
                role,
                &ctx,
                viewport_w,
                self.config.bleed_tolerance_px,
            );
            histogram.record(class);

            if class == BoxOverflowClass::OffscreenDecorative {
                offscreen_decorative_ignored += 1;
            }

            let snap = BoxGeometrySnapshot::capture(node);
            let left_over = (ctx.allowed_left - snap.effective_visual_bounds.x()).max(0.0);
            let right_over = (snap.effective_visual_bounds.right() - ctx.allowed_right).max(0.0);
            let overflow_px = left_over.max(right_over);

            if class == BoxOverflowClass::ExplicitInnerScroller {
                let desc = build_inner_scroller_descriptor(
                    node,
                    box_index,
                    style_tree,
                    &dom_cache,
                    role,
                    &ctx,
                    viewport_w,
                );
                inner_scrollers.push(desc);
            } else if class.requires_containment() && overflow_px > VIEWPORT_GEOM_EPSILON {
                records.push(ClampedBoxRecord {
                    box_index,
                    node_id: node.node_id(),
                    tag_name: role.and_then(|r| r.tag_name.clone()),
                    class,
                    original_border_box: snap.border_box,
                    clamped_border_box: snap.border_box,
                    original_scroll_width: snap.effective_visual_bounds.width(),
                    preserved_inner_scroll: false,
                    action_taken: ContainmentAction::None,
                    overflow_px_before: overflow_px,
                    overflow_px_after: overflow_px,
                });
            }

            let child_ctx = derive_child_context(node, style, role, class, &ctx, viewport_w);
            for child in node.children.iter().rev() {
                stack.push((child, child_ctx));
            }
        }

        let extent = measure_document_extent_iterative(
            layout_root,
            style_tree,
            &dom_cache,
            viewport_w,
            viewport_h,
            self.config.bleed_tolerance_px,
            self.config.enforce_root_overflow_clip,
            self.config.ignore_offscreen_decorative_in_doc_extent,
            effective_dir,
            0,
        );

        let horizontal_locked_to_viewport = extent.is_horizontally_locked();
        if !records.is_empty() {
            summary_diagnostics.push(format!(
                "audit detected {} overflowing boxes prior to containment",
                records.len()
            ));
        }

        Ok(ContainmentReport {
            extent,
            total_boxes_visited,
            max_depth_reached,
            offscreen_decorative_ignored,
            inner_scrollers,
            records,
            class_histogram: histogram,
            horizontal_locked_to_viewport,
            summary_diagnostics,
        })
    }

    /// Enforces mobile screen boundaries across `layout_root` in-place (using
    /// iterative preorder + postorder passes), preserving explicit `overflow-x: auto|scroll`
    /// inner scrollers, excluding `sr-only`/offscreen decorative elements, and returning
    /// the final [`ContainmentReport`] with bounded [`ContainedExtent`].
    pub fn enforce_and_measure(
        &self,
        dom: &DomTree,
        style_tree: &StyleTree,
        layout_root: &mut LayoutBox,
    ) -> Result<ContainmentReport, MobileViewportError> {
        let viewport_w = self.validated_viewport_width()?;
        let viewport_h = self.validated_viewport_height()?;
        let dom_cache = DomSemanticCache::build(dom, self.config.max_traversal_nodes);
        let effective_dir = self.resolve_root_direction(layout_root, style_tree, &dom_cache);

        let mut histogram = OverflowClassHistogram::default();
        let mut records = Vec::new();
        let mut inner_scrollers = Vec::new();
        let mut summary_diagnostics = Vec::new();
        let mut offscreen_decorative_ignored = 0usize;
        let mut total_boxes_visited = 0usize;
        let mut max_depth_reached = 0usize;
        let mut clamped_boxes = 0usize;

        let root_ctx = ContainmentContext::root(viewport_w, effective_dir);
        let mut root_owned = std::mem::replace(layout_root, LayoutBox::new(BoxType::AnonymousBlock));

        // Pre-process root box before pushing onto iterative post-order stack.
        let root_frame = self.prepare_frame(
            &mut root_owned,
            0,
            root_ctx,
            style_tree,
            &dom_cache,
            viewport_w,
            &mut histogram,
            &mut records,
            &mut inner_scrollers,
            &mut offscreen_decorative_ignored,
            &mut clamped_boxes,
        );
        total_boxes_visited += 1;

        let mut stack: Vec<ContainmentFrame> = vec![root_frame];

        while let Some(top) = stack.last_mut() {
            if let Some(mut child) = top.remaining_children.next() {
                if total_boxes_visited >= self.config.max_traversal_nodes {
                    // Restore tree cleanly before returning error.
                    top.processed_children.push(child);
                    top.processed_children.extend(top.remaining_children.by_ref());
                    let mut restored = restore_iterative_stack(stack);
                    std::mem::swap(layout_root, &mut restored);
                    return Err(MobileViewportError::TraversalLimitExceeded {
                        visited: total_boxes_visited,
                        limit: self.config.max_traversal_nodes,
                    });
                }
                let child_index = total_boxes_visited;
                total_boxes_visited += 1;
                max_depth_reached = max_depth_reached.max(top.child_ctx.depth);

                let frame = self.prepare_frame(
                    &mut child,
                    child_index,
                    top.child_ctx,
                    style_tree,
                    &dom_cache,
                    viewport_w,
                    &mut histogram,
                    &mut records,
                    &mut inner_scrollers,
                    &mut offscreen_decorative_ignored,
                    &mut clamped_boxes,
                );
                stack.push(frame);
            } else {
                let mut finished = stack.pop().unwrap_or_else(|| unreachable!());
                finished.node.children = finished.processed_children;
                let grew_here = self.reconcile_postorder(
                    &mut finished.node,
                    &finished.self_ctx,
                    finished.height_delta_from_self,
                    finished.child_height_expanded,
                    style_tree,
                    &dom_cache,
                );

                if let Some(parent) = stack.last_mut() {
                    if grew_here || finished.height_delta_from_self > VIEWPORT_GEOM_EPSILON {
                        parent.child_height_expanded = true;
                    }
                    parent.processed_children.push(finished.node);
                } else {
                    *layout_root = finished.node;
                    break;
                }
            }
        }

        // Enforce root html/body containment so root viewport frames match screen width
        // when `overflow-x` clips or when all in-flow boxes are contained.
        self.clamp_root_shell_boxes(layout_root, style_tree, &dom_cache, viewport_w);

        let extent = measure_document_extent_iterative(
            layout_root,
            style_tree,
            &dom_cache,
            viewport_w,
            viewport_h,
            self.config.bleed_tolerance_px,
            self.config.enforce_root_overflow_clip,
            self.config.ignore_offscreen_decorative_in_doc_extent,
            effective_dir,
            clamped_boxes,
        );

        let horizontal_locked_to_viewport = extent.is_horizontally_locked();
        if extent.snapped_bleed_px > 0.0 {
            summary_diagnostics.push(format!(
                "snapped subpixel horizontal bleed of {:.3}px to 0.0",
                extent.snapped_bleed_px
            ));
        }
        if !inner_scrollers.is_empty() {
            summary_diagnostics.push(format!(
                "preserved {} explicit horizontal inner scroll containers",
                inner_scrollers.len()
            ));
        }
        if offscreen_decorative_ignored > 0 {
            summary_diagnostics.push(format!(
                "excluded {} offscreen/sr-only decorative boxes from document extent",
                offscreen_decorative_ignored
            ));
        }

        Ok(ContainmentReport {
            extent,
            total_boxes_visited,
            max_depth_reached,
            offscreen_decorative_ignored,
            inner_scrollers,
            records,
            class_histogram: histogram,
            horizontal_locked_to_viewport,
            summary_diagnostics,
        })
    }

    fn validated_viewport_width(&self) -> Result<f32, MobileViewportError> {
        let w = self.config.viewport_width;
        let h = self.config.viewport_height;
        if !w.is_finite() || w <= 0.0 || !h.is_finite() || h <= 0.0 {
            return Err(MobileViewportError::InvalidViewportDimensions { width: w, height: h });
        }
        Ok(w)
    }

    fn validated_viewport_height(&self) -> Result<f32, MobileViewportError> {
        let w = self.config.viewport_width;
        let h = self.config.viewport_height;
        if !w.is_finite() || w <= 0.0 || !h.is_finite() || h <= 0.0 {
            return Err(MobileViewportError::InvalidViewportDimensions { width: w, height: h });
        }
        Ok(h)
    }

    fn resolve_root_direction(
        &self,
        root: &LayoutBox,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
    ) -> Direction {
        if self.config.direction == Direction::Rtl || dom_cache.root_direction_rtl() {
            return Direction::Rtl;
        }
        if let Some(style) = root.effective_style(style_tree)
            && style.direction == Direction::Rtl
        {
            return Direction::Rtl;
        }
        for child in &root.children {
            if let Some(style) = child.effective_style(style_tree)
                && style.direction == Direction::Rtl
                && child
                    .node_id()
                    .and_then(|id| dom_cache.get(id))
                    .is_some_and(|r| matches!(r.tag_category, DomTagCategory::Html | DomTagCategory::Body))
            {
                return Direction::Rtl;
            }
        }
        Direction::Ltr
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_frame(
        &self,
        node: &mut LayoutBox,
        box_index: usize,
        ctx: ContainmentContext,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
        viewport_w: f32,
        histogram: &mut OverflowClassHistogram,
        records: &mut Vec<ClampedBoxRecord>,
        inner_scrollers: &mut Vec<InnerScrollerDescriptor>,
        offscreen_decorative_ignored: &mut usize,
        clamped_boxes: &mut usize,
    ) -> ContainmentFrame {
        let style = node.effective_style(style_tree).cloned();
        let role = node.node_id().and_then(|id| dom_cache.get(id));
        let original_snap = BoxGeometrySnapshot::capture(node);

        let class = classify_layout_box(
            node,
            style.as_ref(),
            role,
            &ctx,
            viewport_w,
            self.config.bleed_tolerance_px,
        );
        histogram.record(class);

        let mut height_delta = 0.0f32;
        if class == BoxOverflowClass::OffscreenDecorative {
            *offscreen_decorative_ignored += 1;
            if self.config.ignore_offscreen_decorative_in_doc_extent {
                records.push(ClampedBoxRecord {
                    box_index,
                    node_id: node.node_id(),
                    tag_name: role.and_then(|r| r.tag_name.clone()),
                    class,
                    original_border_box: original_snap.border_box,
                    clamped_border_box: original_snap.border_box,
                    original_scroll_width: original_snap.effective_visual_bounds.width(),
                    preserved_inner_scroll: false,
                    action_taken: ContainmentAction::ExcludedOffscreenDecorative,
                    overflow_px_before: 0.0,
                    overflow_px_after: 0.0,
                });
            }
        } else if class == BoxOverflowClass::ExplicitInnerScroller {
            let outcome = self.enforce_inner_scroller_frame(
                node,
                box_index,
                style_tree,
                dom_cache,
                role,
                &ctx,
            );
            if outcome.clamped {
                *clamped_boxes += 1;
                records.push(outcome.record);
            }
            inner_scrollers.push(outcome.descriptor);
        } else if class.requires_containment() {
            let remediation = self.remediate_overflowing_box(
                node,
                box_index,
                class,
                style.as_ref(),
                role,
                &ctx,
                viewport_w,
                style_tree,
                dom_cache,
            );
            height_delta = remediation.height_delta;
            if let Some(desc) = remediation.promoted_scroller {
                inner_scrollers.push(desc);
            }
            if remediation.mutated {
                *clamped_boxes += 1;
            }
            if remediation.mutated || remediation.record.overflow_px_before > VIEWPORT_GEOM_EPSILON {
                records.push(remediation.record);
            }
        }

        let child_ctx = derive_child_context(
            node,
            style.as_ref(),
            role,
            class,
            &ctx,
            viewport_w,
        );
        let children = std::mem::take(&mut node.children);
        let cap = children.len();

        ContainmentFrame {
            node: std::mem::replace(node, LayoutBox::new(BoxType::AnonymousBlock)),
            remaining_children: children.into_iter(),
            processed_children: Vec::with_capacity(cap),
            self_ctx: ctx,
            child_ctx,
            height_delta_from_self: height_delta,
            child_height_expanded: false,
        }
    }

    fn enforce_inner_scroller_frame(
        &self,
        node: &mut LayoutBox,
        box_index: usize,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
        role: Option<&DomSemanticRole>,
        ctx: &ContainmentContext,
    ) -> InnerScrollerOutcome {
        let orig_snap = BoxGeometrySnapshot::capture(node);
        // Measure internal children's full scroll extent BEFORE clamping the outer frame!
        let pre_desc = build_inner_scroller_descriptor(
            node,
            box_index,
            style_tree,
            dom_cache,
            role,
            ctx,
            self.config.viewport_width,
        );

        let mut clamped = false;
        let mut action = ContainmentAction::None;
        let avail_w = ctx.available_width();
        let left_over = (ctx.allowed_left - orig_snap.border_box.x()).max(0.0);
        let right_over = (orig_snap.border_box.right() - ctx.allowed_right).max(0.0);
        let over_before = left_over.max(right_over);

        if self.config.preserve_explicit_inner_scrollers && over_before > VIEWPORT_GEOM_EPSILON {
            // Clamp the scrollport's outer frame into [allowed_left, allowed_right],
            // WITHOUT clamping its overflowing children, so horizontal scrolling inside
            // the carousel/scroller keeps working!
            if orig_snap.border_box.x() < ctx.allowed_left {
                let shift_x = ctx.allowed_left - orig_snap.border_box.x();
                node.dimensions.content.origin.x += shift_x;
            }
            let cur_bb = sanitize_rect(node.dimensions.border_box());
            if cur_bb.right() > ctx.allowed_right || cur_bb.width() > avail_w {
                let chrome_w = horizontal_chrome_width(node);
                let target_content_w =
                    (avail_w - chrome_w).max(self.config.min_readable_content_width_px.min(avail_w));
                if node.dimensions.content.size.width > target_content_w {
                    node.dimensions.content.size.width = target_content_w;
                }
                let shifted_bb = sanitize_rect(node.dimensions.border_box());
                if shifted_bb.right() > ctx.allowed_right {
                    node.dimensions.content.origin.x -= shifted_bb.right() - ctx.allowed_right;
                    if node.dimensions.border_box().x() < ctx.allowed_left {
                        node.dimensions.content.origin.x +=
                            ctx.allowed_left - node.dimensions.border_box().x();
                    }
                }
            }
            clamped = true;
            action = ContainmentAction::ContainedInnerScrollerFrame;
        }

        let new_bb = sanitize_rect(node.dimensions.border_box());
        let pad_box = sanitize_rect(node.dimensions.padding_box());
        let scroll_w = pre_desc.content_scroll_width.max(pad_box.width());
        let scroll_h = pre_desc.content_scroll_height.max(pad_box.height());
        let (max_sx, min_sx) = if pre_desc.direction == Direction::Rtl {
            (0.0, -(scroll_w - pad_box.width()).max(0.0))
        } else {
            ((scroll_w - pad_box.width()).max(0.0), 0.0)
        };

        let descriptor = InnerScrollerDescriptor {
            box_index,
            node_id: node.node_id(),
            tag_name: pre_desc.tag_name,
            viewport_frame: new_bb,
            content_scroll_width: scroll_w,
            content_scroll_height: scroll_h,
            max_scroll_x: max_sx,
            min_scroll_x: min_sx,
            max_scroll_y: (scroll_h - pad_box.height()).max(0.0),
            direction: pre_desc.direction,
            allows_x_scroll: pre_desc.allows_x_scroll,
            allows_y_scroll: pre_desc.allows_y_scroll,
        };

        let over_after = (ctx.allowed_left - new_bb.x())
            .max(0.0)
            .max((new_bb.right() - ctx.allowed_right).max(0.0));

        let record = ClampedBoxRecord {
            box_index,
            node_id: node.node_id(),
            tag_name: descriptor.tag_name.clone(),
            class: BoxOverflowClass::ExplicitInnerScroller,
            original_border_box: orig_snap.border_box,
            clamped_border_box: new_bb,
            original_scroll_width: scroll_w,
            preserved_inner_scroll: true,
            action_taken: action,
            overflow_px_before: over_before,
            overflow_px_after: over_after,
        };

        InnerScrollerOutcome {
            descriptor,
            record,
            clamped,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn remediate_overflowing_box(
        &self,
        node: &mut LayoutBox,
        box_index: usize,
        class: BoxOverflowClass,
        style: Option<&ComputedValues>,
        role: Option<&DomSemanticRole>,
        ctx: &ContainmentContext,
        viewport_w: f32,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
    ) -> RemediationOutcome {
        let orig_snap = BoxGeometrySnapshot::capture(node);
        let old_h = orig_snap.border_box.height();
        let orig_vis = orig_snap.effective_visual_bounds;
        let over_before = (ctx.allowed_left - orig_vis.x())
            .max(0.0)
            .max((orig_vis.right() - ctx.allowed_right).max(0.0));

        let mut action = ContainmentAction::None;
        let mut mutated = false;
        let mut promoted_scroller: Option<InnerScrollerDescriptor> = None;

        match class {
            BoxOverflowClass::SubpixelBleed => {
                if over_before <= self.config.bleed_tolerance_px {
                    mutated = snap_box_subpixel_bleed(node, ctx);
                    if mutated {
                        action = ContainmentAction::SnappedSubpixelBleed;
                    }
                }
            }
            BoxOverflowClass::ViewportUnitPaddingBloat => {
                if self.config.fix_100vw_padding_bloat {
                    mutated = fix_viewport_unit_padding_bloat_box(
                        node,
                        ctx,
                        self.config.min_readable_content_width_px,
                    );
                    if mutated {
                        action = ContainmentAction::ConvertedToBorderBoxFit;
                    }
                }
            }
            BoxOverflowClass::UnconstrainedReplaced => {
                if self.config.clamp_replaced_elements {
                    mutated = clamp_replaced_media_box(node, style, ctx);
                    if mutated {
                        action = ContainmentAction::ClampedWidthAndAspectRatio;
                    }
                }
            }
            BoxOverflowClass::WidePreformattedCode => {
                if self.config.contain_pre_code {
                    let (did_clamp, scroller) = contain_preformatted_code_box(
                        node,
                        box_index,
                        style,
                        role,
                        ctx,
                        style_tree,
                        dom_cache,
                        viewport_w,
                        self.config.min_readable_content_width_px,
                    );
                    mutated = did_clamp;
                    promoted_scroller = scroller;
                    if mutated {
                        action = if promoted_scroller.is_some() {
                            ContainmentAction::ContainedInnerScrollerFrame
                        } else {
                            ContainmentAction::WrappedInlineOrTextRuns
                        };
                    }
                }
            }
            BoxOverflowClass::WideTableOverflow => {
                if self.config.contain_wide_tables {
                    let (did_clamp, scroller) = contain_wide_table_box(
                        node,
                        box_index,
                        style,
                        role,
                        ctx,
                        style_tree,
                        dom_cache,
                        viewport_w,
                        self.config.min_readable_content_width_px,
                    );
                    mutated = did_clamp;
                    promoted_scroller = scroller;
                    if mutated {
                        action = ContainmentAction::TableScrollContained;
                    }
                }
            }
            BoxOverflowClass::NonWrappingInlineControl => {
                if self.config.wrap_non_wrapping_controls {
                    mutated = reflow_non_wrapping_control_box(
                        node,
                        style,
                        ctx,
                        self.config.min_readable_content_width_px,
                    );
                    if mutated {
                        action = ContainmentAction::WrappedInlineOrTextRuns;
                    }
                }
            }
            BoxOverflowClass::UnwrappedFlexRow => {
                if self.config.unwrap_flex_rows_on_overflow {
                    mutated = reflow_unwrapped_flex_row_box(
                        node,
                        style,
                        ctx,
                        self.config.min_readable_content_width_px,
                    );
                    if mutated {
                        action = ContainmentAction::ReflowedFlexOrGridRow;
                    }
                }
            }
            BoxOverflowClass::WideGridTrackOverflow => {
                if self.config.clamp_wide_grids {
                    mutated = contain_wide_grid_box(
                        node,
                        ctx,
                        self.config.min_readable_content_width_px,
                    );
                    if mutated {
                        action = ContainmentAction::ReflowedFlexOrGridRow;
                    }
                }
            }
            BoxOverflowClass::NegativeOriginShift => {
                if self.config.clamp_negative_origin_shifts {
                    mutated = clamp_generic_or_shifted_box(
                        node,
                        ctx,
                        self.config.min_readable_content_width_px,
                    );
                    if mutated {
                        action = ContainmentAction::ShiftedIntoViewportBounds;
                    }
                }
            }
            BoxOverflowClass::GenericHorizontalBlowout => {
                mutated = clamp_generic_or_shifted_box(
                    node,
                    ctx,
                    self.config.min_readable_content_width_px,
                );
                if mutated {
                    action = ContainmentAction::ClampedGenericBoxWidth;
                }
            }
            _ => {}
        }

        let new_snap = BoxGeometrySnapshot::capture(node);
        let new_vis = new_snap.effective_visual_bounds;
        let over_after = (ctx.allowed_left - new_vis.x())
            .max(0.0)
            .max((new_vis.right() - ctx.allowed_right).max(0.0));
        let height_delta = (new_snap.border_box.height() - old_h).max(0.0);

        let record = ClampedBoxRecord {
            box_index,
            node_id: node.node_id(),
            tag_name: role.and_then(|r| r.tag_name.clone()),
            class,
            original_border_box: orig_snap.border_box,
            clamped_border_box: new_snap.border_box,
            original_scroll_width: orig_vis.width(),
            preserved_inner_scroll: promoted_scroller.is_some(),
            action_taken: action,
            overflow_px_before: over_before,
            overflow_px_after: over_after,
        };

        RemediationOutcome {
            record,
            mutated,
            height_delta,
            promoted_scroller,
        }
    }

    fn reconcile_postorder(
        &self,
        node: &mut LayoutBox,
        ctx: &ContainmentContext,
        height_delta_from_self: f32,
        child_height_expanded: bool,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
    ) -> bool {
        if height_delta_from_self <= VIEWPORT_GEOM_EPSILON && !child_height_expanded {
            return false;
        }
        let style = node.effective_style(style_tree);
        let role = node.node_id().and_then(|id| dom_cache.get(id));

        // Do not expand explicit clip/scroll containers, line-clamp boxes, or replaced elements.
        let fixed_or_clipped = node.is_replaced()
            || style.is_some_and(|s| {
                is_explicit_horizontal_scroller_style(s)
                    || is_horizontal_clip_style(s)
                    || s.overflow_y != Overflow::Visible
            });

        let mut grew = false;
        if !fixed_or_clipped && !ctx.inside_inner_scroller && !ctx.inside_offscreen_decorative {
            // If an auto-height block/container holds children whose height expanded
            // from containment wrapping (e.g. wrapped flex row or wrapped text button),
            // expand parent height to enclose them.
            let auto_height = style.is_none_or(|s| matches!(s.height, Length::Auto));
            if auto_height && !node.children.is_empty() && child_height_expanded {
                let mut max_child_bottom = node.dimensions.content.bottom();
                for child in &node.children {
                    if child.is_out_of_flow() || child.is_float {
                        continue;
                    }
                    let c_style = child.effective_style(style_tree);
                    let c_role = child.node_id().and_then(|id| dom_cache.get(id));
                    if assess_offscreen_decorative(child, c_style, c_role, self.config.viewport_width)
                        .is_offscreen_decorative
                    {
                        continue;
                    }
                    let cb = sanitize_rect(child.dimensions.margin_box());
                    if cb.bottom() > max_child_bottom {
                        max_child_bottom = cb.bottom();
                    }
                }
                let needed_h = (max_child_bottom - node.dimensions.content.y()).max(0.0);
                if needed_h > node.dimensions.content.size.height + VIEWPORT_GEOM_EPSILON {
                    node.dimensions.content.size.height = needed_h;
                    grew = true;
                }
            } else if height_delta_from_self > 0.0
                && role.is_some_and(|r| r.tag_category == DomTagCategory::Body)
            {
                node.dimensions.content.size.height += height_delta_from_self;
                grew = true;
            }
        }
        grew
    }

    fn clamp_root_shell_boxes(
        &self,
        root: &mut LayoutBox,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
        viewport_w: f32,
    ) {
        let mut stack: Vec<&mut LayoutBox> = vec![root];
        while let Some(node) = stack.pop() {
            let role = node.node_id().and_then(|id| dom_cache.get(id));
            let is_shell = role.is_some_and(|r| {
                matches!(r.tag_category, DomTagCategory::Html | DomTagCategory::Body)
            });
            if is_shell {
                let style = node.effective_style(style_tree);
                let bb = sanitize_rect(node.dimensions.border_box());
                if bb.width() > viewport_w + VIEWPORT_GEOM_EPSILON
                    && style.is_none_or(|s| !is_explicit_horizontal_scroller_style(s))
                {
                    let chrome = horizontal_chrome_width(node);
                    node.dimensions.content.size.width = (viewport_w - chrome).max(0.0);
                    if node.dimensions.border_box().x() < 0.0 {
                        node.dimensions.content.origin.x += -node.dimensions.border_box().x();
                    }
                }
                for child in node.children.iter_mut().rev() {
                    stack.push(child);
                }
            }
        }
    }
}

struct InnerScrollerOutcome {
    descriptor: InnerScrollerDescriptor,
    record: ClampedBoxRecord,
    clamped: bool,
}

struct RemediationOutcome {
    record: ClampedBoxRecord,
    mutated: bool,
    height_delta: f32,
    promoted_scroller: Option<InnerScrollerDescriptor>,
}

fn restore_iterative_stack(mut stack: Vec<ContainmentFrame>) -> LayoutBox {
    while let Some(mut finished) = stack.pop() {
        finished.node.children = finished.processed_children;
        if let Some(parent) = stack.last_mut() {
            parent.processed_children.push(finished.node);
        } else {
            return finished.node;
        }
    }
    LayoutBox::new(BoxType::AnonymousBlock)
}

#[inline]
fn horizontal_chrome_width(lbox: &LayoutBox) -> f32 {
    sanitize_nonneg_f32(
        lbox.dimensions.padding.left
            + lbox.dimensions.padding.right
            + lbox.dimensions.border.left
            + lbox.dimensions.border.right,
        0.0,
    )
}

fn derive_child_context(
    node: &LayoutBox,
    style: Option<&ComputedValues>,
    role: Option<&DomSemanticRole>,
    class: BoxOverflowClass,
    parent_ctx: &ContainmentContext,
    viewport_w: f32,
) -> ContainmentContext {
    let is_root = role.is_some_and(|r| {
        matches!(r.tag_category, DomTagCategory::Html | DomTagCategory::Body)
    }) || parent_ctx.depth == 0;

    let mut next = *parent_ctx;
    next.depth = parent_ctx.depth.saturating_add(1);
    if let Some(s) = style {
        next.direction = s.direction;
    }

    if class == BoxOverflowClass::OffscreenDecorative {
        next.inside_offscreen_decorative = true;
        return next;
    }

    if class == BoxOverflowClass::ExplicitInnerScroller
        || (class == BoxOverflowClass::WideTableOverflow && !is_root)
    {
        // Note: For an ExplicitInnerScroller, its children live inside an unconstrained
        // horizontal scroll area, so we preserve them rather than squishing them.
        if class == BoxOverflowClass::ExplicitInnerScroller {
            next.inside_inner_scroller = true;
        }
    }

    let clips_here = !is_root
        && style.is_some_and(|s| is_horizontal_clip_style(s) || is_explicit_horizontal_scroller_style(s));
    if clips_here && !matches!(class, BoxOverflowClass::ExplicitInnerScroller) {
        next.clipped_by_ancestor = true;
    }

    if !next.inside_inner_scroller {
        if is_root {
            next.allowed_left = 0.0;
            next.allowed_right = viewport_w;
        } else if clips_here {
            // Only narrow the allowed horizontal span when this container explicitly clips
            // (`overflow-x: hidden | clip`). `overflow: visible` containers (hover dropdowns,
            // relatively offset rows, abspos static boxes) may freely exceed their own box
            // as long as they fit inside `[0.0, viewport_w]`.
            let cb = sanitize_rect(node.dimensions.content);
            if cb.width() > VIEWPORT_GEOM_EPSILON {
                let clamped_l = cb.x().max(parent_ctx.allowed_left).min(viewport_w);
                let clamped_r = cb.right().min(parent_ctx.allowed_right).max(clamped_l);
                if clamped_r - clamped_l >= 1.0 {
                    next.allowed_left = clamped_l;
                    next.allowed_right = clamped_r;
                }
            }
        }
    }

    next
}

fn build_inner_scroller_descriptor(
    node: &LayoutBox,
    box_index: usize,
    style_tree: &StyleTree,
    dom_cache: &DomSemanticCache,
    role: Option<&DomSemanticRole>,
    ctx: &ContainmentContext,
    viewport_w: f32,
) -> InnerScrollerDescriptor {
    let style = node.effective_style(style_tree);
    let (used_x, used_y) = style.map_or((Overflow::Visible, Overflow::Visible), |s| s.used_overflow());
    let allows_x_scroll = used_x.user_scrollable()
        || style.is_some_and(|s| s.overflow_x_scroll)
        || role.is_some_and(|r| r.tag_category == DomTagCategory::Preformatted || r.tag_category == DomTagCategory::TableRoot);
    let allows_y_scroll = used_y.user_scrollable();

    let direction = style.map_or(ctx.direction, |s| s.direction);
    let frame = sanitize_rect(node.dimensions.border_box());
    let pad_box = sanitize_rect(node.dimensions.padding_box());

    let (min_x, max_right, min_y, max_bottom) =
        measure_box_internal_scroll_bounds(node, style_tree, dom_cache, viewport_w);

    let right_span = (max_right - pad_box.x()).max(pad_box.width());
    let left_span = (pad_box.right() - min_x).max(pad_box.width());
    let content_scroll_width = if direction == Direction::Rtl {
        left_span.max(right_span)
    } else {
        right_span
    };
    let content_scroll_height = (max_bottom - min_y.min(pad_box.y())).max(pad_box.height());

    let (max_scroll_x, min_scroll_x) = if !allows_x_scroll {
        (0.0, 0.0)
    } else if direction == Direction::Rtl {
        (0.0, -(left_span - pad_box.width()).max(0.0))
    } else {
        ((right_span - pad_box.width()).max(0.0), 0.0)
    };
    let max_scroll_y = if allows_y_scroll {
        (content_scroll_height - pad_box.height()).max(0.0)
    } else {
        0.0
    };

    InnerScrollerDescriptor {
        box_index,
        node_id: node.node_id(),
        tag_name: role.and_then(|r| r.tag_name.clone()),
        viewport_frame: frame,
        content_scroll_width,
        content_scroll_height,
        max_scroll_x,
        min_scroll_x,
        max_scroll_y,
        direction,
        allows_x_scroll,
        allows_y_scroll,
    }
}

fn snap_box_subpixel_bleed(node: &mut LayoutBox, ctx: &ContainmentContext) -> bool {
    let snap = BoxGeometrySnapshot::capture(node);
    let vis = snap.effective_visual_bounds;
    let mut changed = false;

    if vis.x() < ctx.allowed_left {
        let dx = ctx.allowed_left - vis.x();
        shift_box_subtree_iterative(node, dx, 0.0, false);
        changed = true;
    }

    let cur_bb = sanitize_rect(node.dimensions.border_box());
    if cur_bb.right() > ctx.allowed_right {
        let excess = cur_bb.right() - ctx.allowed_right;
        if node.dimensions.content.size.width >= excess {
            node.dimensions.content.size.width -= excess;
        } else {
            node.dimensions.content.origin.x -= excess;
        }
        changed = true;
    }
    for run in &mut node.text_runs {
        if run.rect.right() > ctx.allowed_right {
            let trim = run.rect.right() - ctx.allowed_right;
            run.rect.size.width = (run.rect.width() - trim).max(0.0);
            changed = true;
        }
    }
    changed
}

fn fix_viewport_unit_padding_bloat_box(
    node: &mut LayoutBox,
    ctx: &ContainmentContext,
    min_content_w: f32,
) -> bool {
    let avail_w = ctx.available_width();
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    // Shift left-overhanging margin/offset back inside [allowed_left, allowed_right].
    if bb.x() < ctx.allowed_left {
        let dx = ctx.allowed_left - bb.x();
        shift_box_subtree_iterative(node, dx, 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let max_allowed_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let mut chrome = horizontal_chrome_width(node);

    // If padding + border alone consumes almost all available width, scale padding down
    // cleanly while preserving min_content_w.
    let floor_content = min_content_w.min(max_allowed_w * 0.5);
    if chrome > max_allowed_w - floor_content && chrome > 0.0 {
        let target_chrome = (max_allowed_w - floor_content).max(0.0);
        let ratio = target_chrome / chrome;
        let old_pad_left = node.dimensions.padding.left;
        let old_border_left = node.dimensions.border.left;
        node.dimensions.padding.left *= ratio;
        node.dimensions.padding.right *= ratio;
        node.dimensions.border.left *= ratio;
        node.dimensions.border.right *= ratio;
        let left_shift = (old_pad_left - node.dimensions.padding.left)
            + (old_border_left - node.dimensions.border.left);
        node.dimensions.content.origin.x -= left_shift;
        chrome = horizontal_chrome_width(node);
        changed = true;
    }

    let target_content_w = (max_allowed_w - chrome).max(0.0);
    if node.dimensions.content.size.width > target_content_w + VIEWPORT_GEOM_EPSILON {
        node.dimensions.content.size.width = target_content_w;
        changed = true;
    }

    // Also clamp negative margins if they pull border box past allowed_right.
    let final_bb = sanitize_rect(node.dimensions.border_box());
    if final_bb.right() > ctx.allowed_right + VIEWPORT_GEOM_EPSILON {
        let dx = -(final_bb.right() - ctx.allowed_right);
        shift_box_subtree_iterative(node, dx, 0.0, false);
        changed = true;
    }

    clamp_direct_text_runs_to_content_box(node);
    changed
}

fn clamp_replaced_media_box(
    node: &mut LayoutBox,
    style: Option<&ComputedValues>,
    ctx: &ContainmentContext,
) -> bool {
    let bb = sanitize_rect(node.dimensions.border_box());
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        let dx = ctx.allowed_left - bb.x();
        shift_box_subtree_iterative(node, dx, 0.0, false);
        changed = true;
    }

    let cur_bb = sanitize_rect(node.dimensions.border_box());
    let allowed_border_w = (ctx.allowed_right - cur_bb.x()).max(0.0).min(avail_w);
    let max_content_w = (allowed_border_w - chrome_w).max(0.0);
    let old_w = sanitize_nonneg_f32(node.dimensions.content.width(), 0.0);
    let old_h = sanitize_nonneg_f32(node.dimensions.content.height(), 0.0);

    if old_w > max_content_w + VIEWPORT_GEOM_EPSILON && old_w > 0.0 {
        let ratio = max_content_w / old_w;
        node.dimensions.content.size.width = max_content_w;

        // Preserve aspect ratio unless an explicit fixed height was set without auto aspect.
        let explicit_aspect = style.map_or(0.0, |s| s.aspect_ratio);
        if explicit_aspect > 0.0 && explicit_aspect.is_finite() {
            node.dimensions.content.size.height = max_content_w / explicit_aspect;
        } else if node.no_natural_ratio {
            // A form control or iframe narrowed to the viewport keeps its height.
        } else if old_h > 0.0 {
            node.dimensions.content.size.height = old_h * ratio;
        } else if let Some(intr) = node.intrinsic_size
            && intr.width > 0.0
            && intr.height > 0.0
        {
            node.dimensions.content.size.height = max_content_w * (intr.height / intr.width);
        }
        changed = true;
    } else if cur_bb.right() > ctx.allowed_right + VIEWPORT_GEOM_EPSILON {
        let dx = -(cur_bb.right() - ctx.allowed_right);
        shift_box_subtree_iterative(node, dx, 0.0, false);
        changed = true;
    }

    changed
}

#[allow(clippy::too_many_arguments)]
fn contain_preformatted_code_box(
    node: &mut LayoutBox,
    box_index: usize,
    style: Option<&ComputedValues>,
    role: Option<&DomSemanticRole>,
    ctx: &ContainmentContext,
    style_tree: &StyleTree,
    dom_cache: &DomSemanticCache,
    viewport_w: f32,
    min_content_w: f32,
) -> (bool, Option<InnerScrollerDescriptor>) {
    let pre_desc = build_inner_scroller_descriptor(
        node,
        box_index,
        style_tree,
        dom_cache,
        role,
        ctx,
        viewport_w,
    );
    let wrap_allowed = style.is_some_and(|s| s.white_space == WhiteSpace::PreWrap);
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        shift_box_subtree_iterative(node, ctx.allowed_left - bb.x(), 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));

    if node.dimensions.content.size.width > target_content_w + VIEWPORT_GEOM_EPSILON {
        node.dimensions.content.size.width = target_content_w;
        changed = true;
    }

    if wrap_allowed {
        if reflow_box_text_runs_to_width(node, style, target_content_w) {
            changed = true;
        }
        return (changed, None);
    }

    // For `white-space: pre` / `<pre>` blocks, keep the outer frame clamped to the
    // mobile screen and expose horizontal scrolling inside the `<pre>` container.
    let pad_box = sanitize_rect(node.dimensions.padding_box());
    let scroll_w = pre_desc.content_scroll_width.max(pad_box.width());
    if scroll_w > pad_box.width() + VIEWPORT_GEOM_EPSILON {
        let frame = sanitize_rect(node.dimensions.border_box());
        let (max_sx, min_sx) = if pre_desc.direction == Direction::Rtl {
            (0.0, -(scroll_w - pad_box.width()).max(0.0))
        } else {
            ((scroll_w - pad_box.width()).max(0.0), 0.0)
        };
        let desc = InnerScrollerDescriptor {
            box_index,
            node_id: node.node_id(),
            tag_name: role.and_then(|r| r.tag_name.clone()),
            viewport_frame: frame,
            content_scroll_width: scroll_w,
            content_scroll_height: pre_desc.content_scroll_height.max(pad_box.height()),
            max_scroll_x: max_sx,
            min_scroll_x: min_sx,
            max_scroll_y: 0.0,
            direction: pre_desc.direction,
            allows_x_scroll: true,
            allows_y_scroll: pre_desc.allows_y_scroll,
        };
        return (true, Some(desc));
    }

    clamp_direct_text_runs_to_content_box(node);
    (changed, None)
}

#[allow(clippy::too_many_arguments)]
fn contain_wide_table_box(
    node: &mut LayoutBox,
    box_index: usize,
    style: Option<&ComputedValues>,
    role: Option<&DomSemanticRole>,
    ctx: &ContainmentContext,
    style_tree: &StyleTree,
    dom_cache: &DomSemanticCache,
    viewport_w: f32,
    min_content_w: f32,
) -> (bool, Option<InnerScrollerDescriptor>) {
    let pre_desc = build_inner_scroller_descriptor(
        node,
        box_index,
        style_tree,
        dom_cache,
        role,
        ctx,
        viewport_w,
    );
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        shift_box_subtree_iterative(node, ctx.allowed_left - bb.x(), 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));
    let old_content_w = sanitize_nonneg_f32(node.dimensions.content.width(), 0.0);

    if old_content_w > target_content_w + VIEWPORT_GEOM_EPSILON {
        // Determine column count across rows to see if shrinking columns stays legible
        // or if the wide table must be wrapped into an inner horizontal scroller.
        let col_count = estimate_table_column_count(node).max(1);
        let min_legible_table_w = col_count as f32 * 44.0;

        node.dimensions.content.size.width = target_content_w;
        changed = true;

        if old_content_w > min_legible_table_w && target_content_w + 1.0 < min_legible_table_w {
            // Table has too many dense columns to squash further -> keep cells intact and
            // promote to horizontal inner scroll wrapper!
            let pad_box = sanitize_rect(node.dimensions.padding_box());
            let scroll_w = pre_desc.content_scroll_width.max(old_content_w + node.dimensions.padding.left + node.dimensions.padding.right);
            let frame = sanitize_rect(node.dimensions.border_box());
            let dir = style.map_or(ctx.direction, |s| s.direction);
            let (max_sx, min_sx) = if dir == Direction::Rtl {
                (0.0, -(scroll_w - pad_box.width()).max(0.0))
            } else {
                ((scroll_w - pad_box.width()).max(0.0), 0.0)
            };
            let desc = InnerScrollerDescriptor {
                box_index,
                node_id: node.node_id(),
                tag_name: role.and_then(|r| r.tag_name.clone()),
                viewport_frame: frame,
                content_scroll_width: scroll_w,
                content_scroll_height: pre_desc.content_scroll_height.max(pad_box.height()),
                max_scroll_x: max_sx,
                min_scroll_x: min_sx,
                max_scroll_y: 0.0,
                direction: dir,
                allows_x_scroll: true,
                allows_y_scroll: false,
            };
            return (true, Some(desc));
        } else {
            // Proportionally scale table rows & cells cleanly inside `target_content_w`.
            scale_table_rows_horizontally_iterative(
                node,
                node.dimensions.content.x(),
                target_content_w,
                old_content_w,
            );
        }
    }

    (changed, None)
}

fn estimate_table_column_count(table: &LayoutBox) -> usize {
    let mut max_cols = 0usize;
    for child in &table.children {
        match child.display_mode {
            Display::TableRow => {
                let c: usize = child.children.iter().map(|cell| cell.colspan.max(1)).sum();
                max_cols = max_cols.max(c);
            }
            Display::TableRowGroup => {
                for row in &child.children {
                    if row.display_mode == Display::TableRow {
                        let c: usize = row.children.iter().map(|cell| cell.colspan.max(1)).sum();
                        max_cols = max_cols.max(c);
                    }
                }
            }
            _ => {}
        }
    }
    max_cols
}

fn scale_table_rows_horizontally_iterative(
    table: &mut LayoutBox,
    origin_x: f32,
    new_table_w: f32,
    old_table_w: f32,
) {
    if old_table_w <= VIEWPORT_GEOM_EPSILON {
        return;
    }
    let ratio = (new_table_w / old_table_w).clamp(0.05, 1.0);
    for child in &mut table.children {
        match child.display_mode {
            Display::TableRow => scale_single_table_row(child, origin_x, new_table_w, ratio),
            Display::TableRowGroup => {
                child.dimensions.content.origin.x = origin_x;
                child.dimensions.content.size.width = new_table_w;
                for row in &mut child.children {
                    if row.display_mode == Display::TableRow {
                        scale_single_table_row(row, origin_x, new_table_w, ratio);
                    }
                }
            }
            _ => {}
        }
    }
}

fn scale_single_table_row(row: &mut LayoutBox, origin_x: f32, new_row_w: f32, ratio: f32) {
    row.dimensions.content.origin.x = origin_x;
    row.dimensions.content.size.width = new_row_w;
    let mut cursor_x = origin_x;
    for cell in &mut row.children {
        let old_bb = sanitize_rect(cell.dimensions.border_box());
        let scaled_bb_w = (old_bb.width() * ratio).max(0.0);
        let chrome = horizontal_chrome_width(cell);
        let new_content_w = (scaled_bb_w - chrome).max(0.0);
        let target_content_x = cursor_x + cell.dimensions.border.left + cell.dimensions.padding.left;
        let dx = target_content_x - cell.dimensions.content.origin.x;
        cell.dimensions.content.size.width = new_content_w;
        shift_box_subtree_iterative(cell, dx, 0.0, false);
        clamp_direct_text_runs_to_content_box(cell);
        cursor_x += scaled_bb_w;
    }
}

fn reflow_non_wrapping_control_box(
    node: &mut LayoutBox,
    style: Option<&ComputedValues>,
    ctx: &ContainmentContext,
    min_content_w: f32,
) -> bool {
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        shift_box_subtree_iterative(node, ctx.allowed_left - bb.x(), 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));

    if node.dimensions.content.size.width > target_content_w + VIEWPORT_GEOM_EPSILON {
        node.dimensions.content.size.width = target_content_w;
        changed = true;
    }

    let ellipsis_only = style.is_some_and(|s| s.text_overflow == TextOverflow::Ellipsis);
    if !ellipsis_only {
        if reflow_box_text_runs_to_width(node, style, target_content_w) {
            changed = true;
        }
    } else if clamp_direct_text_runs_to_content_box(node) {
        changed = true;
    }

    // Clamp inline child boxes inside the control if any exist.
    let content_right = node.dimensions.content.x() + target_content_w;
    for child in &mut node.children {
        if child.is_out_of_flow() {
            continue;
        }
        let cbb = sanitize_rect(child.dimensions.border_box());
        if cbb.right() > content_right + VIEWPORT_GEOM_EPSILON {
            let max_cw = (content_right - cbb.x()).max(0.0);
            let c_chrome = horizontal_chrome_width(child);
            child.dimensions.content.size.width = (max_cw - c_chrome).max(0.0);
            clamp_direct_text_runs_to_content_box(child);
            changed = true;
        }
    }

    changed
}

fn reflow_box_text_runs_to_width(
    node: &mut LayoutBox,
    style: Option<&ComputedValues>,
    max_content_w: f32,
) -> bool {
    if node.text_runs.is_empty() {
        return false;
    }
    let content_left = node.dimensions.content.x();
    let content_right = content_left + max_content_w.max(0.0);
    let any_overflow = node
        .text_runs
        .iter()
        .any(|r| r.rect.right() > content_right + VIEWPORT_GEOM_EPSILON || r.rect.x() < content_left - VIEWPORT_GEOM_EPSILON);
    if !any_overflow {
        return false;
    }

    let effective_max = max_content_w.max(24.0);
    let rtl = style.is_some_and(|s| s.direction == Direction::Rtl);
    let first = &node.text_runs[0];
    let font = first.font.clone();
    let font_size = first.font_size.max(8.0);
    let letter_spacing = first.letter_spacing;
    let line_h = first.rect.height().max(font_size * 1.2);
    let start_y = first.rect.y();

    let combined_text: String = node
        .text_runs
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    let lines = wrap_text_into_lines(
        &combined_text,
        &font,
        font_size,
        letter_spacing,
        effective_max,
    );

    let mut rebuilt = Vec::with_capacity(lines.len());
    for (idx, line) in lines.into_iter().enumerate() {
        let measured = measure_run_directed(&font, &line, font_size, letter_spacing, rtl)
            .min(effective_max);
        let x = if rtl {
            (content_right - measured).max(content_left)
        } else {
            content_left
        };
        let y = start_y + (idx as f32) * line_h;
        rebuilt.push(TextRun {
            text: line,
            rect: Rect::new(x, y, measured, line_h),
            font_size,
            font: font.clone(),
            letter_spacing,
        });
    }

    let total_h = (rebuilt.len() as f32) * line_h;
    node.text_runs = rebuilt;
    if total_h > node.dimensions.content.size.height {
        node.dimensions.content.size.height = total_h;
    }
    true
}

fn clamp_direct_text_runs_to_content_box(node: &mut LayoutBox) -> bool {
    let left = node.dimensions.content.x();
    let right = left + sanitize_nonneg_f32(node.dimensions.content.width(), 0.0);
    let mut changed = false;
    for run in &mut node.text_runs {
        if run.rect.origin.x < left - VIEWPORT_GEOM_EPSILON {
            run.rect.origin.x = left;
            changed = true;
        }
        if run.rect.right() > right + VIEWPORT_GEOM_EPSILON {
            run.rect.size.width = (right - run.rect.origin.x).max(0.0);
            changed = true;
        }
    }
    changed
}

fn reflow_unwrapped_flex_row_box(
    node: &mut LayoutBox,
    style: Option<&ComputedValues>,
    ctx: &ContainmentContext,
    min_content_w: f32,
) -> bool {
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        shift_box_subtree_iterative(node, ctx.allowed_left - bb.x(), 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));
    if node.dimensions.content.size.width > target_content_w + VIEWPORT_GEOM_EPSILON {
        node.dimensions.content.size.width = target_content_w;
        changed = true;
    }

    let content_x = node.dimensions.content.x();
    let content_y = node.dimensions.content.y();
    let content_right = content_x + target_content_w;
    let gap_x = style.map_or(0.0, |s| s.column_gap.max(s.gap).max(0.0));
    let gap_y = style.map_or(0.0, |s| s.row_gap.max(s.gap).max(0.0));
    let rtl = style.is_some_and(|s| s.direction == Direction::Rtl);

    let in_flow_overflow = node.children.iter().any(|c| {
        !c.is_out_of_flow()
            && (sanitize_rect(c.dimensions.border_box()).right() > content_right + VIEWPORT_GEOM_EPSILON
                || sanitize_rect(c.dimensions.border_box()).x() < content_x - VIEWPORT_GEOM_EPSILON)
    });

    if !in_flow_overflow {
        return changed;
    }

    // Wrap flex row items cleanly onto horizontal rows inside `[content_x, content_right]`.
    let mut cursor_x = if rtl { content_right } else { content_x };
    let mut cursor_y = content_y;
    let mut row_height = 0.0f32;
    let mut items_on_row = 0usize;

    for child in &mut node.children {
        if child.is_out_of_flow() {
            continue;
        }
        let c_chrome = horizontal_chrome_width(child);
        let mut child_bb = sanitize_rect(child.dimensions.border_box());
        if child_bb.width() > target_content_w + VIEWPORT_GEOM_EPSILON {
            let new_cw = (target_content_w - c_chrome).max(0.0);
            child.dimensions.content.size.width = new_cw;
            clamp_direct_text_runs_to_content_box(child);
            child_bb = sanitize_rect(child.dimensions.border_box());
        }

        let item_w = child_bb.width() + child.dimensions.margin.left.max(0.0) + child.dimensions.margin.right.max(0.0);
        let item_h = child_bb.height() + child.dimensions.margin.top.max(0.0) + child.dimensions.margin.bottom.max(0.0);

        let fits_current_row = if items_on_row == 0 {
            true
        } else if rtl {
            cursor_x - gap_x - item_w >= content_x - VIEWPORT_GEOM_EPSILON
        } else {
            cursor_x + gap_x + item_w <= content_right + VIEWPORT_GEOM_EPSILON
        };

        if !fits_current_row {
            cursor_y += row_height + gap_y;
            cursor_x = if rtl { content_right } else { content_x };
            row_height = 0.0;
            items_on_row = 0;
        }

        let target_bb_x = if rtl {
            let start = if items_on_row > 0 { cursor_x - gap_x } else { cursor_x };
            start - child.dimensions.margin.right.max(0.0) - child_bb.width()
        } else {
            let start = if items_on_row > 0 { cursor_x + gap_x } else { cursor_x };
            start + child.dimensions.margin.left.max(0.0)
        };
        let target_bb_y = cursor_y + child.dimensions.margin.top.max(0.0);

        let dx = target_bb_x - child_bb.x();
        let dy = target_bb_y - child_bb.y();
        shift_box_subtree_iterative(child, dx, dy, false);

        if rtl {
            let start = if items_on_row > 0 { cursor_x - gap_x } else { cursor_x };
            cursor_x = start - item_w;
        } else {
            let start = if items_on_row > 0 { cursor_x + gap_x } else { cursor_x };
            cursor_x = start + item_w;
        }
        row_height = row_height.max(item_h);
        items_on_row += 1;
        changed = true;
    }

    let total_h = (cursor_y + row_height - content_y).max(0.0);
    if total_h > node.dimensions.content.size.height {
        node.dimensions.content.size.height = total_h;
    }
    changed
}

fn contain_wide_grid_box(
    node: &mut LayoutBox,
    ctx: &ContainmentContext,
    min_content_w: f32,
) -> bool {
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left {
        shift_box_subtree_iterative(node, ctx.allowed_left - bb.x(), 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    let old_content_w = sanitize_nonneg_f32(node.dimensions.content.width(), 0.0);
    let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
    let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));

    if old_content_w > target_content_w + VIEWPORT_GEOM_EPSILON && old_content_w > 0.0 {
        let ratio = (target_content_w / old_content_w).clamp(0.05, 1.0);
        let origin_x = node.dimensions.content.x();
        node.dimensions.content.size.width = target_content_w;
        changed = true;

        for child in &mut node.children {
            if child.is_out_of_flow() {
                continue;
            }
            let cbb = sanitize_rect(child.dimensions.border_box());
            let rel_x = (cbb.x() - origin_x).max(0.0);
            let new_x = origin_x + rel_x * ratio;
            let new_bb_w = (cbb.width() * ratio).min((origin_x + target_content_w - new_x).max(0.0));
            let c_chrome = horizontal_chrome_width(child);
            child.dimensions.content.size.width = (new_bb_w - c_chrome).max(0.0);
            let dx = new_x - cbb.x();
            shift_box_subtree_iterative(child, dx, 0.0, false);
            clamp_direct_text_runs_to_content_box(child);
        }
    }

    changed
}

fn clamp_generic_or_shifted_box(
    node: &mut LayoutBox,
    ctx: &ContainmentContext,
    min_content_w: f32,
) -> bool {
    let avail_w = ctx.available_width();
    let chrome_w = horizontal_chrome_width(node);
    let mut bb = sanitize_rect(node.dimensions.border_box());
    let mut changed = false;

    if bb.x() < ctx.allowed_left - VIEWPORT_GEOM_EPSILON {
        let dx = ctx.allowed_left - bb.x();
        shift_box_subtree_iterative(node, dx, 0.0, false);
        bb = sanitize_rect(node.dimensions.border_box());
        changed = true;
    }

    if bb.right() > ctx.allowed_right + VIEWPORT_GEOM_EPSILON {
        if bb.width() <= avail_w + VIEWPORT_GEOM_EPSILON && bb.x() > ctx.allowed_left {
            // The box itself fits inside `avail_w` — shift it back left into bounds.
            let pull_left = (bb.right() - ctx.allowed_right).min(bb.x() - ctx.allowed_left);
            if pull_left > VIEWPORT_GEOM_EPSILON {
                shift_box_subtree_iterative(node, -pull_left, 0.0, false);
                bb = sanitize_rect(node.dimensions.border_box());
                changed = true;
            }
        }

        if bb.right() > ctx.allowed_right + VIEWPORT_GEOM_EPSILON {
            let max_border_w = (ctx.allowed_right - bb.x()).max(0.0).min(avail_w);
            let target_content_w = (max_border_w - chrome_w).max(min_content_w.min(max_border_w));
            if node.dimensions.content.size.width > target_content_w + VIEWPORT_GEOM_EPSILON {
                node.dimensions.content.size.width = target_content_w;
                changed = true;
            }
        }
    }

    if clamp_direct_text_runs_to_content_box(node) {
        changed = true;
    }
    changed
}

/// Iteratively measures the final document extent `(doc_w, doc_h, max_scroll_x, min_scroll_x, max_scroll_y)`
/// across the `LayoutBox` tree, honoring clipping containers, inner scrollers,
/// offscreen decorative exclusions, and subpixel bleed tolerance snapping.
#[allow(clippy::too_many_arguments)]
pub fn measure_document_extent_iterative(
    root: &LayoutBox,
    style_tree: &StyleTree,
    dom_cache: &DomSemanticCache,
    viewport_w: f32,
    viewport_h: f32,
    bleed_tolerance_px: f32,
    enforce_root_overflow_clip: bool,
    ignore_offscreen_decorative: bool,
    direction: Direction,
    clamped_boxes: usize,
) -> ContainedExtent {
    let mut min_left = 0.0f64;
    let mut max_right = f64::from(viewport_w);
    let mut max_bottom = f64::from(viewport_h);

    let mut stack: Vec<(&LayoutBox, usize)> = vec![(root, 0)];
    while let Some((node, depth)) = stack.pop() {
        let style = node.effective_style(style_tree);
        let role = node.node_id().and_then(|id| dom_cache.get(id));
        let is_root = role.is_some_and(|r| {
            matches!(r.tag_category, DomTagCategory::Html | DomTagCategory::Body)
        }) || depth == 0;

        if !is_root
            && ignore_offscreen_decorative
            && assess_offscreen_decorative(node, style, role, viewport_w).is_offscreen_decorative
        {
            continue;
        }

        let bb = sanitize_rect(node.dimensions.border_box());
        if bb.width() > 0.0 || bb.height() > 0.0 {
            if is_root && enforce_root_overflow_clip && style.is_some_and(is_horizontal_clip_style) {
                max_right = max_right.max(f64::from(bb.right().min(viewport_w)));
                min_left = min_left.min(f64::from(bb.x().max(0.0)));
            } else {
                max_right = max_right.max(f64::from(bb.right()));
                min_left = min_left.min(f64::from(bb.x()));
            }
            max_bottom = max_bottom.max(f64::from(bb.bottom()));
        }

        let self_clips_x = style.is_some_and(|s| {
            is_horizontal_clip_style(s) || is_explicit_horizontal_scroller_style(s)
        });
        let self_clips_y = style.is_some_and(|s| {
            let (_, uy) = s.used_overflow();
            matches!(uy, Overflow::Hidden | Overflow::Clip | Overflow::Auto | Overflow::Scroll)
        });

        // Root html/body clipping stops horizontal overflow propagation when configured.
        if is_root && enforce_root_overflow_clip && self_clips_x {
            // Still measure vertical extent of children unless Y also clips!
            if !self_clips_y {
                let mut v_stack: Vec<&LayoutBox> = node.children.iter().rev().collect();
                while let Some(vc) = v_stack.pop() {
                    let vs = vc.effective_style(style_tree);
                    let vr = vc.node_id().and_then(|id| dom_cache.get(id));
                    if ignore_offscreen_decorative
                        && assess_offscreen_decorative(vc, vs, vr, viewport_w).is_offscreen_decorative
                    {
                        continue;
                    }
                    let vbb = sanitize_rect(vc.dimensions.border_box());
                    if vbb.width() > 0.0 || vbb.height() > 0.0 {
                        max_bottom = max_bottom.max(f64::from(vbb.bottom()));
                    }
                    for r in &vc.text_runs {
                        max_bottom = max_bottom.max(f64::from(sanitize_rect(r.rect).bottom()));
                    }
                    let child_clips_y = vs.is_some_and(|s| {
                        let (_, uy) = s.used_overflow();
                        matches!(uy, Overflow::Hidden | Overflow::Clip | Overflow::Auto | Overflow::Scroll)
                    });
                    if !child_clips_y {
                        for gc in vc.children.iter().rev() {
                            v_stack.push(gc);
                        }
                    }
                }
            }
            continue;
        }

        if !self_clips_x || is_root {
            for r in &node.text_runs {
                let rr = sanitize_rect(r.rect);
                if rr.width() > 0.0 || rr.height() > 0.0 {
                    min_left = min_left.min(f64::from(rr.x()));
                    max_right = max_right.max(f64::from(rr.right()));
                    max_bottom = max_bottom.max(f64::from(rr.bottom()));
                }
            }
        }

        // Stop descending into non-root clipping or scrolling containers: their
        // overflowing children scroll/clip inside the container's border box.
        if !is_root && self_clips_x {
            continue;
        }

        for child in node.children.iter().rev() {
            stack.push((child, depth + 1));
        }
    }

    let raw_right = f64_to_safe_f32(max_right);
    let raw_left = f64_to_safe_f32(min_left);
    let raw_bottom = f64_to_safe_f32(max_bottom);

    let tol = sanitize_nonneg_f32(bleed_tolerance_px, DEFAULT_BLEED_TOLERANCE_PX);
    let raw_ltr_overflow = (raw_right - viewport_w).max(0.0);
    let raw_rtl_overflow = (-raw_left).max(0.0);

    let (max_scroll_x, min_scroll_x, doc_w, snapped_bleed_px) = match direction {
        Direction::Ltr => {
            let snapped_right = snap_bleed_delta(raw_ltr_overflow, tol);
            let snapped_left = snap_bleed_delta(raw_rtl_overflow, tol);
            let bleed_snapped = if snapped_right == 0.0 && raw_ltr_overflow > 0.0 {
                raw_ltr_overflow
            } else if snapped_left == 0.0 && raw_rtl_overflow > 0.0 {
                raw_rtl_overflow
            } else {
                0.0
            };
            let max_sx = snapped_right;
            let dw = viewport_w + snapped_right + snapped_left;
            (max_sx, 0.0, dw, bleed_snapped)
        }
        Direction::Rtl => {
            let snapped_left = snap_bleed_delta(raw_rtl_overflow, tol);
            let snapped_right = snap_bleed_delta(raw_ltr_overflow, tol);
            let bleed_snapped = if snapped_left == 0.0 && raw_rtl_overflow > 0.0 {
                raw_rtl_overflow
            } else if snapped_right == 0.0 && raw_ltr_overflow > 0.0 {
                raw_ltr_overflow
            } else {
                0.0
            };
            let min_sx = if snapped_left > 0.0 { -snapped_left } else { 0.0 };
            let dw = viewport_w + snapped_left + snapped_right;
            (snapped_right, min_sx, dw, bleed_snapped)
        }
    };

    let doc_h = raw_bottom.max(viewport_h);
    let max_scroll_y = (doc_h - viewport_h).max(0.0);

    ContainedExtent {
        doc_w,
        doc_h,
        max_scroll_x,
        min_scroll_x,
        max_scroll_y,
        clamped_boxes,
        raw_uncontained_right: raw_right,
        raw_uncontained_left: raw_left,
        snapped_bleed_px,
        direction,
    }
}

// ============================================================================
// Section 5: Axis-Locked Scroll & Boundary Arbiter
// ============================================================================

/// Input source generating a scroll delta or gesture event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputDeviceKind {
    /// Touch screen drag / swipe / fling (Chrome Android dominant-axis locking).
    #[default]
    Touch,
    /// Discrete mouse wheel notches.
    Wheel,
    /// Precision trackpad 2D pan gesture.
    Trackpad,
    /// Keyboard arrow / PageUp / PageDown navigation.
    Keyboard,
    /// Scripted `scrollBy` / `scrollTo` programmatic scroll.
    Programmatic,
}

/// Lifecycle phase of an input scroll gesture stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollPhase {
    /// Initial touch-down / gesture start.
    Begin,
    /// Active drag or wheel delta update.
    #[default]
    Update,
    /// Finger lifted / gesture ended cleanly.
    End,
    /// Gesture cancelled by system or pointer capture loss.
    Cancel,
    /// Inertial fling momentum started.
    MomentumBegin,
    /// Inertial fling tick update.
    MomentumUpdate,
    /// Inertial fling settled or interrupted.
    MomentumEnd,
}

/// Optional directional preference hint for gesture arbitration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollDirectionPreference {
    #[default]
    Auto,
    PreferVertical,
    PreferHorizontal,
}

/// CSS `overscroll-behavior` controlling scroll-chaining across nested scrollers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OverscrollBehavior {
    /// Unconsumed scroll chains to ancestor scroll containers and shows glow/bounce.
    #[default]
    Auto,
    /// Prevents scroll-chaining to ancestors while keeping local overscroll effects.
    Contain,
    /// Prevents both scroll-chaining and local overscroll effects.
    None,
}

/// Configuration parameters for [`AxisLockGestureArbiter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisLockConfig {
    /// Distance in CSS px before a touch gesture exits [`AxisLockState::Unlocked`].
    pub touch_slop_px: f32,
    /// Dominant ratio `|dx| / |dy|` needed to lock horizontally when vertical scroll is possible.
    pub horizontal_lock_ratio: f32,
    /// Dominant ratio `|dy| / |dx|` needed to lock vertically when horizontal scroll is possible.
    pub vertical_lock_ratio: f32,
    /// Bias multiplier favoring vertical locking on diagonal touch swipes (`>= 1.0`).
    pub vertical_bias_factor: f32,
    /// Minimum perpendicular excursion required if re-evaluation is enabled.
    pub re_lock_hysteresis_px: f32,
    /// Residual delta below this epsilon is snapped to `0.0`.
    pub subpixel_snap_epsilon: f32,
    /// Allow 2D simultaneous diagonal scrolling for trackpads when both axes scroll.
    pub allow_free_diagonal_on_trackpad: bool,
    /// Exponential per-16ms fling velocity decay factor in `(0.0, 1.0)`.
    pub fling_deceleration_per_frame: f32,
    /// Minimum velocity magnitude (px/sec) below which fling terminates.
    pub fling_stop_velocity_px_per_sec: f32,
}

impl Default for AxisLockConfig {
    fn default() -> Self {
        Self {
            touch_slop_px: DEFAULT_TOUCH_SLOP_PX,
            horizontal_lock_ratio: DEFAULT_HORIZONTAL_LOCK_RATIO,
            vertical_lock_ratio: DEFAULT_VERTICAL_LOCK_RATIO,
            vertical_bias_factor: 1.15,
            re_lock_hysteresis_px: 48.0,
            subpixel_snap_epsilon: 0.01,
            allow_free_diagonal_on_trackpad: false,
            fling_deceleration_per_frame: 0.94,
            fling_stop_velocity_px_per_sec: 12.0,
        }
    }
}

/// Current dominant-axis lock state of an active scroll gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AxisLockState {
    /// Gesture is still within touch slop; dominant axis not yet committed.
    #[default]
    Unlocked,
    /// Gesture locked strictly onto the vertical axis (`applied_dx == 0.0`).
    LockedVertical,
    /// Gesture locked strictly onto the horizontal axis (`applied_dy == 0.0`).
    LockedHorizontal,
    /// Both axes allowed simultaneously (e.g. zoomed trackpad pan).
    FreeDiagonal,
    /// Neither axis can scroll; all deltas absorbed cleanly.
    Absorbed,
}

/// Valid scroll offset range `[min_x, max_x] x [min_y, max_y]` for a scroll container
/// or root viewport, supporting both LTR (`[0, max_x]`) and RTL (`[min_x, 0]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollBounds {
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
    pub direction: Direction,
}

impl Default for ScrollBounds {
    fn default() -> Self {
        Self {
            min_x: 0.0,
            max_x: 0.0,
            min_y: 0.0,
            max_y: 0.0,
            direction: Direction::Ltr,
        }
    }
}

impl ScrollBounds {
    /// Builds LTR scroll bounds `[0.0, max_x] x [0.0, max_y]`.
    pub fn ltr(max_x: f32, max_y: f32) -> Self {
        Self {
            min_x: 0.0,
            max_x: sanitize_nonneg_f32(max_x, 0.0),
            min_y: 0.0,
            max_y: sanitize_nonneg_f32(max_y, 0.0),
            direction: Direction::Ltr,
        }
    }

    /// Builds RTL scroll bounds `[min_x, 0.0] x [0.0, max_y]` where `min_x <= 0.0`.
    pub fn rtl(min_x: f32, max_y: f32) -> Self {
        let clean_min = sanitize_finite_f32(min_x, 0.0).min(0.0);
        Self {
            min_x: clean_min,
            max_x: 0.0,
            min_y: 0.0,
            max_y: sanitize_nonneg_f32(max_y, 0.0),
            direction: Direction::Rtl,
        }
    }

    /// Derives root scroll bounds directly from [`ContainedExtent`].
    pub fn from_contained_extent(extent: &ContainedExtent) -> Self {
        let max_y = sanitize_nonneg_f32(extent.max_scroll_y, 0.0);
        match extent.direction {
            Direction::Ltr => Self::ltr(extent.max_scroll_x, max_y),
            Direction::Rtl => {
                let min_x = sanitize_finite_f32(extent.min_scroll_x, 0.0).min(0.0);
                let max_x = sanitize_nonneg_f32(extent.max_scroll_x, 0.0);
                Self {
                    min_x,
                    max_x,
                    min_y: 0.0,
                    max_y,
                    direction: Direction::Rtl,
                }
            }
        }
    }

    /// Derives scroll bounds for an inner scroll container from [`InnerScrollerDescriptor`].
    pub fn from_inner_scroller(desc: &InnerScrollerDescriptor) -> Self {
        let min_x = if desc.allows_x_scroll {
            sanitize_finite_f32(desc.min_scroll_x, 0.0).min(0.0)
        } else {
            0.0
        };
        let max_x = if desc.allows_x_scroll {
            sanitize_nonneg_f32(desc.max_scroll_x, 0.0)
        } else {
            0.0
        };
        let max_y = if desc.allows_y_scroll {
            sanitize_nonneg_f32(desc.max_scroll_y, 0.0)
        } else {
            0.0
        };
        Self {
            min_x,
            max_x,
            min_y: 0.0,
            max_y,
            direction: desc.direction,
        }
    }

    /// True if horizontal scrolling is possible in either direction.
    #[inline]
    pub fn can_scroll_x(&self) -> bool {
        (self.max_x - self.min_x) > VIEWPORT_GEOM_EPSILON
    }

    /// True if vertical scrolling is possible.
    #[inline]
    pub fn can_scroll_y(&self) -> bool {
        (self.max_y - self.min_y) > VIEWPORT_GEOM_EPSILON
    }

    /// Clamps `(x, y)` into `[min_x, max_x] x [min_y, max_y]`, replacing non-finite
    /// values with the direction's resting origin (`0.0`).
    pub fn clamp_offset(&self, x: f32, y: f32) -> Point {
        let lo_x = sanitize_finite_f32(self.min_x, 0.0);
        let hi_x = sanitize_finite_f32(self.max_x, 0.0).max(lo_x);
        let lo_y = sanitize_finite_f32(self.min_y, 0.0);
        let hi_y = sanitize_finite_f32(self.max_y, 0.0).max(lo_y);

        let cx = if x.is_finite() {
            x.clamp(lo_x, hi_x)
        } else {
            0.0f32.clamp(lo_x, hi_x)
        };
        let cy = if y.is_finite() {
            y.clamp(lo_y, hi_y)
        } else {
            0.0f32.clamp(lo_y, hi_y)
        };
        Point::new(cx, cy)
    }

    /// Returns whether applying `(dx, dy)` from `offset` could move on X or Y.
    pub fn can_consume_in_direction(&self, offset: Point, dx: f32, dy: f32) -> (bool, bool) {
        let clamped = self.clamp_offset(offset.x, offset.y);
        let x_can = (dx > VIEWPORT_GEOM_EPSILON && clamped.x < self.max_x - VIEWPORT_GEOM_EPSILON)
            || (dx < -VIEWPORT_GEOM_EPSILON && clamped.x > self.min_x + VIEWPORT_GEOM_EPSILON);
        let y_can = (dy > VIEWPORT_GEOM_EPSILON && clamped.y < self.max_y - VIEWPORT_GEOM_EPSILON)
            || (dy < -VIEWPORT_GEOM_EPSILON && clamped.y > self.min_y + VIEWPORT_GEOM_EPSILON);
        (x_can, y_can)
    }
}

/// Single scroll input delta event fed into [`AxisLockGestureArbiter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollInputDelta {
    pub dx: f32,
    pub dy: f32,
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub device: InputDeviceKind,
    pub phase: ScrollPhase,
    pub velocity_x: f32,
    pub velocity_y: f32,
    pub dt_ms: f32,
}

impl Default for ScrollInputDelta {
    fn default() -> Self {
        Self {
            dx: 0.0,
            dy: 0.0,
            pointer_x: 0.0,
            pointer_y: 0.0,
            device: InputDeviceKind::Touch,
            phase: ScrollPhase::Update,
            velocity_x: 0.0,
            velocity_y: 0.0,
            dt_ms: 16.0,
        }
    }
}

impl ScrollInputDelta {
    /// Creates a simple touch scroll update delta at `(pointer_x, pointer_y)`.
    pub fn touch(dx: f32, dy: f32, pointer_x: f32, pointer_y: f32) -> Self {
        Self {
            dx,
            dy,
            pointer_x,
            pointer_y,
            device: InputDeviceKind::Touch,
            phase: ScrollPhase::Update,
            ..Self::default()
        }
    }

    /// Creates a touch gesture `Begin` event.
    pub fn touch_begin(pointer_x: f32, pointer_y: f32) -> Self {
        Self {
            dx: 0.0,
            dy: 0.0,
            pointer_x,
            pointer_y,
            device: InputDeviceKind::Touch,
            phase: ScrollPhase::Begin,
            ..Self::default()
        }
    }

    /// Creates a touch gesture `End` event with release velocity.
    pub fn touch_end(pointer_x: f32, pointer_y: f32, velocity_x: f32, velocity_y: f32) -> Self {
        Self {
            dx: 0.0,
            dy: 0.0,
            pointer_x,
            pointer_y,
            device: InputDeviceKind::Touch,
            phase: ScrollPhase::End,
            velocity_x,
            velocity_y,
            dt_ms: 16.0,
        }
    }

    /// Creates a wheel or trackpad scroll delta.
    pub fn wheel(dx: f32, dy: f32, pointer_x: f32, pointer_y: f32) -> Self {
        Self {
            dx,
            dy,
            pointer_x,
            pointer_y,
            device: InputDeviceKind::Wheel,
            phase: ScrollPhase::Update,
            ..Self::default()
        }
    }
}

/// Result of arbitrating and clamping a scroll input against viewport or inner-scroller bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundaryClampedScroll {
    pub previous_offset: Point,
    pub new_offset: Point,
    pub applied_dx: f32,
    pub applied_dy: f32,
    pub unconsumed_dx: f32,
    pub unconsumed_dy: f32,
    pub hit_left_edge: bool,
    pub hit_right_edge: bool,
    pub hit_top_edge: bool,
    pub hit_bottom_edge: bool,
    pub axis_lock: AxisLockState,
    pub target_scroller_id: Option<NodeId>,
    pub target_scroller_index: Option<usize>,
    pub handed_off_to_ancestor: bool,
}

/// Live scroll state of a single registered scrollable container (inner scroller or root).
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollableNodeState {
    pub node_id: Option<NodeId>,
    pub box_index: usize,
    pub frame: Rect,
    pub bounds: ScrollBounds,
    pub offset: Point,
    pub overscroll_x: OverscrollBehavior,
    pub overscroll_y: OverscrollBehavior,
    pub parent_index: Option<usize>,
}

impl ScrollableNodeState {
    /// Creates a [`ScrollableNodeState`] from an [`InnerScrollerDescriptor`] and optional parent.
    pub fn from_descriptor(
        desc: &InnerScrollerDescriptor,
        overscroll_x: OverscrollBehavior,
        overscroll_y: OverscrollBehavior,
        parent_index: Option<usize>,
    ) -> Self {
        Self {
            node_id: desc.node_id,
            box_index: desc.box_index,
            frame: desc.viewport_frame,
            bounds: ScrollBounds::from_inner_scroller(desc),
            offset: Point::ZERO,
            overscroll_x,
            overscroll_y,
            parent_index,
        }
    }
}

/// Registry of nested inner scroll containers plus the root document viewport,
/// supporting hit-testing and scroll-chaining / handoff during touch & wheel gestures.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollChainRegistry {
    /// Index 0 is always the root document viewport.
    nodes: Vec<ScrollableNodeState>,
}

impl ScrollChainRegistry {
    /// Constructs a registry containing the root document viewport and all
    /// inner scrollers discovered in [`ContainmentReport`].
    pub fn from_report(
        report: &ContainmentReport,
        viewport_size: Size,
    ) -> Self {
        let root_bounds = ScrollBounds::from_contained_extent(&report.extent);
        let root_node = ScrollableNodeState {
            node_id: None,
            box_index: 0,
            frame: Rect::new(0.0, 0.0, viewport_size.width, viewport_size.height),
            bounds: root_bounds,
            offset: Point::ZERO,
            overscroll_x: OverscrollBehavior::Auto,
            overscroll_y: OverscrollBehavior::Auto,
            parent_index: None,
        };

        let mut nodes = Vec::with_capacity(1 + report.inner_scrollers.len());
        nodes.push(root_node);

        // Link nested scrollers to enclosing scroller frames (or root index 0).
        for desc in &report.inner_scrollers {
            let mut parent_idx = 0usize;
            for (idx, candidate) in nodes.iter().enumerate().skip(1) {
                if rect_contains_center(candidate.frame, desc.viewport_frame) {
                    parent_idx = idx;
                }
            }
            nodes.push(ScrollableNodeState::from_descriptor(
                desc,
                OverscrollBehavior::Auto,
                OverscrollBehavior::Auto,
                Some(parent_idx),
            ));
        }

        Self { nodes }
    }

    /// Creates a registry with only the root viewport bounds.
    pub fn root_only(root_bounds: ScrollBounds, viewport_size: Size) -> Self {
        Self {
            nodes: vec![ScrollableNodeState {
                node_id: None,
                box_index: 0,
                frame: Rect::new(0.0, 0.0, viewport_size.width, viewport_size.height),
                bounds: root_bounds,
                offset: Point::ZERO,
                overscroll_x: OverscrollBehavior::Auto,
                overscroll_y: OverscrollBehavior::Auto,
                parent_index: None,
            }],
        }
    }

    /// Registers an additional inner scroll container and returns its registry index.
    pub fn push_inner_scroller(&mut self, state: ScrollableNodeState) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(state);
        idx
    }

    /// Returns the number of registered scroll targets (including root at index 0).
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Always false because root is registered at index 0.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns the root viewport scroll state.
    #[inline]
    pub fn root(&self) -> &ScrollableNodeState {
        &self.nodes[0]
    }

    /// Returns mutable access to a registered node by index.
    pub fn get_mut(&mut self, index: usize) -> Result<&mut ScrollableNodeState, MobileViewportError> {
        let count = self.nodes.len();
        self.nodes
            .get_mut(index)
            .ok_or(MobileViewportError::InvalidScrollerIndex { index, count })
    }

    /// Returns immutable access to a registered node by index.
    pub fn get(&self, index: usize) -> Option<&ScrollableNodeState> {
        self.nodes.get(index)
    }

    /// Finds the index of the scroller matching `node_id`, if registered.
    pub fn find_by_node_id(&self, node_id: NodeId) -> Option<usize> {
        self.nodes.iter().position(|n| n.node_id == Some(node_id))
    }

    /// Hit-tests `(pointer_x, pointer_y)` returning the innermost scroller index
    /// (deepest matching frame, falling back to `0` root).
    pub fn hit_test_scroller(&self, pointer_x: f32, pointer_y: f32) -> usize {
        let px = sanitize_finite_f32(pointer_x, 0.0);
        let py = sanitize_finite_f32(pointer_y, 0.0);
        let p = Point::new(px, py);

        // Search from deepest/last registered inner scroller back to root.
        for idx in (1..self.nodes.len()).rev() {
            if self.nodes[idx].frame.contains_point(p) {
                return idx;
            }
        }
        0
    }

    /// Builds the chain of target indices starting from `start_idx` up to root `0`.
    pub fn ancestor_chain(&self, start_idx: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cur = if start_idx < self.nodes.len() {
            Some(start_idx)
        } else {
            Some(0)
        };
        let mut guard = 0usize;
        while let Some(idx) = cur {
            chain.push(idx);
            guard += 1;
            if idx == 0 || guard > self.nodes.len() {
                break;
            }
            cur = self.nodes[idx].parent_index.or(Some(0));
        }
        chain
    }
}

fn rect_contains_center(outer: Rect, inner: Rect) -> bool {
    let cx = inner.x() + inner.width() * 0.5;
    let cy = inner.y() + inner.height() * 0.5;
    outer.contains_point(Point::new(cx, cy))
}

/// CSS Scroll Snap axis mode (`scroll-snap-type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollSnapMode {
    #[default]
    None,
    Mandatory,
    Proximity,
}

/// Computes the nearest horizontal snap offset inside an inner carousel given
/// candidate item snap offsets and `ScrollSnapMode`.
pub fn resolve_horizontal_snap_target(
    current_x: f32,
    snap_positions: &[f32],
    bounds: &ScrollBounds,
    mode: ScrollSnapMode,
    proximity_threshold_px: f32,
) -> f32 {
    let clamped_x = bounds.clamp_offset(current_x, 0.0).x;
    if mode == ScrollSnapMode::None || snap_positions.is_empty() {
        return clamped_x;
    }

    let mut best_x = clamped_x;
    let mut best_dist = f32::INFINITY;
    for &pos in snap_positions {
        if !pos.is_finite() {
            continue;
        }
        let target = bounds.clamp_offset(pos, 0.0).x;
        let d = (target - clamped_x).abs();
        if d < best_dist {
            best_dist = d;
            best_x = target;
        }
    }

    match mode {
        ScrollSnapMode::Mandatory => best_x,
        ScrollSnapMode::Proximity => {
            let thresh = sanitize_nonneg_f32(proximity_threshold_px, 48.0);
            if best_dist <= thresh {
                best_x
            } else {
                clamped_x
            }
        }
        ScrollSnapMode::None => clamped_x,
    }
}

/// Chrome Android dominant-axis touch gesture lock & boundary scroll arbiter.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisLockGestureArbiter {
    config: AxisLockConfig,
    state: AxisLockState,
    preference: ScrollDirectionPreference,
    accumulated_dx: f32,
    accumulated_dy: f32,
    gesture_active: bool,
    active_scroller_index: Option<usize>,
    fling_velocity: (f32, f32),
}

impl Default for AxisLockGestureArbiter {
    fn default() -> Self {
        Self::new(AxisLockConfig::default())
    }
}

impl AxisLockGestureArbiter {
    /// Creates a new [`AxisLockGestureArbiter`] with the given configuration.
    pub fn new(config: AxisLockConfig) -> Self {
        Self {
            config,
            state: AxisLockState::Unlocked,
            preference: ScrollDirectionPreference::Auto,
            accumulated_dx: 0.0,
            accumulated_dy: 0.0,
            gesture_active: false,
            active_scroller_index: None,
            fling_velocity: (0.0, 0.0),
        }
    }

    /// Returns the current [`AxisLockState`].
    #[inline]
    pub const fn state(&self) -> AxisLockState {
        self.state
    }

    /// Returns the active configuration.
    #[inline]
    pub const fn config(&self) -> &AxisLockConfig {
        &self.config
    }

    /// Sets a directional preference hint for the arbiter.
    pub fn set_preference(&mut self, preference: ScrollDirectionPreference) {
        self.preference = preference;
    }

    /// Returns current inertial fling velocity `(vx, vy)` in px/sec.
    #[inline]
    pub const fn fling_velocity(&self) -> (f32, f32) {
        self.fling_velocity
    }

    /// Resets gesture accumulation, axis lock, and fling velocity.
    pub fn reset_gesture(&mut self) {
        self.state = AxisLockState::Unlocked;
        self.accumulated_dx = 0.0;
        self.accumulated_dy = 0.0;
        self.gesture_active = false;
        self.active_scroller_index = None;
        self.fling_velocity = (0.0, 0.0);
    }

    /// Processes a single scroll input delta against a single [`ScrollBounds`]
    /// (typically the root viewport) starting from `current_offset`.
    pub fn process_delta(
        &mut self,
        input: ScrollInputDelta,
        bounds: &ScrollBounds,
        current_offset: Point,
    ) -> BoundaryClampedScroll {
        let clamped_start = bounds.clamp_offset(current_offset.x, current_offset.y);
        let raw_dx = sanitize_finite_f32(input.dx, 0.0);
        let raw_dy = sanitize_finite_f32(input.dy, 0.0);

        match input.phase {
            ScrollPhase::Begin => {
                self.state = AxisLockState::Unlocked;
                self.accumulated_dx = 0.0;
                self.accumulated_dy = 0.0;
                self.gesture_active = true;
                self.fling_velocity = (0.0, 0.0);
                return self.no_op_result(clamped_start, raw_dx, raw_dy, None, None, false);
            }
            ScrollPhase::Cancel => {
                self.reset_gesture();
                return self.no_op_result(clamped_start, raw_dx, raw_dy, None, None, false);
            }
            ScrollPhase::End => {
                let locked = self.state;
                self.capture_axis_locked_velocity(input.velocity_x, input.velocity_y, bounds);
                self.gesture_active = false;
                if raw_dx.abs() <= self.config.subpixel_snap_epsilon
                    && raw_dy.abs() <= self.config.subpixel_snap_epsilon
                {
                    let res = self.no_op_result(clamped_start, 0.0, 0.0, None, None, false);
                    self.state = AxisLockState::Unlocked;
                    self.accumulated_dx = 0.0;
                    self.accumulated_dy = 0.0;
                    return BoundaryClampedScroll {
                        axis_lock: locked,
                        ..res
                    };
                }
            }
            ScrollPhase::MomentumEnd => {
                self.fling_velocity = (0.0, 0.0);
                self.state = AxisLockState::Unlocked;
                return self.no_op_result(clamped_start, 0.0, 0.0, None, None, false);
            }
            ScrollPhase::Update | ScrollPhase::MomentumBegin | ScrollPhase::MomentumUpdate => {
                if !self.gesture_active && input.phase == ScrollPhase::Update {
                    self.gesture_active = true;
                }
            }
        }

        let can_x = bounds.can_scroll_x();
        let can_y = bounds.can_scroll_y();

        if !can_x && !can_y {
            self.state = AxisLockState::Absorbed;
            return BoundaryClampedScroll {
                previous_offset: clamped_start,
                new_offset: clamped_start,
                applied_dx: 0.0,
                applied_dy: 0.0,
                unconsumed_dx: raw_dx,
                unconsumed_dy: raw_dy,
                hit_left_edge: clamped_start.x <= bounds.min_x + VIEWPORT_GEOM_EPSILON,
                hit_right_edge: clamped_start.x >= bounds.max_x - VIEWPORT_GEOM_EPSILON,
                hit_top_edge: clamped_start.y <= bounds.min_y + VIEWPORT_GEOM_EPSILON,
                hit_bottom_edge: clamped_start.y >= bounds.max_y - VIEWPORT_GEOM_EPSILON,
                axis_lock: AxisLockState::Absorbed,
                target_scroller_id: None,
                target_scroller_index: None,
                handed_off_to_ancestor: false,
            };
        }

        let (filtered_dx, filtered_dy) =
            self.arbitrate_axis_deltas(raw_dx, raw_dy, input.device, can_x, can_y);

        let result = apply_clamped_scroll_step(
            clamped_start,
            filtered_dx,
            filtered_dy,
            raw_dx,
            raw_dy,
            bounds,
            self.state,
            None,
            None,
            false,
        );

        if input.phase == ScrollPhase::End {
            self.state = AxisLockState::Unlocked;
            self.accumulated_dx = 0.0;
            self.accumulated_dy = 0.0;
        }

        result
    }

    /// Processes a scroll delta across a full [`ScrollChainRegistry`] (nested inner
    /// scrollers + root viewport), handling touch hit-testing, dominant-axis locking,
    /// inner-scroller priority (e.g. horizontal carousels inside vertical pages),
    /// and ancestor scroll handoff!
    pub fn process_delta_with_chain(
        &mut self,
        input: ScrollInputDelta,
        registry: &mut ScrollChainRegistry,
    ) -> BoundaryClampedScroll {
        let raw_dx = sanitize_finite_f32(input.dx, 0.0);
        let raw_dy = sanitize_finite_f32(input.dy, 0.0);

        if input.phase == ScrollPhase::Begin {
            self.state = AxisLockState::Unlocked;
            self.accumulated_dx = 0.0;
            self.accumulated_dy = 0.0;
            self.gesture_active = true;
            self.fling_velocity = (0.0, 0.0);
            let hit_idx = registry.hit_test_scroller(input.pointer_x, input.pointer_y);
            self.active_scroller_index = Some(hit_idx);
            let node = &registry.nodes[hit_idx];
            return self.no_op_result(
                node.offset,
                raw_dx,
                raw_dy,
                node.node_id,
                Some(hit_idx),
                false,
            );
        }

        if input.phase == ScrollPhase::Cancel {
            let idx = self.active_scroller_index.unwrap_or(0).min(registry.nodes.len() - 1);
            let node = &registry.nodes[idx];
            let res = self.no_op_result(node.offset, raw_dx, raw_dy, node.node_id, Some(idx), false);
            self.reset_gesture();
            return res;
        }

        let start_idx = match self.active_scroller_index {
            Some(idx) if idx < registry.nodes.len() => idx,
            _ => {
                let idx = registry.hit_test_scroller(input.pointer_x, input.pointer_y);
                self.active_scroller_index = Some(idx);
                idx
            }
        };

        let chain = registry.ancestor_chain(start_idx);

        // Determine effective scrollability across the chain so a horizontal-only
        // carousel inside a vertical-only page lets vertical swipes immediately hand
        // off to the page while horizontal swipes lock onto the carousel!
        let chain_can_x = chain.iter().any(|&i| registry.nodes[i].bounds.can_scroll_x());
        let chain_can_y = chain.iter().any(|&i| registry.nodes[i].bounds.can_scroll_y());

        if !chain_can_x && !chain_can_y {
            self.state = AxisLockState::Absorbed;
            let root = &registry.nodes[0];
            return self.no_op_result(root.offset, raw_dx, raw_dy, root.node_id, Some(0), false);
        }

        let (eff_dx, eff_dy) =
            self.arbitrate_axis_deltas(raw_dx, raw_dy, input.device, chain_can_x, chain_can_y);

        // Walk the scroll chain from innermost hit scroller upward to root.
        let mut rem_dx = eff_dx;
        let mut rem_dy = eff_dy;
        let mut primary_result: Option<BoundaryClampedScroll> = None;

        for (pos, &node_idx) in chain.iter().enumerate() {
            let node = &mut registry.nodes[node_idx];
            let bounds = node.bounds;
            let cur_offset = bounds.clamp_offset(node.offset.x, node.offset.y);
            node.offset = cur_offset;

            let (can_consume_x, can_consume_y) =
                bounds.can_consume_in_direction(cur_offset, rem_dx, rem_dy);

            let step_dx = if can_consume_x { rem_dx } else { 0.0 };
            let step_dy = if can_consume_y { rem_dy } else { 0.0 };

            if step_dx.abs() > VIEWPORT_GEOM_EPSILON || step_dy.abs() > VIEWPORT_GEOM_EPSILON {
                let step = apply_clamped_scroll_step(
                    cur_offset,
                    step_dx,
                    step_dy,
                    raw_dx,
                    raw_dy,
                    &bounds,
                    self.state,
                    node.node_id,
                    Some(node_idx),
                    pos > 0,
                );
                node.offset = step.new_offset;
                rem_dx = (rem_dx - step.applied_dx).clamp(-1.0e6, 1.0e6);
                rem_dy = (rem_dy - step.applied_dy).clamp(-1.0e6, 1.0e6);
                if primary_result.is_none() {
                    primary_result = Some(step);
                }
            }

            // Respect CSS `overscroll-behavior` before chaining to parent.
            if (rem_dx.abs() > VIEWPORT_GEOM_EPSILON && node.overscroll_x != OverscrollBehavior::Auto)
                || (rem_dy.abs() > VIEWPORT_GEOM_EPSILON
                    && node.overscroll_y != OverscrollBehavior::Auto)
            {
                if node.overscroll_x != OverscrollBehavior::Auto {
                    rem_dx = 0.0;
                }
                if node.overscroll_y != OverscrollBehavior::Auto {
                    rem_dy = 0.0;
                }
            }

            if rem_dx.abs() <= VIEWPORT_GEOM_EPSILON && rem_dy.abs() <= VIEWPORT_GEOM_EPSILON {
                break;
            }
        }

        if input.phase == ScrollPhase::End {
            let active_bounds = primary_result
                .and_then(|r| r.target_scroller_index)
                .map(|i| registry.nodes[i].bounds)
                .unwrap_or(registry.nodes[start_idx].bounds);
            self.capture_axis_locked_velocity(input.velocity_x, input.velocity_y, &active_bounds);
            self.gesture_active = false;
            self.state = AxisLockState::Unlocked;
            self.accumulated_dx = 0.0;
            self.accumulated_dy = 0.0;
        }

        primary_result.unwrap_or_else(|| {
            let node = &registry.nodes[start_idx];
            apply_clamped_scroll_step(
                node.offset,
                0.0,
                0.0,
                raw_dx,
                raw_dy,
                &node.bounds,
                self.state,
                node.node_id,
                Some(start_idx),
                false,
            )
        })
    }

    /// Advances active inertial fling by `dt_ms` against `bounds`, decaying velocity
    /// and clamping cleanly at edges (stopping axis velocity on boundary impact).
    pub fn step_fling(
        &mut self,
        dt_ms: f32,
        bounds: &ScrollBounds,
        current_offset: Point,
    ) -> BoundaryClampedScroll {
        let clamped_start = bounds.clamp_offset(current_offset.x, current_offset.y);
        let dt = sanitize_nonneg_f32(dt_ms, 16.0).min(250.0);
        if dt <= 0.0 {
            return self.no_op_result(clamped_start, 0.0, 0.0, None, None, false);
        }

        let dt_sec = dt / 1000.0;
        let mut vx = if bounds.can_scroll_x() {
            sanitize_finite_f32(self.fling_velocity.0, 0.0)
        } else {
            0.0
        };
        let mut vy = if bounds.can_scroll_y() {
            sanitize_finite_f32(self.fling_velocity.1, 0.0)
        } else {
            0.0
        };

        match self.state {
            AxisLockState::LockedVertical => vx = 0.0,
            AxisLockState::LockedHorizontal => vy = 0.0,
            AxisLockState::Absorbed => {
                vx = 0.0;
                vy = 0.0;
            }
            _ => {}
        }

        let dx = vx * dt_sec;
        let dy = vy * dt_sec;
        let res = apply_clamped_scroll_step(
            clamped_start,
            dx,
            dy,
            dx,
            dy,
            bounds,
            self.state,
            None,
            None,
            false,
        );

        let frames = (dt / 16.6667).max(0.1);
        let decay = self
            .config
            .fling_deceleration_per_frame
            .clamp(0.5, 0.999)
            .powf(frames);
        let stop_v = self.config.fling_stop_velocity_px_per_sec.max(1.0);

        vx *= decay;
        vy *= decay;
        if res.hit_left_edge || res.hit_right_edge || vx.abs() < stop_v {
            vx = 0.0;
        }
        if res.hit_top_edge || res.hit_bottom_edge || vy.abs() < stop_v {
            vy = 0.0;
        }
        self.fling_velocity = (vx, vy);
        if vx == 0.0 && vy == 0.0 {
            self.state = AxisLockState::Unlocked;
        }

        res
    }

    fn capture_axis_locked_velocity(&mut self, vx: f32, vy: f32, bounds: &ScrollBounds) {
        let clean_vx = if bounds.can_scroll_x() {
            sanitize_finite_f32(vx, 0.0)
        } else {
            0.0
        };
        let clean_vy = if bounds.can_scroll_y() {
            sanitize_finite_f32(vy, 0.0)
        } else {
            0.0
        };
        self.fling_velocity = match self.state {
            AxisLockState::LockedVertical => (0.0, clean_vy),
            AxisLockState::LockedHorizontal => (clean_vx, 0.0),
            AxisLockState::Absorbed => (0.0, 0.0),
            _ => (clean_vx, clean_vy),
        };
    }

    fn arbitrate_axis_deltas(
        &mut self,
        raw_dx: f32,
        raw_dy: f32,
        device: InputDeviceKind,
        can_x: bool,
        can_y: bool,
    ) -> (f32, f32) {
        // Hard boundary lock: if horizontal scrolling is impossible (`max_scroll_x == 0`),
        // NEVER emit horizontal movement and immediately suppress X wobble!
        let gated_dx = if can_x { raw_dx } else { 0.0 };
        let gated_dy = if can_y { raw_dy } else { 0.0 };

        if device == InputDeviceKind::Programmatic || device == InputDeviceKind::Keyboard {
            return (gated_dx, gated_dy);
        }

        if device == InputDeviceKind::Trackpad
            && self.config.allow_free_diagonal_on_trackpad
            && can_x
            && can_y
        {
            self.state = AxisLockState::FreeDiagonal;
            return (gated_dx, gated_dy);
        }

        if !can_x && can_y {
            self.state = AxisLockState::LockedVertical;
            return (0.0, gated_dy);
        }
        if can_x && !can_y {
            self.state = AxisLockState::LockedHorizontal;
            return (gated_dx, 0.0);
        }

        // Both axes are scrollable -> Chrome Android dominant-axis touch slop + angle lock.
        match self.state {
            AxisLockState::LockedVertical => (0.0, gated_dy),
            AxisLockState::LockedHorizontal => (gated_dx, 0.0),
            AxisLockState::FreeDiagonal => (gated_dx, gated_dy),
            AxisLockState::Absorbed => (0.0, 0.0),
            AxisLockState::Unlocked => {
                self.accumulated_dx += gated_dx;
                self.accumulated_dy += gated_dy;

                let abs_x = self.accumulated_dx.abs();
                let abs_y = self.accumulated_dy.abs();
                let mag = (abs_x * abs_x + abs_y * abs_y).sqrt();
                let slop = if device == InputDeviceKind::Wheel {
                    0.5
                } else {
                    self.config.touch_slop_px.max(0.0)
                };

                if mag < slop {
                    // Within touch slop: do not drift page horizontally while finger settles!
                    return (0.0, 0.0);
                }

                let biased_y = abs_y * self.config.vertical_bias_factor.max(1.0);
                let lock_horiz = match self.preference {
                    ScrollDirectionPreference::PreferHorizontal => {
                        abs_x >= abs_y * 0.9
                    }
                    ScrollDirectionPreference::PreferVertical => {
                        abs_x > biased_y * self.config.horizontal_lock_ratio * 1.2
                    }
                    ScrollDirectionPreference::Auto => {
                        abs_x > biased_y * self.config.horizontal_lock_ratio
                            && abs_y <= abs_x / self.config.vertical_lock_ratio.max(0.1)
                    }
                };

                if lock_horiz {
                    self.state = AxisLockState::LockedHorizontal;
                    let emit_x = self.accumulated_dx;
                    self.accumulated_dx = 0.0;
                    self.accumulated_dy = 0.0;
                    (emit_x, 0.0)
                } else {
                    self.state = AxisLockState::LockedVertical;
                    let emit_y = self.accumulated_dy;
                    self.accumulated_dx = 0.0;
                    self.accumulated_dy = 0.0;
                    (0.0, emit_y)
                }
            }
        }
    }

    fn no_op_result(
        &self,
        offset: Point,
        raw_dx: f32,
        raw_dy: f32,
        node_id: Option<NodeId>,
        idx: Option<usize>,
        handed_off: bool,
    ) -> BoundaryClampedScroll {
        BoundaryClampedScroll {
            previous_offset: offset,
            new_offset: offset,
            applied_dx: 0.0,
            applied_dy: 0.0,
            unconsumed_dx: raw_dx,
            unconsumed_dy: raw_dy,
            hit_left_edge: false,
            hit_right_edge: false,
            hit_top_edge: false,
            hit_bottom_edge: false,
            axis_lock: self.state,
            target_scroller_id: node_id,
            target_scroller_index: idx,
            handed_off_to_ancestor: handed_off,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_clamped_scroll_step(
    start: Point,
    filtered_dx: f32,
    filtered_dy: f32,
    raw_dx: f32,
    raw_dy: f32,
    bounds: &ScrollBounds,
    axis_lock: AxisLockState,
    target_scroller_id: Option<NodeId>,
    target_scroller_index: Option<usize>,
    handed_off_to_ancestor: bool,
) -> BoundaryClampedScroll {
    let target = bounds.clamp_offset(start.x + filtered_dx, start.y + filtered_dy);
    let applied_dx = target.x - start.x;
    let applied_dy = target.y - start.y;

    let hit_left_edge = target.x <= bounds.min_x + VIEWPORT_GEOM_EPSILON;
    let hit_right_edge = target.x >= bounds.max_x - VIEWPORT_GEOM_EPSILON;
    let hit_top_edge = target.y <= bounds.min_y + VIEWPORT_GEOM_EPSILON;
    let hit_bottom_edge = target.y >= bounds.max_y - VIEWPORT_GEOM_EPSILON;

    BoundaryClampedScroll {
        previous_offset: start,
        new_offset: target,
        applied_dx,
        applied_dy,
        unconsumed_dx: raw_dx - applied_dx,
        unconsumed_dy: raw_dy - applied_dy,
        hit_left_edge,
        hit_right_edge,
        hit_top_edge,
        hit_bottom_edge,
        axis_lock,
        target_scroller_id,
        target_scroller_index,
        handed_off_to_ancestor,
    }
}

// ============================================================================
// Section 6: End-to-End Mobile Viewport Pipeline Coordinator & Audit Telemetry
// ============================================================================

/// Severity of a mobile usability / viewport containment audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewportAuditSeverity {
    Info,
    Warning,
    Critical,
}

/// Structured mobile viewport audit finding suitable for DevTools or telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportAuditFinding {
    pub severity: ViewportAuditSeverity,
    pub code: &'static str,
    pub message: String,
    pub node_id: Option<NodeId>,
    pub overflow_px: f32,
}

/// Synchronized scroll & dynamic browser toolbar state for mobile UI integration.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollViewportSyncState {
    pub chrome: BrowserChromeInsets,
    pub layout_scroll_offset: Point,
    pub zoom_state: ViewportZoomState,
    last_scroll_y: f32,
}

impl ScrollViewportSyncState {
    /// Initializes synchronized state from resolved metrics and device chrome.
    pub fn new(metrics: &ResolvedViewportMetrics, chrome: BrowserChromeInsets) -> Self {
        Self {
            chrome,
            layout_scroll_offset: Point::ZERO,
            zoom_state: ViewportZoomState::from_metrics(metrics),
            last_scroll_y: 0.0,
        }
    }

    /// Updates browser top/bottom toolbar visibility ratio smoothly from vertical scroll delta
    /// (collapses toolbars when scrolling down, reveals when scrolling up).
    pub fn update_from_scroll(&mut self, clamped_scroll: &BoundaryClampedScroll) {
        self.layout_scroll_offset = clamped_scroll.new_offset;
        let dy = clamped_scroll.new_offset.y - self.last_scroll_y;
        self.last_scroll_y = clamped_scroll.new_offset.y;

        if dy.abs() <= VIEWPORT_GEOM_EPSILON {
            return;
        }
        if clamped_scroll.new_offset.y <= 4.0 {
            self.chrome.top_controls_shown_ratio = 1.0;
            self.chrome.bottom_controls_shown_ratio = 1.0;
            return;
        }
        let top_h = self.chrome.top_controls_height_px.max(1.0);
        let next_top = (self.chrome.top_controls_shown_ratio - dy / top_h).clamp(0.0, 1.0);
        self.chrome.top_controls_shown_ratio = next_top;

        let bot_h = self.chrome.bottom_controls_height_px.max(1.0);
        let next_bot = (self.chrome.bottom_controls_shown_ratio - dy / bot_h).clamp(0.0, 1.0);
        self.chrome.bottom_controls_shown_ratio = next_bot;
    }

    /// Computes live dynamic viewport height (`100dvh`) given current toolbar ratio.
    pub fn current_dynamic_height_px(&self, base_safe_height: f32) -> f32 {
        (sanitize_nonneg_f32(base_safe_height, 844.0) - self.chrome.current_shown_height())
            .max(MIN_SAFE_LAYOUT_HEIGHT_PX.min(base_safe_height))
    }
}

/// Complete snapshot produced by [`MobileViewportPipeline`] after viewport resolution,
/// boundary containment, and scroll registry binding.
#[derive(Debug, Clone, PartialEq)]
pub struct MobileViewportSnapshot {
    pub metrics: ResolvedViewportMetrics,
    pub containment: ContainmentReport,
    pub scroll_registry: ScrollChainRegistry,
    pub root_bounds: ScrollBounds,
    pub audit_findings: Vec<ViewportAuditFinding>,
}

impl MobileViewportSnapshot {
    /// Returns `true` when the page's horizontal root scroll is strictly locked (`0.0`).
    #[inline]
    pub fn is_horizontally_contained(&self) -> bool {
        self.containment.extent.is_horizontally_locked()
    }

    /// Dispatches a scroll input delta through `arbiter` against this snapshot's
    /// nested scroll chain registry.
    pub fn dispatch_scroll(
        &mut self,
        arbiter: &mut AxisLockGestureArbiter,
        input: ScrollInputDelta,
    ) -> BoundaryClampedScroll {
        arbiter.process_delta_with_chain(input, &mut self.scroll_registry)
    }

    /// Returns the number of explicit horizontal inner scroll containers preserved.
    #[inline]
    pub fn inner_scroller_count(&self) -> usize {
        self.containment.inner_scrollers.len()
    }
}

/// Unified coordinator binding [`ResponsiveViewportResolver`], [`MobileViewportGuard`],
/// and [`AxisLockGestureArbiter`] into a single mobile layout boundary pipeline.
#[derive(Debug, Clone)]
pub struct MobileViewportPipeline {
    resolver: ResponsiveViewportResolver,
    containment_template: ViewportContainmentConfig,
    axis_lock_config: AxisLockConfig,
}

impl Default for MobileViewportPipeline {
    fn default() -> Self {
        Self::new(
            ViewportContainmentConfig::default(),
            AxisLockConfig::default(),
        )
    }
}

impl MobileViewportPipeline {
    /// Creates a new [`MobileViewportPipeline`].
    pub fn new(
        containment_template: ViewportContainmentConfig,
        axis_lock_config: AxisLockConfig,
    ) -> Self {
        Self {
            resolver: ResponsiveViewportResolver::new(),
            containment_template,
            axis_lock_config,
        }
    }

    /// Resolves responsive viewport metrics from a `DomTree` and `DeviceViewportEnvironment`.
    pub fn resolve_viewport(
        &self,
        dom: &DomTree,
        env: &DeviceViewportEnvironment,
    ) -> ResolvedViewportMetrics {
        self.resolver.resolve_from_dom(dom, env)
    }

    /// Creates a fresh [`AxisLockGestureArbiter`] configured by this pipeline.
    pub fn create_arbiter(&self) -> AxisLockGestureArbiter {
        AxisLockGestureArbiter::new(self.axis_lock_config)
    }

    /// Runs full mobile boundary containment on `layout_root`, binds the nested
    /// [`ScrollChainRegistry`], and produces structured audit findings.
    pub fn contain_and_bind(
        &self,
        dom: &DomTree,
        style_tree: &StyleTree,
        layout_root: &mut LayoutBox,
        metrics: &ResolvedViewportMetrics,
    ) -> Result<MobileViewportSnapshot, MobileViewportError> {
        let mut cfg = self.containment_template.clone();
        cfg.viewport_width = metrics.layout_viewport_width;
        cfg.viewport_height = metrics.layout_viewport_height;

        let guard = MobileViewportGuard::new(cfg);
        let containment = guard.enforce_and_measure(dom, style_tree, layout_root)?;
        let root_bounds = ScrollBounds::from_contained_extent(&containment.extent);
        let scroll_registry = ScrollChainRegistry::from_report(&containment, metrics.layout_size());
        let audit_findings = build_audit_findings(metrics, &containment);

        Ok(MobileViewportSnapshot {
            metrics: metrics.clone(),
            containment,
            scroll_registry,
            root_bounds,
            audit_findings,
        })
    }
}

fn build_audit_findings(
    metrics: &ResolvedViewportMetrics,
    report: &ContainmentReport,
) -> Vec<ViewportAuditFinding> {
    let mut findings = Vec::new();
    for diag in &metrics.diagnostics {
        let severity = match diag.kind {
            ViewportWarningKind::AccessibilityZoomLocked => ViewportAuditSeverity::Warning,
            ViewportWarningKind::NonFiniteOrNegativeWidth
            | ViewportWarningKind::NonFiniteOrNegativeHeight
            | ViewportWarningKind::InvalidScaleToken => ViewportAuditSeverity::Critical,
            _ => ViewportAuditSeverity::Info,
        };
        findings.push(ViewportAuditFinding {
            severity,
            code: "META_VIEWPORT_DIAGNOSTIC",
            message: format!("{}: {}", diag.key, diag.detail),
            node_id: None,
            overflow_px: 0.0,
        });
    }

    for rec in &report.records {
        if rec.overflow_px_before > 1.0 && rec.class.requires_containment() {
            findings.push(ViewportAuditFinding {
                severity: if rec.overflow_px_after > 1.0 {
                    ViewportAuditSeverity::Critical
                } else {
                    ViewportAuditSeverity::Warning
                },
                code: match rec.class {
                    BoxOverflowClass::ViewportUnitPaddingBloat => "MOBILE_100VW_PADDING_BLOAT",
                    BoxOverflowClass::UnconstrainedReplaced => "MOBILE_UNCONSTRAINED_MEDIA",
                    BoxOverflowClass::WidePreformattedCode => "MOBILE_WIDE_PRE_CODE",
                    BoxOverflowClass::NonWrappingInlineControl => "MOBILE_NOWRAP_CONTROL",
                    BoxOverflowClass::WideTableOverflow => "MOBILE_WIDE_TABLE",
                    BoxOverflowClass::UnwrappedFlexRow => "MOBILE_UNWRAPPED_FLEX",
                    BoxOverflowClass::WideGridTrackOverflow => "MOBILE_WIDE_GRID",
                    _ => "MOBILE_HORIZONTAL_OVERFLOW",
                },
                message: format!(
                    "contained {:?} ({:?}): before={:.1}px -> after={:.1}px",
                    rec.class, rec.action_taken, rec.overflow_px_before, rec.overflow_px_after
                ),
                node_id: rec.node_id,
                overflow_px: rec.overflow_px_before,
            });
        }
    }

    findings
}

// ============================================================================
// Section 7: Fixed & Sticky Viewport Pinning and Safe-Area Collision Guard
// ============================================================================

/// Edge to which a `position: fixed` element is pinned inside the mobile screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FixedEdgePin {
    TopBanner,
    BottomBanner,
    LeftRail,
    RightRail,
    FullViewportOverlay,
    FloatingCorner,
}

/// Summary of a contained `position: fixed` or `position: sticky` box.
#[derive(Debug, Clone, PartialEq)]
pub struct PinnedBoxReport {
    pub box_index: usize,
    pub node_id: Option<NodeId>,
    pub position_mode: Position,
    pub pin_kind: FixedEdgePin,
    pub original_rect: Rect,
    pub contained_rect: Rect,
    pub clamped_horizontally: bool,
    pub covers_excessive_viewport: bool,
}

/// Report produced by [`FixedStickyViewportGuard`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ViewportPinningReport {
    pub fixed_boxes: Vec<PinnedBoxReport>,
    pub sticky_boxes: Vec<PinnedBoxReport>,
    pub clamped_count: usize,
    pub excessive_overlay_count: usize,
}

/// Guards `position: fixed` and `position: sticky` boxes against overflowing
/// mobile screen boundaries, notch safe-area collisions, and excessive viewport coverage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedStickyViewportGuard {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub safe_area: SafeAreaInsets,
    pub excessive_coverage_ratio: f32,
}

impl Default for FixedStickyViewportGuard {
    fn default() -> Self {
        Self {
            viewport_width: 390.0,
            viewport_height: 844.0,
            safe_area: SafeAreaInsets::default(),
            excessive_coverage_ratio: 0.75,
        }
    }
}

impl FixedStickyViewportGuard {
    /// Creates a guard from [`ResolvedViewportMetrics`].
    pub fn from_metrics(metrics: &ResolvedViewportMetrics) -> Self {
        Self {
            viewport_width: metrics.layout_viewport_width,
            viewport_height: metrics.layout_viewport_height,
            safe_area: metrics.effective_safe_area,
            excessive_coverage_ratio: 0.75,
        }
    }

    /// Iteratively inspects and clamps `position: fixed` and `position: sticky`
    /// boxes inside `[safe_left, viewport_width - safe_right]`.
    pub fn enforce_pins(
        &self,
        layout_root: &mut LayoutBox,
        style_tree: &StyleTree,
        dom_cache: &DomSemanticCache,
    ) -> ViewportPinningReport {
        let mut report = ViewportPinningReport::default();
        let vw = sanitize_nonneg_f32(self.viewport_width, 390.0).max(1.0);
        let vh = sanitize_nonneg_f32(self.viewport_height, 844.0).max(1.0);
        let safe_left = self.safe_area.left.min(vw * 0.25);
        let safe_right = (vw - self.safe_area.right.min(vw * 0.25)).max(safe_left + 1.0);
        let safe_w = safe_right - safe_left;

        let mut stack: Vec<(&mut LayoutBox, usize)> = vec![(layout_root, 0)];
        let mut idx = 0usize;

        while let Some((node, depth)) = stack.pop() {
            let box_index = idx;
            idx += 1;
            let style = node.effective_style(style_tree);
            let role = node.node_id().and_then(|id| dom_cache.get(id));

            let is_offscreen_drawer = depth > 0
                && assess_offscreen_decorative(node, style, role, vw).is_offscreen_decorative;

            if !is_offscreen_drawer
                && matches!(node.position_mode, Position::Fixed | Position::Sticky)
            {
                let orig = sanitize_rect(node.dimensions.border_box());
                let mut clamped_h = false;

                if orig.x() < safe_left - VIEWPORT_GEOM_EPSILON {
                    let dx = safe_left - orig.x();
                    node.dimensions.content.origin.x += dx;
                    for run in &mut node.text_runs {
                        run.rect.origin.x += dx;
                    }
                    clamped_h = true;
                }

                let cur = sanitize_rect(node.dimensions.border_box());
                if cur.right() > safe_right + VIEWPORT_GEOM_EPSILON {
                    let chrome = horizontal_chrome_width(node);
                    let max_cw = (safe_right - cur.x() - chrome).max(0.0).min(safe_w);
                    if node.dimensions.content.size.width > max_cw + VIEWPORT_GEOM_EPSILON {
                        node.dimensions.content.size.width = max_cw;
                        clamp_direct_text_runs_to_content_box(node);
                        clamped_h = true;
                    }
                }

                let final_rect = sanitize_rect(node.dimensions.border_box());
                let pin_kind = classify_fixed_pin(final_rect, vw, vh);
                let vp_area = (vw * vh).max(1.0);
                let box_area = final_rect.width() * final_rect.height();
                let excessive = node.position_mode == Position::Fixed
                    && (box_area / vp_area) >= self.excessive_coverage_ratio
                    && !matches!(pin_kind, FixedEdgePin::FullViewportOverlay);

                if clamped_h {
                    report.clamped_count += 1;
                }
                if excessive {
                    report.excessive_overlay_count += 1;
                }

                let entry = PinnedBoxReport {
                    box_index,
                    node_id: node.node_id(),
                    position_mode: node.position_mode,
                    pin_kind,
                    original_rect: orig,
                    contained_rect: final_rect,
                    clamped_horizontally: clamped_h,
                    covers_excessive_viewport: excessive,
                };
                if node.position_mode == Position::Fixed {
                    report.fixed_boxes.push(entry);
                } else {
                    report.sticky_boxes.push(entry);
                }
            }

            for child in node.children.iter_mut().rev() {
                stack.push((child, depth + 1));
            }
        }

        report
    }

    /// Resolves the live painted Y offset for a `position: sticky` element inside
    /// a vertical scrollport at `scroll_y`, clamped to its containing block.
    pub fn compute_sticky_y_offset(
        &self,
        box_rest_top: f32,
        box_height: f32,
        containing_block: Rect,
        sticky_top_inset: Option<f32>,
        sticky_bottom_inset: Option<f32>,
        scroll_y: f32,
    ) -> f32 {
        let sy = sanitize_finite_f32(scroll_y, 0.0).max(0.0);
        let vh = sanitize_nonneg_f32(self.viewport_height, 844.0);
        let cb_top = sanitize_finite_f32(containing_block.y(), 0.0);
        let cb_bottom = sanitize_finite_f32(containing_block.bottom(), cb_top).max(cb_top);

        let mut y = box_rest_top;
        if let Some(top_in) = sticky_top_inset {
            let min_pinned = sy + top_in.max(self.safe_area.top);
            let max_in_cb = (cb_bottom - box_height).max(cb_top);
            if min_pinned > y {
                y = min_pinned.min(max_in_cb);
            }
        }
        if let Some(bot_in) = sticky_bottom_inset {
            let max_pinned = sy + vh - bot_in.max(self.safe_area.bottom) - box_height;
            if max_pinned < y {
                y = max_pinned.max(cb_top);
            }
        }
        y
    }
}

fn classify_fixed_pin(rect: Rect, vw: f32, vh: f32) -> FixedEdgePin {
    let full_w = rect.width() >= vw * 0.9;
    let full_h = rect.height() >= vh * 0.9;
    if full_w && full_h {
        FixedEdgePin::FullViewportOverlay
    } else if full_w && rect.y() <= vh * 0.25 {
        FixedEdgePin::TopBanner
    } else if full_w && rect.bottom() >= vh * 0.75 {
        FixedEdgePin::BottomBanner
    } else if rect.x() <= vw * 0.15 && rect.height() >= vh * 0.5 {
        FixedEdgePin::LeftRail
    } else if rect.right() >= vw * 0.85 && rect.height() >= vh * 0.5 {
        FixedEdgePin::RightRail
    } else {
        FixedEdgePin::FloatingCorner
    }
}

// ============================================================================
// Section 8: Mobile Text Autosizing & Overlong Token Reflow
// ============================================================================

/// Configuration for Blink-style mobile text autosizing when a page lacks a
/// responsive viewport meta tag and renders at a wider legacy layout width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextAutosizeConfig {
    pub enabled: bool,
    pub device_width_dip: f32,
    pub layout_width_px: f32,
    pub min_boost_multiplier: f32,
    pub max_boost_multiplier: f32,
    pub min_cluster_text_chars: usize,
    pub min_font_size_px: f32,
    pub max_font_size_px: f32,
}

impl Default for TextAutosizeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            device_width_dip: 390.0,
            layout_width_px: 980.0,
            min_boost_multiplier: 1.0,
            max_boost_multiplier: 2.8,
            min_cluster_text_chars: 120,
            min_font_size_px: 10.0,
            max_font_size_px: 48.0,
        }
    }
}

impl TextAutosizeConfig {
    /// Derives an autosizing config from [`ResolvedViewportMetrics`].
    pub fn from_metrics(metrics: &ResolvedViewportMetrics) -> Self {
        Self {
            enabled: metrics.requires_horizontal_shrink,
            device_width_dip: metrics.dip_screen_size.width,
            layout_width_px: metrics.layout_viewport_width,
            ..Self::default()
        }
    }

    /// Computes the raw scale boost factor `(layout_width / device_width)` clamped
    /// to `[min_boost_multiplier, max_boost_multiplier]`.
    pub fn target_multiplier(&self) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        let dw = sanitize_nonneg_f32(self.device_width_dip, 390.0).max(1.0);
        let lw = sanitize_nonneg_f32(self.layout_width_px, dw).max(dw);
        (lw / dw).clamp(self.min_boost_multiplier, self.max_boost_multiplier)
    }
}

/// Report describing text-run autosizing and overlong-token clamping adjustments.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextAutosizeReport {
    pub multiplier_applied: f32,
    pub clusters_boosted: usize,
    pub runs_resized: usize,
    pub runs_wrapped_for_viewport: usize,
}

/// Mobile Text Autosizer & Overlong Unbroken Token Reflower.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MobileTextAutosizer {
    config: TextAutosizeConfig,
}

impl Default for MobileTextAutosizer {
    fn default() -> Self {
        Self::new(TextAutosizeConfig::default())
    }
}

impl MobileTextAutosizer {
    /// Creates a new [`MobileTextAutosizer`].
    pub const fn new(config: TextAutosizeConfig) -> Self {
        Self { config }
    }

    /// Applies mobile text autosizing to eligible paragraph clusters and wraps
    /// overlong unbroken text runs so no boosted line breaches `max_line_width`.
    pub fn apply(
        &self,
        layout_root: &mut LayoutBox,
        style_tree: &StyleTree,
        max_line_width: f32,
    ) -> TextAutosizeReport {
        let mut report = TextAutosizeReport {
            multiplier_applied: self.config.target_multiplier(),
            ..TextAutosizeReport::default()
        };
        let mult = report.multiplier_applied;
        let line_cap = sanitize_nonneg_f32(max_line_width, self.config.layout_width_px).max(40.0);

        let mut stack: Vec<&mut LayoutBox> = vec![layout_root];
        while let Some(node) = stack.pop() {
            let total_chars: usize = node.text_runs.iter().map(|r| r.text.chars().count()).sum();

            if mult > 1.02 && total_chars >= self.config.min_cluster_text_chars {
                let mut cluster_changed = false;
                for run in &mut node.text_runs {
                    let next_fs = (run.font_size * mult)
                        .clamp(self.config.min_font_size_px, self.config.max_font_size_px);
                    if (next_fs - run.font_size).abs() > 0.1 {
                        let scale = next_fs / run.font_size.max(1.0);
                        run.font_size = next_fs;
                        run.rect.size.width = (run.rect.size.width * scale).min(line_cap);
                        run.rect.size.height *= scale;
                        report.runs_resized += 1;
                        cluster_changed = true;
                    }
                }
                if cluster_changed {
                    report.clusters_boosted += 1;
                }
            }

            // Ensure no text run in this node exceeds `line_cap` horizontally.
            let box_avail = node
                .dimensions
                .content
                .width()
                .max(0.0)
                .min(line_cap);
            if box_avail >= 24.0
                && node
                    .text_runs
                    .iter()
                    .any(|r| r.rect.width() > box_avail + VIEWPORT_GEOM_EPSILON)
            {
                let style = node.effective_style(style_tree).cloned();
                if reflow_box_text_runs_to_width(node, style.as_ref(), box_avail) {
                    report.runs_wrapped_for_viewport += 1;
                }
            }

            for child in node.children.iter_mut().rev() {
                stack.push(child);
            }
        }

        report
    }
}

// ============================================================================
// Section 9: Mobile Tap-Target Accessibility & Spacing Auditor
// ============================================================================

/// Kind of mobile tap-target usability issue detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TapTargetIssueKind {
    /// Interactive target is smaller than WCAG 2.2 minimum (`24x24` CSS px).
    BelowMinimumSize,
    /// Interactive target is smaller than Android/Material recommended (`44x44` / `48x48` CSS px).
    BelowRecommendedSize,
    /// Interactive target extends outside mobile viewport horizontal bounds.
    ClippedAtViewportEdge,
    /// Two neighboring interactive targets are closer than minimum spacing (`8px`).
    CrowdedNeighbors,
}

/// Single tap-target audit record.
#[derive(Debug, Clone, PartialEq)]
pub struct TapTargetIssue {
    pub kind: TapTargetIssueKind,
    pub node_id: Option<NodeId>,
    pub tag_name: String,
    pub rect: Rect,
    pub neighbor_node_id: Option<NodeId>,
    pub detail: String,
}

/// Summary of mobile tap-target usability across a contained `LayoutBox` tree.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TapTargetAuditReport {
    pub interactive_targets_scanned: usize,
    pub passing_targets: usize,
    pub issues: Vec<TapTargetIssue>,
}

/// Mobile Tap-Target Size & Spacing Analyzer (WCAG 2.2 / Material Touch Target rules).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchTargetAnalyzer {
    pub viewport_width: f32,
    pub min_wcag_size_px: f32,
    pub recommended_size_px: f32,
    pub min_spacing_px: f32,
}

impl Default for TouchTargetAnalyzer {
    fn default() -> Self {
        Self {
            viewport_width: 390.0,
            min_wcag_size_px: 24.0,
            recommended_size_px: 44.0,
            min_spacing_px: 8.0,
        }
    }
}

impl TouchTargetAnalyzer {
    /// Creates an analyzer for a specific mobile viewport width.
    pub fn for_viewport(viewport_width: f32) -> Self {
        Self {
            viewport_width: sanitize_nonneg_f32(viewport_width, 390.0).max(1.0),
            ..Self::default()
        }
    }

    /// Scans `layout_root` iteratively for interactive tap targets (`<a>`, `<button>`,
    /// `<input>`, `<select>`, `<textarea>`), validating sizes, viewport edge containment,
    /// and neighbor spacing via sorted Y-band sweep.
    pub fn audit(
        &self,
        dom: &DomTree,
        style_tree: &StyleTree,
        layout_root: &LayoutBox,
    ) -> TapTargetAuditReport {
        let dom_cache = DomSemanticCache::build(dom, DEFAULT_MAX_TRAVERSAL_NODES);
        let mut targets: Vec<(Option<NodeId>, String, Rect)> = Vec::new();
        let mut stack = vec![layout_root];

        while let Some(node) = stack.pop() {
            let style = node.effective_style(style_tree);
            let role = node.node_id().and_then(|id| dom_cache.get(id));
            if let Some(r) = role
                && r.tag_category.is_inline_control()
                && !style.is_some_and(|s| s.pointer_events_none)
                && !assess_offscreen_decorative(node, style, Some(r), self.viewport_width)
                    .is_offscreen_decorative
            {
                let rect = sanitize_rect(node.dimensions.border_box());
                if rect.width() > 0.0 && rect.height() > 0.0 {
                    targets.push((
                        node.node_id(),
                        r.tag_name.clone().unwrap_or_else(|| "control".to_string()),
                        rect,
                    ));
                }
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }

        let mut report = TapTargetAuditReport {
            interactive_targets_scanned: targets.len(),
            passing_targets: 0,
            issues: Vec::new(),
        };
        let mut flagged: HashSet<usize> = HashSet::new();

        for (i, (nid, tag, rect)) in targets.iter().enumerate() {
            if rect.x() < -VIEWPORT_GEOM_EPSILON
                || rect.right() > self.viewport_width + VIEWPORT_GEOM_EPSILON
            {
                flagged.insert(i);
                report.issues.push(TapTargetIssue {
                    kind: TapTargetIssueKind::ClippedAtViewportEdge,
                    node_id: *nid,
                    tag_name: tag.clone(),
                    rect: *rect,
                    neighbor_node_id: None,
                    detail: format!(
                        "target [{:.1}, {:.1}] crosses viewport [0, {:.1}]",
                        rect.x(),
                        rect.right(),
                        self.viewport_width
                    ),
                });
            }

            if rect.width() < self.min_wcag_size_px || rect.height() < self.min_wcag_size_px {
                flagged.insert(i);
                report.issues.push(TapTargetIssue {
                    kind: TapTargetIssueKind::BelowMinimumSize,
                    node_id: *nid,
                    tag_name: tag.clone(),
                    rect: *rect,
                    neighbor_node_id: None,
                    detail: format!(
                        "size {:.1}x{:.1}px is below WCAG minimum {:.1}px",
                        rect.width(),
                        rect.height(),
                        self.min_wcag_size_px
                    ),
                });
            } else if rect.width() < self.recommended_size_px
                || rect.height() < self.recommended_size_px
            {
                flagged.insert(i);
                report.issues.push(TapTargetIssue {
                    kind: TapTargetIssueKind::BelowRecommendedSize,
                    node_id: *nid,
                    tag_name: tag.clone(),
                    rect: *rect,
                    neighbor_node_id: None,
                    detail: format!(
                        "size {:.1}x{:.1}px is below recommended {:.1}px mobile target",
                        rect.width(),
                        rect.height(),
                        self.recommended_size_px
                    ),
                });
            }
        }

        // Sweep-line sorted by Y-origin to check neighbor spacing in near-linear time.
        let mut order: Vec<usize> = (0..targets.len()).collect();
        order.sort_by(|&a, &b| {
            targets[a]
                .2
                .y()
                .partial_cmp(&targets[b].2.y())
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        for pos_a in 0..order.len() {
            let ia = order[pos_a];
            let (nid_a, ref tag_a, rect_a) = targets[ia];
            for &ib in &order[(pos_a + 1)..] {
                let (nid_b, _, rect_b) = &targets[ib];
                if rect_b.y() - rect_a.bottom() > self.min_spacing_px {
                    break;
                }
                let gap = rect_edge_distance(rect_a, *rect_b);
                if gap < self.min_spacing_px
                    && (rect_a.width() < self.min_wcag_size_px
                        || rect_b.width() < self.min_wcag_size_px
                        || rect_a.height() < self.min_wcag_size_px
                        || rect_b.height() < self.min_wcag_size_px)
                {
                    flagged.insert(ia);
                    flagged.insert(ib);
                    report.issues.push(TapTargetIssue {
                        kind: TapTargetIssueKind::CrowdedNeighbors,
                        node_id: nid_a,
                        tag_name: tag_a.clone(),
                        rect: rect_a,
                        neighbor_node_id: *nid_b,
                        detail: format!(
                            "edge gap {:.1}px is below {:.1}px spacing threshold",
                            gap, self.min_spacing_px
                        ),
                    });
                }
            }
        }

        report.passing_targets = targets.len().saturating_sub(flagged.len());
        report
    }
}

fn rect_edge_distance(a: Rect, b: Rect) -> f32 {
    let dx = (b.x() - a.right()).max(a.x() - b.right()).max(0.0);
    let dy = (b.y() - a.bottom()).max(a.y() - b.bottom()).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

// ============================================================================
// Section 10: Viewport Transitions, Media Breakpoints & Revalidation Planner
// ============================================================================

/// Device screen orientation derived from DIP screen dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenOrientation {
    Portrait,
    Landscape,
}

impl ScreenOrientation {
    /// Determines orientation from screen dimensions.
    pub fn from_size(size: Size) -> Self {
        if size.width > size.height {
            Self::Landscape
        } else {
            Self::Portrait
        }
    }
}

/// Invalidations required when viewport metrics transition (e.g. rotation, IME, toolbar scroll).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewportTransitionAction {
    /// Metrics did not change meaningfully; reuse existing layout and scroll bounds.
    NoOp,
    /// Only visual viewport / zoom / `100dvh` toolbar changed; no layout tree rebuild needed.
    VisualViewportOrDvhOnly,
    /// Boundary clamping / re-containment pass suffices (e.g. small width tweak).
    BoundaryRecontainmentOnly,
    /// Layout viewport width or height changed (`resizes-content`, rotation); full relayout needed.
    FullStyleAndLayoutRecalc,
}

/// Plan produced by comparing previous and next [`ResolvedViewportMetrics`].
#[derive(Debug, Clone, PartialEq)]
pub struct MobileLayoutRevalidationPlan {
    pub action: ViewportTransitionAction,
    pub orientation_changed: bool,
    pub layout_width_delta: f32,
    pub layout_height_delta: f32,
    pub visual_height_delta: f32,
    pub safe_area_changed: bool,
    pub new_orientation: ScreenOrientation,
}

/// Computes the exact revalidation plan when transitioning between two [`ResolvedViewportMetrics`].
pub fn plan_viewport_revalidation(
    prev: &ResolvedViewportMetrics,
    next: &ResolvedViewportMetrics,
) -> MobileLayoutRevalidationPlan {
    let prev_orient = ScreenOrientation::from_size(prev.dip_screen_size);
    let new_orientation = ScreenOrientation::from_size(next.dip_screen_size);
    let orientation_changed = prev_orient != new_orientation;

    let layout_width_delta = (next.layout_viewport_width - prev.layout_viewport_width).abs();
    let layout_height_delta = (next.layout_viewport_height - prev.layout_viewport_height).abs();
    let visual_height_delta = (next.visual_viewport_height - prev.visual_viewport_height).abs();
    let safe_area_changed = prev.effective_safe_area != next.effective_safe_area;
    let dvh_changed = (next.css_dvh_px - prev.css_dvh_px).abs() > 0.01;

    let action = if orientation_changed
        || layout_width_delta > 1.0
        || layout_height_delta > 1.0
        || safe_area_changed
    {
        ViewportTransitionAction::FullStyleAndLayoutRecalc
    } else if layout_width_delta > VIEWPORT_GEOM_EPSILON {
        ViewportTransitionAction::BoundaryRecontainmentOnly
    } else if visual_height_delta > 0.5
        || dvh_changed
        || (next.effective_scale - prev.effective_scale).abs() > 0.001
    {
        ViewportTransitionAction::VisualViewportOrDvhOnly
    } else {
        ViewportTransitionAction::NoOp
    };

    MobileLayoutRevalidationPlan {
        action,
        orientation_changed,
        layout_width_delta,
        layout_height_delta,
        visual_height_delta,
        safe_area_changed,
        new_orientation,
    }
}

/// Evaluates common CSS responsive media query conditions against [`ResolvedViewportMetrics`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResponsiveMediaQuerySnapshot {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub orientation: ScreenOrientation,
    pub is_coarse_pointer: bool,
    pub has_hover: bool,
}

impl ResponsiveMediaQuerySnapshot {
    /// Builds a mobile touch media query snapshot from resolved metrics.
    pub fn mobile_touch(metrics: &ResolvedViewportMetrics) -> Self {
        Self {
            viewport_width: metrics.layout_viewport_width,
            viewport_height: metrics.layout_viewport_height,
            orientation: ScreenOrientation::from_size(metrics.dip_screen_size),
            is_coarse_pointer: true,
            has_hover: false,
        }
    }

    /// Evaluates `(min-width <= width <= max-width)`.
    pub fn matches_width_range(&self, min_width: Option<f32>, max_width: Option<f32>) -> bool {
        let min_ok = min_width.is_none_or(|m| self.viewport_width + VIEWPORT_GEOM_EPSILON >= m);
        let max_ok = max_width.is_none_or(|m| self.viewport_width - VIEWPORT_GEOM_EPSILON <= m);
        min_ok && max_ok
    }
}

// ============================================================================
// Section 11: CSS Viewport Units (vw/vh/svh/lvh/dvh) & env() Safe-Area Solver
// ============================================================================

/// CSS viewport-percentage unit kind (CSS Values & Units Level 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssViewportUnit {
    Vw,
    Vh,
    Vmin,
    Vmax,
    Vi,
    Vb,
    Svw,
    Svh,
    Lvw,
    Lvh,
    Dvw,
    Dvh,
}

impl CssViewportUnit {
    /// Parses a CSS viewport unit suffix (case-insensitive).
    pub fn parse(unit: &str) -> Option<Self> {
        match unit.trim().to_ascii_lowercase().as_str() {
            "vw" => Some(Self::Vw),
            "vh" => Some(Self::Vh),
            "vmin" => Some(Self::Vmin),
            "vmax" => Some(Self::Vmax),
            "vi" => Some(Self::Vi),
            "vb" => Some(Self::Vb),
            "svw" => Some(Self::Svw),
            "svh" => Some(Self::Svh),
            "lvw" => Some(Self::Lvw),
            "lvh" => Some(Self::Lvh),
            "dvw" => Some(Self::Dvw),
            "dvh" => Some(Self::Dvh),
            _ => None,
        }
    }
}

/// Resolved 1% unit multipliers in CSS pixels for all CSS Values 4 viewport units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportUnitTable {
    pub vw: f32,
    pub vh: f32,
    pub svw: f32,
    pub svh: f32,
    pub lvw: f32,
    pub lvh: f32,
    pub dvw: f32,
    pub dvh: f32,
    pub vertical_writing_mode: bool,
}

impl ViewportUnitTable {
    /// Derives all viewport unit percentages from [`ResolvedViewportMetrics`].
    pub fn from_metrics(metrics: &ResolvedViewportMetrics, vertical_writing_mode: bool) -> Self {
        Self {
            vw: metrics.css_vw_px,
            vh: metrics.css_vh_px,
            svw: metrics.css_vw_px,
            svh: metrics.css_svh_px,
            lvw: metrics.css_vw_px,
            lvh: metrics.css_lvh_px,
            dvw: metrics.css_vw_px,
            dvh: metrics.css_dvh_px,
            vertical_writing_mode,
        }
    }

    /// Evaluates `amount * unit` in CSS pixels, clamping non-finite results to `0.0`.
    pub fn resolve(&self, amount: f32, unit: CssViewportUnit) -> f32 {
        let a = sanitize_finite_f32(amount, 0.0);
        let pct_px = match unit {
            CssViewportUnit::Vw => self.vw,
            CssViewportUnit::Vh => self.vh,
            CssViewportUnit::Vmin => self.vw.min(self.vh),
            CssViewportUnit::Vmax => self.vw.max(self.vh),
            CssViewportUnit::Vi => {
                if self.vertical_writing_mode {
                    self.vh
                } else {
                    self.vw
                }
            }
            CssViewportUnit::Vb => {
                if self.vertical_writing_mode {
                    self.vw
                } else {
                    self.vh
                }
            }
            CssViewportUnit::Svw => self.svw,
            CssViewportUnit::Svh => self.svh,
            CssViewportUnit::Lvw => self.lvw,
            CssViewportUnit::Lvh => self.lvh,
            CssViewportUnit::Dvw => self.dvw,
            CssViewportUnit::Dvh => self.dvh,
        };
        sanitize_finite_f32(a * pct_px, 0.0)
    }

    /// Resolves a `100vw` element's border-box width when combined with horizontal padding/border
    /// and clamps it cleanly to `viewport_width` if content-box bloat would overflow.
    pub fn clamp_full_viewport_width_with_chrome(
        &self,
        authored_vw: f32,
        horizontal_padding_and_border: f32,
        viewport_width: f32,
    ) -> f32 {
        let raw_content = self.resolve(authored_vw, CssViewportUnit::Vw).max(0.0);
        let chrome = sanitize_nonneg_f32(horizontal_padding_and_border, 0.0);
        let cap = sanitize_nonneg_f32(viewport_width, 390.0);
        if raw_content + chrome > cap {
            (cap - chrome).max(0.0)
        } else {
            raw_content
        }
    }
}

/// Known CSS `env(...)` environment variables for mobile notch and virtual keyboard insets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileCssEnvVar {
    SafeAreaInsetTop,
    SafeAreaInsetRight,
    SafeAreaInsetBottom,
    SafeAreaInsetLeft,
    KeyboardInsetTop,
    KeyboardInsetRight,
    KeyboardInsetBottom,
    KeyboardInsetLeft,
    KeyboardInsetWidth,
    KeyboardInsetHeight,
}

impl MobileCssEnvVar {
    /// Parses a CSS `env(...)` variable identifier.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "safe-area-inset-top" => Some(Self::SafeAreaInsetTop),
            "safe-area-inset-right" => Some(Self::SafeAreaInsetRight),
            "safe-area-inset-bottom" => Some(Self::SafeAreaInsetBottom),
            "safe-area-inset-left" => Some(Self::SafeAreaInsetLeft),
            "keyboard-inset-top" => Some(Self::KeyboardInsetTop),
            "keyboard-inset-right" => Some(Self::KeyboardInsetRight),
            "keyboard-inset-bottom" => Some(Self::KeyboardInsetBottom),
            "keyboard-inset-left" => Some(Self::KeyboardInsetLeft),
            "keyboard-inset-width" => Some(Self::KeyboardInsetWidth),
            "keyboard-inset-height" => Some(Self::KeyboardInsetHeight),
            _ => None,
        }
    }
}

/// Evaluates CSS `env(...)` mobile environment variables against [`ResolvedViewportMetrics`]
/// and [`ImeOcclusionState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeAreaEnvResolver {
    pub safe_area: SafeAreaInsets,
    pub ime: ImeOcclusionState,
    pub visual_viewport_size: Size,
}

impl SafeAreaEnvResolver {
    /// Creates a resolver from [`ResolvedViewportMetrics`] and active [`ImeOcclusionState`].
    pub fn from_metrics(metrics: &ResolvedViewportMetrics, ime: ImeOcclusionState) -> Self {
        Self {
            safe_area: metrics.effective_safe_area,
            ime,
            visual_viewport_size: metrics.visual_size(),
        }
    }

    /// Resolves `env(var_name, fallback_px)` in CSS pixels.
    pub fn resolve_env(&self, raw_name: &str, fallback_px: Option<f32>) -> f32 {
        let kb_h = self.ime.effective_occlusion_px(self.visual_viewport_size.height);
        let kb_w = if kb_h > 0.0 {
            self.visual_viewport_size.width
        } else {
            0.0
        };
        let kb_top = if kb_h > 0.0 {
            (self.visual_viewport_size.height - kb_h).max(0.0)
        } else {
            0.0
        };

        match MobileCssEnvVar::parse(raw_name) {
            Some(MobileCssEnvVar::SafeAreaInsetTop) => self.safe_area.top,
            Some(MobileCssEnvVar::SafeAreaInsetRight) => self.safe_area.right,
            Some(MobileCssEnvVar::SafeAreaInsetBottom) => self.safe_area.bottom,
            Some(MobileCssEnvVar::SafeAreaInsetLeft) => self.safe_area.left,
            Some(MobileCssEnvVar::KeyboardInsetTop) => kb_top,
            Some(MobileCssEnvVar::KeyboardInsetRight) => kb_w,
            Some(MobileCssEnvVar::KeyboardInsetBottom) => {
                if kb_h > 0.0 {
                    self.visual_viewport_size.height
                } else {
                    0.0
                }
            }
            Some(MobileCssEnvVar::KeyboardInsetLeft) => 0.0,
            Some(MobileCssEnvVar::KeyboardInsetWidth) => kb_w,
            Some(MobileCssEnvVar::KeyboardInsetHeight) => kb_h,
            None => sanitize_nonneg_f32(fallback_px.unwrap_or(0.0), 0.0),
        }
    }
}

// ============================================================================
// Section 12: Mobile Overlay Scrollbar & Overscroll Glow Solver
// ============================================================================

/// Configuration for overlay touch scrollbar indicator geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollIndicatorConfig {
    pub thumb_thickness_px: f32,
    pub track_margin_px: f32,
    pub min_thumb_length_px: f32,
    pub overscroll_glow_max_px: f32,
}

impl Default for ScrollIndicatorConfig {
    fn default() -> Self {
        Self {
            thumb_thickness_px: 4.0,
            track_margin_px: 3.0,
            min_thumb_length_px: 28.0,
            overscroll_glow_max_px: 48.0,
        }
    }
}

/// Computed overlay scrollbar thumb geometry for one scrollable axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollIndicatorTrack {
    pub visible: bool,
    pub thumb_rect: Rect,
    pub normalized_progress: f32,
}

/// Edge-glow / stretch intensity `[0.0..=1.0]` when user hits scroll boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OverscrollEdgeGlow {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

/// Complete visual overlay indicator state for a viewport or inner scroll container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollIndicatorState {
    pub horizontal: ScrollIndicatorTrack,
    pub vertical: ScrollIndicatorTrack,
    pub glow: OverscrollEdgeGlow,
}

/// Computes overlay scrollbar thumbs (including RTL horizontal mirroring) and
/// overscroll edge-glow intensities without allocating.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MobileScrollIndicatorSolver {
    config: ScrollIndicatorConfig,
}

impl Default for MobileScrollIndicatorSolver {
    fn default() -> Self {
        Self::new(ScrollIndicatorConfig::default())
    }
}

impl MobileScrollIndicatorSolver {
    /// Creates a new [`MobileScrollIndicatorSolver`].
    pub const fn new(config: ScrollIndicatorConfig) -> Self {
        Self { config }
    }

    /// Computes horizontal & vertical overlay scrollbar thumb rects and edge glows
    /// for `container_frame`, `bounds`, current `offset`, and optional `last_step`.
    pub fn compute(
        &self,
        container_frame: Rect,
        bounds: &ScrollBounds,
        offset: Point,
        last_step: Option<&BoundaryClampedScroll>,
    ) -> ScrollIndicatorState {
        let frame = sanitize_rect(container_frame);
        let clamped = bounds.clamp_offset(offset.x, offset.y);
        let thickness = sanitize_nonneg_f32(self.config.thumb_thickness_px, 4.0).max(1.0);
        let margin = sanitize_nonneg_f32(self.config.track_margin_px, 3.0);
        let min_len = sanitize_nonneg_f32(self.config.min_thumb_length_px, 28.0).max(4.0);

        let horizontal = compute_horizontal_thumb(
            frame,
            bounds,
            clamped.x,
            thickness,
            margin,
            min_len,
        );
        let vertical = compute_vertical_thumb(
            frame,
            bounds,
            clamped.y,
            thickness,
            margin,
            min_len,
        );
        let glow = compute_overscroll_glow(
            bounds,
            last_step,
            self.config.overscroll_glow_max_px,
        );

        ScrollIndicatorState {
            horizontal,
            vertical,
            glow,
        }
    }
}

fn compute_horizontal_thumb(
    frame: Rect,
    bounds: &ScrollBounds,
    scroll_x: f32,
    thickness: f32,
    margin: f32,
    min_len: f32,
) -> ScrollIndicatorTrack {
    let range = (bounds.max_x - bounds.min_x).max(0.0);
    if range <= VIEWPORT_GEOM_EPSILON || frame.width() <= margin * 2.0 + 4.0 {
        return ScrollIndicatorTrack {
            visible: false,
            thumb_rect: Rect::ZERO,
            normalized_progress: 0.0,
        };
    }

    let track_w = (frame.width() - margin * 2.0).max(min_len);
    let content_w = frame.width() + range;
    let thumb_w = (track_w * (frame.width() / content_w.max(1.0)))
        .clamp(min_len.min(track_w), track_w);
    let travel = (track_w - thumb_w).max(0.0);

    // In LTR: offset 0 -> left edge (progress 0), max_x -> right edge (progress 1).
    // In RTL: offset 0 -> right edge (progress 0 from right), min_x -> left edge (progress 1).
    let (progress, thumb_x) = if bounds.direction == Direction::Rtl {
        let p = ((-scroll_x) / range).clamp(0.0, 1.0);
        let right_end = frame.x() + margin + track_w;
        (p, right_end - thumb_w - p * travel)
    } else {
        let p = ((scroll_x - bounds.min_x) / range).clamp(0.0, 1.0);
        (p, frame.x() + margin + p * travel)
    };

    let thumb_y = (frame.bottom() - margin - thickness).max(frame.y());
    ScrollIndicatorTrack {
        visible: true,
        thumb_rect: Rect::new(thumb_x, thumb_y, thumb_w, thickness),
        normalized_progress: progress,
    }
}

fn compute_vertical_thumb(
    frame: Rect,
    bounds: &ScrollBounds,
    scroll_y: f32,
    thickness: f32,
    margin: f32,
    min_len: f32,
) -> ScrollIndicatorTrack {
    let range = (bounds.max_y - bounds.min_y).max(0.0);
    if range <= VIEWPORT_GEOM_EPSILON || frame.height() <= margin * 2.0 + 4.0 {
        return ScrollIndicatorTrack {
            visible: false,
            thumb_rect: Rect::ZERO,
            normalized_progress: 0.0,
        };
    }

    let track_h = (frame.height() - margin * 2.0).max(min_len);
    let content_h = frame.height() + range;
    let thumb_h = (track_h * (frame.height() / content_h.max(1.0)))
        .clamp(min_len.min(track_h), track_h);
    let travel = (track_h - thumb_h).max(0.0);
    let progress = ((scroll_y - bounds.min_y) / range).clamp(0.0, 1.0);
    let thumb_y = frame.y() + margin + progress * travel;
    let thumb_x = if bounds.direction == Direction::Rtl {
        frame.x() + margin
    } else {
        (frame.right() - margin - thickness).max(frame.x())
    };

    ScrollIndicatorTrack {
        visible: true,
        thumb_rect: Rect::new(thumb_x, thumb_y, thickness, thumb_h),
        normalized_progress: progress,
    }
}

fn compute_overscroll_glow(
    bounds: &ScrollBounds,
    last_step: Option<&BoundaryClampedScroll>,
    max_px: f32,
) -> OverscrollEdgeGlow {
    let Some(step) = last_step else {
        return OverscrollEdgeGlow::default();
    };
    let denom = sanitize_nonneg_f32(max_px, 48.0).max(1.0);
    let mut glow = OverscrollEdgeGlow::default();

    if bounds.can_scroll_x() {
        if step.hit_left_edge && step.unconsumed_dx < -VIEWPORT_GEOM_EPSILON {
            glow.left = ((-step.unconsumed_dx) / denom).clamp(0.0, 1.0);
        }
        if step.hit_right_edge && step.unconsumed_dx > VIEWPORT_GEOM_EPSILON {
            glow.right = (step.unconsumed_dx / denom).clamp(0.0, 1.0);
        }
    }
    if bounds.can_scroll_y() {
        if step.hit_top_edge && step.unconsumed_dy < -VIEWPORT_GEOM_EPSILON {
            glow.top = ((-step.unconsumed_dy) / denom).clamp(0.0, 1.0);
        }
        if step.hit_bottom_edge && step.unconsumed_dy > VIEWPORT_GEOM_EPSILON {
            glow.bottom = (step.unconsumed_dy / denom).clamp(0.0, 1.0);
        }
    }
    glow
}

// ============================================================================
// Section 13: Edge-Swipe Back-Navigation & Pull-to-Refresh Conflict Arbiter
// ============================================================================

/// Screen edge zone classification for browser-level edge gesture arbitration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeSwipeZone {
    LeftScreenEdge,
    RightScreenEdge,
    TopScreenEdge,
    Interior,
}

/// Resolution of whether a touch gesture belongs to web content scrolling,
/// browser edge back/forward navigation, or browser pull-to-refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeGestureDecision {
    /// Content (an inner horizontal scroller or root document) consumes the gesture.
    ContentScroll,
    /// Left/right edge swipe triggers browser history back/forward navigation.
    BrowserHistoryNavigation { forward: bool },
    /// Top downward overscroll at `scroll_y == 0` triggers browser pull-to-refresh.
    PullToRefresh,
}

/// Configuration for [`EdgeGestureConflictResolver`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeGestureConfig {
    pub edge_zone_width_px: f32,
    pub pull_to_refresh_min_dy_px: f32,
    pub enable_edge_history_swipe: bool,
    pub enable_pull_to_refresh: bool,
}

impl Default for EdgeGestureConfig {
    fn default() -> Self {
        Self {
            edge_zone_width_px: 24.0,
            pull_to_refresh_min_dy_px: 12.0,
            enable_edge_history_swipe: true,
            enable_pull_to_refresh: true,
        }
    }
}

/// Resolves gesture ownership between browser shell chrome (back-swipe, pull-to-refresh)
/// and page/carousel scrollers in [`ScrollChainRegistry`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeGestureConflictResolver {
    config: EdgeGestureConfig,
}

impl Default for EdgeGestureConflictResolver {
    fn default() -> Self {
        Self::new(EdgeGestureConfig::default())
    }
}

impl EdgeGestureConflictResolver {
    /// Creates a new [`EdgeGestureConflictResolver`].
    pub const fn new(config: EdgeGestureConfig) -> Self {
        Self { config }
    }

    /// Classifies the screen edge zone where a touch-down began.
    pub fn classify_touch_zone(&self, pointer_x: f32, pointer_y: f32, viewport_w: f32) -> EdgeSwipeZone {
        let px = sanitize_finite_f32(pointer_x, 0.0);
        let py = sanitize_finite_f32(pointer_y, 0.0);
        let vw = sanitize_nonneg_f32(viewport_w, 390.0).max(1.0);
        let edge_w = sanitize_nonneg_f32(self.config.edge_zone_width_px, 24.0).min(vw * 0.25);

        if px <= edge_w {
            EdgeSwipeZone::LeftScreenEdge
        } else if px >= vw - edge_w {
            EdgeSwipeZone::RightScreenEdge
        } else if py <= edge_w * 2.0 {
            EdgeSwipeZone::TopScreenEdge
        } else {
            EdgeSwipeZone::Interior
        }
    }

    /// Arbitrates whether a gesture starting at `(input.pointer_x, input.pointer_y)`
    /// with delta `(input.dx, input.dy)` should scroll page/carousel content or be
    /// yielded to browser navigation / pull-to-refresh.
    pub fn arbitrate(
        &self,
        input: &ScrollInputDelta,
        registry: &ScrollChainRegistry,
        viewport_w: f32,
    ) -> EdgeGestureDecision {
        let hit_idx = registry.hit_test_scroller(input.pointer_x, input.pointer_y);
        let chain = registry.ancestor_chain(hit_idx);
        let zone = self.classify_touch_zone(input.pointer_x, input.pointer_y, viewport_w);

        // 1. Check horizontal browser history back/forward swipe vs inner horizontal scroller.
        if self.config.enable_edge_history_swipe && input.dx.abs() > input.dy.abs() {
            let can_any_scroll_x = chain.iter().any(|&idx| {
                let node = &registry.nodes[idx];
                let (can_x, _) = node.bounds.can_consume_in_direction(node.offset, input.dx, 0.0);
                can_x
            });
            if !can_any_scroll_x {
                if zone == EdgeSwipeZone::LeftScreenEdge && input.dx < -VIEWPORT_GEOM_EPSILON {
                    return EdgeGestureDecision::BrowserHistoryNavigation { forward: false };
                }
                if zone == EdgeSwipeZone::RightScreenEdge && input.dx > VIEWPORT_GEOM_EPSILON {
                    return EdgeGestureDecision::BrowserHistoryNavigation { forward: true };
                }
            }
        }

        // 2. Check pull-to-refresh: only when pulling down (`dy < 0` in scroll coords, i.e.,
        // finger dragging downward), root is at top (`scroll_y <= 0`), no inner scroller can
        // scroll up, and `overscroll-behavior-y` permits chaining.
        if self.config.enable_pull_to_refresh
            && input.dy < -self.config.pull_to_refresh_min_dy_px
            && input.dy.abs() > input.dx.abs()
        {
            let root = registry.root();
            let root_at_top = root.offset.y <= root.bounds.min_y + VIEWPORT_GEOM_EPSILON;
            let any_inner_scrolls_up = chain.iter().any(|&idx| {
                let node = &registry.nodes[idx];
                let (_, can_y) = node.bounds.can_consume_in_direction(node.offset, 0.0, input.dy);
                can_y
            });
            let blocked_by_overscroll = chain.iter().any(|&idx| {
                registry.nodes[idx].overscroll_y != OverscrollBehavior::Auto
            });
            if root_at_top && !any_inner_scrolls_up && !blocked_by_overscroll {
                return EdgeGestureDecision::PullToRefresh;
            }
        }

        EdgeGestureDecision::ContentScroll
    }
}

// ============================================================================
// Section 14: Responsive Image Srcset/Sizes Selector & Keyboard Avoidance
// ============================================================================

/// Descriptor kind for a single HTML `<img srcset>` candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SrcsetDescriptor {
    /// Width descriptor (e.g. `800w`).
    WidthPx(f32),
    /// Pixel density descriptor (e.g. `2x`).
    Density(f32),
}

/// Parsed `<img srcset>` candidate URL and descriptor.
#[derive(Debug, Clone, PartialEq)]
pub struct SrcsetCandidate {
    pub url: String,
    pub descriptor: SrcsetDescriptor,
}

/// Parses an HTML `srcset` attribute string into validated [`SrcsetCandidate`] items.
pub fn parse_srcset_candidates(srcset: &str) -> Vec<SrcsetCandidate> {
    let mut out = Vec::new();
    for raw_entry in srcset.split(',') {
        let trimmed = raw_entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(url) = parts.next() else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let descriptor = match parts.next() {
            None => SrcsetDescriptor::Density(1.0),
            Some(tok) => {
                let low = tok.to_ascii_lowercase();
                if let Some(w_str) = low.strip_suffix('w')
                    && let Ok(w) = w_str.parse::<f32>()
                    && w.is_finite()
                    && w > 0.0
                {
                    SrcsetDescriptor::WidthPx(w)
                } else if let Some(x_str) = low.strip_suffix('x')
                    && let Ok(x) = x_str.parse::<f32>()
                    && x.is_finite()
                    && x > 0.0
                {
                    SrcsetDescriptor::Density(x)
                } else {
                    continue;
                }
            }
        };
        out.push(SrcsetCandidate {
            url: url.to_string(),
            descriptor,
        });
    }
    out
}

/// Evaluates an HTML `<img sizes="...">` media-condition list against `viewport_w`
/// and returns the effective CSS slot width in pixels.
pub fn evaluate_img_sizes_attribute(sizes: &str, viewport_w: f32) -> f32 {
    let vw = sanitize_nonneg_f32(viewport_w, 390.0).max(1.0);
    for raw_item in sizes.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        if let Some(close_idx) = item.rfind(')') {
            let cond = item[..=close_idx].trim();
            let len_part = item[close_idx + 1..].trim();
            if eval_simple_width_media_condition(cond, vw)
                && let Some(px) = parse_sizes_length_token(len_part, vw)
            {
                return px.min(vw);
            }
        } else if let Some(px) = parse_sizes_length_token(item, vw) {
            return px.min(vw);
        }
    }
    vw
}

fn eval_simple_width_media_condition(cond: &str, vw: f32) -> bool {
    let low = cond.trim().to_ascii_lowercase();
    let inner = low
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(&low)
        .trim();

    if let Some((prop, val_raw)) = inner.split_once(':') {
        let prop_t = prop.trim();
        let val_px = parse_sizes_length_token(val_raw.trim(), vw);
        return match (prop_t, val_px) {
            ("max-width", Some(limit)) => vw <= limit + VIEWPORT_GEOM_EPSILON,
            ("min-width", Some(limit)) => vw + VIEWPORT_GEOM_EPSILON >= limit,
            _ => false,
        };
    }
    false
}

fn parse_sizes_length_token(tok: &str, vw: f32) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(px_str) = low.strip_suffix("px")
        && let Ok(v) = px_str.trim().parse::<f32>()
        && v.is_finite()
        && v >= 0.0
    {
        return Some(v);
    }
    if let Some(vw_str) = low.strip_suffix("vw")
        && let Ok(v) = vw_str.trim().parse::<f32>()
        && v.is_finite()
        && v >= 0.0
    {
        return Some((v / 100.0) * vw);
    }
    if let Some(rem_str) = low.strip_suffix("rem")
        && let Ok(v) = rem_str.trim().parse::<f32>()
        && v.is_finite()
        && v >= 0.0
    {
        return Some(v * 16.0);
    }
    None
}

/// Selected responsive image candidate result.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaCandidateSelection {
    pub selected_url: String,
    pub target_pixel_width: f32,
    pub slot_css_width: f32,
    pub candidate_descriptor: SrcsetDescriptor,
}

/// Selects the optimal `srcset` candidate for mobile display given `sizes`,
/// `layout_viewport_width`, and `device_pixel_ratio`.
pub fn select_responsive_image_candidate(
    srcset: &str,
    sizes: Option<&str>,
    fallback_src: &str,
    viewport_w: f32,
    device_pixel_ratio: f32,
) -> MediaCandidateSelection {
    let dpr = sanitize_finite_f32(device_pixel_ratio, 1.0).clamp(1.0, 4.0);
    let slot_w = sizes
        .map(|s| evaluate_img_sizes_attribute(s, viewport_w))
        .unwrap_or_else(|| sanitize_nonneg_f32(viewport_w, 390.0));
    let target_px = (slot_w * dpr).max(1.0);
    let candidates = parse_srcset_candidates(srcset);

    if candidates.is_empty() {
        return MediaCandidateSelection {
            selected_url: fallback_src.to_string(),
            target_pixel_width: target_px,
            slot_css_width: slot_w,
            candidate_descriptor: SrcsetDescriptor::Density(1.0),
        };
    }

    let mut best: Option<&SrcsetCandidate> = None;
    let mut best_score = f32::INFINITY;

    for cand in &candidates {
        let cand_px = match cand.descriptor {
            SrcsetDescriptor::WidthPx(w) => w,
            SrcsetDescriptor::Density(d) => slot_w * d,
        };
        // Prefer smallest candidate >= target_px; if none reach target_px, pick largest.
        let score = if cand_px >= target_px {
            cand_px - target_px
        } else {
            1.0e6 + (target_px - cand_px)
        };
        if score < best_score {
            best_score = score;
            best = Some(cand);
        }
    }

    let chosen = best.unwrap_or(&candidates[0]);
    MediaCandidateSelection {
        selected_url: chosen.url.clone(),
        target_pixel_width: target_px,
        slot_css_width: slot_w,
        candidate_descriptor: chosen.descriptor,
    }
}

/// Result of computing a safe vertical scroll adjustment so a focused form input
/// stays visible above the virtual keyboard and clear of fixed top/bottom bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyboardAvoidanceAdjustment {
    pub scroll_needed: bool,
    pub target_scroll_offset: Point,
    pub visible_band_top: f32,
    pub visible_band_bottom: f32,
    pub input_fully_visible: bool,
}

/// Computes bounded scroll adjustments to reveal focused form controls above mobile
/// soft keyboards and fixed banners without inducing horizontal scroll drift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyboardAvoidanceSolver {
    pub margin_above_keyboard_px: f32,
    pub margin_below_header_px: f32,
}

impl Default for KeyboardAvoidanceSolver {
    fn default() -> Self {
        Self {
            margin_above_keyboard_px: 16.0,
            margin_below_header_px: 12.0,
        }
    }
}

impl KeyboardAvoidanceSolver {
    /// Creates a new [`KeyboardAvoidanceSolver`].
    pub const fn new(margin_above_keyboard_px: f32, margin_below_header_px: f32) -> Self {
        Self {
            margin_above_keyboard_px,
            margin_below_header_px,
        }
    }

    /// Computes the safe target scroll offset for `focused_rect` (in document coordinates)
    /// inside `bounds`, keeping X strictly clamped and avoiding fixed header/footer bars
    /// plus `ime` keyboard occlusion.
    pub fn compute_scroll_adjustment(
        &self,
        focused_rect: Rect,
        current_scroll: Point,
        bounds: &ScrollBounds,
        metrics: &ResolvedViewportMetrics,
        pinning: Option<&ViewportPinningReport>,
    ) -> KeyboardAvoidanceAdjustment {
        let clamped_cur = bounds.clamp_offset(current_scroll.x, current_scroll.y);
        let vis_h = metrics.visual_viewport_height.max(40.0);

        let mut header_h = metrics.effective_safe_area.top;
        let mut footer_h = metrics.effective_safe_area.bottom;
        if let Some(pin) = pinning {
            for f in &pin.fixed_boxes {
                match f.pin_kind {
                    FixedEdgePin::TopBanner => {
                        header_h = header_h.max(f.contained_rect.bottom());
                    }
                    FixedEdgePin::BottomBanner => {
                        footer_h = footer_h.max((vis_h - f.contained_rect.y()).max(0.0));
                    }
                    _ => {}
                }
            }
        }

        let safe_top = (header_h + sanitize_nonneg_f32(self.margin_below_header_px, 12.0))
            .min(vis_h * 0.45);
        let safe_bottom = (vis_h - footer_h - sanitize_nonneg_f32(self.margin_above_keyboard_px, 16.0))
            .max(safe_top + 24.0);

        let rel_top = focused_rect.y() - clamped_cur.y;
        let rel_bottom = focused_rect.bottom() - clamped_cur.y;

        let mut desired_y = clamped_cur.y;
        if rel_bottom > safe_bottom {
            desired_y += rel_bottom - safe_bottom;
        } else if rel_top < safe_top {
            desired_y -= safe_top - rel_top;
        }

        // Only scroll horizontally if horizontal scrolling is explicitly allowed on bounds.
        let desired_x = if bounds.can_scroll_x() {
            let vis_w = metrics.visual_viewport_width.max(40.0);
            let rel_left = focused_rect.x() - clamped_cur.x;
            let rel_right = focused_rect.right() - clamped_cur.x;
            if rel_right > vis_w - 8.0 {
                clamped_cur.x + (rel_right - (vis_w - 8.0))
            } else if rel_left < 8.0 {
                clamped_cur.x - (8.0 - rel_left)
            } else {
                clamped_cur.x
            }
        } else {
            clamped_cur.x
        };

        let target = bounds.clamp_offset(desired_x, desired_y);
        let new_rel_top = focused_rect.y() - target.y;
        let new_rel_bottom = focused_rect.bottom() - target.y;

        KeyboardAvoidanceAdjustment {
            scroll_needed: (target.y - clamped_cur.y).abs() > VIEWPORT_GEOM_EPSILON
                || (target.x - clamped_cur.x).abs() > VIEWPORT_GEOM_EPSILON,
            target_scroll_offset: target,
            visible_band_top: safe_top,
            visible_band_bottom: safe_bottom,
            input_fully_visible: new_rel_top >= safe_top - VIEWPORT_GEOM_EPSILON
                && new_rel_bottom <= safe_bottom + VIEWPORT_GEOM_EPSILON,
        }
    }
}

// ============================================================================
// Section 15: CSSOM View scrollIntoView & Fragment Target Alignment Solver
// ============================================================================

/// CSSOM View vertical/inline alignment option for `scrollIntoView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollLogicalPosition {
    #[default]
    Start,
    Center,
    End,
    Nearest,
}

/// Request options for [`FragmentScrollTargetSolver`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollIntoViewOptions {
    pub block: ScrollLogicalPosition,
    pub inline: ScrollLogicalPosition,
    pub top_header_clearance_px: f32,
    pub scroll_margin_px: f32,
}

/// Computed scroll updates for both the root viewport and an optional enclosing
/// inner scroll container when scrolling a DOM target into view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FragmentScrollResolution {
    pub found: bool,
    pub target_rect: Rect,
    pub root_scroll_target: Point,
    pub inner_scroller_index: Option<usize>,
    pub inner_scroll_target: Option<Point>,
}

/// Resolves fragment `#id` and `Element.scrollIntoView()` scroll targets against
/// mobile viewport bounds, sticky headers, and nested inner scroll containers.
#[derive(Debug, Clone, Copy, Default)]
pub struct FragmentScrollTargetSolver;

impl FragmentScrollTargetSolver {
    /// Creates a new [`FragmentScrollTargetSolver`].
    pub const fn new() -> Self {
        Self
    }

    /// Resolves the scroll targets needed to bring `target_node` cleanly into view
    /// inside `snapshot`, honoring `options` and keeping `root_scroll_target.x == 0.0`
    /// whenever the root document is horizontally locked.
    pub fn resolve_for_node(
        &self,
        layout_root: &LayoutBox,
        target_node: NodeId,
        snapshot: &MobileViewportSnapshot,
        options: ScrollIntoViewOptions,
    ) -> FragmentScrollResolution {
        let Some(target_rect) = find_node_border_box_iterative(layout_root, target_node) else {
            return FragmentScrollResolution {
                found: false,
                target_rect: Rect::ZERO,
                root_scroll_target: snapshot.scroll_registry.root().offset,
                inner_scroller_index: None,
                inner_scroll_target: None,
            };
        };

        let margin = sanitize_nonneg_f32(options.scroll_margin_px, 0.0);
        let top_clear = sanitize_nonneg_f32(options.top_header_clearance_px, 0.0)
            + snapshot.metrics.effective_safe_area.top;
        let cur_root = snapshot.scroll_registry.root().offset;
        let vis_size = snapshot.metrics.visual_size();

        let padded_top = (target_rect.y() - margin - top_clear).max(0.0);
        let padded_bottom = target_rect.bottom() + margin;
        let target_y = align_axis_scroll_offset(
            cur_root.y,
            padded_top,
            padded_bottom - padded_top,
            vis_size.height,
            options.block,
        );

        // If target lies inside an inner horizontal scroller (by layout ancestry or frame),
        // scroll that inner scroller horizontally rather than moving the root page!
        let ancestor_nodes = collect_layout_ancestors_iterative(layout_root, target_node);
        let mut inner_idx = None;
        let mut inner_target = None;
        for idx in (1..snapshot.scroll_registry.len()).rev() {
            if let Some(scroller) = snapshot.scroll_registry.get(idx)
                && (scroller
                    .node_id
                    .is_some_and(|sid| ancestor_nodes.contains(&sid))
                    || rect_contains_center(scroller.frame, target_rect))
            {
                let rel_x = target_rect.x() - scroller.frame.x() + scroller.offset.x;
                let next_inner_x = align_axis_scroll_offset(
                    scroller.offset.x,
                    rel_x - margin,
                    target_rect.width() + margin * 2.0,
                    scroller.frame.width(),
                    options.inline,
                );
                let next_inner_y = scroller.offset.y;
                inner_idx = Some(idx);
                inner_target = Some(scroller.bounds.clamp_offset(next_inner_x, next_inner_y));
                break;
            }
        }

        let desired_root_x = if snapshot.root_bounds.can_scroll_x() && inner_idx.is_none() {
            align_axis_scroll_offset(
                cur_root.x,
                target_rect.x() - margin,
                target_rect.width() + margin * 2.0,
                vis_size.width,
                options.inline,
            )
        } else {
            cur_root.x
        };

        let root_scroll_target = snapshot.root_bounds.clamp_offset(desired_root_x, target_y);
        FragmentScrollResolution {
            found: true,
            target_rect,
            root_scroll_target,
            inner_scroller_index: inner_idx,
            inner_scroll_target: inner_target,
        }
    }
}

fn find_node_border_box_iterative(root: &LayoutBox, target: NodeId) -> Option<Rect> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.node_id() == Some(target)
            && !matches!(node.box_type, BoxType::PseudoElement { .. })
        {
            return Some(sanitize_rect(node.dimensions.border_box()));
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn collect_layout_ancestors_iterative(root: &LayoutBox, target: NodeId) -> HashSet<NodeId> {
    let mut stack: Vec<(&LayoutBox, usize)> = vec![(root, 0)];
    let mut path: Vec<Option<NodeId>> = Vec::new();
    while let Some((node, depth)) = stack.pop() {
        path.truncate(depth);
        path.push(node.node_id());
        if node.node_id() == Some(target)
            && !matches!(node.box_type, BoxType::PseudoElement { .. })
        {
            return path.into_iter().flatten().collect();
        }
        for child in node.children.iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    HashSet::new()
}

fn align_axis_scroll_offset(
    current: f32,
    item_start: f32,
    item_len: f32,
    viewport_len: f32,
    mode: ScrollLogicalPosition,
) -> f32 {
    let vp = viewport_len.max(1.0);
    let len = item_len.max(0.0);
    match mode {
        ScrollLogicalPosition::Start => item_start,
        ScrollLogicalPosition::End => item_start + len - vp,
        ScrollLogicalPosition::Center => item_start + (len - vp) * 0.5,
        ScrollLogicalPosition::Nearest => {
            if item_start < current {
                item_start
            } else if item_start + len > current + vp {
                item_start + len - vp
            } else {
                current
            }
        }
    }
}
