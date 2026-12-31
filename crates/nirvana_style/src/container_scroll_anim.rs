//! CSS Container Queries (`@container`), Scroll-Driven Animations (`scroll()` / `view()`),
//! View Transitions API Level 1 & Level 2, and CSS Nesting & `:has()` Invalidation Graph.
//!
//! Implements four foundational modern CSS & Web Platform specifications:
//!
//! 1. **CSS Containment Module Level 3 — Container Queries (`@container`)**:
//!    - Named and unnamed container queries with `container-type` (`normal`, `size`,
//!      `inline-size`, `scroll-state`) and `container-name` / `container` shorthand
//!    - Size feature queries (`width`, `height`, `inline-size`, `block-size`,
//!      `aspect-ratio`, `orientation`) in boolean, plain, `min-`/`max-`, single-bound
//!      range, and double-bound interval range syntax (`400px <= inline-size < 900px`)
//!    - Custom property `style(--var: value)` and `scroll-state(...)` queries
//!    - Kleene three-valued logic (`True`, `False`, `Unknown`) with `not`/`and`/`or`
//!      and forward-compatible `<general-enclosed>` handling
//!    - Container query length units (`cqw`, `cqh`, `cqi`, `cqb`, `cqmin`, `cqmax`)
//!      with ancestor container resolution and small-viewport fallback (`svw`/`svh`)
//!
//! 2. **CSS Scroll-Driven Animations Level 1 (`scroll()` & `view()`)**:
//!    - Anonymous and named `ScrollTimeline` (`scroll(<scroller> <axis>)`) and
//!      `ViewTimeline` (`view(<axis> <inset>)`) with `timeline-scope` hoisting
//!    - Full W3C named range geometry (`cover`, `contain`, `entry`, `exit`,
//!      `entry-crossing`, `exit-crossing`) with `view-timeline-inset` adjustments
//!    - `animation-range-start` / `animation-range-end` mapping, fill modes, directions,
//!      iteration counts, inactive/zero-scroll-range handling, and keyframe interpolation
//!
//! 3. **CSS View Transitions API Level 1 & Level 2**:
//!    - Complete `document.startViewTransition()` lifecycle (`Idle` -> `CapturingOld` ->
//!      `UpdatingDom` -> `CapturingNew` -> `Animating` -> `Finished` / `Skipped`)
//!    - Duplicate `view-transition-name` skip guard, viewport-resize & visibility-change
//!      cancellation, and promise state tracking (`updateCallbackDone`, `ready`, `finished`)
//!    - Cross-document MPA `@view-transition { navigation: auto }` same-origin gating
//!    - Active transition types (`:active-view-transition-type(...)`) and
//!      `view-transition-class` matching
//!    - `::view-transition-group` rect, transform, and cross-fade opacity morphing
//!
//! 4. **CSS Nesting Level 1 Desugarer & Selectors Level 4 `:has()` Invalidation Graph**:
//!    - Full CSS Nesting desugaring: `&` substitution, implicit descendant prefixing,
//!      `:is()` specificity-preserving wrapping, relative combinator handling, and
//!      nested `@media` / `@supports` / `@container` / `@layer` / `@scope` bubbling
//!    - Accurate CSS specificity calculator (`:is()`, `:not()`, `:has()`, `:where()`)
//!    - Fast `:has()` reverse dependency graph indexing tag/class/id/attribute/pseudo
//!      triggers across descendant, child, next-sibling, subsequent-sibling, and
//!      sibling-descendant axes, paired with a forward `:has()` evaluator
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fmt;

pub use crate::top_layer_ui::ElementId;

// ============================================================================
// 0. Core Primitives: Errors, Geometry, Writing Modes, Units, Colors, Easings
// ============================================================================

/// Error type returned by parsers and state machines in `container_scroll_anim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerScrollAnimError {
    /// Syntax error while parsing a CSS query, range, length, or selector.
    ParseError {
        /// Subsystem or grammar production being parsed.
        context: String,
        /// Human-readable reason for the failure.
        message: String,
        /// Byte offset in the input string where the error occurred.
        offset: usize,
    },
    /// Invalid state transition in the View Transition lifecycle.
    InvalidTransitionState {
        /// Expected state(s) for the operation.
        expected: String,
        /// Actual current state.
        actual: String,
    },
    /// Duplicate `view-transition-name` encountered during snapshot capture.
    DuplicateTransitionName {
        /// The colliding transition name.
        name: String,
        /// First element claiming the name.
        first: ElementId,
        /// Second element claiming the same name.
        second: ElementId,
    },
    /// Referenced element or timeline was not found in the active registry.
    NotFound {
        /// Kind of entity (`element`, `timeline`, `container`, etc.).
        kind: &'static str,
        /// Identifier or name that could not be resolved.
        name: String,
    },
    /// Nesting depth exceeded the configured safety limit.
    NestingDepthExceeded {
        /// Maximum permitted nesting depth.
        limit: usize,
    },
}

impl fmt::Display for ContainerScrollAnimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError {
                context,
                message,
                offset,
            } => write!(f, "parse error in {context} at byte {offset}: {message}"),
            Self::InvalidTransitionState { expected, actual } => {
                write!(
                    f,
                    "invalid view transition state: expected {expected}, found {actual}"
                )
            }
            Self::DuplicateTransitionName {
                name,
                first,
                second,
            } => write!(
                f,
                "duplicate view-transition-name `{name}` on elements {} and {}",
                first.raw(),
                second.raw()
            ),
            Self::NotFound { kind, name } => write!(f, "{kind} `{name}` not found"),
            Self::NestingDepthExceeded { limit } => {
                write!(f, "CSS nesting depth exceeded maximum limit of {limit}")
            }
        }
    }
}

impl Error for ContainerScrollAnimError {}

/// Two-dimensional axis-aligned layout rectangle in CSS pixels (`f64`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutRect {
    /// Left edge X coordinate in CSS pixels.
    pub x: f64,
    /// Top edge Y coordinate in CSS pixels.
    pub y: f64,
    /// Physical width in CSS pixels.
    pub width: f64,
    /// Physical height in CSS pixels.
    pub height: f64,
}

impl Default for LayoutRect {
    fn default() -> Self {
        Self::ZERO
    }
}

impl LayoutRect {
    /// Zero-sized rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Creates a new `LayoutRect` clamping negative dimensions to zero.
    #[inline]
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    /// Creates a `LayoutRect` at `(0, 0)` with the given dimensions.
    #[inline]
    pub fn from_size(width: f64, height: f64) -> Self {
        Self::new(0.0, 0.0, width, height)
    }

    /// Right edge (`x + width`).
    #[inline]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    #[inline]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    /// Center X coordinate.
    #[inline]
    pub fn center_x(self) -> f64 {
        self.x + self.width * 0.5
    }

    /// Center Y coordinate.
    #[inline]
    pub fn center_y(self) -> f64 {
        self.y + self.height * 0.5
    }

    /// Area in square CSS pixels.
    #[inline]
    pub fn area(self) -> f64 {
        self.width * self.height
    }

    /// Returns `true` if either width or height is zero or non-finite.
    #[inline]
    pub fn is_empty(self) -> bool {
        !(self.width > 0.0 && self.height > 0.0)
    }

    /// Aspect ratio (`width / height`), returning `None` if height is zero.
    #[inline]
    pub fn aspect_ratio(self) -> Option<f64> {
        if self.height > 0.0 {
            Some(self.width / self.height)
        } else {
            None
        }
    }

    /// Returns a translated copy of this rectangle.
    #[inline]
    pub fn translate(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    /// Returns a copy inset by `(top, right, bottom, left)`.
    #[inline]
    pub fn inset(self, top: f64, right: f64, bottom: f64, left: f64) -> Self {
        let new_w = (self.width - left - right).max(0.0);
        let new_h = (self.height - top - bottom).max(0.0);
        Self {
            x: self.x + left,
            y: self.y + top,
            width: new_w,
            height: new_h,
        }
    }

    /// Returns the intersection of two rectangles, or `None` if disjoint.
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Self {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        } else {
            None
        }
    }

    /// Returns the bounding union of two rectangles.
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Linearly interpolates between `self` and `other` at progress `t`.
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
            width: (self.width + (other.width - self.width) * t).max(0.0),
            height: (self.height + (other.height - self.height) * t).max(0.0),
        }
    }

    /// Returns `true` if the point `(px, py)` lies inside this rectangle.
    #[inline]
    pub fn contains_point(self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    /// Returns inline size of this rectangle under the given writing mode.
    #[inline]
    pub fn inline_size(self, writing_mode: WritingMode) -> f64 {
        if writing_mode.is_horizontal() {
            self.width
        } else {
            self.height
        }
    }

    /// Returns block size of this rectangle under the given writing mode.
    #[inline]
    pub fn block_size(self, writing_mode: WritingMode) -> f64 {
        if writing_mode.is_horizontal() {
            self.height
        } else {
            self.width
        }
    }
}

/// CSS Writing Modes Level 4 `writing-mode` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WritingMode {
    /// Horizontal top-to-bottom (`horizontal-tb`).
    #[default]
    HorizontalTb,
    /// Vertical right-to-left (`vertical-rl`).
    VerticalRl,
    /// Vertical left-to-right (`vertical-lr`).
    VerticalLr,
    /// Sideways right-to-left (`sideways-rl`).
    SidewaysRl,
    /// Sideways left-to-right (`sideways-lr`).
    SidewaysLr,
}

impl WritingMode {
    /// Returns `true` for horizontal writing modes (`horizontal-tb`).
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::HorizontalTb)
    }

    /// Returns `true` for vertical writing modes.
    #[inline]
    pub const fn is_vertical(self) -> bool {
        !self.is_horizontal()
    }

    /// Parses a CSS `writing-mode` keyword.
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "horizontal-tb" => Some(Self::HorizontalTb),
            "vertical-rl" => Some(Self::VerticalRl),
            "vertical-lr" => Some(Self::VerticalLr),
            "sideways-rl" => Some(Self::SidewaysRl),
            "sideways-lr" => Some(Self::SidewaysLr),
            _ => None,
        }
    }

    /// Formats as a CSS keyword string.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::HorizontalTb => "horizontal-tb",
            Self::VerticalRl => "vertical-rl",
            Self::VerticalLr => "vertical-lr",
            Self::SidewaysRl => "sideways-rl",
            Self::SidewaysLr => "sideways-lr",
        }
    }
}

/// Physical 2D scroll/layout axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalAxis {
    /// Physical X (left-right) axis.
    Horizontal,
    /// Physical Y (top-bottom) axis.
    Vertical,
}

/// Viewport dimension metrics used as fallback for viewport and container units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportMetrics {
    /// Layout viewport width (`vw`).
    pub width: f64,
    /// Layout viewport height (`vh`).
    pub height: f64,
    /// Small viewport width (`svw`), also used as container unit fallback.
    pub small_width: f64,
    /// Small viewport height (`svh`), also used as container unit fallback.
    pub small_height: f64,
    /// Large viewport width (`lvw`).
    pub large_width: f64,
    /// Large viewport height (`lvh`).
    pub large_height: f64,
    /// Dynamic viewport width (`dvw`).
    pub dynamic_width: f64,
    /// Dynamic viewport height (`dvh`).
    pub dynamic_height: f64,
    /// Root element (`:root`) font size in CSS pixels (`rem`).
    pub root_font_size: f64,
    /// Default element font size in CSS pixels (`em`).
    pub default_font_size: f64,
    /// Root writing mode for logical viewport units (`svi`/`svb`).
    pub root_writing_mode: WritingMode,
}

impl Default for ViewportMetrics {
    fn default() -> Self {
        Self::new(1280.0, 720.0)
    }
}

impl ViewportMetrics {
    /// Creates a `ViewportMetrics` where small/large/dynamic viewports equal `(width, height)`.
    pub fn new(width: f64, height: f64) -> Self {
        let w = width.max(0.0);
        let h = height.max(0.0);
        Self {
            width: w,
            height: h,
            small_width: w,
            small_height: h,
            large_width: w,
            large_height: h,
            dynamic_width: w,
            dynamic_height: h,
            root_font_size: 16.0,
            default_font_size: 16.0,
            root_writing_mode: WritingMode::HorizontalTb,
        }
    }

    /// Sets distinct small viewport dimensions (e.g., mobile browser with toolbar shown).
    pub fn with_small_viewport(mut self, small_width: f64, small_height: f64) -> Self {
        self.small_width = small_width.max(0.0);
        self.small_height = small_height.max(0.0);
        self
    }

    /// Sets the root font size used for `rem` resolution.
    pub fn with_root_font_size(mut self, root_font_size: f64) -> Self {
        self.root_font_size = root_font_size.max(1.0);
        self
    }

    /// Returns small viewport inline size (`svi` * 100).
    #[inline]
    pub fn small_inline_size(self) -> f64 {
        if self.root_writing_mode.is_horizontal() {
            self.small_width
        } else {
            self.small_height
        }
    }

    /// Returns small viewport block size (`svb` * 100).
    #[inline]
    pub fn small_block_size(self) -> f64 {
        if self.root_writing_mode.is_horizontal() {
            self.small_height
        } else {
            self.small_width
        }
    }
}

/// CSS length and percentage units supported across container queries and scroll animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssLengthUnit {
    /// CSS pixels (`px`).
    Px,
    /// Relative to element font size (`em`).
    Em,
    /// Relative to root font size (`rem`).
    Rem,
    /// Relative to `0` glyph advance (`ch`, approximated as `0.5em`).
    Ch,
    /// Relative to x-height (`ex`, approximated as `0.5em`).
    Ex,
    /// Centimeters (`cm`).
    Cm,
    /// Millimeters (`mm`).
    Mm,
    /// Inches (`in`).
    In,
    /// Points (`pt`).
    Pt,
    /// Picas (`pc`).
    Pc,
    /// 1% of layout viewport width (`vw`).
    Vw,
    /// 1% of layout viewport height (`vh`).
    Vh,
    /// 1% of small viewport width (`svw`).
    Svw,
    /// 1% of small viewport height (`svh`).
    Svh,
    /// 1% of large viewport width (`lvw`).
    Lvw,
    /// 1% of large viewport height (`lvh`).
    Lvh,
    /// 1% of dynamic viewport width (`dvw`).
    Dvw,
    /// 1% of dynamic viewport height (`dvh`).
    Dvh,
    /// 1% of smaller viewport dimension (`vmin`).
    Vmin,
    /// 1% of larger viewport dimension (`vmax`).
    Vmax,
    /// 1% of query container's width (`cqw`).
    Cqw,
    /// 1% of query container's height (`cqh`).
    Cqh,
    /// 1% of query container's inline size (`cqi`).
    Cqi,
    /// 1% of query container's block size (`cqb`).
    Cqb,
    /// Smaller of `cqi` and `cqb` (`cqmin`).
    Cqmin,
    /// Larger of `cqi` and `cqb` (`cqmax`).
    Cqmax,
    /// Percentage (`%`), resolved relative to a caller-supplied reference size.
    Percent,
}

impl CssLengthUnit {
    /// Parses a unit suffix (case-insensitive).
    pub fn parse(unit: &str) -> Option<Self> {
        match unit.trim().to_ascii_lowercase().as_str() {
            "px" => Some(Self::Px),
            "em" => Some(Self::Em),
            "rem" => Some(Self::Rem),
            "ch" => Some(Self::Ch),
            "ex" => Some(Self::Ex),
            "cm" => Some(Self::Cm),
            "mm" => Some(Self::Mm),
            "in" => Some(Self::In),
            "pt" => Some(Self::Pt),
            "pc" => Some(Self::Pc),
            "vw" => Some(Self::Vw),
            "vh" => Some(Self::Vh),
            "svw" => Some(Self::Svw),
            "svh" => Some(Self::Svh),
            "lvw" => Some(Self::Lvw),
            "lvh" => Some(Self::Lvh),
            "dvw" => Some(Self::Dvw),
            "dvh" => Some(Self::Dvh),
            "vmin" => Some(Self::Vmin),
            "vmax" => Some(Self::Vmax),
            "cqw" => Some(Self::Cqw),
            "cqh" => Some(Self::Cqh),
            "cqi" => Some(Self::Cqi),
            "cqb" => Some(Self::Cqb),
            "cqmin" => Some(Self::Cqmin),
            "cqmax" => Some(Self::Cqmax),
            "%" => Some(Self::Percent),
            _ => None,
        }
    }

    /// Returns `true` if this unit is one of the CSS Containment 3 container query units.
    #[inline]
    pub const fn is_container_unit(self) -> bool {
        matches!(
            self,
            Self::Cqw | Self::Cqh | Self::Cqi | Self::Cqb | Self::Cqmin | Self::Cqmax
        )
    }

    /// Formats the unit suffix as CSS text.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Px => "px",
            Self::Em => "em",
            Self::Rem => "rem",
            Self::Ch => "ch",
            Self::Ex => "ex",
            Self::Cm => "cm",
            Self::Mm => "mm",
            Self::In => "in",
            Self::Pt => "pt",
            Self::Pc => "pc",
            Self::Vw => "vw",
            Self::Vh => "vh",
            Self::Svw => "svw",
            Self::Svh => "svh",
            Self::Lvw => "lvw",
            Self::Lvh => "lvh",
            Self::Dvw => "dvw",
            Self::Dvh => "dvh",
            Self::Vmin => "vmin",
            Self::Vmax => "vmax",
            Self::Cqw => "cqw",
            Self::Cqh => "cqh",
            Self::Cqi => "cqi",
            Self::Cqb => "cqb",
            Self::Cqmin => "cqmin",
            Self::Cqmax => "cqmax",
            Self::Percent => "%",
        }
    }
}

/// A CSS dimension value combining a numeric magnitude with a `CssLengthUnit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssLength {
    /// Numeric value.
    pub value: f64,
    /// Dimension unit.
    pub unit: CssLengthUnit,
}

impl CssLength {
    /// Creates a new `CssLength`.
    #[inline]
    pub const fn new(value: f64, unit: CssLengthUnit) -> Self {
        Self { value, unit }
    }

    /// Convenience constructor for pixel lengths.
    #[inline]
    pub const fn px(value: f64) -> Self {
        Self::new(value, CssLengthUnit::Px)
    }

    /// Convenience constructor for percentage lengths.
    #[inline]
    pub const fn percent(value: f64) -> Self {
        Self::new(value, CssLengthUnit::Percent)
    }

    /// Parses a CSS length token such as `"400px"`, `"-12.5rem"`, `"50cqi"`, or `"0"`.
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: "empty length value".to_string(),
                offset: 0,
            });
        }
        let bytes = trimmed.as_bytes();
        let mut idx = 0;
        if idx < bytes.len() && (bytes[idx] == b'+' || bytes[idx] == b'-') {
            idx += 1;
        }
        let mut saw_digit = false;
        let mut saw_dot = false;
        while idx < bytes.len() {
            let b = bytes[idx];
            if b.is_ascii_digit() {
                saw_digit = true;
                idx += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                idx += 1;
            } else {
                break;
            }
        }
        if idx < bytes.len() && (bytes[idx] == b'e' || bytes[idx] == b'E') {
            let save = idx;
            idx += 1;
            if idx < bytes.len() && (bytes[idx] == b'+' || bytes[idx] == b'-') {
                idx += 1;
            }
            let exp_start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            if idx == exp_start {
                // Not an exponent; e.g. `10em` or `10ex`
                idx = save;
            }
        }
        if !saw_digit {
            return Err(ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: format!("invalid number in length `{trimmed}`"),
                offset: 0,
            });
        }
        let num_str = &trimmed[..idx];
        let unit_str = trimmed[idx..].trim();
        let value: f64 = num_str
            .parse()
            .map_err(|_| ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: format!("failed to parse float `{num_str}`"),
                offset: 0,
            })?;
        if !value.is_finite() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: "non-finite length value".to_string(),
                offset: 0,
            });
        }
        if unit_str.is_empty() {
            if value == 0.0 {
                return Ok(Self::px(0.0));
            }
            return Err(ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: format!("missing unit on non-zero length `{trimmed}`"),
                offset: idx,
            });
        }
        let unit =
            CssLengthUnit::parse(unit_str).ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "CssLength".to_string(),
                message: format!("unknown length unit `{unit_str}`"),
                offset: idx,
            })?;
        Ok(Self { value, unit })
    }

    /// Resolves non-container length units to CSS pixels using viewport, font size, and
    /// an optional percentage reference size. Container units fall back to small viewport.
    pub fn resolve_px_without_container(
        self,
        viewport: ViewportMetrics,
        element_font_size: f64,
        percent_reference: f64,
    ) -> f64 {
        match self.unit {
            CssLengthUnit::Px => self.value,
            CssLengthUnit::Em => self.value * element_font_size,
            CssLengthUnit::Rem => self.value * viewport.root_font_size,
            CssLengthUnit::Ch | CssLengthUnit::Ex => self.value * element_font_size * 0.5,
            CssLengthUnit::In => self.value * 96.0,
            CssLengthUnit::Cm => self.value * (96.0 / 2.54),
            CssLengthUnit::Mm => self.value * (96.0 / 25.4),
            CssLengthUnit::Pt => self.value * (96.0 / 72.0),
            CssLengthUnit::Pc => self.value * 16.0,
            CssLengthUnit::Vw => self.value * viewport.width * 0.01,
            CssLengthUnit::Vh => self.value * viewport.height * 0.01,
            CssLengthUnit::Svw | CssLengthUnit::Cqw => self.value * viewport.small_width * 0.01,
            CssLengthUnit::Svh | CssLengthUnit::Cqh => self.value * viewport.small_height * 0.01,
            CssLengthUnit::Lvw => self.value * viewport.large_width * 0.01,
            CssLengthUnit::Lvh => self.value * viewport.large_height * 0.01,
            CssLengthUnit::Dvw => self.value * viewport.dynamic_width * 0.01,
            CssLengthUnit::Dvh => self.value * viewport.dynamic_height * 0.01,
            CssLengthUnit::Vmin => self.value * viewport.width.min(viewport.height) * 0.01,
            CssLengthUnit::Vmax => self.value * viewport.width.max(viewport.height) * 0.01,
            CssLengthUnit::Cqi => self.value * viewport.small_inline_size() * 0.01,
            CssLengthUnit::Cqb => self.value * viewport.small_block_size() * 0.01,
            CssLengthUnit::Cqmin => {
                self.value
                    * viewport
                        .small_inline_size()
                        .min(viewport.small_block_size())
                    * 0.01
            }
            CssLengthUnit::Cqmax => {
                self.value
                    * viewport
                        .small_inline_size()
                        .max(viewport.small_block_size())
                    * 0.01
            }
            CssLengthUnit::Percent => self.value * percent_reference * 0.01,
        }
    }
}

impl fmt::Display for CssLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.value, self.unit.as_css())
    }
}

/// Normalized sRGBA color (`0.0..=1.0` per channel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbaColor {
    /// Red channel (`0.0..=1.0`).
    pub r: f32,
    /// Green channel (`0.0..=1.0`).
    pub g: f32,
    /// Blue channel (`0.0..=1.0`).
    pub b: f32,
    /// Alpha channel (`0.0..=1.0`).
    pub a: f32,
}

impl RgbaColor {
    /// Transparent black (`rgba(0, 0, 0, 0)`).
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    /// Opaque black.
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    /// Opaque white.
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };

    /// Creates a color from clamped floating-point channels.
    #[inline]
    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
        }
    }

    /// Creates a color from 8-bit `0..=255` RGBA bytes.
    #[inline]
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        }
    }

    /// Premultiplied sRGB linear interpolation per CSS Color 4.
    pub fn lerp(self, other: Self, t: f64) -> Self {
        let tf = t as f32;
        let inv = 1.0 - tf;
        let a = (self.a * inv + other.a * tf).clamp(0.0, 1.0);
        if a <= f32::EPSILON {
            return Self::TRANSPARENT;
        }
        let r = ((self.r * self.a * inv + other.r * other.a * tf) / a).clamp(0.0, 1.0);
        let g = ((self.g * self.a * inv + other.g * other.a * tf) / a).clamp(0.0, 1.0);
        let b = ((self.b * self.a * inv + other.b * other.a * tf) / a).clamp(0.0, 1.0);
        Self { r, g, b, a }
    }

    /// Parses hex (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) or common named CSS colors.
    pub fn parse(input: &str) -> Option<Self> {
        let s = input.trim().to_ascii_lowercase();
        if let Some(hex) = s.strip_prefix('#') {
            return match hex.len() {
                3 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                    Some(Self::from_rgba8(r, g, b, 255))
                }
                4 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                    let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                    Some(Self::from_rgba8(r, g, b, a))
                }
                6 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    Some(Self::from_rgba8(r, g, b, 255))
                }
                8 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                    Some(Self::from_rgba8(r, g, b, a))
                }
                _ => None,
            };
        }
        match s.as_str() {
            "transparent" => Some(Self::TRANSPARENT),
            "black" => Some(Self::BLACK),
            "white" => Some(Self::WHITE),
            "red" => Some(Self::from_rgba8(255, 0, 0, 255)),
            "green" => Some(Self::from_rgba8(0, 128, 0, 255)),
            "blue" => Some(Self::from_rgba8(0, 0, 255, 255)),
            "yellow" => Some(Self::from_rgba8(255, 255, 0, 255)),
            "cyan" => Some(Self::from_rgba8(0, 255, 255, 255)),
            "magenta" => Some(Self::from_rgba8(255, 0, 255, 255)),
            "gray" | "grey" => Some(Self::from_rgba8(128, 128, 128, 255)),
            "rebeccapurple" => Some(Self::from_rgba8(102, 51, 153, 255)),
            _ => None,
        }
    }
}

/// Decomposed 2D CSS transform used for smooth scroll-driven and view-transition morphing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    /// Horizontal translation in CSS pixels.
    pub translate_x: f64,
    /// Vertical translation in CSS pixels.
    pub translate_y: f64,
    /// Horizontal scale factor.
    pub scale_x: f64,
    /// Vertical scale factor.
    pub scale_y: f64,
    /// Rotation angle in degrees.
    pub rotate_deg: f64,
    /// Horizontal skew angle in degrees.
    pub skew_x_deg: f64,
    /// Vertical skew angle in degrees.
    pub skew_y_deg: f64,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    /// Identity transform (no translation, unit scale, zero rotation/skew).
    pub const IDENTITY: Self = Self {
        translate_x: 0.0,
        translate_y: 0.0,
        scale_x: 1.0,
        scale_y: 1.0,
        rotate_deg: 0.0,
        skew_x_deg: 0.0,
        skew_y_deg: 0.0,
    };

    /// Creates a pure translation transform.
    #[inline]
    pub const fn translate(x: f64, y: f64) -> Self {
        Self {
            translate_x: x,
            translate_y: y,
            ..Self::IDENTITY
        }
    }

    /// Creates a pure scale transform.
    #[inline]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            scale_x: sx,
            scale_y: sy,
            ..Self::IDENTITY
        }
    }

    /// Creates a pure rotation transform in degrees.
    #[inline]
    pub const fn rotate(deg: f64) -> Self {
        Self {
            rotate_deg: deg,
            ..Self::IDENTITY
        }
    }

    /// Linearly interpolates each decomposed component at progress `t`.
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            translate_x: self.translate_x + (other.translate_x - self.translate_x) * t,
            translate_y: self.translate_y + (other.translate_y - self.translate_y) * t,
            scale_x: self.scale_x + (other.scale_x - self.scale_x) * t,
            scale_y: self.scale_y + (other.scale_y - self.scale_y) * t,
            rotate_deg: self.rotate_deg + (other.rotate_deg - self.rotate_deg) * t,
            skew_x_deg: self.skew_x_deg + (other.skew_x_deg - self.skew_x_deg) * t,
            skew_y_deg: self.skew_y_deg + (other.skew_y_deg - self.skew_y_deg) * t,
        }
    }

    /// Converts this decomposed transform into a 2D affine matrix `[a, b, c, d, e, f]`.
    pub fn to_matrix(self) -> [f64; 6] {
        let rad = self.rotate_deg.to_radians();
        let (sin_r, cos_r) = rad.sin_cos();
        let tan_kx = self.skew_x_deg.to_radians().tan();
        let tan_ky = self.skew_y_deg.to_radians().tan();

        // Compose T * R * Skew * S
        let m00 = (cos_r - sin_r * tan_ky) * self.scale_x;
        let m10 = (sin_r + cos_r * tan_ky) * self.scale_x;
        let m01 = (cos_r * tan_kx - sin_r) * self.scale_y;
        let m11 = (sin_r * tan_kx + cos_r) * self.scale_y;
        [m00, m10, m01, m11, self.translate_x, self.translate_y]
    }

    /// Applies this transform to a 2D point `(px, py)`.
    pub fn transform_point(self, px: f64, py: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.to_matrix();
        (a * px + c * py + e, b * px + d * py + f)
    }

    /// Serializes to a CSS `transform` value string.
    pub fn to_css(self) -> String {
        let mut parts = Vec::new();
        if self.translate_x.abs() > 1e-6 || self.translate_y.abs() > 1e-6 {
            parts.push(format!(
                "translate({:.3}px, {:.3}px)",
                self.translate_x, self.translate_y
            ));
        }
        if self.rotate_deg.abs() > 1e-6 {
            parts.push(format!("rotate({:.3}deg)", self.rotate_deg));
        }
        if self.skew_x_deg.abs() > 1e-6 || self.skew_y_deg.abs() > 1e-6 {
            parts.push(format!(
                "skew({:.3}deg, {:.3}deg)",
                self.skew_x_deg, self.skew_y_deg
            ));
        }
        if (self.scale_x - 1.0).abs() > 1e-6 || (self.scale_y - 1.0).abs() > 1e-6 {
            parts.push(format!("scale({:.4}, {:.4})", self.scale_x, self.scale_y));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(" ")
        }
    }
}

/// Step position modifier for CSS `steps(n, <position>)` easing functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StepPosition {
    /// Step occurs at the start of each interval (`jump-start` / `start`).
    JumpStart,
    /// Step occurs at the end of each interval (`jump-end` / `end`).
    #[default]
    JumpEnd,
    /// No jump at either endpoint (`jump-none`).
    JumpNone,
    /// Jump at both start and end (`jump-both`).
    JumpBoth,
}

/// CSS Easing Functions Level 2 timing function.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum EasingFunction {
    /// Constant speed (`linear`).
    #[default]
    Linear,
    /// Standard CSS `ease` (`cubic-bezier(0.25, 0.1, 0.25, 1.0)`).
    Ease,
    /// CSS `ease-in` (`cubic-bezier(0.42, 0.0, 1.0, 1.0)`).
    EaseIn,
    /// CSS `ease-out` (`cubic-bezier(0.0, 0.0, 0.58, 1.0)`).
    EaseOut,
    /// CSS `ease-in-out` (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
    EaseInOut,
    /// General cubic Bézier curve `(x1, y1, x2, y2)` with `x1, x2 in [0, 1]`.
    CubicBezier(f64, f64, f64, f64),
    /// Discrete step easing (`steps(count, position)`).
    Steps(u32, StepPosition),
    /// Piecewise-linear `linear(...)` easing with `(input_progress, output_value)` stops.
    LinearStops(Vec<(f64, f64)>),
}

impl EasingFunction {
    /// Evaluates the easing function at normalized input progress `x`.
    pub fn sample(&self, x: f64) -> f64 {
        match self {
            Self::Linear => x,
            Self::Ease => eval_cubic_bezier(0.25, 0.1, 0.25, 1.0, x),
            Self::EaseIn => eval_cubic_bezier(0.42, 0.0, 1.0, 1.0, x),
            Self::EaseOut => eval_cubic_bezier(0.0, 0.0, 0.58, 1.0, x),
            Self::EaseInOut => eval_cubic_bezier(0.42, 0.0, 0.58, 1.0, x),
            Self::CubicBezier(x1, y1, x2, y2) => eval_cubic_bezier(*x1, *y1, *x2, *y2, x),
            Self::Steps(count, pos) => eval_steps(*count, *pos, x),
            Self::LinearStops(stops) => eval_linear_stops(stops, x),
        }
    }

    /// Parses a CSS easing keyword or function (`ease`, `cubic-bezier(...)`, `steps(...)`).
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "linear" => return Ok(Self::Linear),
            "ease" => return Ok(Self::Ease),
            "ease-in" => return Ok(Self::EaseIn),
            "ease-out" => return Ok(Self::EaseOut),
            "ease-in-out" => return Ok(Self::EaseInOut),
            "step-start" => return Ok(Self::Steps(1, StepPosition::JumpStart)),
            "step-end" => return Ok(Self::Steps(1, StepPosition::JumpEnd)),
            _ => {}
        }
        if let Some(inner) = lower
            .strip_prefix("cubic-bezier(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let nums: Vec<f64> = inner
                .split(',')
                .map(|part| part.trim().parse::<f64>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: format!("invalid cubic-bezier arguments `{inner}`"),
                    offset: 13,
                })?;
            if nums.len() != 4 || !(0.0..=1.0).contains(&nums[0]) || !(0.0..=1.0).contains(&nums[2])
            {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: "cubic-bezier requires 4 numbers with x1,x2 in [0,1]".to_string(),
                    offset: 13,
                });
            }
            return Ok(Self::CubicBezier(nums[0], nums[1], nums[2], nums[3]));
        }
        if let Some(inner) = lower
            .strip_prefix("steps(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.is_empty() || parts.len() > 2 {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: format!("invalid steps() arguments `{inner}`"),
                    offset: 6,
                });
            }
            let count: u32 = parts[0]
                .parse()
                .map_err(|_| ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: format!("invalid step count `{}`", parts[0]),
                    offset: 6,
                })?;
            if count == 0 {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: "step count must be >= 1".to_string(),
                    offset: 6,
                });
            }
            let pos = if parts.len() == 2 {
                match parts[1] {
                    "start" | "jump-start" => StepPosition::JumpStart,
                    "end" | "jump-end" => StepPosition::JumpEnd,
                    "jump-none" => StepPosition::JumpNone,
                    "jump-both" => StepPosition::JumpBoth,
                    other => {
                        return Err(ContainerScrollAnimError::ParseError {
                            context: "EasingFunction".to_string(),
                            message: format!("unknown step position `{other}`"),
                            offset: 6,
                        });
                    }
                }
            } else {
                StepPosition::JumpEnd
            };
            if pos == StepPosition::JumpNone && count < 2 {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "EasingFunction".to_string(),
                    message: "jump-none requires step count >= 2".to_string(),
                    offset: 6,
                });
            }
            return Ok(Self::Steps(count, pos));
        }
        Err(ContainerScrollAnimError::ParseError {
            context: "EasingFunction".to_string(),
            message: format!("unrecognized easing function `{trimmed}`"),
            offset: 0,
        })
    }
}

fn eval_cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let sample_x = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t
    };
    let sample_dx = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2)
    };
    let sample_y = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t
    };

    // Newton-Raphson with bisection fallback for guaranteed convergence.
    let mut t = x;
    for _ in 0..8 {
        let err = sample_x(t) - x;
        if err.abs() < 1e-7 {
            return sample_y(t);
        }
        let dx = sample_dx(t);
        if dx.abs() < 1e-9 {
            break;
        }
        t = (t - err / dx).clamp(0.0, 1.0);
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    t = x;
    for _ in 0..24 {
        let sx = sample_x(t);
        if (sx - x).abs() < 1e-7 {
            break;
        }
        if sx < x {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }
    sample_y(t)
}

fn eval_steps(count: u32, pos: StepPosition, x: f64) -> f64 {
    let steps = f64::from(count.max(1));
    let mut current_step = (x * steps).floor();
    if matches!(pos, StepPosition::JumpStart | StepPosition::JumpBoth) {
        current_step += 1.0;
    }
    let jumps = match pos {
        StepPosition::JumpStart | StepPosition::JumpEnd => steps,
        StepPosition::JumpNone => (steps - 1.0).max(1.0),
        StepPosition::JumpBoth => steps + 1.0,
    };
    if x < 0.0 {
        current_step = current_step.max(0.0);
    }
    if x >= 1.0 {
        current_step = current_step.min(jumps);
    }
    (current_step / jumps).clamp(0.0, 1.0)
}

fn eval_linear_stops(stops: &[(f64, f64)], x: f64) -> f64 {
    if stops.is_empty() {
        return x;
    }
    if stops.len() == 1 {
        return stops[0].1;
    }
    if x <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if x >= last.0 {
        return last.1;
    }
    for pair in stops.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        if x >= x0 && x <= x1 {
            let span = x1 - x0;
            if span.abs() <= f64::EPSILON {
                return y1;
            }
            let local_t = (x - x0) / span;
            return y0 + (y1 - y0) * local_t;
        }
    }
    last.1
}

/// Interpolatable CSS property value used in scroll-driven keyframes and transitions.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimatableValue {
    /// Unitless scalar number (e.g., `z-index`, `line-height`, `flex-grow`).
    Number(f64),
    /// Resolved pixel length (e.g., `width`, `top`, `border-radius`).
    LengthPx(f64),
    /// Percentage value (`0.0..=100.0` or unbounded).
    Percentage(f64),
    /// Clamped opacity value (`0.0..=1.0`).
    Opacity(f64),
    /// sRGBA color value.
    Color(RgbaColor),
    /// Decomposed 2D transform.
    Transform(Transform2D),
    /// Blur filter radius in pixels (`filter: blur(...)`).
    FilterBlur(f64),
    /// Axis-aligned clip rectangle (`clip-path: inset(...)`).
    ClipRect(LayoutRect),
    /// Discrete keyword value that flips at `t >= 0.5`.
    Discrete(String),
}

impl AnimatableValue {
    /// Interpolates between `self` and `other` at eased progress `t`.
    /// Falls back to discrete 50%-flip when variants differ.
    pub fn interpolate(&self, other: &Self, t: f64) -> Self {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => Self::Number(a + (b - a) * t),
            (Self::LengthPx(a), Self::LengthPx(b)) => Self::LengthPx(a + (b - a) * t),
            (Self::Percentage(a), Self::Percentage(b)) => Self::Percentage(a + (b - a) * t),
            (Self::Opacity(a), Self::Opacity(b)) => Self::Opacity((a + (b - a) * t).clamp(0.0, 1.0)),
            (Self::Color(a), Self::Color(b)) => Self::Color(a.lerp(*b, t)),
            (Self::Transform(a), Self::Transform(b)) => Self::Transform(a.lerp(*b, t)),
            (Self::FilterBlur(a), Self::FilterBlur(b)) => {
                Self::FilterBlur((a + (b - a) * t).max(0.0))
            }
            (Self::ClipRect(a), Self::ClipRect(b)) => Self::ClipRect(a.lerp(*b, t)),
            _ => {
                if t < 0.5 {
                    self.clone()
                } else {
                    other.clone()
                }
            }
        }
    }
}

// ============================================================================
// 1. CSS Containment Level 3 — Container Queries (@container)
// ============================================================================

/// CSS `container-type` property value (CSS Containment Level 3 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ContainerType {
    /// Not a size query container (still eligible for `style()` queries).
    #[default]
    Normal,
    /// Establishes a query container for both inline-axis and block-axis size queries.
    Size,
    /// Establishes a query container for inline-axis size queries only.
    InlineSize,
    /// Establishes a scroll-state query container (`scroll-state(...)`).
    ScrollState,
    /// Combined `inline-size scroll-state` container.
    InlineSizeScrollState,
    /// Combined `size scroll-state` container.
    SizeScrollState,
}

impl ContainerType {
    /// Returns `true` if this container supports inline-size queries (`cqi`, `inline-size`).
    #[inline]
    pub const fn tracks_inline_size(self) -> bool {
        matches!(
            self,
            Self::Size | Self::InlineSize | Self::InlineSizeScrollState | Self::SizeScrollState
        )
    }

    /// Returns `true` if this container supports block-size queries (`cqb`, `block-size`, `aspect-ratio`, `orientation`).
    #[inline]
    pub const fn tracks_block_size(self) -> bool {
        matches!(self, Self::Size | Self::SizeScrollState)
    }

    /// Returns `true` if this container tracks physical width in the given writing mode.
    #[inline]
    pub const fn tracks_physical_width(self, writing_mode: WritingMode) -> bool {
        if writing_mode.is_horizontal() {
            self.tracks_inline_size()
        } else {
            self.tracks_block_size()
        }
    }

    /// Returns `true` if this container tracks physical height in the given writing mode.
    #[inline]
    pub const fn tracks_physical_height(self, writing_mode: WritingMode) -> bool {
        if writing_mode.is_horizontal() {
            self.tracks_block_size()
        } else {
            self.tracks_inline_size()
        }
    }

    /// Returns `true` if this container supports `scroll-state(...)` queries.
    #[inline]
    pub const fn tracks_scroll_state(self) -> bool {
        matches!(
            self,
            Self::ScrollState | Self::InlineSizeScrollState | Self::SizeScrollState
        )
    }

    /// Parses a CSS `container-type` value (supports single or combined keywords).
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let tokens: Vec<String> = input
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        if tokens.is_empty() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "container-type".to_string(),
                message: "empty container-type value".to_string(),
                offset: 0,
            });
        }
        if tokens.len() == 1 {
            return match tokens[0].as_str() {
                "normal" => Ok(Self::Normal),
                "size" => Ok(Self::Size),
                "inline-size" => Ok(Self::InlineSize),
                "scroll-state" => Ok(Self::ScrollState),
                other => Err(ContainerScrollAnimError::ParseError {
                    context: "container-type".to_string(),
                    message: format!("unknown container-type `{other}`"),
                    offset: 0,
                }),
            };
        }
        let mut has_size = false;
        let mut has_inline_size = false;
        let mut has_scroll_state = false;
        for tok in &tokens {
            match tok.as_str() {
                "size" => has_size = true,
                "inline-size" => has_inline_size = true,
                "scroll-state" => has_scroll_state = true,
                other => {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "container-type".to_string(),
                        message: format!("invalid combined container-type token `{other}`"),
                        offset: 0,
                    });
                }
            }
        }
        if has_size && has_inline_size {
            return Err(ContainerScrollAnimError::ParseError {
                context: "container-type".to_string(),
                message: "`size` and `inline-size` are mutually exclusive".to_string(),
                offset: 0,
            });
        }
        match (has_size, has_inline_size, has_scroll_state) {
            (true, false, true) => Ok(Self::SizeScrollState),
            (false, true, true) => Ok(Self::InlineSizeScrollState),
            (true, false, false) => Ok(Self::Size),
            (false, true, false) => Ok(Self::InlineSize),
            (false, false, true) => Ok(Self::ScrollState),
            _ => Err(ContainerScrollAnimError::ParseError {
                context: "container-type".to_string(),
                message: format!("invalid container-type `{input}`"),
                offset: 0,
            }),
        }
    }

    /// Formats this `ContainerType` back to CSS syntax.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Size => "size",
            Self::InlineSize => "inline-size",
            Self::ScrollState => "scroll-state",
            Self::InlineSizeScrollState => "inline-size scroll-state",
            Self::SizeScrollState => "size scroll-state",
        }
    }
}

/// Validates whether an identifier is a legal CSS `<container-name>` per CSS Containment 3.
pub fn is_valid_container_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "and" | "not" | "or") {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let valid_start = first.is_ascii_alphabetic() || first == '_' || first == '-';
    if !valid_start {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Parses the CSS `container` shorthand (`<container-name> [ / <container-type> ]?`).
pub fn parse_container_shorthand(
    input: &str,
) -> Result<(Vec<String>, ContainerType), ContainerScrollAnimError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ContainerScrollAnimError::ParseError {
            context: "container".to_string(),
            message: "empty container shorthand".to_string(),
            offset: 0,
        });
    }
    let (names_part, type_part) = match trimmed.split_once('/') {
        Some((n, t)) => (n.trim(), Some(t.trim())),
        None => (trimmed, None),
    };
    let mut names = Vec::new();
    if !names_part.eq_ignore_ascii_case("none") {
        for tok in names_part.split_whitespace() {
            if !is_valid_container_name(tok) {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "container-name".to_string(),
                    message: format!("invalid container name `{tok}`"),
                    offset: 0,
                });
            }
            names.push(tok.to_string());
        }
    }
    let container_type = match type_part {
        Some(tp) => ContainerType::parse(tp)?,
        None => ContainerType::Normal,
    };
    Ok((names, container_type))
}

/// Kleene three-valued truth state used by CSS Media Queries 4 and Container Queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KleeneState {
    /// Condition evaluated to true.
    True,
    /// Condition evaluated to false.
    False,
    /// Condition could not be resolved (e.g., unknown feature or missing container axis).
    Unknown,
}

impl KleeneState {
    /// Logical negation (`not Unknown == Unknown`).
    #[inline]
    pub const fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }

    /// Logical conjunction (`False and Unknown == False`).
    #[inline]
    pub const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }

    /// Logical disjunction (`True or Unknown == True`).
    #[inline]
    pub const fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            _ => Self::Unknown,
        }
    }

    /// Converts to a final boolean per CSS Containment 3 (top-level `Unknown` is `false`).
    #[inline]
    pub const fn to_bool(self) -> bool {
        matches!(self, Self::True)
    }

    /// Converts a boolean into `KleeneState`.
    #[inline]
    pub const fn from_bool(v: bool) -> Self {
        if v {
            Self::True
        } else {
            Self::False
        }
    }
}

/// Supported CSS Containment Level 3 container size features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeFeatureName {
    /// Physical `width`.
    Width,
    /// Physical `height`.
    Height,
    /// Logical `inline-size`.
    InlineSize,
    /// Logical `block-size`.
    BlockSize,
    /// `aspect-ratio` (`width / height`).
    AspectRatio,
    /// `orientation` (`portrait` or `landscape`).
    Orientation,
}

impl SizeFeatureName {
    /// Parses a feature name (case-insensitive).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "width" => Some(Self::Width),
            "height" => Some(Self::Height),
            "inline-size" => Some(Self::InlineSize),
            "block-size" => Some(Self::BlockSize),
            "aspect-ratio" => Some(Self::AspectRatio),
            "orientation" => Some(Self::Orientation),
            _ => None,
        }
    }

    /// Returns `true` if evaluating this feature requires block-axis containment.
    #[inline]
    pub const fn requires_block_containment(self, writing_mode: WritingMode) -> bool {
        match self {
            Self::InlineSize => false,
            Self::BlockSize | Self::AspectRatio | Self::Orientation => true,
            Self::Width => !writing_mode.is_horizontal(),
            Self::Height => writing_mode.is_horizontal(),
        }
    }

    /// Returns `true` if evaluating this feature requires inline-axis containment.
    #[inline]
    pub const fn requires_inline_containment(self, writing_mode: WritingMode) -> bool {
        match self {
            Self::InlineSize | Self::AspectRatio | Self::Orientation => true,
            Self::BlockSize => false,
            Self::Width => writing_mode.is_horizontal(),
            Self::Height => !writing_mode.is_horizontal(),
        }
    }
}

/// Comparison operator used in CSS Media Queries 4 / Container Queries range syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComparisonOp {
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `=`
    Eq,
    /// `>=`
    Ge,
    /// `>`
    Gt,
}

impl ComparisonOp {
    /// Reverses the operator direction (used when rewriting `val < feature` as `feature > val`).
    #[inline]
    pub const fn flip(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Eq => Self::Eq,
            Self::Ge => Self::Le,
            Self::Gt => Self::Lt,
        }
    }

    /// Evaluates `lhs <op> rhs` with small floating-point epsilon tolerance for equality.
    #[inline]
    pub fn compare(self, lhs: f64, rhs: f64) -> bool {
        const EPS: f64 = 1e-6;
        match self {
            Self::Lt => lhs < rhs - EPS,
            Self::Le => lhs <= rhs + EPS,
            Self::Eq => (lhs - rhs).abs() <= EPS,
            Self::Ge => lhs >= rhs - EPS,
            Self::Gt => lhs > rhs + EPS,
        }
    }

    /// Returns `true` if this is a "less-than" direction operator (`<` or `<=`).
    #[inline]
    pub const fn is_less_direction(self) -> bool {
        matches!(self, Self::Lt | Self::Le)
    }

    /// Returns `true` if this is a "greater-than" direction operator (`>` or `>=`).
    #[inline]
    pub const fn is_greater_direction(self) -> bool {
        matches!(self, Self::Gt | Self::Ge)
    }
}

/// CSS `<ratio>` value (`numerator / denominator`, with denominator defaulting to `1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectRatioValue {
    /// Ratio numerator.
    pub numerator: f64,
    /// Ratio denominator.
    pub denominator: f64,
}

impl AspectRatioValue {
    /// Creates a new ratio value.
    pub const fn new(numerator: f64, denominator: f64) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    /// Evaluates the numeric ratio (`numerator / denominator`).
    pub fn as_f64(self) -> f64 {
        if self.denominator == 0.0 {
            if self.numerator > 0.0 {
                f64::INFINITY
            } else {
                0.0
            }
        } else {
            self.numerator / self.denominator
        }
    }

    /// Parses a CSS `<ratio>` string such as `"16/9"`, `"4 / 3"`, or `"1.5"`.
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        if let Some((num_s, den_s)) = trimmed.split_once('/') {
            let num: f64 =
                num_s
                    .trim()
                    .parse()
                    .map_err(|_| ContainerScrollAnimError::ParseError {
                        context: "AspectRatio".to_string(),
                        message: format!("invalid numerator `{num_s}`"),
                        offset: 0,
                    })?;
            let den: f64 =
                den_s
                    .trim()
                    .parse()
                    .map_err(|_| ContainerScrollAnimError::ParseError {
                        context: "AspectRatio".to_string(),
                        message: format!("invalid denominator `{den_s}`"),
                        offset: 0,
                    })?;
            if num < 0.0 || den < 0.0 || !num.is_finite() || !den.is_finite() {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "AspectRatio".to_string(),
                    message: "ratio components must be non-negative finite numbers".to_string(),
                    offset: 0,
                });
            }
            Ok(Self::new(num, den))
        } else {
            let num: f64 = trimmed
                .parse()
                .map_err(|_| ContainerScrollAnimError::ParseError {
                    context: "AspectRatio".to_string(),
                    message: format!("invalid ratio `{trimmed}`"),
                    offset: 0,
                })?;
            if num < 0.0 || !num.is_finite() {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "AspectRatio".to_string(),
                    message: "ratio must be non-negative and finite".to_string(),
                    offset: 0,
                });
            }
            Ok(Self::new(num, 1.0))
        }
    }
}

/// CSS `orientation` container feature value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrientationValue {
    /// Height is greater than or equal to width (`height >= width`).
    Portrait,
    /// Width is strictly greater than height (`width > height`).
    Landscape,
}

impl OrientationValue {
    /// Parses `portrait` or `landscape`.
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "portrait" => Some(Self::Portrait),
            "landscape" => Some(Self::Landscape),
            _ => None,
        }
    }
}

/// Typed value on the right-hand or left-hand side of a size feature query.
#[derive(Debug, Clone, PartialEq)]
pub enum SizeFeatureValue {
    /// CSS length value (for `width`, `height`, `inline-size`, `block-size`).
    Length(CssLength),
    /// Aspect ratio value (for `aspect-ratio`).
    Ratio(AspectRatioValue),
    /// Orientation keyword (for `orientation`).
    Orientation(OrientationValue),
}

/// A parsed container size feature expression inside parentheses.
#[derive(Debug, Clone, PartialEq)]
pub enum SizeFeatureQuery {
    /// Boolean context, e.g., `(width)` or `(inline-size)` — true when non-zero.
    Boolean(SizeFeatureName),
    /// Exact equality, e.g., `(width: 600px)` or `(orientation: landscape)`.
    Plain {
        /// Feature being tested.
        feature: SizeFeatureName,
        /// Target value.
        value: SizeFeatureValue,
    },
    /// Legacy `min-*` range, e.g., `(min-width: 400px)`.
    Min {
        /// Feature being tested.
        feature: SizeFeatureName,
        /// Inclusive lower bound.
        value: SizeFeatureValue,
    },
    /// Legacy `max-*` range, e.g., `(max-inline-size: 900px)`.
    Max {
        /// Feature being tested.
        feature: SizeFeatureName,
        /// Inclusive upper bound.
        value: SizeFeatureValue,
    },
    /// Single comparison range, e.g., `(inline-size >= 400px)`.
    Range {
        /// Feature being tested (always normalized to LHS).
        feature: SizeFeatureName,
        /// Comparison operator (`feature <op> value`).
        op: ComparisonOp,
        /// Compared value.
        value: SizeFeatureValue,
    },
    /// Double-bounded interval range, e.g., `(400px <= inline-size < 900px)`.
    /// Stored normalized so `feature <first_op> first_value` AND `feature <second_op> second_value`.
    Interval {
        /// Feature being tested.
        feature: SizeFeatureName,
        /// First normalized comparison (`feature <first_op> first_value`).
        first_op: ComparisonOp,
        /// First bound value.
        first_value: SizeFeatureValue,
        /// Second normalized comparison (`feature <second_op> second_value`).
        second_op: ComparisonOp,
        /// Second bound value.
        second_value: SizeFeatureValue,
    },
}

impl SizeFeatureQuery {
    /// Returns the underlying `SizeFeatureName` referenced by this query.
    #[inline]
    pub const fn feature_name(&self) -> SizeFeatureName {
        match self {
            Self::Boolean(f)
            | Self::Plain { feature: f, .. }
            | Self::Min { feature: f, .. }
            | Self::Max { feature: f, .. }
            | Self::Range { feature: f, .. }
            | Self::Interval { feature: f, .. } => *f,
        }
    }
}

/// Custom property style query condition inside `style(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StyleQueryCondition {
    /// Checks whether a custom property is set to a non-initial value, e.g. `style(--theme)`.
    PropertyExists(String),
    /// Checks whether a custom property matches an expected value, e.g. `style(--theme: dark)`.
    PropertyEquals {
        /// Custom property name including `--` prefix.
        property: String,
        /// Expected normalized value.
        value: String,
    },
    /// Negated style condition.
    Not(Box<StyleQueryCondition>),
    /// Conjunction of style conditions.
    And(Vec<StyleQueryCondition>),
    /// Disjunction of style conditions.
    Or(Vec<StyleQueryCondition>),
}

/// Scroll-state query feature (`scroll-state(...)`, CSS Conditional Rules 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrollStateFeature {
    /// `stuck: none | top | bottom | left | right | inline-start | inline-end | block-start | block-end`
    Stuck(String),
    /// `snapped: none | x | y | inline | block | both`
    Snapped(String),
    /// `scrollable: none | top | bottom | left | right | x | y | inline | block`
    Scrollable(String),
}

/// Boolean AST representing the condition of a `@container` rule.
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerCondition {
    /// Container size feature query.
    Size(SizeFeatureQuery),
    /// Custom property style query (`style(...)`).
    Style(StyleQueryCondition),
    /// Scroll-state query (`scroll-state(...)`).
    ScrollState(ScrollStateFeature),
    /// Logical negation (`not <cond>`).
    Not(Box<ContainerCondition>),
    /// Logical conjunction (`<cond> and <cond> ...`).
    And(Vec<ContainerCondition>),
    /// Logical disjunction (`<cond> or <cond> ...`).
    Or(Vec<ContainerCondition>),
    /// Unknown or future `<general-enclosed>` expression (evaluates to `KleeneState::Unknown`).
    GeneralEnclosed(String),
}

impl ContainerCondition {
    /// Collects all `SizeFeatureName`s referenced anywhere inside this condition.
    pub fn collect_size_features(&self, out: &mut Vec<SizeFeatureName>) {
        match self {
            Self::Size(sq) => out.push(sq.feature_name()),
            Self::Not(inner) => inner.collect_size_features(out),
            Self::And(items) | Self::Or(items) => {
                for item in items {
                    item.collect_size_features(out);
                }
            }
            Self::Style(_) | Self::ScrollState(_) | Self::GeneralEnclosed(_) => {}
        }
    }

    /// Returns `true` if this condition contains at least one `scroll-state(...)` query.
    pub fn has_scroll_state_query(&self) -> bool {
        match self {
            Self::ScrollState(_) => true,
            Self::Not(inner) => inner.has_scroll_state_query(),
            Self::And(items) | Self::Or(items) => items.iter().any(Self::has_scroll_state_query),
            Self::Size(_) | Self::Style(_) | Self::GeneralEnclosed(_) => false,
        }
    }

    /// Returns `true` if this condition contains at least one size query.
    pub fn has_size_query(&self) -> bool {
        match self {
            Self::Size(_) => true,
            Self::Not(inner) => inner.has_size_query(),
            Self::And(items) | Self::Or(items) => items.iter().any(Self::has_size_query),
            Self::Style(_) | Self::ScrollState(_) | Self::GeneralEnclosed(_) => false,
        }
    }
}

/// Complete parsed `@container` prelude: optional container name plus condition AST.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQueryExpr {
    /// Optional target container name (e.g., `sidebar` in `@container sidebar (min-width: 400px)`).
    pub container_name: Option<String>,
    /// Condition AST to evaluate against the resolved query container.
    pub condition: ContainerCondition,
}

/// Recursive-descent parser for CSS Containment Level 3 `@container` query preludes.
#[derive(Debug, Default)]
pub struct ContainerQueryParser;

impl ContainerQueryParser {
    /// Creates a new `ContainerQueryParser`.
    pub const fn new() -> Self {
        Self
    }

    /// Parses a `@container` query prelude (with or without a leading `@container` keyword).
    pub fn parse(&self, input: &str) -> Result<ContainerQueryExpr, ContainerScrollAnimError> {
        let mut s = input.trim();
        if let Some(rest) = s.strip_prefix("@container") {
            s = rest.trim();
        }
        if s.is_empty() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: "empty container query".to_string(),
                offset: 0,
            });
        }

        // Check for optional leading container name (identifier not followed by '(' and not `not`).
        let mut cursor = QueryCursor::new(s);
        let container_name = Self::try_parse_container_name(&mut cursor);
        cursor.skip_ws();
        if cursor.is_eof() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: "missing condition after container name".to_string(),
                offset: cursor.pos,
            });
        }

        let condition = Self::parse_condition(&mut cursor)?;
        cursor.skip_ws();
        if !cursor.is_eof() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: format!("unexpected trailing input `{}`", cursor.remaining()),
                offset: cursor.pos,
            });
        }

        Ok(ContainerQueryExpr {
            container_name,
            condition,
        })
    }

    fn try_parse_container_name(cursor: &mut QueryCursor<'_>) -> Option<String> {
        cursor.skip_ws();
        let save = cursor.pos;
        let ident = cursor.read_ident()?;
        let lower = ident.to_ascii_lowercase();
        // `not`, `style(`, `scroll-state(` start a condition, not a container name.
        if matches!(lower.as_str(), "not" | "and" | "or" | "none") {
            cursor.pos = save;
            return None;
        }
        if cursor.peek_char() == Some('(') {
            cursor.pos = save;
            return None;
        }
        if !is_valid_container_name(ident) {
            cursor.pos = save;
            return None;
        }
        Some(ident.to_string())
    }

    fn parse_condition(
        cursor: &mut QueryCursor<'_>,
    ) -> Result<ContainerCondition, ContainerScrollAnimError> {
        cursor.skip_ws();
        if cursor.consume_keyword_ci("not") {
            let inner = Self::parse_in_parens(cursor)?;
            return Ok(ContainerCondition::Not(Box::new(inner)));
        }

        let first = Self::parse_in_parens(cursor)?;
        cursor.skip_ws();

        let mut combinator: Option<&'static str> = None;
        let mut items = vec![first];

        while !cursor.is_eof() && cursor.peek_char() != Some(')') {
            let save = cursor.pos;
            if cursor.consume_keyword_ci("and") {
                if combinator == Some("or") {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "@container".to_string(),
                        message: "cannot mix `and` and `or` without parentheses".to_string(),
                        offset: save,
                    });
                }
                combinator = Some("and");
                items.push(Self::parse_in_parens(cursor)?);
            } else if cursor.consume_keyword_ci("or") {
                if combinator == Some("and") {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "@container".to_string(),
                        message: "cannot mix `and` and `or` without parentheses".to_string(),
                        offset: save,
                    });
                }
                combinator = Some("or");
                items.push(Self::parse_in_parens(cursor)?);
            } else {
                break;
            }
            cursor.skip_ws();
        }

        match combinator {
            Some("and") => Ok(ContainerCondition::And(items)),
            Some("or") => Ok(ContainerCondition::Or(items)),
            _ => Ok(items.into_iter().next().unwrap_or_else(|| {
                ContainerCondition::GeneralEnclosed(String::new())
            })),
        }
    }

    fn parse_in_parens(
        cursor: &mut QueryCursor<'_>,
    ) -> Result<ContainerCondition, ContainerScrollAnimError> {
        cursor.skip_ws();
        let start = cursor.pos;

        // Check for functional query: `style(...)`, `scroll-state(...)`, or unknown `fn(...)`
        if let Some(ident) = cursor.peek_ident() {
            let lower = ident.to_ascii_lowercase();
            let after_ident = start + ident.len();
            if cursor.input[after_ident..].starts_with('(') {
                cursor.pos = after_ident;
                let inner = cursor.read_balanced_parens()?;
                if lower == "style" {
                    let style_cond = Self::parse_style_condition(inner)?;
                    return Ok(ContainerCondition::Style(style_cond));
                }
                if lower == "scroll-state" {
                    let ss = Self::parse_scroll_state_feature(inner)?;
                    return Ok(ContainerCondition::ScrollState(ss));
                }
                return Ok(ContainerCondition::GeneralEnclosed(format!(
                    "{ident}({inner})"
                )));
            }
        }

        if cursor.peek_char() != Some('(') {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: format!("expected `(` or query function at `{}`", cursor.remaining()),
                offset: cursor.pos,
            });
        }

        let inner = cursor.read_balanced_parens()?;
        let trimmed = inner.trim();
        if trimmed.is_empty() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: "empty parenthesized container condition".to_string(),
                offset: start,
            });
        }

        // If inner starts with `(`, `not `, `style(`, or `scroll-state(`, parse as nested condition.
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.starts_with('(')
            || lower.starts_with("not ")
            || lower.starts_with("not(")
            || lower.starts_with("style(")
            || lower.starts_with("scroll-state(")
        {
            let mut sub = QueryCursor::new(trimmed);
            let cond = Self::parse_condition(&mut sub)?;
            sub.skip_ws();
            if !sub.is_eof() {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "@container".to_string(),
                    message: format!("unexpected tokens in group `{}`", sub.remaining()),
                    offset: start + sub.pos,
                });
            }
            return Ok(cond);
        }

        // Otherwise parse as a size feature query (or fall back to GeneralEnclosed if unknown feature).
        match Self::parse_size_feature(trimmed) {
            Ok(sf) => Ok(ContainerCondition::Size(sf)),
            Err(err) => {
                // Only convert truly unknown feature names into GeneralEnclosed;
                // structural syntax errors (like inconsistent range directions) propagate.
                if is_unknown_feature_error(&err) {
                    Ok(ContainerCondition::GeneralEnclosed(format!("({trimmed})")))
                } else {
                    Err(err)
                }
            }
        }
    }

    fn parse_size_feature(input: &str) -> Result<SizeFeatureQuery, ContainerScrollAnimError> {
        let trimmed = input.trim();

        // Case 1: Colon syntax: `(min-width: 400px)`, `(width: 600px)`, `(orientation: portrait)`
        if let Some((lhs, rhs)) = trimmed.split_once(':') {
            let raw_name = lhs.trim().to_ascii_lowercase();
            let val_str = rhs.trim();
            if let Some(stripped) = raw_name.strip_prefix("min-") {
                let feature = SizeFeatureName::parse(stripped).ok_or_else(|| {
                    ContainerScrollAnimError::ParseError {
                        context: "unknown-feature".to_string(),
                        message: format!("unknown size feature `{raw_name}`"),
                        offset: 0,
                    }
                })?;
                if matches!(feature, SizeFeatureName::Orientation) {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "SizeFeatureQuery".to_string(),
                        message: "`min-orientation` is not valid".to_string(),
                        offset: 0,
                    });
                }
                let value = Self::parse_feature_value(feature, val_str)?;
                return Ok(SizeFeatureQuery::Min { feature, value });
            }
            if let Some(stripped) = raw_name.strip_prefix("max-") {
                let feature = SizeFeatureName::parse(stripped).ok_or_else(|| {
                    ContainerScrollAnimError::ParseError {
                        context: "unknown-feature".to_string(),
                        message: format!("unknown size feature `{raw_name}`"),
                        offset: 0,
                    }
                })?;
                if matches!(feature, SizeFeatureName::Orientation) {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "SizeFeatureQuery".to_string(),
                        message: "`max-orientation` is not valid".to_string(),
                        offset: 0,
                    });
                }
                let value = Self::parse_feature_value(feature, val_str)?;
                return Ok(SizeFeatureQuery::Max { feature, value });
            }
            let feature = SizeFeatureName::parse(&raw_name).ok_or_else(|| {
                ContainerScrollAnimError::ParseError {
                    context: "unknown-feature".to_string(),
                    message: format!("unknown size feature `{raw_name}`"),
                    offset: 0,
                }
            })?;
            let value = Self::parse_feature_value(feature, val_str)?;
            return Ok(SizeFeatureQuery::Plain { feature, value });
        }

        // Case 2: Range syntax with `<`, `<=`, `=`, `>=`, `>`
        let range_tokens = split_range_operators(trimmed);
        if range_tokens.1.is_empty() {
            // Case 3: Boolean feature context, e.g., `(width)` or `(inline-size)`
            let feature = SizeFeatureName::parse(trimmed).ok_or_else(|| {
                ContainerScrollAnimError::ParseError {
                    context: "unknown-feature".to_string(),
                    message: format!("unknown boolean feature `{trimmed}`"),
                    offset: 0,
                }
            })?;
            return Ok(SizeFeatureQuery::Boolean(feature));
        }

        let (operands, ops) = range_tokens;
        if ops.len() == 1 && operands.len() == 2 {
            let left = operands[0].trim();
            let right = operands[1].trim();
            let op = ops[0];
            if let Some(feature) = SizeFeatureName::parse(left) {
                let value = Self::parse_feature_value(feature, right)?;
                return Ok(SizeFeatureQuery::Range { feature, op, value });
            }
            if let Some(feature) = SizeFeatureName::parse(right) {
                let value = Self::parse_feature_value(feature, left)?;
                return Ok(SizeFeatureQuery::Range {
                    feature,
                    op: op.flip(),
                    value,
                });
            }
            return Err(ContainerScrollAnimError::ParseError {
                context: "unknown-feature".to_string(),
                message: format!("no recognized size feature in range `{trimmed}`"),
                offset: 0,
            });
        }

        if ops.len() == 2 && operands.len() == 3 {
            let left = operands[0].trim();
            let middle = operands[1].trim();
            let right = operands[2].trim();
            let op1 = ops[0];
            let op2 = ops[1];

            // CSS Media Queries 4: interval operators must point in the same direction
            // (both `<`/`<=` or both `>`/`>=`).
            let consistent = (op1.is_less_direction() && op2.is_less_direction())
                || (op1.is_greater_direction() && op2.is_greater_direction());
            if !consistent {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "SizeFeatureQuery".to_string(),
                    message: format!("inconsistent range operators in `{trimmed}`"),
                    offset: 0,
                });
            }

            let feature = SizeFeatureName::parse(middle).ok_or_else(|| {
                ContainerScrollAnimError::ParseError {
                    context: "unknown-feature".to_string(),
                    message: format!("unknown middle feature `{middle}` in interval"),
                    offset: 0,
                }
            })?;
            let left_val = Self::parse_feature_value(feature, left)?;
            let right_val = Self::parse_feature_value(feature, right)?;
            // `left <op1> feature <op2> right` => `feature <op1.flip()> left` AND `feature <op2> right`.
            return Ok(SizeFeatureQuery::Interval {
                feature,
                first_op: op1.flip(),
                first_value: left_val,
                second_op: op2,
                second_value: right_val,
            });
        }

        Err(ContainerScrollAnimError::ParseError {
            context: "SizeFeatureQuery".to_string(),
            message: format!("malformed range expression `{trimmed}`"),
            offset: 0,
        })
    }

    fn parse_feature_value(
        feature: SizeFeatureName,
        raw: &str,
    ) -> Result<SizeFeatureValue, ContainerScrollAnimError> {
        match feature {
            SizeFeatureName::Width
            | SizeFeatureName::Height
            | SizeFeatureName::InlineSize
            | SizeFeatureName::BlockSize => {
                let len = CssLength::parse(raw)?;
                Ok(SizeFeatureValue::Length(len))
            }
            SizeFeatureName::AspectRatio => {
                let ratio = AspectRatioValue::parse(raw)?;
                Ok(SizeFeatureValue::Ratio(ratio))
            }
            SizeFeatureName::Orientation => {
                let ori = OrientationValue::parse(raw).ok_or_else(|| {
                    ContainerScrollAnimError::ParseError {
                        context: "Orientation".to_string(),
                        message: format!("invalid orientation `{raw}`"),
                        offset: 0,
                    }
                })?;
                Ok(SizeFeatureValue::Orientation(ori))
            }
        }
    }

    fn parse_style_condition(
        input: &str,
    ) -> Result<StyleQueryCondition, ContainerScrollAnimError> {
        let mut cursor = QueryCursor::new(input.trim());
        let cond = Self::parse_style_expr(&mut cursor)?;
        cursor.skip_ws();
        if !cursor.is_eof() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "style()".to_string(),
                message: format!("unexpected trailing style query `{}`", cursor.remaining()),
                offset: cursor.pos,
            });
        }
        Ok(cond)
    }

    fn parse_style_expr(
        cursor: &mut QueryCursor<'_>,
    ) -> Result<StyleQueryCondition, ContainerScrollAnimError> {
        cursor.skip_ws();
        if cursor.consume_keyword_ci("not") {
            let inner = Self::parse_style_atom(cursor)?;
            return Ok(StyleQueryCondition::Not(Box::new(inner)));
        }
        let first = Self::parse_style_atom(cursor)?;
        cursor.skip_ws();
        let mut combinator: Option<&'static str> = None;
        let mut items = vec![first];

        while !cursor.is_eof() {
            let save = cursor.pos;
            if cursor.consume_keyword_ci("and") {
                if combinator == Some("or") {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "style()".to_string(),
                        message: "cannot mix `and` and `or` in style() without parentheses"
                            .to_string(),
                        offset: save,
                    });
                }
                combinator = Some("and");
                items.push(Self::parse_style_atom(cursor)?);
            } else if cursor.consume_keyword_ci("or") {
                if combinator == Some("and") {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "style()".to_string(),
                        message: "cannot mix `and` and `or` in style() without parentheses"
                            .to_string(),
                        offset: save,
                    });
                }
                combinator = Some("or");
                items.push(Self::parse_style_atom(cursor)?);
            } else {
                break;
            }
            cursor.skip_ws();
        }

        match combinator {
            Some("and") => Ok(StyleQueryCondition::And(items)),
            Some("or") => Ok(StyleQueryCondition::Or(items)),
            _ => Ok(items
                .into_iter()
                .next()
                .unwrap_or_else(|| StyleQueryCondition::PropertyExists(String::new()))),
        }
    }

    fn parse_style_atom(
        cursor: &mut QueryCursor<'_>,
    ) -> Result<StyleQueryCondition, ContainerScrollAnimError> {
        cursor.skip_ws();
        if cursor.peek_char() == Some('(') {
            let inner = cursor.read_balanced_parens()?;
            return Self::parse_style_condition(inner);
        }
        // Read until top-level `and` / `or` or end.
        let raw = cursor.read_until_boolean_keyword().trim();
        if raw.is_empty() {
            return Err(ContainerScrollAnimError::ParseError {
                context: "style()".to_string(),
                message: "empty style feature".to_string(),
                offset: cursor.pos,
            });
        }
        if let Some((prop, val)) = raw.split_once(':') {
            let prop_name = prop.trim();
            if !prop_name.starts_with("--") || prop_name.len() <= 2 {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "style()".to_string(),
                    message: format!("style query requires custom property `--*`, got `{prop_name}`"),
                    offset: 0,
                });
            }
            let normalized_val = normalize_css_value(val);
            Ok(StyleQueryCondition::PropertyEquals {
                property: prop_name.to_string(),
                value: normalized_val,
            })
        } else {
            if !raw.starts_with("--") || raw.len() <= 2 {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "style()".to_string(),
                    message: format!("style query requires custom property `--*`, got `{raw}`"),
                    offset: 0,
                });
            }
            Ok(StyleQueryCondition::PropertyExists(raw.to_string()))
        }
    }

    fn parse_scroll_state_feature(
        input: &str,
    ) -> Result<ScrollStateFeature, ContainerScrollAnimError> {
        let trimmed = input.trim();
        let (lhs, rhs) = trimmed
            .split_once(':')
            .ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "scroll-state()".to_string(),
                message: format!("expected `feature: value` in scroll-state(`{trimmed}`)"),
                offset: 0,
            })?;
        let feat = lhs.trim().to_ascii_lowercase();
        let val = rhs.trim().to_ascii_lowercase();
        match feat.as_str() {
            "stuck" => Ok(ScrollStateFeature::Stuck(val)),
            "snapped" => Ok(ScrollStateFeature::Snapped(val)),
            "scrollable" => Ok(ScrollStateFeature::Scrollable(val)),
            other => Err(ContainerScrollAnimError::ParseError {
                context: "scroll-state()".to_string(),
                message: format!("unknown scroll-state feature `{other}`"),
                offset: 0,
            }),
        }
    }
}

fn is_unknown_feature_error(err: &ContainerScrollAnimError) -> bool {
    matches!(
        err,
        ContainerScrollAnimError::ParseError { context, .. } if context == "unknown-feature"
    )
}

fn normalize_css_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits a range expression into operands and comparison operators (`<=`, `>=`, `<`, `>`, `=`).
fn split_range_operators(input: &str) -> (Vec<String>, Vec<ComparisonOp>) {
    let bytes = input.as_bytes();
    let mut operands = Vec::new();
    let mut ops = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let matched = if i + 1 < bytes.len() && bytes[i] == b'<' && bytes[i + 1] == b'=' {
            Some((ComparisonOp::Le, 2))
        } else if i + 1 < bytes.len() && bytes[i] == b'>' && bytes[i + 1] == b'=' {
            Some((ComparisonOp::Ge, 2))
        } else if bytes[i] == b'<' {
            Some((ComparisonOp::Lt, 1))
        } else if bytes[i] == b'>' {
            Some((ComparisonOp::Gt, 1))
        } else if bytes[i] == b'=' {
            Some((ComparisonOp::Eq, 1))
        } else {
            None
        };

        if let Some((op, len)) = matched {
            operands.push(input[start..i].to_string());
            ops.push(op);
            i += len;
            start = i;
        } else {
            i += 1;
        }
    }
    operands.push(input[start..].to_string());
    (operands, ops)
}

/// Lightweight byte-slice cursor used by `ContainerQueryParser`.
struct QueryCursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> QueryCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek_char() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek_ident(&self) -> Option<&'a str> {
        let rest = self.remaining();
        let mut end = 0;
        for (idx, c) in rest.char_indices() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                end = idx + c.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            None
        } else {
            Some(&rest[..end])
        }
    }

    fn read_ident(&mut self) -> Option<&'a str> {
        let ident = self.peek_ident()?;
        self.pos += ident.len();
        Some(ident)
    }

    fn consume_keyword_ci(&mut self, kw: &str) -> bool {
        self.skip_ws();
        let rest = self.remaining();
        if rest.len() < kw.len() {
            return false;
        }
        if !rest.get(..kw.len()).is_some_and(|h| h.eq_ignore_ascii_case(kw)) {
            return false;
        }
        let next = rest[kw.len()..].chars().next();
        if let Some(ch) = next
            && (ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return false;
        }
        self.pos += kw.len();
        true
    }

    fn read_balanced_parens(&mut self) -> Result<&'a str, ContainerScrollAnimError> {
        if self.peek_char() != Some('(') {
            return Err(ContainerScrollAnimError::ParseError {
                context: "@container".to_string(),
                message: "expected `(`".to_string(),
                offset: self.pos,
            });
        }
        let open_pos = self.pos;
        self.pos += 1;
        let content_start = self.pos;
        let mut depth = 1usize;
        let mut quote: Option<char> = None;

        while let Some(c) = self.peek_char() {
            self.pos += c.len_utf8();
            if let Some(q) = quote {
                if c == '\\' {
                    if let Some(esc) = self.peek_char() {
                        self.pos += esc.len_utf8();
                    }
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(&self.input[content_start..self.pos - 1]);
                    }
                }
                _ => {}
            }
        }
        Err(ContainerScrollAnimError::ParseError {
            context: "@container".to_string(),
            message: "unclosed `(` in container query".to_string(),
            offset: open_pos,
        })
    }

    fn read_until_boolean_keyword(&mut self) -> &'a str {
        let start = self.pos;
        let mut depth = 0usize;
        while !self.is_eof() {
            let c = self.peek_char().unwrap_or('\0');
            if c == '(' {
                depth += 1;
                self.pos += 1;
                continue;
            }
            if c == ')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                self.pos += 1;
                continue;
            }
            if depth == 0 && c.is_whitespace() {
                let save = self.pos;
                self.skip_ws();
                if let Some(ident) = self.peek_ident()
                    && (ident.eq_ignore_ascii_case("and") || ident.eq_ignore_ascii_case("or"))
                {
                    self.pos = save;
                    break;
                }
                continue;
            }
            self.pos += c.len_utf8();
        }
        &self.input[start..self.pos]
    }
}

/// Scroll-state flags attached to a `scroll-state` query container.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScrollStateSnapshot {
    /// Active `stuck` directions (e.g., `"top"`, `"bottom"`).
    pub stuck: BTreeSet<String>,
    /// Active `snapped` axes (e.g., `"x"`, `"y"`, `"inline"`, `"block"`).
    pub snapped: BTreeSet<String>,
    /// Active `scrollable` edges (e.g., `"top"`, `"bottom"`, `"y"`).
    pub scrollable: BTreeSet<String>,
}

/// Per-element container metadata stored in `ContainerContext`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerElementState {
    /// Element identifier.
    pub id: ElementId,
    /// Parent element in the flat tree (`None` for the root).
    pub parent: Option<ElementId>,
    /// `container-type` property value.
    pub container_type: ContainerType,
    /// `container-name` list.
    pub container_names: Vec<String>,
    /// Content-box layout rectangle in CSS pixels.
    pub content_box: LayoutRect,
    /// Element writing mode.
    pub writing_mode: WritingMode,
    /// Computed font size in CSS pixels (used for `em`/`ch`/`ex` in container queries).
    pub font_size: f64,
    /// Computed CSS custom properties (`--*`) on this element.
    pub custom_properties: BTreeMap<String, String>,
    /// Optional scroll-state flags for `scroll-state(...)` containers.
    pub scroll_state: ScrollStateSnapshot,
}

impl ContainerElementState {
    /// Creates a default element state with `container-type: normal`.
    pub fn new(id: ElementId, parent: Option<ElementId>) -> Self {
        Self {
            id,
            parent,
            container_type: ContainerType::Normal,
            container_names: Vec::new(),
            content_box: LayoutRect::ZERO,
            writing_mode: WritingMode::HorizontalTb,
            font_size: 16.0,
            custom_properties: BTreeMap::new(),
            scroll_state: ScrollStateSnapshot::default(),
        }
    }

    /// Returns `true` if this element's `container-name` list contains `name`.
    pub fn has_name(&self, name: &str) -> bool {
        self.container_names.iter().any(|n| n == name)
    }

    /// Returns the content-box inline size under this element's writing mode.
    #[inline]
    pub fn inline_size(&self) -> f64 {
        self.content_box.inline_size(self.writing_mode)
    }

    /// Returns the content-box block size under this element's writing mode.
    #[inline]
    pub fn block_size(&self) -> f64 {
        self.content_box.block_size(self.writing_mode)
    }
}

/// Tree-wide context storing element hierarchy, container metadata, and viewport metrics.
#[derive(Debug, Clone)]
pub struct ContainerContext {
    /// Viewport metrics for viewport units and container-unit small-viewport fallback.
    pub viewport: ViewportMetrics,
    /// Registered element states keyed by `ElementId`.
    elements: HashMap<ElementId, ContainerElementState>,
    /// Direct children adjacency list for fast descendant invalidation.
    children: HashMap<ElementId, Vec<ElementId>>,
}

impl Default for ContainerContext {
    fn default() -> Self {
        Self::new(ViewportMetrics::default())
    }
}

impl ContainerContext {
    /// Creates an empty `ContainerContext` with the given viewport metrics.
    pub fn new(viewport: ViewportMetrics) -> Self {
        Self {
            viewport,
            elements: HashMap::new(),
            children: HashMap::new(),
        }
    }

    /// Inserts or updates an element in the context.
    pub fn upsert_element(&mut self, state: ContainerElementState) {
        let id = state.id;
        let new_parent = state.parent;
        if let Some(old) = self.elements.get(&id) {
            if old.parent != new_parent {
                if let Some(old_p) = old.parent
                    && let Some(list) = self.children.get_mut(&old_p)
                {
                    list.retain(|&c| c != id);
                }
                if let Some(np) = new_parent {
                    self.children.entry(np).or_default().push(id);
                }
            }
        } else if let Some(np) = new_parent {
            self.children.entry(np).or_default().push(id);
        }
        self.elements.insert(id, state);
    }

    /// Returns a shared reference to an element's state.
    #[inline]
    pub fn get(&self, id: ElementId) -> Option<&ContainerElementState> {
        self.elements.get(&id)
    }

    /// Returns a mutable reference to an element's state.
    #[inline]
    pub fn get_mut(&mut self, id: ElementId) -> Option<&mut ContainerElementState> {
        self.elements.get_mut(&id)
    }

    /// Total number of registered elements.
    #[inline]
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Returns `true` if no elements are registered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Updates a container's content-box size and returns all descendant elements that
    /// depend on it (stopping at nested `size` containers when appropriate).
    pub fn update_container_size(&mut self, id: ElementId, new_box: LayoutRect) -> Vec<ElementId> {
        let changed = match self.elements.get_mut(&id) {
            Some(elem) => {
                let diff = (elem.content_box.width - new_box.width).abs() > 1e-6
                    || (elem.content_box.height - new_box.height).abs() > 1e-6;
                elem.content_box = new_box;
                diff && elem.container_type.tracks_inline_size()
            }
            None => false,
        };
        if !changed {
            return Vec::new();
        }
        self.collect_descendants(id)
    }

    /// Updates a custom property on an element and returns all descendants for `style()` invalidation.
    pub fn set_custom_property(
        &mut self,
        id: ElementId,
        property: impl Into<String>,
        value: Option<String>,
    ) -> Vec<ElementId> {
        let prop = property.into();
        let changed = match self.elements.get_mut(&id) {
            Some(elem) => match value {
                Some(v) => {
                    let norm = normalize_css_value(&v);
                    elem.custom_properties.insert(prop, norm.clone()).as_deref() != Some(&norm)
                }
                None => elem.custom_properties.remove(&prop).is_some(),
            },
            None => false,
        };
        if !changed {
            return Vec::new();
        }
        self.collect_descendants(id)
    }

    /// Collects all descendant `ElementId`s of `root` in breadth-first order.
    pub fn collect_descendants(&self, root: ElementId) -> Vec<ElementId> {
        let mut out = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        if let Some(direct) = self.children.get(&root) {
            queue.extend(direct.iter().copied());
        }
        while let Some(curr) = queue.pop_front() {
            out.push(curr);
            if let Some(kids) = self.children.get(&curr) {
                queue.extend(kids.iter().copied());
            }
        }
        out
    }

    /// Walks strictly upward through ancestors of `element` (never including `element` itself,
    /// per CSS Containment 3: an element can never query itself).
    pub fn ancestors(&self, element: ElementId) -> Vec<&ContainerElementState> {
        let mut result = Vec::new();
        let mut current = self.elements.get(&element).and_then(|e| e.parent);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if let Some(state) = self.elements.get(&id) {
                result.push(state);
                current = state.parent;
            } else {
                break;
            }
        }
        result
    }
}

/// Evaluates `@container` queries against a `ContainerContext`.
#[derive(Debug, Default)]
pub struct ContainerQueryEvaluator;

impl ContainerQueryEvaluator {
    /// Creates a new `ContainerQueryEvaluator`.
    pub const fn new() -> Self {
        Self
    }

    /// Evaluates a parsed `ContainerQueryExpr` for `element` and returns a boolean result.
    pub fn evaluate(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        query: &ContainerQueryExpr,
    ) -> bool {
        self.evaluate_kleene(ctx, element, query).to_bool()
    }

    /// Evaluates a `ContainerQueryExpr` returning its full `KleeneState`.
    pub fn evaluate_kleene(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        query: &ContainerQueryExpr,
    ) -> KleeneState {
        let Some(container) = self.find_query_container(ctx, element, query) else {
            return KleeneState::Unknown;
        };
        self.eval_condition(ctx, container, &query.condition)
    }

    /// Finds the nearest qualifying ancestor container for `query` per CSS Containment 3 §5.
    pub fn find_query_container<'a>(
        &self,
        ctx: &'a ContainerContext,
        element: ElementId,
        query: &ContainerQueryExpr,
    ) -> Option<&'a ContainerElementState> {
        let mut size_features = Vec::new();
        query.condition.collect_size_features(&mut size_features);
        let needs_scroll_state = query.condition.has_scroll_state_query();

        for ancestor in ctx.ancestors(element) {
            if let Some(ref required_name) = query.container_name
                && !ancestor.has_name(required_name)
            {
                continue;
            }
            if needs_scroll_state && !ancestor.container_type.tracks_scroll_state() {
                continue;
            }
            let size_ok = size_features.iter().all(|&feat| {
                let need_inline = feat.requires_inline_containment(ancestor.writing_mode);
                let need_block = feat.requires_block_containment(ancestor.writing_mode);
                (!need_inline || ancestor.container_type.tracks_inline_size())
                    && (!need_block || ancestor.container_type.tracks_block_size())
            });
            if !size_ok {
                continue;
            }
            return Some(ancestor);
        }
        None
    }

    fn eval_condition(
        &self,
        ctx: &ContainerContext,
        container: &ContainerElementState,
        cond: &ContainerCondition,
    ) -> KleeneState {
        match cond {
            ContainerCondition::Size(sq) => self.eval_size_feature(ctx, container, sq),
            ContainerCondition::Style(sc) => self.eval_style_condition(container, sc),
            ContainerCondition::ScrollState(ss) => self.eval_scroll_state(container, ss),
            ContainerCondition::Not(inner) => self.eval_condition(ctx, container, inner).not(),
            ContainerCondition::And(items) => {
                let mut acc = KleeneState::True;
                for item in items {
                    acc = acc.and(self.eval_condition(ctx, container, item));
                    if acc == KleeneState::False {
                        return KleeneState::False;
                    }
                }
                acc
            }
            ContainerCondition::Or(items) => {
                let mut acc = KleeneState::False;
                for item in items {
                    acc = acc.or(self.eval_condition(ctx, container, item));
                    if acc == KleeneState::True {
                        return KleeneState::True;
                    }
                }
                acc
            }
            ContainerCondition::GeneralEnclosed(_) => KleeneState::Unknown,
        }
    }

    fn eval_size_feature(
        &self,
        ctx: &ContainerContext,
        container: &ContainerElementState,
        query: &SizeFeatureQuery,
    ) -> KleeneState {
        match query {
            SizeFeatureQuery::Boolean(feat) => match feat {
                SizeFeatureName::Width => KleeneState::from_bool(container.content_box.width > 0.0),
                SizeFeatureName::Height => {
                    KleeneState::from_bool(container.content_box.height > 0.0)
                }
                SizeFeatureName::InlineSize => KleeneState::from_bool(container.inline_size() > 0.0),
                SizeFeatureName::BlockSize => KleeneState::from_bool(container.block_size() > 0.0),
                SizeFeatureName::AspectRatio => KleeneState::from_bool(
                    container.content_box.width > 0.0 && container.content_box.height > 0.0,
                ),
                SizeFeatureName::Orientation => KleeneState::True,
            },
            SizeFeatureQuery::Plain { feature, value } => {
                self.compare_feature(ctx, container, *feature, ComparisonOp::Eq, value)
            }
            SizeFeatureQuery::Min { feature, value } => {
                self.compare_feature(ctx, container, *feature, ComparisonOp::Ge, value)
            }
            SizeFeatureQuery::Max { feature, value } => {
                self.compare_feature(ctx, container, *feature, ComparisonOp::Le, value)
            }
            SizeFeatureQuery::Range { feature, op, value } => {
                self.compare_feature(ctx, container, *feature, *op, value)
            }
            SizeFeatureQuery::Interval {
                feature,
                first_op,
                first_value,
                second_op,
                second_value,
            } => {
                let a = self.compare_feature(ctx, container, *feature, *first_op, first_value);
                let b = self.compare_feature(ctx, container, *feature, *second_op, second_value);
                a.and(b)
            }
        }
    }

    fn compare_feature(
        &self,
        ctx: &ContainerContext,
        container: &ContainerElementState,
        feature: SizeFeatureName,
        op: ComparisonOp,
        value: &SizeFeatureValue,
    ) -> KleeneState {
        match (feature, value) {
            (SizeFeatureName::Orientation, SizeFeatureValue::Orientation(expected)) => {
                if op != ComparisonOp::Eq {
                    return KleeneState::Unknown;
                }
                let actual = if container.content_box.width > container.content_box.height {
                    OrientationValue::Landscape
                } else {
                    OrientationValue::Portrait
                };
                KleeneState::from_bool(actual == *expected)
            }
            (SizeFeatureName::AspectRatio, SizeFeatureValue::Ratio(target)) => {
                let Some(actual) = container.content_box.aspect_ratio() else {
                    return KleeneState::False;
                };
                KleeneState::from_bool(op.compare(actual, target.as_f64()))
            }
            (
                SizeFeatureName::Width
                | SizeFeatureName::Height
                | SizeFeatureName::InlineSize
                | SizeFeatureName::BlockSize,
                SizeFeatureValue::Length(len),
            ) => {
                let actual = match feature {
                    SizeFeatureName::Width => container.content_box.width,
                    SizeFeatureName::Height => container.content_box.height,
                    SizeFeatureName::InlineSize => container.inline_size(),
                    SizeFeatureName::BlockSize => container.block_size(),
                    _ => unreachable!(),
                };
                let rhs = if len.unit.is_container_unit() {
                    ContainerUnitResolver::new().resolve_length(ctx, container.id, *len, actual)
                } else {
                    len.resolve_px_without_container(ctx.viewport, container.font_size, actual)
                };
                KleeneState::from_bool(op.compare(actual, rhs))
            }
            _ => KleeneState::Unknown,
        }
    }

    fn eval_style_condition(
        &self,
        container: &ContainerElementState,
        cond: &StyleQueryCondition,
    ) -> KleeneState {
        match cond {
            StyleQueryCondition::PropertyExists(prop) => {
                let exists = container
                    .custom_properties
                    .get(prop)
                    .is_some_and(|v| !v.is_empty());
                KleeneState::from_bool(exists)
            }
            StyleQueryCondition::PropertyEquals { property, value } => {
                let matches = container
                    .custom_properties
                    .get(property)
                    .is_some_and(|actual| actual == value);
                KleeneState::from_bool(matches)
            }
            StyleQueryCondition::Not(inner) => self.eval_style_condition(container, inner).not(),
            StyleQueryCondition::And(items) => {
                let mut acc = KleeneState::True;
                for item in items {
                    acc = acc.and(self.eval_style_condition(container, item));
                }
                acc
            }
            StyleQueryCondition::Or(items) => {
                let mut acc = KleeneState::False;
                for item in items {
                    acc = acc.or(self.eval_style_condition(container, item));
                }
                acc
            }
        }
    }

    fn eval_scroll_state(
        &self,
        container: &ContainerElementState,
        feat: &ScrollStateFeature,
    ) -> KleeneState {
        match feat {
            ScrollStateFeature::Stuck(dir) => {
                if dir == "none" {
                    KleeneState::from_bool(container.scroll_state.stuck.is_empty())
                } else {
                    KleeneState::from_bool(container.scroll_state.stuck.contains(dir))
                }
            }
            ScrollStateFeature::Snapped(axis) => {
                if axis == "none" {
                    KleeneState::from_bool(container.scroll_state.snapped.is_empty())
                } else {
                    KleeneState::from_bool(container.scroll_state.snapped.contains(axis))
                }
            }
            ScrollStateFeature::Scrollable(edge) => {
                if edge == "none" {
                    KleeneState::from_bool(container.scroll_state.scrollable.is_empty())
                } else {
                    KleeneState::from_bool(container.scroll_state.scrollable.contains(edge))
                }
            }
        }
    }
}

/// Resolves CSS Containment 3 container query length units (`cqw`, `cqh`, `cqi`, `cqb`,
/// `cqmin`, `cqmax`) by walking ancestor query containers, falling back to the small
/// viewport (`svw`/`svh`/`svi`/`svb`) when no qualifying container exists.
#[derive(Debug, Default)]
pub struct ContainerUnitResolver;

impl ContainerUnitResolver {
    /// Creates a new `ContainerUnitResolver`.
    pub const fn new() -> Self {
        Self
    }

    /// Resolves a single `CssLength` (including container query units) into CSS pixels.
    pub fn resolve_length(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        length: CssLength,
        percent_reference: f64,
    ) -> f64 {
        let elem_font = ctx
            .get(element)
            .map_or(ctx.viewport.default_font_size, |e| e.font_size);
        match length.unit {
            CssLengthUnit::Cqw => length.value * self.resolve_cqw_unit(ctx, element),
            CssLengthUnit::Cqh => length.value * self.resolve_cqh_unit(ctx, element),
            CssLengthUnit::Cqi => length.value * self.resolve_cqi_unit(ctx, element),
            CssLengthUnit::Cqb => length.value * self.resolve_cqb_unit(ctx, element),
            CssLengthUnit::Cqmin => {
                let cqi = self.resolve_cqi_unit(ctx, element);
                let cqb = self.resolve_cqb_unit(ctx, element);
                length.value * cqi.min(cqb)
            }
            CssLengthUnit::Cqmax => {
                let cqi = self.resolve_cqi_unit(ctx, element);
                let cqb = self.resolve_cqb_unit(ctx, element);
                length.value * cqi.max(cqb)
            }
            _ => length.resolve_px_without_container(ctx.viewport, elem_font, percent_reference),
        }
    }

    /// Returns the pixel value of `1cqw` for `element`.
    pub fn resolve_cqw_unit(&self, ctx: &ContainerContext, element: ElementId) -> f64 {
        for ancestor in ctx.ancestors(element) {
            if ancestor.container_type.tracks_physical_width(ancestor.writing_mode) {
                return ancestor.content_box.width * 0.01;
            }
        }
        ctx.viewport.small_width * 0.01
    }

    /// Returns the pixel value of `1cqh` for `element`.
    pub fn resolve_cqh_unit(&self, ctx: &ContainerContext, element: ElementId) -> f64 {
        for ancestor in ctx.ancestors(element) {
            if ancestor.container_type.tracks_physical_height(ancestor.writing_mode) {
                return ancestor.content_box.height * 0.01;
            }
        }
        ctx.viewport.small_height * 0.01
    }

    /// Returns the pixel value of `1cqi` for `element`.
    pub fn resolve_cqi_unit(&self, ctx: &ContainerContext, element: ElementId) -> f64 {
        for ancestor in ctx.ancestors(element) {
            if ancestor.container_type.tracks_inline_size() {
                return ancestor.inline_size() * 0.01;
            }
        }
        ctx.viewport.small_inline_size() * 0.01
    }

    /// Returns the pixel value of `1cqb` for `element`.
    pub fn resolve_cqb_unit(&self, ctx: &ContainerContext, element: ElementId) -> f64 {
        for ancestor in ctx.ancestors(element) {
            if ancestor.container_type.tracks_block_size() {
                return ancestor.block_size() * 0.01;
            }
        }
        ctx.viewport.small_block_size() * 0.01
    }
}

/// A linear combination term inside a container-aware `calc(...)` expression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalcLengthTerm {
    /// Multiplier applied to the resolved length (e.g., `1.0`, `-0.5`, `2.0`).
    pub scale: f64,
    /// Length operand (may use `cqw`/`cqi`/`px`/`rem`/`%`, etc.).
    pub length: CssLength,
}

impl ContainerUnitResolver {
    /// Evaluates a linear `calc()` sum of mixed container, viewport, font, and pixel units.
    pub fn resolve_calc_terms(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        terms: &[CalcLengthTerm],
        percent_reference: f64,
    ) -> f64 {
        let mut total = 0.0;
        for term in terms {
            total += term.scale
                * self.resolve_length(ctx, element, term.length, percent_reference);
        }
        total
    }

    /// Evaluates `clamp(min, preferred, max)` with full container-unit resolution.
    pub fn resolve_clamp(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        min_len: CssLength,
        preferred: CssLength,
        max_len: CssLength,
        percent_reference: f64,
    ) -> f64 {
        let lo = self.resolve_length(ctx, element, min_len, percent_reference);
        let pref = self.resolve_length(ctx, element, preferred, percent_reference);
        let hi = self.resolve_length(ctx, element, max_len, percent_reference);
        pref.min(hi).max(lo)
    }
}

/// A `@container` stylesheet rule pairing a parsed query with style declarations.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQueryRule {
    /// Unique rule identifier within a stylesheet.
    pub rule_id: u32,
    /// Parsed `@container` prelude.
    pub query: ContainerQueryExpr,
    /// Target selector inside the `@container` block.
    pub selector: String,
    /// Declarations applied when the query matches.
    pub declarations: Vec<(String, String)>,
}

/// Summary of `@container` rules matched for a given element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedContainerRules {
    /// Element evaluated.
    pub element: ElementId,
    /// Rule IDs whose `@container` query evaluated to `true`.
    pub matched_rule_ids: Vec<u32>,
    /// Container element IDs that were consulted during evaluation.
    pub consulted_containers: Vec<ElementId>,
}

impl ContainerQueryEvaluator {
    /// Batch-evaluates a slice of `ContainerQueryRule`s for `element`, recording which
    /// rules matched and which ancestor containers were consulted.
    pub fn evaluate_rules(
        &self,
        ctx: &ContainerContext,
        element: ElementId,
        rules: &[ContainerQueryRule],
    ) -> MatchedContainerRules {
        let mut matched_rule_ids = Vec::new();
        let mut consulted = Vec::new();
        let mut seen_containers = HashSet::new();

        for rule in rules {
            if let Some(container) = self.find_query_container(ctx, element, &rule.query) {
                if seen_containers.insert(container.id) {
                    consulted.push(container.id);
                }
                if self
                    .eval_condition(ctx, container, &rule.query.condition)
                    .to_bool()
                {
                    matched_rule_ids.push(rule.rule_id);
                }
            }
        }

        MatchedContainerRules {
            element,
            matched_rule_ids,
            consulted_containers: consulted,
        }
    }
}

// ============================================================================
// 2. CSS Scroll-Driven Animations Level 1 (`scroll()` & `view()`)
// ============================================================================

/// Scroll axis specifier for `scroll()` and `view()` timelines (W3C Scroll-Driven Animations 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAxis {
    /// Logical block axis of the scroller (`block`, default).
    #[default]
    Block,
    /// Logical inline axis of the scroller (`inline`).
    Inline,
    /// Physical horizontal axis (`x`).
    X,
    /// Physical vertical axis (`y`).
    Y,
}

impl ScrollAxis {
    /// Resolves this axis to a physical axis given the scroller's `WritingMode`.
    #[inline]
    pub const fn to_physical(self, writing_mode: WritingMode) -> PhysicalAxis {
        match self {
            Self::X => PhysicalAxis::Horizontal,
            Self::Y => PhysicalAxis::Vertical,
            Self::Block => {
                if writing_mode.is_horizontal() {
                    PhysicalAxis::Vertical
                } else {
                    PhysicalAxis::Horizontal
                }
            }
            Self::Inline => {
                if writing_mode.is_horizontal() {
                    PhysicalAxis::Horizontal
                } else {
                    PhysicalAxis::Vertical
                }
            }
        }
    }

    /// Parses a CSS `<axis>` keyword (`block`, `inline`, `x`, `y`).
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "block" => Some(Self::Block),
            "inline" => Some(Self::Inline),
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            _ => None,
        }
    }

    /// Formats as a CSS keyword.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

/// Scroller reference keyword for anonymous `scroll(<scroller> <axis>)` timelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollerRef {
    /// Nearest ancestor scroll container (`nearest`, default).
    #[default]
    Nearest,
    /// Document root scrolling element (`root`).
    Root,
    /// The animated element itself (`self`).
    SelfElement,
}

impl ScrollerRef {
    /// Parses a CSS `<scroller>` keyword (`nearest`, `root`, `self`).
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "nearest" => Some(Self::Nearest),
            "root" => Some(Self::Root),
            "self" => Some(Self::SelfElement),
            _ => None,
        }
    }

    /// Formats as a CSS keyword.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Root => "root",
            Self::SelfElement => "self",
        }
    }
}

/// Named timeline ranges for `view()` timelines (W3C Scroll-Driven Animations 1 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationRangeName {
    /// Full range from first pixel entering scrollport to last pixel leaving (`cover`).
    Cover,
    /// Range while the subject is completely contained within (or covers) the scrollport (`contain`).
    Contain,
    /// Range during which the subject enters the scrollport (`entry`).
    Entry,
    /// Range during which the subject exits the scrollport (`exit`).
    Exit,
    /// Range while the subject crosses the start-entry edge (`entry-crossing`).
    EntryCrossing,
    /// Range while the subject crosses the end-exit edge (`exit-crossing`).
    ExitCrossing,
}

impl AnimationRangeName {
    /// Parses a CSS `<timeline-range-name>` keyword.
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "cover" => Some(Self::Cover),
            "contain" => Some(Self::Contain),
            "entry" => Some(Self::Entry),
            "exit" => Some(Self::Exit),
            "entry-crossing" => Some(Self::EntryCrossing),
            "exit-crossing" => Some(Self::ExitCrossing),
            _ => None,
        }
    }

    /// Formats as a CSS keyword.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Entry => "entry",
            Self::Exit => "exit",
            Self::EntryCrossing => "entry-crossing",
            Self::ExitCrossing => "exit-crossing",
        }
    }
}

/// Offset endpoint inside an `animation-range-start` or `animation-range-end` declaration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimationRangeOffset {
    /// Optional named view-timeline range (`None` defaults to `Cover` for view timelines
    /// or full `[0, max_scroll]` for scroll timelines).
    pub name: Option<AnimationRangeName>,
    /// Percentage or pixel offset within that range (`0%` = start, `100%` = end).
    pub offset: CssLength,
}

impl AnimationRangeOffset {
    /// Creates a named percentage offset (e.g., `entry 25%`).
    pub const fn named_percent(name: AnimationRangeName, pct: f64) -> Self {
        Self {
            name: Some(name),
            offset: CssLength::percent(pct),
        }
    }

    /// Creates an unnamed percentage offset (e.g., `0%`, `100%`).
    pub const fn percent(pct: f64) -> Self {
        Self {
            name: None,
            offset: CssLength::percent(pct),
        }
    }

    /// Creates an unnamed pixel offset (e.g., `120px`).
    pub const fn px(px: f64) -> Self {
        Self {
            name: None,
            offset: CssLength::px(px),
        }
    }
}

/// Full `animation-range` specification (`animation-range-start` + `animation-range-end`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimationRange {
    /// Range start boundary (`normal` = `0%`).
    pub start: AnimationRangeOffset,
    /// Range end boundary (`normal` = `100%`).
    pub end: AnimationRangeOffset,
}

impl Default for AnimationRange {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl AnimationRange {
    /// Default `animation-range: normal` (`0%` to `100%` of the timeline).
    pub const NORMAL: Self = Self {
        start: AnimationRangeOffset::percent(0.0),
        end: AnimationRangeOffset::percent(100.0),
    };

    /// Creates a range spanning `0%` to `100%` of a single named range (e.g., `entry`).
    pub const fn named(name: AnimationRangeName) -> Self {
        Self {
            start: AnimationRangeOffset::named_percent(name, 0.0),
            end: AnimationRangeOffset::named_percent(name, 100.0),
        }
    }

    /// Creates a custom range from explicit start and end offsets.
    pub const fn new(start: AnimationRangeOffset, end: AnimationRangeOffset) -> Self {
        Self { start, end }
    }

    /// Parses CSS `animation-range` shorthand (e.g., `"entry 0% exit 100%"`, `"contain"`,
    /// `"entry 20% contain 80%"`, `"10% 90%"`, `"normal"`).
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        if trimmed.eq_ignore_ascii_case("normal") || trimmed.is_empty() {
            return Ok(Self::NORMAL);
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        match tokens.len() {
            1 => {
                if let Some(name) = AnimationRangeName::parse(tokens[0]) {
                    Ok(Self::named(name))
                } else {
                    let start_len = CssLength::parse(tokens[0])?;
                    Ok(Self {
                        start: AnimationRangeOffset {
                            name: None,
                            offset: start_len,
                        },
                        end: AnimationRangeOffset::percent(100.0),
                    })
                }
            }
            2 => {
                let first_name = AnimationRangeName::parse(tokens[0]);
                let second_name = AnimationRangeName::parse(tokens[1]);
                match (first_name, second_name) {
                    (Some(n1), Some(n2)) => Ok(Self {
                        start: AnimationRangeOffset::named_percent(n1, 0.0),
                        end: AnimationRangeOffset::named_percent(n2, 100.0),
                    }),
                    (Some(n1), None) => {
                        let start_len = CssLength::parse(tokens[1])?;
                        Ok(Self {
                            start: AnimationRangeOffset {
                                name: Some(n1),
                                offset: start_len,
                            },
                            end: AnimationRangeOffset::named_percent(n1, 100.0),
                        })
                    }
                    (None, Some(n2)) => {
                        let start_len = CssLength::parse(tokens[0])?;
                        Ok(Self {
                            start: AnimationRangeOffset {
                                name: None,
                                offset: start_len,
                            },
                            end: AnimationRangeOffset::named_percent(n2, 100.0),
                        })
                    }
                    (None, None) => {
                        let start_len = CssLength::parse(tokens[0])?;
                        let end_len = CssLength::parse(tokens[1])?;
                        Ok(Self {
                            start: AnimationRangeOffset {
                                name: None,
                                offset: start_len,
                            },
                            end: AnimationRangeOffset {
                                name: None,
                                offset: end_len,
                            },
                        })
                    }
                }
            }
            3 => {
                // Either `<name> <len> <name>` or `<name> <name> <len>` or `<len> <name> <len>`
                if let (Some(n1), Some(n2)) = (
                    AnimationRangeName::parse(tokens[0]),
                    AnimationRangeName::parse(tokens[2]),
                ) {
                    let start_len = CssLength::parse(tokens[1])?;
                    return Ok(Self {
                        start: AnimationRangeOffset {
                            name: Some(n1),
                            offset: start_len,
                        },
                        end: AnimationRangeOffset::named_percent(n2, 100.0),
                    });
                }
                if let (Some(n1), Some(n2)) = (
                    AnimationRangeName::parse(tokens[0]),
                    AnimationRangeName::parse(tokens[1]),
                ) {
                    let end_len = CssLength::parse(tokens[2])?;
                    return Ok(Self {
                        start: AnimationRangeOffset::named_percent(n1, 0.0),
                        end: AnimationRangeOffset {
                            name: Some(n2),
                            offset: end_len,
                        },
                    });
                }
                if let Some(n2) = AnimationRangeName::parse(tokens[1]) {
                    let start_len = CssLength::parse(tokens[0])?;
                    let end_len = CssLength::parse(tokens[2])?;
                    return Ok(Self {
                        start: AnimationRangeOffset {
                            name: None,
                            offset: start_len,
                        },
                        end: AnimationRangeOffset {
                            name: Some(n2),
                            offset: end_len,
                        },
                    });
                }
                Err(ContainerScrollAnimError::ParseError {
                    context: "animation-range".to_string(),
                    message: format!("malformed animation-range `{trimmed}`"),
                    offset: 0,
                })
            }
            4 => {
                let n1 = AnimationRangeName::parse(tokens[0]).ok_or_else(|| {
                    ContainerScrollAnimError::ParseError {
                        context: "animation-range".to_string(),
                        message: format!("invalid start range name `{}`", tokens[0]),
                        offset: 0,
                    }
                })?;
                let l1 = CssLength::parse(tokens[1])?;
                let n2 = AnimationRangeName::parse(tokens[2]).ok_or_else(|| {
                    ContainerScrollAnimError::ParseError {
                        context: "animation-range".to_string(),
                        message: format!("invalid end range name `{}`", tokens[2]),
                        offset: 0,
                    }
                })?;
                let l2 = CssLength::parse(tokens[3])?;
                Ok(Self {
                    start: AnimationRangeOffset {
                        name: Some(n1),
                        offset: l1,
                    },
                    end: AnimationRangeOffset {
                        name: Some(n2),
                        offset: l2,
                    },
                })
            }
            _ => Err(ContainerScrollAnimError::ParseError {
                context: "animation-range".to_string(),
                message: format!("too many tokens in animation-range `{trimmed}`"),
                offset: 0,
            }),
        }
    }
}

/// Endpoint value for `view-timeline-inset` (`auto`, `<length>`, or `<percentage>`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ViewInsetValue {
    /// Uses `scroll-padding` (defaults to `0px` when no scroll-padding is set).
    #[default]
    Auto,
    /// Fixed length or percentage of the scrollport size along the timeline axis.
    Length(CssLength),
}

impl ViewInsetValue {
    /// Resolves this inset in CSS pixels against `scrollport_size` and `scroll_padding_px`.
    pub fn resolve_px(
        self,
        scrollport_size: f64,
        scroll_padding_px: f64,
        viewport: ViewportMetrics,
        font_size: f64,
    ) -> f64 {
        match self {
            Self::Auto => scroll_padding_px,
            Self::Length(len) => {
                len.resolve_px_without_container(viewport, font_size, scrollport_size)
            }
        }
    }
}

/// `view-timeline-inset` start and end insets shrinking/expanding the effective scrollport.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ViewTimelineInset {
    /// Inset from the start edge of the scrollport (top in vertical, left in horizontal).
    pub start: ViewInsetValue,
    /// Inset from the end edge of the scrollport (bottom in vertical, right in horizontal).
    pub end: ViewInsetValue,
}

impl ViewTimelineInset {
    /// Zero inset on both edges.
    pub const ZERO: Self = Self {
        start: ViewInsetValue::Length(CssLength::px(0.0)),
        end: ViewInsetValue::Length(CssLength::px(0.0)),
    };

    /// Creates a symmetric pixel inset on both start and end edges.
    pub const fn symmetric_px(px: f64) -> Self {
        Self {
            start: ViewInsetValue::Length(CssLength::px(px)),
            end: ViewInsetValue::Length(CssLength::px(px)),
        }
    }

    /// Creates distinct start and end pixel insets.
    pub const fn px(start: f64, end: f64) -> Self {
        Self {
            start: ViewInsetValue::Length(CssLength::px(start)),
            end: ViewInsetValue::Length(CssLength::px(end)),
        }
    }

    /// Parses CSS `view-timeline-inset` (1 or 2 values: `auto | <length-percentage>`).
    pub fn parse(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let tokens: Vec<&str> = input.split_whitespace().collect();
        let parse_one = |tok: &str| -> Result<ViewInsetValue, ContainerScrollAnimError> {
            if tok.eq_ignore_ascii_case("auto") {
                Ok(ViewInsetValue::Auto)
            } else {
                Ok(ViewInsetValue::Length(CssLength::parse(tok)?))
            }
        };
        match tokens.len() {
            0 => Ok(Self::default()),
            1 => {
                let v = parse_one(tokens[0])?;
                Ok(Self { start: v, end: v })
            }
            2 => Ok(Self {
                start: parse_one(tokens[0])?,
                end: parse_one(tokens[1])?,
            }),
            _ => Err(ContainerScrollAnimError::ParseError {
                context: "view-timeline-inset".to_string(),
                message: format!("expected 1 or 2 inset values, got `{input}`"),
                offset: 0,
            }),
        }
    }
}

/// Layout and scroll-offset metrics for a scrollable container element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollerMetrics {
    /// Element ID of the scroll container.
    pub scroller_id: ElementId,
    /// Current horizontal scroll offset (`scrollLeft`) in CSS pixels.
    pub scroll_left: f64,
    /// Current vertical scroll offset (`scrollTop`) in CSS pixels.
    pub scroll_top: f64,
    /// Total scrollable content width (`scrollWidth`).
    pub scroll_width: f64,
    /// Total scrollable content height (`scrollHeight`).
    pub scroll_height: f64,
    /// Visible scrollport width (`clientWidth`).
    pub client_width: f64,
    /// Visible scrollport height (`clientHeight`).
    pub client_height: f64,
    /// Writing mode of the scroll container.
    pub writing_mode: WritingMode,
    /// Whether this element is actually a scroll container (`overflow: auto | scroll | hidden`).
    pub is_scroll_container: bool,
    /// Optional `scroll-padding` start/end values along the block/inline axes.
    pub scroll_padding_start: f64,
    /// Optional `scroll-padding` end value.
    pub scroll_padding_end: f64,
}

impl ScrollerMetrics {
    /// Creates a standard vertical scroll container at `scroll_top = 0`.
    pub fn new(
        scroller_id: ElementId,
        scroll_width: f64,
        scroll_height: f64,
        client_width: f64,
        client_height: f64,
    ) -> Self {
        Self {
            scroller_id,
            scroll_left: 0.0,
            scroll_top: 0.0,
            scroll_width: scroll_width.max(0.0),
            scroll_height: scroll_height.max(0.0),
            client_width: client_width.max(0.0),
            client_height: client_height.max(0.0),
            writing_mode: WritingMode::HorizontalTb,
            is_scroll_container: true,
            scroll_padding_start: 0.0,
            scroll_padding_end: 0.0,
        }
    }

    /// Returns `(current_scroll_offset, max_scroll_offset, scrollport_size)` along `axis`.
    pub fn axis_metrics(&self, axis: ScrollAxis) -> (f64, f64, f64) {
        match axis.to_physical(self.writing_mode) {
            PhysicalAxis::Horizontal => {
                let max_scroll = (self.scroll_width - self.client_width).max(0.0);
                (self.scroll_left, max_scroll, self.client_width)
            }
            PhysicalAxis::Vertical => {
                let max_scroll = (self.scroll_height - self.client_height).max(0.0);
                (self.scroll_top, max_scroll, self.client_height)
            }
        }
    }

    /// Returns `true` if the scroller has a strictly positive scrollable overflow along `axis`.
    pub fn has_scroll_range(&self, axis: ScrollAxis) -> bool {
        let (_, max_scroll, _) = self.axis_metrics(axis);
        self.is_scroll_container && max_scroll > 1e-6
    }
}

/// Subject element geometry within its ancestor scroll container for `view()` timelines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewSubjectMetrics {
    /// Subject element ID.
    pub subject_id: ElementId,
    /// Owning scroll container element ID.
    pub scroller_id: ElementId,
    /// Subject border-box rectangle in the scroll container's scrolled content coordinate space.
    pub subject_rect_in_content: LayoutRect,
    /// Font size of the subject element (for `em` insets).
    pub font_size: f64,
}

impl ViewSubjectMetrics {
    /// Creates a `ViewSubjectMetrics` with default `16px` font size.
    pub fn new(
        subject_id: ElementId,
        scroller_id: ElementId,
        subject_rect_in_content: LayoutRect,
    ) -> Self {
        Self {
            subject_id,
            scroller_id,
            subject_rect_in_content,
            font_size: 16.0,
        }
    }

    /// Returns `(subject_start, subject_size)` along the resolved physical axis.
    pub fn axis_span(&self, axis: ScrollAxis, writing_mode: WritingMode) -> (f64, f64) {
        match axis.to_physical(writing_mode) {
            PhysicalAxis::Horizontal => (
                self.subject_rect_in_content.x,
                self.subject_rect_in_content.width,
            ),
            PhysicalAxis::Vertical => (
                self.subject_rect_in_content.y,
                self.subject_rect_in_content.height,
            ),
        }
    }
}

/// CSS `scroll()` progress timeline (anonymous or named `scroll-timeline`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollTimeline {
    /// Optional dashed-ident name (e.g., `--page-scroll`). `None` for anonymous `scroll()`.
    pub name: Option<String>,
    /// Scroller lookup mode (`nearest`, `root`, `self`).
    pub scroller: ScrollerRef,
    /// Explicit source element when defined via `scroll-timeline-name` on an element.
    pub source_element: Option<ElementId>,
    /// Scroll axis tracked by this timeline.
    pub axis: ScrollAxis,
}

impl ScrollTimeline {
    /// Creates an anonymous `scroll(<scroller> <axis>)` timeline.
    pub const fn anonymous(scroller: ScrollerRef, axis: ScrollAxis) -> Self {
        Self {
            name: None,
            scroller,
            source_element: None,
            axis,
        }
    }

    /// Creates a named `scroll-timeline` attached to `source_element`.
    pub fn named(name: impl Into<String>, source_element: ElementId, axis: ScrollAxis) -> Self {
        Self {
            name: Some(name.into()),
            scroller: ScrollerRef::SelfElement,
            source_element: Some(source_element),
            axis,
        }
    }

    /// Parses CSS `scroll(...)` functional notation (e.g., `scroll()`, `scroll(root y)`,
    /// `scroll(inline nearest)`).
    pub fn parse_function(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        let inner = trimmed
            .strip_prefix("scroll(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "scroll()".to_string(),
                message: format!("expected `scroll(...)`, got `{trimmed}`"),
                offset: 0,
            })?;
        let mut scroller: Option<ScrollerRef> = None;
        let mut axis: Option<ScrollAxis> = None;
        for tok in inner.split_whitespace() {
            if let Some(sr) = ScrollerRef::parse(tok) {
                if scroller.is_some() {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "scroll()".to_string(),
                        message: "duplicate scroller keyword in scroll()".to_string(),
                        offset: 0,
                    });
                }
                scroller = Some(sr);
            } else if let Some(ax) = ScrollAxis::parse(tok) {
                if axis.is_some() {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "scroll()".to_string(),
                        message: "duplicate axis keyword in scroll()".to_string(),
                        offset: 0,
                    });
                }
                axis = Some(ax);
            } else {
                return Err(ContainerScrollAnimError::ParseError {
                    context: "scroll()".to_string(),
                    message: format!("unknown token `{tok}` in scroll()"),
                    offset: 0,
                });
            }
        }
        Ok(Self::anonymous(
            scroller.unwrap_or_default(),
            axis.unwrap_or_default(),
        ))
    }
}

/// CSS `view()` progress timeline (anonymous or named `view-timeline`).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTimeline {
    /// Optional dashed-ident name (e.g., `--reveal`). `None` for anonymous `view()`.
    pub name: Option<String>,
    /// Subject element whose visibility inside its scroller drives the timeline.
    pub subject_element: Option<ElementId>,
    /// Scroll axis tracked by this view timeline.
    pub axis: ScrollAxis,
    /// `view-timeline-inset` adjusting the effective visibility bounds.
    pub inset: ViewTimelineInset,
}

impl ViewTimeline {
    /// Creates an anonymous `view(<axis> <inset>)` timeline.
    pub const fn anonymous(axis: ScrollAxis, inset: ViewTimelineInset) -> Self {
        Self {
            name: None,
            subject_element: None,
            axis,
            inset,
        }
    }

    /// Creates a named `view-timeline` bound to `subject_element`.
    pub fn named(
        name: impl Into<String>,
        subject_element: ElementId,
        axis: ScrollAxis,
        inset: ViewTimelineInset,
    ) -> Self {
        Self {
            name: Some(name.into()),
            subject_element: Some(subject_element),
            axis,
            inset,
        }
    }

    /// Parses CSS `view(...)` functional notation (e.g., `view()`, `view(inline 10% 20px)`).
    pub fn parse_function(input: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = input.trim();
        let inner = trimmed
            .strip_prefix("view(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "view()".to_string(),
                message: format!("expected `view(...)`, got `{trimmed}`"),
                offset: 0,
            })?;
        let mut axis: Option<ScrollAxis> = None;
        let mut inset_tokens = Vec::new();
        for tok in inner.split_whitespace() {
            if let Some(ax) = ScrollAxis::parse(tok) {
                if axis.is_some() {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "view()".to_string(),
                        message: "duplicate axis keyword in view()".to_string(),
                        offset: 0,
                    });
                }
                axis = Some(ax);
            } else {
                inset_tokens.push(tok);
            }
        }
        let inset = if inset_tokens.is_empty() {
            ViewTimelineInset::default()
        } else {
            ViewTimelineInset::parse(&inset_tokens.join(" "))?
        };
        Ok(Self::anonymous(axis.unwrap_or_default(), inset))
    }
}

/// CSS `animation-fill-mode` governing values before `0%` and after `100%`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollFillMode {
    /// Animation has no effect outside `[0, 1]`.
    #[default]
    None,
    /// Retains final keyframe after `100%`.
    Forwards,
    /// Applies initial keyframe before `0%`.
    Backwards,
    /// Applies initial keyframe before `0%` and final keyframe after `100%`.
    Both,
}

/// CSS `animation-direction` controlling playback direction across iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAnimDirection {
    /// Forward (`0 -> 1`).
    #[default]
    Normal,
    /// Reversed (`1 -> 0`).
    Reverse,
    /// Alternates forward/reverse on even/odd iterations.
    Alternate,
    /// Alternates reverse/forward on even/odd iterations.
    AlternateReverse,
}

/// Computed phase of a scroll-driven animation at the current scroll offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelinePhase {
    /// Timeline is inactive (non-scroll container or zero scroll range).
    Inactive,
    /// Scroll offset is strictly before `animation-range-start`.
    Before,
    /// Scroll offset is within `[animation-range-start, animation-range-end]`.
    Active,
    /// Scroll offset is strictly after `animation-range-end`.
    After,
}

/// Exact output of `TimelineProgressCalculator` for a timeline + range evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineProgressResult {
    /// Phase of the animation.
    pub phase: TimelinePhase,
    /// Raw unclamped timeline progress in `[0.0, 1.0]` (`None` when `Inactive`).
    pub timeline_progress: Option<f64>,
    /// Range-mapped effect progress in `[0.0, 1.0]` (`None` when `Inactive` or not filling).
    pub effect_progress: Option<f64>,
    /// Resolved absolute scroll offset (px) where `animation-range-start` begins.
    pub range_start_px: f64,
    /// Resolved absolute scroll offset (px) where `animation-range-end` finishes.
    pub range_end_px: f64,
}

/// Stateless calculator computing exact W3C Scroll-Driven Animations Level 1 progress.
#[derive(Debug, Clone, Copy, Default)]
pub struct TimelineProgressCalculator;

impl TimelineProgressCalculator {
    /// Creates a new `TimelineProgressCalculator`.
    pub const fn new() -> Self {
        Self
    }

    /// Computes `[0.0, 1.0]` raw progress for a `ScrollTimeline`.
    /// Returns `None` if the scroller is inactive or has zero scroll range.
    pub fn scroll_timeline_progress(
        &self,
        timeline: &ScrollTimeline,
        scroller: &ScrollerMetrics,
    ) -> Option<f64> {
        if !scroller.is_scroll_container {
            return None;
        }
        let (offset, max_scroll, _) = scroller.axis_metrics(timeline.axis);
        if max_scroll <= 1e-6 {
            return None;
        }
        Some((offset / max_scroll).clamp(0.0, 1.0))
    }

    /// Computes the `(start_scroll_px, end_scroll_px)` boundaries of a named `ViewTimeline`
    /// range (`Cover`, `Contain`, `Entry`, `Exit`, `EntryCrossing`, `ExitCrossing`) per
    /// W3C Scroll-Driven Animations Level 1 §4.3.
    pub fn view_named_range_bounds(
        &self,
        timeline: &ViewTimeline,
        scroller: &ScrollerMetrics,
        subject: &ViewSubjectMetrics,
        range_name: AnimationRangeName,
        viewport: ViewportMetrics,
    ) -> (f64, f64) {
        let (_, _, viewport_size) = scroller.axis_metrics(timeline.axis);
        let (subject_start, subject_size) = subject.axis_span(timeline.axis, scroller.writing_mode);

        let inset_start = timeline.inset.start.resolve_px(
            viewport_size,
            scroller.scroll_padding_start,
            viewport,
            subject.font_size,
        );
        let inset_end = timeline.inset.end.resolve_px(
            viewport_size,
            scroller.scroll_padding_end,
            viewport,
            subject.font_size,
        );

        let eff_start = inset_start;
        let eff_end = viewport_size - inset_end;
        let eff_size = (eff_end - eff_start).max(0.0);

        match range_name {
            AnimationRangeName::Cover => {
                // 0%: subject start touches scrollport end; 100%: subject end touches scrollport start.
                let start = subject_start - eff_end;
                let end = subject_start + subject_size - eff_start;
                (start, end)
            }
            AnimationRangeName::Contain => {
                if subject_size <= eff_size {
                    // Subject fits inside scrollport: 0% when fully entered, 100% just before exiting.
                    let start = subject_start + subject_size - eff_end;
                    let end = subject_start - eff_start;
                    (start, end)
                } else {
                    // Subject larger than scrollport: 0% when covering start, 100% when covering end.
                    let start = subject_start - eff_start;
                    let end = subject_start + subject_size - eff_end;
                    (start, end)
                }
            }
            AnimationRangeName::Entry => {
                // 0%: leading edge enters; 100%: trailing edge enters.
                let start = subject_start - eff_end;
                let end = subject_start + subject_size - eff_end;
                (start, end)
            }
            AnimationRangeName::Exit => {
                // 0%: leading edge begins exiting; 100%: trailing edge finishes exiting.
                let start = subject_start - eff_start;
                let end = subject_start + subject_size - eff_start;
                (start, end)
            }
            AnimationRangeName::EntryCrossing => {
                // Crosses entry edge until either full subject entered or leading edge reaches opposite edge.
                let start = subject_start - eff_end;
                let end = subject_start + subject_size.min(eff_size) - eff_end;
                (start, end)
            }
            AnimationRangeName::ExitCrossing => {
                // Crosses exit edge from when trailing edge is within eff_size until trailing edge exits.
                let start = subject_start + (subject_size - eff_size).max(0.0) - eff_start;
                let end = subject_start + subject_size - eff_start;
                (start, end)
            }
        }
    }

    /// Computes `[0.0, 1.0]` raw `cover` progress for a `ViewTimeline`.
    /// Returns `None` if the scroller is inactive or has zero scroll range.
    pub fn view_timeline_progress(
        &self,
        timeline: &ViewTimeline,
        scroller: &ScrollerMetrics,
        subject: &ViewSubjectMetrics,
        viewport: ViewportMetrics,
    ) -> Option<f64> {
        if !scroller.has_scroll_range(timeline.axis) {
            return None;
        }
        let (scroll_offset, _, _) = scroller.axis_metrics(timeline.axis);
        let (cover_start, cover_end) = self.view_named_range_bounds(
            timeline,
            scroller,
            subject,
            AnimationRangeName::Cover,
            viewport,
        );
        let span = cover_end - cover_start;
        if span.abs() <= 1e-6 {
            return None;
        }
        Some(((scroll_offset - cover_start) / span).clamp(0.0, 1.0))
    }

    /// Evaluates a `ScrollTimeline` with an `AnimationRange`, fill mode, direction, and
    /// iteration count.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_scroll_range(
        &self,
        timeline: &ScrollTimeline,
        scroller: &ScrollerMetrics,
        range: AnimationRange,
        fill_mode: ScrollFillMode,
        direction: ScrollAnimDirection,
        iterations: f64,
        viewport: ViewportMetrics,
    ) -> TimelineProgressResult {
        if !scroller.has_scroll_range(timeline.axis) {
            return TimelineProgressResult {
                phase: TimelinePhase::Inactive,
                timeline_progress: None,
                effect_progress: None,
                range_start_px: 0.0,
                range_end_px: 0.0,
            };
        }
        let (scroll_offset, max_scroll, _) = scroller.axis_metrics(timeline.axis);
        let raw_progress = (scroll_offset / max_scroll).clamp(0.0, 1.0);
        let start_px = range.start.offset.resolve_px_without_container(
            viewport,
            viewport.default_font_size,
            max_scroll,
        );
        let end_px = range.end.offset.resolve_px_without_container(
            viewport,
            viewport.default_font_size,
            max_scroll,
        );
        self.finalize_range_progress(
            scroll_offset,
            raw_progress,
            start_px,
            end_px,
            fill_mode,
            direction,
            iterations,
        )
    }

    /// Evaluates a `ViewTimeline` with an `AnimationRange`, fill mode, direction, and
    /// iteration count.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_view_range(
        &self,
        timeline: &ViewTimeline,
        scroller: &ScrollerMetrics,
        subject: &ViewSubjectMetrics,
        range: AnimationRange,
        fill_mode: ScrollFillMode,
        direction: ScrollAnimDirection,
        iterations: f64,
        viewport: ViewportMetrics,
    ) -> TimelineProgressResult {
        if !scroller.has_scroll_range(timeline.axis) {
            return TimelineProgressResult {
                phase: TimelinePhase::Inactive,
                timeline_progress: None,
                effect_progress: None,
                range_start_px: 0.0,
                range_end_px: 0.0,
            };
        }
        let (scroll_offset, _, _) = scroller.axis_metrics(timeline.axis);
        let (cover_start, cover_end) = self.view_named_range_bounds(
            timeline,
            scroller,
            subject,
            AnimationRangeName::Cover,
            viewport,
        );
        let cover_span = cover_end - cover_start;
        if cover_span.abs() <= 1e-6 {
            return TimelineProgressResult {
                phase: TimelinePhase::Inactive,
                timeline_progress: None,
                effect_progress: None,
                range_start_px: cover_start,
                range_end_px: cover_end,
            };
        }
        let raw_progress = ((scroll_offset - cover_start) / cover_span).clamp(0.0, 1.0);

        let resolve_endpoint = |ep: AnimationRangeOffset| -> f64 {
            let rname = ep.name.unwrap_or(AnimationRangeName::Cover);
            let (r_start, r_end) =
                self.view_named_range_bounds(timeline, scroller, subject, rname, viewport);
            let r_span = r_end - r_start;
            let delta = ep.offset.resolve_px_without_container(
                viewport,
                subject.font_size,
                r_span,
            );
            r_start + delta
        };

        let start_px = resolve_endpoint(range.start);
        let end_px = resolve_endpoint(range.end);

        self.finalize_range_progress(
            scroll_offset,
            raw_progress,
            start_px,
            end_px,
            fill_mode,
            direction,
            iterations,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_range_progress(
        &self,
        scroll_offset: f64,
        raw_timeline_progress: f64,
        range_start_px: f64,
        range_end_px: f64,
        fill_mode: ScrollFillMode,
        direction: ScrollAnimDirection,
        iterations: f64,
    ) -> TimelineProgressResult {
        let span = range_end_px - range_start_px;
        if span <= 1e-6 {
            let phase = if scroll_offset < range_start_px {
                TimelinePhase::Before
            } else {
                TimelinePhase::After
            };
            let fills = match phase {
                TimelinePhase::Before => {
                    matches!(fill_mode, ScrollFillMode::Backwards | ScrollFillMode::Both)
                }
                TimelinePhase::After => {
                    matches!(fill_mode, ScrollFillMode::Forwards | ScrollFillMode::Both)
                }
                _ => false,
            };
            let effect = if fills {
                let raw = if phase == TimelinePhase::Before {
                    0.0
                } else {
                    1.0
                };
                Some(apply_direction_and_iterations(raw, direction, iterations))
            } else {
                None
            };
            return TimelineProgressResult {
                phase,
                timeline_progress: Some(raw_timeline_progress),
                effect_progress: effect,
                range_start_px,
                range_end_px,
            };
        }

        let unclamped = (scroll_offset - range_start_px) / span;
        if unclamped < 0.0 {
            let effect = matches!(fill_mode, ScrollFillMode::Backwards | ScrollFillMode::Both)
                .then(|| apply_direction_and_iterations(0.0, direction, iterations));
            return TimelineProgressResult {
                phase: TimelinePhase::Before,
                timeline_progress: Some(raw_timeline_progress),
                effect_progress: effect,
                range_start_px,
                range_end_px,
            };
        }
        if unclamped > 1.0 {
            let effect = matches!(fill_mode, ScrollFillMode::Forwards | ScrollFillMode::Both)
                .then(|| apply_direction_and_iterations(1.0, direction, iterations));
            return TimelineProgressResult {
                phase: TimelinePhase::After,
                timeline_progress: Some(raw_timeline_progress),
                effect_progress: effect,
                range_start_px,
                range_end_px,
            };
        }
        let effect = apply_direction_and_iterations(unclamped, direction, iterations);
        TimelineProgressResult {
            phase: TimelinePhase::Active,
            timeline_progress: Some(raw_timeline_progress),
            effect_progress: Some(effect),
            range_start_px,
            range_end_px,
        }
    }
}

fn apply_direction_and_iterations(
    progress: f64,
    direction: ScrollAnimDirection,
    iterations: f64,
) -> f64 {
    let iters = iterations.max(0.0);
    if iters == 0.0 {
        return 0.0;
    }
    let scaled = progress * iters;
    let is_at_end = (progress - 1.0).abs() <= 1e-9 && iters.fract() == 0.0;
    let (iter_idx, mut iter_prog) = if is_at_end {
        ((iters as u64).saturating_sub(1), 1.0)
    } else {
        (scaled.floor() as u64, scaled.fract())
    };
    let reversed = match direction {
        ScrollAnimDirection::Normal => false,
        ScrollAnimDirection::Reverse => true,
        ScrollAnimDirection::Alternate => iter_idx % 2 == 1,
        ScrollAnimDirection::AlternateReverse => iter_idx % 2 == 0,
    };
    if reversed {
        iter_prog = 1.0 - iter_prog;
    }
    iter_prog.clamp(0.0, 1.0)
}

/// A single keyframe stop in a scroll-driven animation.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollKeyframe {
    /// Normalized offset in `[0.0, 1.0]`.
    pub offset: f64,
    /// Per-property values at this keyframe.
    pub properties: BTreeMap<String, AnimatableValue>,
    /// Easing function applied between this keyframe and the next keyframe.
    pub easing: EasingFunction,
}

impl ScrollKeyframe {
    /// Creates a new `ScrollKeyframe` with `EasingFunction::Linear`.
    pub fn new(offset: f64) -> Self {
        Self {
            offset: offset.clamp(0.0, 1.0),
            properties: BTreeMap::new(),
            easing: EasingFunction::Linear,
        }
    }

    /// Builder method adding a property value to this keyframe.
    pub fn with_property(mut self, name: impl Into<String>, value: AnimatableValue) -> Self {
        self.properties.insert(name.into(), value);
        self
    }

    /// Builder method setting the segment easing function.
    pub fn with_easing(mut self, easing: EasingFunction) -> Self {
        self.easing = easing;
        self
    }
}

/// Selector for which timeline drives a `ScrollDrivenAnimation`.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimationTimelineSource {
    /// Anonymous `scroll(...)` timeline.
    Scroll(ScrollTimeline),
    /// Anonymous `view(...)` timeline (subject is the animated element itself).
    View(ViewTimeline),
    /// Named timeline resolved via `scroll-timeline-name`, `view-timeline-name`, or `timeline-scope`.
    Named(String),
}

/// Complete binding of a scroll-driven animation to an element.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollDrivenAnimation {
    /// Unique animation identifier.
    pub id: u64,
    /// Target element receiving interpolated properties.
    pub target_element: ElementId,
    /// Timeline driving this animation.
    pub timeline: AnimationTimelineSource,
    /// Active range (`animation-range`).
    pub range: AnimationRange,
    /// Fill mode (`animation-fill-mode`).
    pub fill_mode: ScrollFillMode,
    /// Direction (`animation-direction`).
    pub direction: ScrollAnimDirection,
    /// Iteration count (`animation-iteration-count`, default `1.0`).
    pub iterations: f64,
    /// Ordered keyframe track.
    pub keyframes: Vec<ScrollKeyframe>,
}

impl ScrollDrivenAnimation {
    /// Interpolates all animated properties at normalized effect progress `t` in `[0.0, 1.0]`.
    pub fn sample_keyframes(&self, t: f64) -> BTreeMap<String, AnimatableValue> {
        let mut out = BTreeMap::new();
        if self.keyframes.is_empty() {
            return out;
        }
        let mut sorted: Vec<&ScrollKeyframe> = self.keyframes.iter().collect();
        sorted.sort_by(|a, b| a.offset.total_cmp(&b.offset));

        // Collect every property name mentioned in any keyframe.
        let mut prop_names = BTreeSet::new();
        for kf in &sorted {
            for k in kf.properties.keys() {
                prop_names.insert(k.as_str());
            }
        }

        let clamped_t = t.clamp(0.0, 1.0);
        for prop in prop_names {
            let prop_stops: Vec<(&ScrollKeyframe, &AnimatableValue)> = sorted
                .iter()
                .filter_map(|kf| kf.properties.get(prop).map(|v| (*kf, v)))
                .collect();
            if prop_stops.is_empty() {
                continue;
            }
            if prop_stops.len() == 1 || clamped_t <= prop_stops[0].0.offset {
                out.insert(prop.to_string(), prop_stops[0].1.clone());
                continue;
            }
            let last = prop_stops[prop_stops.len() - 1];
            if clamped_t >= last.0.offset {
                out.insert(prop.to_string(), last.1.clone());
                continue;
            }
            for win in prop_stops.windows(2) {
                let (kf0, v0) = win[0];
                let (kf1, v1) = win[1];
                if clamped_t >= kf0.offset && clamped_t <= kf1.offset {
                    let span = kf1.offset - kf0.offset;
                    let local_t = if span <= 1e-9 {
                        1.0
                    } else {
                        ((clamped_t - kf0.offset) / span).clamp(0.0, 1.0)
                    };
                    let eased = kf0.easing.sample(local_t);
                    out.insert(prop.to_string(), v0.interpolate(v1, eased));
                    break;
                }
            }
        }
        out
    }
}

/// Output of evaluating a single `ScrollDrivenAnimation` at the current scroll state.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedScrollAnimation {
    /// Animation ID.
    pub animation_id: u64,
    /// Target element ID.
    pub target_element: ElementId,
    /// Progress and phase details.
    pub progress: TimelineProgressResult,
    /// Interpolated CSS property values (`empty` when inactive or outside range without fill).
    pub computed_values: BTreeMap<String, AnimatableValue>,
}

/// Named timeline registration stored inside `ScrollDrivenAnimationEngine`.
#[derive(Debug, Clone, PartialEq)]
enum NamedTimelineEntry {
    Scroll(ScrollTimeline),
    View(ViewTimeline),
}

/// Orchestrates scroll containers, view subjects, named timelines, `timeline-scope`
/// hoisting, and keyframe evaluation across a document.
#[derive(Debug, Clone)]
pub struct ScrollDrivenAnimationEngine {
    /// Viewport metrics for length resolution.
    pub viewport: ViewportMetrics,
    /// Root document scroller ID (`scroll(root)`).
    root_scroller: Option<ElementId>,
    /// Parent pointers for ancestor scroller / named timeline resolution.
    parents: HashMap<ElementId, ElementId>,
    /// Registered scroller metrics keyed by scroller `ElementId`.
    scrollers: HashMap<ElementId, ScrollerMetrics>,
    /// Registered view subject metrics keyed by subject `ElementId`.
    subjects: HashMap<ElementId, ViewSubjectMetrics>,
    /// Named timelines declared on elements (`scroll-timeline-name` / `view-timeline-name`).
    named_timelines: HashMap<String, Vec<(ElementId, NamedTimelineEntry)>>,
    /// `timeline-scope` hoisting declarations: scope element -> set of hoisted timeline names.
    timeline_scopes: HashMap<ElementId, HashSet<String>>,
    /// Active scroll-driven animations keyed by animation ID.
    animations: BTreeMap<u64, ScrollDrivenAnimation>,
    /// Progress calculator instance.
    calculator: TimelineProgressCalculator,
}

impl Default for ScrollDrivenAnimationEngine {
    fn default() -> Self {
        Self::new(ViewportMetrics::default())
    }
}

impl ScrollDrivenAnimationEngine {
    /// Creates a new `ScrollDrivenAnimationEngine`.
    pub fn new(viewport: ViewportMetrics) -> Self {
        Self {
            viewport,
            root_scroller: None,
            parents: HashMap::new(),
            scrollers: HashMap::new(),
            subjects: HashMap::new(),
            named_timelines: HashMap::new(),
            timeline_scopes: HashMap::new(),
            animations: BTreeMap::new(),
            calculator: TimelineProgressCalculator::new(),
        }
    }

    /// Sets the document root scroller element ID.
    pub fn set_root_scroller(&mut self, root_id: ElementId) {
        self.root_scroller = Some(root_id);
    }

    /// Records the DOM parent of `child` for nearest-scroller and named-timeline lookup.
    pub fn set_parent(&mut self, child: ElementId, parent: ElementId) {
        self.parents.insert(child, parent);
    }

    /// Registers or updates a scroll container's metrics.
    pub fn upsert_scroller(&mut self, metrics: ScrollerMetrics) {
        self.scrollers.insert(metrics.scroller_id, metrics);
    }

    /// Updates the scroll offset of an existing scroller and returns `true` if it changed.
    pub fn set_scroll_offset(
        &mut self,
        scroller_id: ElementId,
        scroll_left: f64,
        scroll_top: f64,
    ) -> bool {
        let Some(sc) = self.scrollers.get_mut(&scroller_id) else {
            return false;
        };
        let max_x = (sc.scroll_width - sc.client_width).max(0.0);
        let max_y = (sc.scroll_height - sc.client_height).max(0.0);
        let new_x = scroll_left.clamp(0.0, max_x);
        let new_y = scroll_top.clamp(0.0, max_y);
        let changed = (sc.scroll_left - new_x).abs() > 1e-6 || (sc.scroll_top - new_y).abs() > 1e-6;
        sc.scroll_left = new_x;
        sc.scroll_top = new_y;
        changed
    }

    /// Registers or updates a `view()` timeline subject's box metrics.
    pub fn upsert_subject(&mut self, metrics: ViewSubjectMetrics) {
        self.subjects.insert(metrics.subject_id, metrics);
    }

    /// Registers a named `scroll-timeline` on `owner_element`.
    pub fn register_named_scroll_timeline(&mut self, timeline: ScrollTimeline) {
        if let (Some(name), Some(owner)) = (timeline.name.clone(), timeline.source_element) {
            self.named_timelines
                .entry(name)
                .or_default()
                .push((owner, NamedTimelineEntry::Scroll(timeline)));
        }
    }

    /// Registers a named `view-timeline` on `subject_element`.
    pub fn register_named_view_timeline(&mut self, timeline: ViewTimeline) {
        if let (Some(name), Some(subject)) = (timeline.name.clone(), timeline.subject_element) {
            self.named_timelines
                .entry(name)
                .or_default()
                .push((subject, NamedTimelineEntry::View(timeline)));
        }
    }

    /// Declares `timeline-scope: --name` on `scope_element`, allowing descendants of
    /// `scope_element` (such as siblings of the timeline owner) to bind to `--name`.
    pub fn declare_timeline_scope(&mut self, scope_element: ElementId, name: impl Into<String>) {
        self.timeline_scopes
            .entry(scope_element)
            .or_default()
            .insert(name.into());
    }

    /// Registers a `ScrollDrivenAnimation`.
    pub fn add_animation(&mut self, anim: ScrollDrivenAnimation) {
        self.animations.insert(anim.id, anim);
    }

    /// Removes a `ScrollDrivenAnimation` by ID.
    pub fn remove_animation(&mut self, id: u64) -> Option<ScrollDrivenAnimation> {
        self.animations.remove(&id)
    }

    /// Evaluates a single registered animation by ID.
    pub fn evaluate_animation(&self, id: u64) -> Option<EvaluatedScrollAnimation> {
        let anim = self.animations.get(&id)?;
        Some(self.eval_single(anim))
    }

    /// Evaluates all registered scroll-driven animations at the current scroll offsets.
    pub fn evaluate_all(&self) -> Vec<EvaluatedScrollAnimation> {
        self.animations
            .values()
            .map(|anim| self.eval_single(anim))
            .collect()
    }

    /// Evaluates only the animations bound to `scroller_id` (incremental scroll tick).
    pub fn evaluate_for_scroller(&self, scroller_id: ElementId) -> Vec<EvaluatedScrollAnimation> {
        self.animations
            .values()
            .filter(|anim| self.resolve_scroller_id(anim) == Some(scroller_id))
            .map(|anim| self.eval_single(anim))
            .collect()
    }

    fn resolve_scroller_id(&self, anim: &ScrollDrivenAnimation) -> Option<ElementId> {
        match &anim.timeline {
            AnimationTimelineSource::Scroll(st) => self.find_scroll_source(anim.target_element, st),
            AnimationTimelineSource::View(vt) => {
                let subject_id = vt.subject_element.unwrap_or(anim.target_element);
                self.subjects.get(&subject_id).map(|s| s.scroller_id)
            }
            AnimationTimelineSource::Named(name) => {
                match self.resolve_named_timeline(anim.target_element, name)? {
                    NamedTimelineEntry::Scroll(st) => st.source_element,
                    NamedTimelineEntry::View(vt) => {
                        let sid = vt.subject_element?;
                        self.subjects.get(&sid).map(|s| s.scroller_id)
                    }
                }
            }
        }
    }

    fn eval_single(&self, anim: &ScrollDrivenAnimation) -> EvaluatedScrollAnimation {
        let inactive = TimelineProgressResult {
            phase: TimelinePhase::Inactive,
            timeline_progress: None,
            effect_progress: None,
            range_start_px: 0.0,
            range_end_px: 0.0,
        };

        let progress = match &anim.timeline {
            AnimationTimelineSource::Scroll(st) => {
                if let Some(sc_id) = self.find_scroll_source(anim.target_element, st) {
                    if let Some(sc) = self.scrollers.get(&sc_id) {
                        self.calculator.evaluate_scroll_range(
                            st,
                            sc,
                            anim.range,
                            anim.fill_mode,
                            anim.direction,
                            anim.iterations,
                            self.viewport,
                        )
                    } else {
                        inactive
                    }
                } else {
                    inactive
                }
            }
            AnimationTimelineSource::View(vt) => {
                let subject_id = vt.subject_element.unwrap_or(anim.target_element);
                if let Some(subj) = self.subjects.get(&subject_id) {
                    if let Some(sc) = self.scrollers.get(&subj.scroller_id) {
                        self.calculator.evaluate_view_range(
                            vt,
                            sc,
                            subj,
                            anim.range,
                            anim.fill_mode,
                            anim.direction,
                            anim.iterations,
                            self.viewport,
                        )
                    } else {
                        inactive
                    }
                } else {
                    inactive
                }
            }
            AnimationTimelineSource::Named(name) => {
                match self.resolve_named_timeline(anim.target_element, name) {
                    Some(NamedTimelineEntry::Scroll(st)) => {
                        if let Some(sc) = st.source_element.and_then(|id| self.scrollers.get(&id)) {
                            self.calculator.evaluate_scroll_range(
                                st,
                                sc,
                                anim.range,
                                anim.fill_mode,
                                anim.direction,
                                anim.iterations,
                                self.viewport,
                            )
                        } else {
                            inactive
                        }
                    }
                    Some(NamedTimelineEntry::View(vt)) => {
                        if let Some(subj) =
                            vt.subject_element.and_then(|id| self.subjects.get(&id))
                        {
                            if let Some(sc) = self.scrollers.get(&subj.scroller_id) {
                                self.calculator.evaluate_view_range(
                                    vt,
                                    sc,
                                    subj,
                                    anim.range,
                                    anim.fill_mode,
                                    anim.direction,
                                    anim.iterations,
                                    self.viewport,
                                )
                            } else {
                                inactive
                            }
                        } else {
                            inactive
                        }
                    }
                    None => inactive,
                }
            }
        };

        let computed_values = match progress.effect_progress {
            Some(ep) => anim.sample_keyframes(ep),
            None => BTreeMap::new(),
        };

        EvaluatedScrollAnimation {
            animation_id: anim.id,
            target_element: anim.target_element,
            progress,
            computed_values,
        }
    }

    fn find_scroll_source(&self, target: ElementId, st: &ScrollTimeline) -> Option<ElementId> {
        if let Some(explicit) = st.source_element {
            return Some(explicit);
        }
        match st.scroller {
            ScrollerRef::SelfElement => {
                self.scrollers
                    .get(&target)
                    .filter(|s| s.is_scroll_container)
                    .map(|_| target)
            }
            ScrollerRef::Root => self.root_scroller,
            ScrollerRef::Nearest => {
                let mut cur = self.parents.get(&target).copied();
                let mut guard = 0usize;
                while let Some(id) = cur {
                    guard += 1;
                    if guard > 4096 {
                        break;
                    }
                    if self
                        .scrollers
                        .get(&id)
                        .is_some_and(|s| s.is_scroll_container)
                    {
                        return Some(id);
                    }
                    cur = self.parents.get(&id).copied();
                }
                self.root_scroller
            }
        }
    }

    fn resolve_named_timeline<'a>(
        &'a self,
        target: ElementId,
        name: &str,
    ) -> Option<&'a NamedTimelineEntry> {
        let candidates = self.named_timelines.get(name)?;
        // 1. Check self and ancestors (nearest wins).
        let mut cur = Some(target);
        let mut guard = 0usize;
        while let Some(id) = cur {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if let Some((_, entry)) = candidates.iter().find(|(owner, _)| *owner == id) {
                return Some(entry);
            }
            // Check if `id` hoists `name` via `timeline-scope`: if so, match any candidate
            // whose ancestor chain includes `id` (closest descendant).
            if self
                .timeline_scopes
                .get(&id)
                .is_some_and(|set| set.contains(name))
            {
                for (owner, entry) in candidates {
                    if self.is_descendant_of(*owner, id) {
                        return Some(entry);
                    }
                }
            }
            cur = self.parents.get(&id).copied();
        }
        None
    }

    fn is_descendant_of(&self, node: ElementId, ancestor: ElementId) -> bool {
        let mut cur = Some(node);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            guard += 1;
            if guard > 4096 {
                break;
            }
            cur = self.parents.get(&id).copied();
        }
        false
    }
}

// ============================================================================
// 3. CSS View Transitions API Level 1 & Level 2
// ============================================================================

/// Reason why a View Transition was aborted and skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewTransitionSkipReason {
    /// Two or more participating elements shared the same `view-transition-name`.
    DuplicateTransitionName {
        /// Colliding `view-transition-name`.
        name: String,
        /// First element that claimed the name.
        first: ElementId,
        /// Second element that collided with `first`.
        second: ElementId,
    },
    /// The DOM update callback rejected or threw an error.
    UpdateCallbackRejected(String),
    /// `transition.skipTransition()` was called explicitly.
    ExplicitSkip,
    /// A newer `document.startViewTransition()` superseded the active transition.
    SupersededByNewTransition,
    /// The document became hidden (`visibilityState == "hidden"`).
    DocumentHidden,
    /// Cross-document navigation crossed origins (disallowed by MPA L2 spec).
    CrossOriginNavigation,
    /// One or both documents did not opt into `@view-transition { navigation: auto }`.
    NavigationOptOut,
    /// The viewport was resized during an active transition.
    ViewportResized,
    /// Transition skipped due to `prefers-reduced-motion: reduce` policy.
    ReducedMotion,
}

impl fmt::Display for ViewTransitionSkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTransitionName {
                name,
                first,
                second,
            } => write!(
                f,
                "duplicate view-transition-name `{name}` on elements {} and {}",
                first.raw(),
                second.raw()
            ),
            Self::UpdateCallbackRejected(msg) => write!(f, "update callback rejected: {msg}"),
            Self::ExplicitSkip => write!(f, "explicit skipTransition()"),
            Self::SupersededByNewTransition => write!(f, "superseded by new view transition"),
            Self::DocumentHidden => write!(f, "document became hidden"),
            Self::CrossOriginNavigation => write!(f, "cross-origin navigation"),
            Self::NavigationOptOut => write!(f, "navigation opt-out"),
            Self::ViewportResized => write!(f, "viewport resized"),
            Self::ReducedMotion => write!(f, "reduced motion preference"),
        }
    }
}

/// Lifecycle phase of a `ViewTransitionController` (W3C View Transitions L1 §4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ViewTransitionState {
    /// No active view transition.
    #[default]
    Idle,
    /// Capturing raster/geometry snapshots of the old DOM state.
    CapturingOld,
    /// Executing the DOM mutation callback (`update`).
    UpdatingDom,
    /// Capturing live snapshots of the new DOM state and building pseudo-element groups.
    CapturingNew,
    /// Actively animating `::view-transition-group(...)` morphs and cross-fades.
    Animating,
    /// All animations completed normally and pseudo-elements were torn down.
    Finished,
    /// Transition was skipped before completion.
    Skipped(ViewTransitionSkipReason),
}

impl ViewTransitionState {
    /// Returns `true` if the transition is currently active (affecting `:active-view-transition`).
    #[inline]
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::CapturingOld | Self::UpdatingDom | Self::CapturingNew | Self::Animating
        )
    }

    /// Returns `true` if the transition has reached a terminal state (`Finished` or `Skipped`).
    #[inline]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Finished | Self::Skipped(_))
    }

    /// Short human-readable name for error diagnostics.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::CapturingOld => "CapturingOld",
            Self::UpdatingDom => "UpdatingDom",
            Self::CapturingNew => "CapturingNew",
            Self::Animating => "Animating",
            Self::Finished => "Finished",
            Self::Skipped(_) => "Skipped",
        }
    }
}

/// Resolution state of a View Transition lifecycle promise (`updateCallbackDone`, `ready`, `finished`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ViewTransitionPromiseState {
    /// Promise has not yet settled.
    #[default]
    Pending,
    /// Promise fulfilled.
    Resolved,
    /// Promise rejected with a reason string.
    Rejected(String),
}

/// Captured geometry and visual state of a single element participating in a View Transition.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTransitionSnapshot {
    /// Source element ID.
    pub element_id: ElementId,
    /// Unique `view-transition-name` (must not be `"none"`).
    pub transition_name: String,
    /// View Transitions Level 2 `view-transition-class` list for shared styling.
    pub transition_classes: Vec<String>,
    /// Border-box rectangle in viewport coordinates.
    pub border_box: LayoutRect,
    /// Ink overflow rectangle (including box-shadow / outlines).
    pub ink_overflow_rect: LayoutRect,
    /// Accumulated 2D transform relative to the snapshot containing block.
    pub transform: Transform2D,
    /// Computed opacity (`0.0..=1.0`).
    pub opacity: f64,
    /// Element writing mode.
    pub writing_mode: WritingMode,
    /// Stacking order index for sorting `::view-transition-group` paint order.
    pub z_index: i32,
    /// Opaque handle to the captured raster snapshot layer.
    pub snapshot_bitmap_id: u64,
}

impl ViewTransitionSnapshot {
    /// Creates a snapshot with sensible defaults (`ink_overflow_rect = border_box`, identity transform, opacity 1.0).
    pub fn new(
        element_id: ElementId,
        transition_name: impl Into<String>,
        border_box: LayoutRect,
    ) -> Self {
        Self {
            element_id,
            transition_name: transition_name.into(),
            transition_classes: Vec::new(),
            border_box,
            ink_overflow_rect: border_box,
            transform: Transform2D::IDENTITY,
            opacity: 1.0,
            writing_mode: WritingMode::HorizontalTb,
            z_index: 0,
            snapshot_bitmap_id: element_id.raw(),
        }
    }

    /// Builder method attaching a `Transform2D`.
    pub fn with_transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self
    }

    /// Builder method attaching an opacity value.
    pub fn with_opacity(mut self, opacity: f64) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Builder method attaching `view-transition-class` identifiers (Level 2).
    pub fn with_classes(mut self, classes: Vec<String>) -> Self {
        self.transition_classes = classes;
        self
    }

    /// Builder method setting z-index.
    pub fn with_z_index(mut self, z_index: i32) -> Self {
        self.z_index = z_index;
        self
    }
}

/// Classification of a `::view-transition-group(<name>)` pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewTransitionGroupKind {
    /// Present in both old and new states: morphs rect/transform and cross-fades images.
    PairedMorph,
    /// Present only in the new state: fades in (`0 -> 1`).
    EntryOnly,
    /// Present only in the old state: fades out (`1 -> 0`).
    ExitOnly,
}

/// Evaluated per-frame state of a single `::view-transition-group(<name>)` pseudo-element.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTransitionGroupFrame {
    /// Group transition name.
    pub name: String,
    /// Transition classes attached to this group (Level 2).
    pub classes: Vec<String>,
    /// Morph/entry/exit kind.
    pub kind: ViewTransitionGroupKind,
    /// Interpolated group border-box rectangle.
    pub group_rect: LayoutRect,
    /// Interpolated group transform.
    pub group_transform: Transform2D,
    /// Opacity of `::view-transition-old(<name>)` (`0.0` for entry-only).
    pub old_opacity: f64,
    /// Opacity of `::view-transition-new(<name>)` (`0.0` for exit-only).
    pub new_opacity: f64,
    /// Whether `mix-blend-mode: plus-lighter` should be applied to prevent mid-fade dip.
    pub use_plus_lighter_blend: bool,
    /// Normalized eased progress in `[0.0, 1.0]`.
    pub progress: f64,
    /// Whether this group's animation has completed.
    pub finished: bool,
}

/// Animation track for a single `::view-transition-group(<name>)` pseudo-element.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTransitionGroupAnim {
    /// Unique `view-transition-name`.
    pub name: String,
    /// Merged `view-transition-class` list (Level 2).
    pub classes: Vec<String>,
    /// Old snapshot (`None` for entry-only elements).
    pub old_snapshot: Option<ViewTransitionSnapshot>,
    /// New snapshot (`None` for exit-only elements).
    pub new_snapshot: Option<ViewTransitionSnapshot>,
    /// Animation duration in milliseconds (W3C default: `250ms`).
    pub duration_ms: f64,
    /// Animation delay in milliseconds (default: `0ms`).
    pub delay_ms: f64,
    /// Easing function for geometry & opacity interpolation (default: `Ease`).
    pub easing: EasingFunction,
    /// Stacking order for painting `::view-transition-group`.
    pub z_index: i32,
}

impl ViewTransitionGroupAnim {
    /// Default W3C UA stylesheet duration (`250ms`).
    pub const DEFAULT_DURATION_MS: f64 = 250.0;

    /// Constructs a `ViewTransitionGroupAnim` from optional old and new snapshots.
    pub fn from_snapshots(
        name: impl Into<String>,
        old_snapshot: Option<ViewTransitionSnapshot>,
        new_snapshot: Option<ViewTransitionSnapshot>,
        duration_ms: f64,
        easing: EasingFunction,
    ) -> Self {
        let mut classes = Vec::new();
        if let Some(ref new_s) = new_snapshot {
            classes.extend(new_s.transition_classes.iter().cloned());
        } else if let Some(ref old_s) = old_snapshot {
            classes.extend(old_s.transition_classes.iter().cloned());
        }
        let z_index = new_snapshot
            .as_ref()
            .or(old_snapshot.as_ref())
            .map_or(0, |s| s.z_index);
        Self {
            name: name.into(),
            classes,
            old_snapshot,
            new_snapshot,
            duration_ms: duration_ms.max(0.0),
            delay_ms: 0.0,
            easing,
            z_index,
        }
    }

    /// Returns the pairing kind (`PairedMorph`, `EntryOnly`, or `ExitOnly`).
    pub const fn kind(&self) -> ViewTransitionGroupKind {
        match (&self.old_snapshot, &self.new_snapshot) {
            (Some(_), Some(_)) => ViewTransitionGroupKind::PairedMorph,
            (None, Some(_)) => ViewTransitionGroupKind::EntryOnly,
            (Some(_), None) => ViewTransitionGroupKind::ExitOnly,
            (None, None) => ViewTransitionGroupKind::ExitOnly,
        }
    }

    /// Total time in milliseconds until this group finishes (`delay_ms + duration_ms`).
    #[inline]
    pub fn end_time_ms(&self) -> f64 {
        self.delay_ms + self.duration_ms
    }

    /// Samples this group's interpolated rect, transform, and cross-fade opacities at
    /// elapsed time `elapsed_ms`.
    pub fn sample_at_ms(&self, elapsed_ms: f64) -> ViewTransitionGroupFrame {
        let local_ms = elapsed_ms - self.delay_ms;
        let (raw_t, finished) = if self.duration_ms <= 1e-6 {
            if local_ms >= 0.0 {
                (1.0, true)
            } else {
                (0.0, false)
            }
        } else if local_ms <= 0.0 {
            (0.0, false)
        } else if local_ms >= self.duration_ms {
            (1.0, true)
        } else {
            (local_ms / self.duration_ms, false)
        };

        let eased_t = self.easing.sample(raw_t).clamp(0.0, 1.0);
        let kind = self.kind();

        match (&self.old_snapshot, &self.new_snapshot) {
            (Some(old_s), Some(new_s)) => {
                let group_rect = old_s.border_box.lerp(new_s.border_box, eased_t);
                let group_transform = old_s.transform.lerp(new_s.transform, eased_t);
                let old_opacity = (old_s.opacity * (1.0 - eased_t)).clamp(0.0, 1.0);
                let new_opacity = (new_s.opacity * eased_t).clamp(0.0, 1.0);
                ViewTransitionGroupFrame {
                    name: self.name.clone(),
                    classes: self.classes.clone(),
                    kind,
                    group_rect,
                    group_transform,
                    old_opacity,
                    new_opacity,
                    use_plus_lighter_blend: true,
                    progress: eased_t,
                    finished,
                }
            }
            (None, Some(new_s)) => ViewTransitionGroupFrame {
                name: self.name.clone(),
                classes: self.classes.clone(),
                kind,
                group_rect: new_s.border_box,
                group_transform: new_s.transform,
                old_opacity: 0.0,
                new_opacity: (new_s.opacity * eased_t).clamp(0.0, 1.0),
                use_plus_lighter_blend: false,
                progress: eased_t,
                finished,
            },
            (Some(old_s), None) => ViewTransitionGroupFrame {
                name: self.name.clone(),
                classes: self.classes.clone(),
                kind,
                group_rect: old_s.border_box,
                group_transform: old_s.transform,
                old_opacity: (old_s.opacity * (1.0 - eased_t)).clamp(0.0, 1.0),
                new_opacity: 0.0,
                use_plus_lighter_blend: false,
                progress: eased_t,
                finished,
            },
            (None, None) => ViewTransitionGroupFrame {
                name: self.name.clone(),
                classes: self.classes.clone(),
                kind,
                group_rect: LayoutRect::ZERO,
                group_transform: Transform2D::IDENTITY,
                old_opacity: 0.0,
                new_opacity: 0.0,
                use_plus_lighter_blend: false,
                progress: 1.0,
                finished: true,
            },
        }
    }
}

/// Active View Transition type set (View Transitions Level 2 `:active-view-transition-type(...)`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewTransitionTypeSet {
    types: BTreeSet<String>,
}

impl ViewTransitionTypeSet {
    /// Creates an empty type set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a type set initialized from an iterator of type identifiers.
    pub fn from_types<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut set = BTreeSet::new();
        for item in iter {
            let s = item.into();
            if is_valid_transition_ident(&s) {
                set.insert(s);
            }
        }
        Self { types: set }
    }

    /// Adds a type identifier if valid (rejects `"none"` and empty strings).
    pub fn add(&mut self, ident: impl Into<String>) -> bool {
        let s = ident.into();
        if is_valid_transition_ident(&s) {
            self.types.insert(s)
        } else {
            false
        }
    }

    /// Removes a type identifier.
    pub fn delete(&mut self, ident: &str) -> bool {
        self.types.remove(ident)
    }

    /// Clears all active types.
    pub fn clear(&mut self) {
        self.types.clear();
    }

    /// Returns `true` if `ident` is in the active type set.
    pub fn contains(&self, ident: &str) -> bool {
        self.types.contains(ident)
    }

    /// Returns `true` if the set matches `:active-view-transition-type(t1, t2, ...)`
    /// (CSS View Transitions L2: matches if ANY listed type is present).
    pub fn matches_pseudo(&self, requested_types: &[&str]) -> bool {
        requested_types.iter().any(|t| self.types.contains(*t))
    }

    /// Returns all active type identifiers in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.types.iter().map(String::as_str)
    }

    /// Returns the number of active transition types.
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Returns `true` if no transition types are active.
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
}

fn is_valid_transition_ident(ident: &str) -> bool {
    if ident.is_empty() || ident.eq_ignore_ascii_case("none") {
        return false;
    }
    !ident.chars().any(char::is_whitespace)
}

/// Parsed web origin `(scheme, host, port)` for MPA cross-document same-origin checks.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecurityOrigin {
    /// Lowercase scheme (e.g., `"https"`, `"http"`).
    pub scheme: String,
    /// Lowercase host (e.g., `"example.com"`).
    pub host: String,
    /// Explicit or default port (e.g., `443` for `https`, `80` for `http`).
    pub port: u16,
    /// Whether this origin is opaque (never same-origin with anything).
    pub opaque: bool,
}

impl SecurityOrigin {
    /// Parses a URL string into a `SecurityOrigin`.
    pub fn parse(url: &str) -> Self {
        let trimmed = url.trim();
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Self::opaque();
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Self::opaque();
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() {
            return Self::opaque();
        }
        // Strip optional userinfo (`user@host`).
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let default_port: u16 = if scheme == "https" { 443 } else { 80 };

        let (host, port) = if let Some(stripped) = host_port.strip_prefix('[') {
            // IPv6 literal `[::1]:8080`
            if let Some((v6, after)) = stripped.split_once(']') {
                let p = after
                    .strip_prefix(':')
                    .and_then(|ps| ps.parse::<u16>().ok())
                    .unwrap_or(default_port);
                (format!("[{}]", v6.to_ascii_lowercase()), p)
            } else {
                return Self::opaque();
            }
        } else if let Some((h, ps)) = host_port.rsplit_once(':') {
            let Ok(p) = ps.parse::<u16>() else {
                return Self::opaque();
            };
            (h.to_ascii_lowercase(), p)
        } else {
            (host_port.to_ascii_lowercase(), default_port)
        };

        if host.is_empty() {
            return Self::opaque();
        }
        Self {
            scheme,
            host,
            port,
            opaque: false,
        }
    }

    /// Creates an opaque origin (never same-origin with any other origin).
    pub fn opaque() -> Self {
        Self {
            scheme: String::new(),
            host: String::new(),
            port: 0,
            opaque: true,
        }
    }

    /// Returns `true` if `self` and `other` are tuple same-origin (non-opaque, matching
    /// scheme, host, and port).
    pub fn is_same_origin(&self, other: &Self) -> bool {
        !self.opaque
            && !other.opaque
            && self.scheme == other.scheme
            && self.host == other.host
            && self.port == other.port
    }
}

/// `navigation` descriptor inside `@view-transition` (CSS View Transitions Level 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CrossDocumentNavigationMode {
    /// Opt out of cross-document view transitions (`navigation: none`).
    #[default]
    None,
    /// Opt in to automatic same-origin cross-document view transitions (`navigation: auto`).
    Auto,
}

/// Parsed `@view-transition { navigation: auto | none; types: ...; }` at-rule (Level 2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CrossDocumentTransitionRule {
    /// Whether this document opts into cross-document view transitions.
    pub navigation: CrossDocumentNavigationMode,
    /// Transition types declared by this rule (`types: slide-left forward;`).
    pub types: Vec<String>,
}

impl CrossDocumentTransitionRule {
    /// Creates an opted-in `@view-transition { navigation: auto }` rule.
    pub fn auto(types: Vec<String>) -> Self {
        Self {
            navigation: CrossDocumentNavigationMode::Auto,
            types,
        }
    }

    /// Creates an opted-out `@view-transition { navigation: none }` rule.
    pub fn none() -> Self {
        Self {
            navigation: CrossDocumentNavigationMode::None,
            types: Vec::new(),
        }
    }

    /// Parses a `@view-transition { ... }` CSS rule string.
    pub fn parse(css: &str) -> Result<Self, ContainerScrollAnimError> {
        let trimmed = css.trim();
        let after_at = trimmed
            .strip_prefix("@view-transition")
            .ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "@view-transition".to_string(),
                message: "expected `@view-transition` at-rule".to_string(),
                offset: 0,
            })?
            .trim();
        let body = after_at
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .ok_or_else(|| ContainerScrollAnimError::ParseError {
                context: "@view-transition".to_string(),
                message: "expected `{ ... }` block".to_string(),
                offset: 0,
            })?;

        let mut rule = Self::default();
        for decl in body.split(';') {
            let d = decl.trim();
            if d.is_empty() {
                continue;
            }
            let (prop, val) = d.split_once(':').ok_or_else(|| {
                ContainerScrollAnimError::ParseError {
                    context: "@view-transition".to_string(),
                    message: format!("malformed descriptor `{d}`"),
                    offset: 0,
                }
            })?;
            let prop_l = prop.trim().to_ascii_lowercase();
            let val_t = val.trim();
            match prop_l.as_str() {
                "navigation" => match val_t.to_ascii_lowercase().as_str() {
                    "auto" => rule.navigation = CrossDocumentNavigationMode::Auto,
                    "none" => rule.navigation = CrossDocumentNavigationMode::None,
                    other => {
                        return Err(ContainerScrollAnimError::ParseError {
                            context: "@view-transition".to_string(),
                            message: format!("invalid navigation value `{other}`"),
                            offset: 0,
                        });
                    }
                },
                "types" => {
                    rule.types.clear();
                    if !val_t.eq_ignore_ascii_case("none") {
                        for tok in val_t.split_whitespace() {
                            if is_valid_transition_ident(tok) {
                                rule.types.push(tok.to_string());
                            }
                        }
                    }
                }
                _ => {
                    // Unknown descriptors are ignored per CSS Syntax forward-compatibility.
                }
            }
        }
        Ok(rule)
    }

    /// Evaluates whether a cross-document navigation from `from_url` (with `old_rule`) to
    /// `to_url` (with `new_rule`) qualifies for a Level 2 MPA View Transition.
    /// Returns the merged active transition types on success, or the `ViewTransitionSkipReason`.
    pub fn evaluate_navigation(
        from_url: &str,
        to_url: &str,
        old_rule: &Self,
        new_rule: &Self,
    ) -> Result<Vec<String>, ViewTransitionSkipReason> {
        let from_origin = SecurityOrigin::parse(from_url);
        let to_origin = SecurityOrigin::parse(to_url);
        if !from_origin.is_same_origin(&to_origin) {
            return Err(ViewTransitionSkipReason::CrossOriginNavigation);
        }
        if old_rule.navigation != CrossDocumentNavigationMode::Auto
            || new_rule.navigation != CrossDocumentNavigationMode::Auto
        {
            return Err(ViewTransitionSkipReason::NavigationOptOut);
        }
        // Per CSS View Transitions L2, the new document's @view-transition types take effect
        // once swapped (and old document types apply during pageswap); merge unique list.
        let mut merged = Vec::new();
        let mut seen = HashSet::new();
        for t in new_rule.types.iter().chain(old_rule.types.iter()) {
            if seen.insert(t.clone()) {
                merged.push(t.clone());
            }
        }
        Ok(merged)
    }
}

/// Result of advancing a `ViewTransitionController` by one animation frame tick.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTransitionFrameResult {
    /// Current controller state after this tick.
    pub state: ViewTransitionState,
    /// Elapsed animation time in milliseconds.
    pub elapsed_ms: f64,
    /// Evaluated `::view-transition-group` frames sorted by `(z_index, name)`.
    pub groups: Vec<ViewTransitionGroupFrame>,
}

/// Full W3C View Transitions API Level 1 & Level 2 lifecycle controller.
#[derive(Debug, Clone)]
pub struct ViewTransitionController {
    /// Current lifecycle state.
    state: ViewTransitionState,
    /// Monotonic transition sequence ID.
    transition_id: u64,
    /// Default animation duration for generated `::view-transition-group` morphs (ms).
    pub default_duration_ms: f64,
    /// Default animation easing function.
    pub default_easing: EasingFunction,
    /// Active transition types (Level 2).
    active_types: ViewTransitionTypeSet,
    /// Captured old snapshots keyed by `view-transition-name`.
    old_snapshots: BTreeMap<String, ViewTransitionSnapshot>,
    /// Captured new snapshots keyed by `view-transition-name`.
    new_snapshots: BTreeMap<String, ViewTransitionSnapshot>,
    /// Generated `::view-transition-group` animation tracks.
    group_anims: BTreeMap<String, ViewTransitionGroupAnim>,
    /// Current elapsed animation time in milliseconds.
    elapsed_ms: f64,
    /// Promise state for `transition.updateCallbackDone`.
    pub update_callback_done: ViewTransitionPromiseState,
    /// Promise state for `transition.ready`.
    pub ready_promise: ViewTransitionPromiseState,
    /// Promise state for `transition.finished`.
    pub finished_promise: ViewTransitionPromiseState,
    /// History of superseded transition IDs (for diagnostics/auditing).
    superseded_count: u64,
}

impl Default for ViewTransitionController {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewTransitionController {
    /// Creates a new idle `ViewTransitionController` with W3C default `250ms ease`.
    pub fn new() -> Self {
        Self {
            state: ViewTransitionState::Idle,
            transition_id: 0,
            default_duration_ms: ViewTransitionGroupAnim::DEFAULT_DURATION_MS,
            default_easing: EasingFunction::Ease,
            active_types: ViewTransitionTypeSet::new(),
            old_snapshots: BTreeMap::new(),
            new_snapshots: BTreeMap::new(),
            group_anims: BTreeMap::new(),
            elapsed_ms: 0.0,
            update_callback_done: ViewTransitionPromiseState::Pending,
            ready_promise: ViewTransitionPromiseState::Pending,
            finished_promise: ViewTransitionPromiseState::Pending,
            superseded_count: 0,
        }
    }

    /// Returns the current lifecycle state.
    #[inline]
    pub fn state(&self) -> &ViewTransitionState {
        &self.state
    }

    /// Returns the monotonic ID of the current transition.
    #[inline]
    pub const fn transition_id(&self) -> u64 {
        self.transition_id
    }

    /// Returns the number of prior transitions superseded by a new `start_view_transition()`.
    #[inline]
    pub const fn superseded_count(&self) -> u64 {
        self.superseded_count
    }

    /// Returns a reference to the active `ViewTransitionTypeSet`.
    #[inline]
    pub fn types(&self) -> &ViewTransitionTypeSet {
        &self.active_types
    }

    /// Returns a mutable reference to the active `ViewTransitionTypeSet`.
    #[inline]
    pub fn types_mut(&mut self) -> &mut ViewTransitionTypeSet {
        &mut self.active_types
    }

    /// Returns `true` if `:active-view-transition` matches the document element.
    #[inline]
    pub fn matches_active_view_transition(&self) -> bool {
        self.state.is_active()
    }

    /// Returns `true` if `:active-view-transition-type(...)` matches any of `requested`.
    pub fn matches_active_view_transition_type(&self, requested: &[&str]) -> bool {
        self.state.is_active() && self.active_types.matches_pseudo(requested)
    }

    /// Returns the generated `::view-transition-group` animations.
    #[inline]
    pub fn groups(&self) -> &BTreeMap<String, ViewTransitionGroupAnim> {
        &self.group_anims
    }

    /// Starts a new same-document View Transition (`document.startViewTransition({ types })`).
    /// If another transition is currently active, it is cleanly superseded first.
    pub fn start_view_transition<I, S>(&mut self, types: I) -> u64
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if self.state.is_active() {
            self.superseded_count += 1;
        }
        self.transition_id += 1;
        self.old_snapshots.clear();
        self.new_snapshots.clear();
        self.group_anims.clear();
        self.elapsed_ms = 0.0;
        self.active_types = ViewTransitionTypeSet::from_types(types);
        self.update_callback_done = ViewTransitionPromiseState::Pending;
        self.ready_promise = ViewTransitionPromiseState::Pending;
        self.finished_promise = ViewTransitionPromiseState::Pending;
        self.state = ViewTransitionState::CapturingOld;
        self.transition_id
    }

    /// Starts a cross-document MPA View Transition if both documents opt in and share origin.
    pub fn start_cross_document_transition(
        &mut self,
        from_url: &str,
        to_url: &str,
        old_rule: &CrossDocumentTransitionRule,
        new_rule: &CrossDocumentTransitionRule,
    ) -> Result<u64, ViewTransitionSkipReason> {
        match CrossDocumentTransitionRule::evaluate_navigation(from_url, to_url, old_rule, new_rule)
        {
            Ok(types) => Ok(self.start_view_transition(types)),
            Err(reason) => {
                self.skip_with_reason(reason.clone());
                Err(reason)
            }
        }
    }

    /// Phase 1 (`CapturingOld` -> `UpdatingDom`): captures old element snapshots.
    /// Enforces the W3C duplicate `view-transition-name` skip guard.
    pub fn capture_old_snapshots(
        &mut self,
        snapshots: Vec<ViewTransitionSnapshot>,
    ) -> Result<(), ContainerScrollAnimError> {
        if self.state != ViewTransitionState::CapturingOld {
            return Err(ContainerScrollAnimError::InvalidTransitionState {
                expected: "CapturingOld".to_string(),
                actual: self.state.label().to_string(),
            });
        }

        let mut seen: BTreeMap<String, ViewTransitionSnapshot> = BTreeMap::new();
        for snap in snapshots {
            if !is_valid_transition_ident(&snap.transition_name) {
                continue;
            }
            if let Some(existing) = seen.get(&snap.transition_name) {
                let reason = ViewTransitionSkipReason::DuplicateTransitionName {
                    name: snap.transition_name.clone(),
                    first: existing.element_id,
                    second: snap.element_id,
                };
                let err = ContainerScrollAnimError::DuplicateTransitionName {
                    name: snap.transition_name.clone(),
                    first: existing.element_id,
                    second: snap.element_id,
                };
                self.skip_with_reason(reason);
                return Err(err);
            }
            seen.insert(snap.transition_name.clone(), snap);
        }

        self.old_snapshots = seen;
        self.state = ViewTransitionState::UpdatingDom;
        Ok(())
    }

    /// Phase 2 (`UpdatingDom` -> `CapturingNew`): commits the DOM update callback outcome.
    pub fn finish_dom_update(
        &mut self,
        outcome: Result<(), String>,
    ) -> Result<(), ContainerScrollAnimError> {
        if self.state != ViewTransitionState::UpdatingDom {
            return Err(ContainerScrollAnimError::InvalidTransitionState {
                expected: "UpdatingDom".to_string(),
                actual: self.state.label().to_string(),
            });
        }
        match outcome {
            Ok(()) => {
                self.update_callback_done = ViewTransitionPromiseState::Resolved;
                self.state = ViewTransitionState::CapturingNew;
                Ok(())
            }
            Err(msg) => {
                self.update_callback_done = ViewTransitionPromiseState::Rejected(msg.clone());
                self.skip_with_reason(ViewTransitionSkipReason::UpdateCallbackRejected(msg));
                Ok(())
            }
        }
    }

    /// Phase 3 (`CapturingNew` -> `Animating`): captures new snapshots, validates uniqueness,
    /// builds `::view-transition-group` animation tracks, and resolves `ready`.
    pub fn capture_new_snapshots(
        &mut self,
        snapshots: Vec<ViewTransitionSnapshot>,
    ) -> Result<(), ContainerScrollAnimError> {
        if self.state != ViewTransitionState::CapturingNew {
            return Err(ContainerScrollAnimError::InvalidTransitionState {
                expected: "CapturingNew".to_string(),
                actual: self.state.label().to_string(),
            });
        }

        let mut seen: BTreeMap<String, ViewTransitionSnapshot> = BTreeMap::new();
        for snap in snapshots {
            if !is_valid_transition_ident(&snap.transition_name) {
                continue;
            }
            if let Some(existing) = seen.get(&snap.transition_name) {
                let reason = ViewTransitionSkipReason::DuplicateTransitionName {
                    name: snap.transition_name.clone(),
                    first: existing.element_id,
                    second: snap.element_id,
                };
                let err = ContainerScrollAnimError::DuplicateTransitionName {
                    name: snap.transition_name.clone(),
                    first: existing.element_id,
                    second: snap.element_id,
                };
                self.skip_with_reason(reason);
                return Err(err);
            }
            seen.insert(snap.transition_name.clone(), snap);
        }

        self.new_snapshots = seen;

        // Pair old and new snapshots by transition name.
        let mut all_names = BTreeSet::new();
        all_names.extend(self.old_snapshots.keys().cloned());
        all_names.extend(self.new_snapshots.keys().cloned());

        self.group_anims.clear();
        for name in all_names {
            let old_s = self.old_snapshots.get(&name).cloned();
            let new_s = self.new_snapshots.get(&name).cloned();
            let anim = ViewTransitionGroupAnim::from_snapshots(
                name.clone(),
                old_s,
                new_s,
                self.default_duration_ms,
                self.default_easing.clone(),
            );
            self.group_anims.insert(name, anim);
        }

        self.elapsed_ms = 0.0;
        self.ready_promise = ViewTransitionPromiseState::Resolved;
        self.state = ViewTransitionState::Animating;
        Ok(())
    }

    /// Customizes duration, delay, and easing for a specific `::view-transition-group(<name>)`.
    pub fn configure_group_animation(
        &mut self,
        name: &str,
        duration_ms: f64,
        delay_ms: f64,
        easing: EasingFunction,
    ) -> bool {
        if let Some(group) = self.group_anims.get_mut(name) {
            group.duration_ms = duration_ms.max(0.0);
            group.delay_ms = delay_ms.max(0.0);
            group.easing = easing;
            true
        } else {
            false
        }
    }

    /// Phase 4 (`Animating` -> `Finished`): advances the transition clock by `delta_ms` and
    /// evaluates every `::view-transition-group` frame.
    pub fn tick(&mut self, delta_ms: f64) -> ViewTransitionFrameResult {
        if self.state != ViewTransitionState::Animating {
            return ViewTransitionFrameResult {
                state: self.state.clone(),
                elapsed_ms: self.elapsed_ms,
                groups: Vec::new(),
            };
        }

        self.elapsed_ms = (self.elapsed_ms + delta_ms.max(0.0)).max(0.0);

        let mut ordered: Vec<&ViewTransitionGroupAnim> = self.group_anims.values().collect();
        ordered.sort_by(|a, b| a.z_index.cmp(&b.z_index).then_with(|| a.name.cmp(&b.name)));

        let mut frames = Vec::with_capacity(ordered.len());
        let mut all_finished = true;
        for group in ordered {
            let frame = group.sample_at_ms(self.elapsed_ms);
            if !frame.finished {
                all_finished = false;
            }
            frames.push(frame);
        }

        if all_finished {
            self.state = ViewTransitionState::Finished;
            self.finished_promise = ViewTransitionPromiseState::Resolved;
            self.active_types.clear();
            self.group_anims.clear();
            self.old_snapshots.clear();
            self.new_snapshots.clear();
        }

        ViewTransitionFrameResult {
            state: self.state.clone(),
            elapsed_ms: self.elapsed_ms,
            groups: frames,
        }
    }

    /// Explicitly aborts the transition (`transition.skipTransition()`).
    pub fn skip_transition(&mut self) {
        if self.state.is_active() {
            self.skip_with_reason(ViewTransitionSkipReason::ExplicitSkip);
        }
    }

    /// Skips an active transition if the viewport is resized (W3C View Transitions L1 §4.5).
    pub fn on_viewport_resize(&mut self) {
        if self.state.is_active() {
            self.skip_with_reason(ViewTransitionSkipReason::ViewportResized);
        }
    }

    /// Skips an active transition if the document becomes hidden.
    pub fn on_document_hidden(&mut self) {
        if self.state.is_active() {
            self.skip_with_reason(ViewTransitionSkipReason::DocumentHidden);
        }
    }

    fn skip_with_reason(&mut self, reason: ViewTransitionSkipReason) {
        let msg = reason.to_string();
        if self.ready_promise == ViewTransitionPromiseState::Pending {
            self.ready_promise = ViewTransitionPromiseState::Rejected(msg);
        }
        if self.finished_promise == ViewTransitionPromiseState::Pending {
            self.finished_promise = ViewTransitionPromiseState::Resolved;
        }
        self.active_types.clear();
        self.group_anims.clear();
        self.old_snapshots.clear();
        self.new_snapshots.clear();
        self.state = ViewTransitionState::Skipped(reason);
    }
}

// ============================================================================
// 4. CSS Nesting Level 1 Desugarer & Selectors Level 4 `:has()` Invalidation
// ============================================================================

/// A single CSS property declaration (`property: value [!important]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssDeclaration {
    /// Property name (e.g., `"color"`, `"--accent"`).
    pub property: String,
    /// Raw property value (e.g., `"rebeccapurple"`, `"1rem"`).
    pub value: String,
    /// Whether `!important` was specified.
    pub important: bool,
}

impl CssDeclaration {
    /// Creates a normal (non-important) CSS declaration.
    pub fn new(property: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            property: property.into(),
            value: value.into(),
            important: false,
        }
    }

    /// Creates an `!important` CSS declaration.
    pub fn important(property: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            property: property.into(),
            value: value.into(),
            important: true,
        }
    }
}

/// CSS Selectors Level 4 specificity tuple `(ids, classes_attrs_pseudos, types_pseudo_elems)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CssSpecificity {
    /// Column A: ID selectors (`#foo`).
    pub ids: u32,
    /// Column B: class selectors (`.bar`), attribute selectors (`[a=b]`), pseudo-classes (`:hover`).
    pub classes: u32,
    /// Column C: type selectors (`div`) and pseudo-elements (`::before`).
    pub types: u32,
}

impl CssSpecificity {
    /// Zero specificity `(0, 0, 0)`.
    pub const ZERO: Self = Self {
        ids: 0,
        classes: 0,
        types: 0,
    };

    /// Creates a specificity tuple `(ids, classes, types)`.
    #[inline]
    pub const fn new(ids: u32, classes: u32, types: u32) -> Self {
        Self {
            ids,
            classes,
            types,
        }
    }

    /// Adds two specificity tuples component-wise.
    #[inline]
    pub const fn add(self, other: Self) -> Self {
        Self {
            ids: self.ids.saturating_add(other.ids),
            classes: self.classes.saturating_add(other.classes),
            types: self.types.saturating_add(other.types),
        }
    }

    /// Computes the maximum specificity of a comma-separated CSS selector list.
    /// Correctly accounts for `:is(...)`, `:not(...)`, `:has(...)` (max of arguments)
    /// and `:where(...)` (always zero).
    pub fn compute_selector_list(selector_list: &str) -> Self {
        let mut best = Self::ZERO;
        for sel in split_top_level_commas(selector_list) {
            let s = Self::compute_single_selector(sel.trim());
            if s > best {
                best = s;
            }
        }
        best
    }

    /// Computes the specificity of a single complex selector.
    pub fn compute_single_selector(selector: &str) -> Self {
        let bytes = selector.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        let mut spec = Self::ZERO;

        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~' | b'|') {
                i += 1;
                continue;
            }
            if b == b'*' {
                i += 1;
                continue;
            }
            if b == b'#' {
                i += 1;
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                if i > start {
                    spec.ids = spec.ids.saturating_add(1);
                }
                continue;
            }
            if b == b'.' {
                i += 1;
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                if i > start {
                    spec.classes = spec.classes.saturating_add(1);
                }
                continue;
            }
            if b == b'[' {
                // Skip balanced `[...]` attribute selector.
                i = skip_balanced_bracket(selector, i);
                spec.classes = spec.classes.saturating_add(1);
                continue;
            }
            if b == b':' {
                let is_pseudo_elem = i + 1 < len && bytes[i + 1] == b':';
                i += if is_pseudo_elem { 2 } else { 1 };
                let name_start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                let name = selector[name_start..i].to_ascii_lowercase();
                if i < len && bytes[i] == b'(' {
                    let (inner, next_i) = read_balanced_paren_slice(selector, i);
                    i = next_i;
                    if is_pseudo_elem {
                        spec.types = spec.types.saturating_add(1);
                    } else {
                        match name.as_str() {
                            "where" => {
                                // `:where()` always contributes (0, 0, 0).
                            }
                            "is" | "not" | "has" | "matches" | "-webkit-any" | "-moz-any" => {
                                spec = spec.add(Self::compute_selector_list(inner));
                            }
                            "nth-child" | "nth-last-child" => {
                                spec.classes = spec.classes.saturating_add(1);
                                if let Some((_, of_sel)) = inner.split_once(" of ") {
                                    spec = spec.add(Self::compute_selector_list(of_sel));
                                }
                            }
                            _ => {
                                spec.classes = spec.classes.saturating_add(1);
                            }
                        }
                    }
                } else if is_pseudo_elem
                    || matches!(
                        name.as_str(),
                        "before" | "after" | "first-line" | "first-letter"
                    )
                {
                    spec.types = spec.types.saturating_add(1);
                } else if !name.is_empty() {
                    spec.classes = spec.classes.saturating_add(1);
                }
                continue;
            }
            if b == b'&' {
                i += 1;
                continue;
            }
            if is_ident_byte(b) {
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                spec.types = spec.types.saturating_add(1);
                continue;
            }
            i += 1;
        }
        spec
    }
}

/// A conditional at-rule wrapper bubbled out during CSS Nesting desugaring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtRuleCondition {
    /// `@media <query>`
    Media(String),
    /// `@supports <condition>`
    Supports(String),
    /// `@container <query>`
    Container(String),
    /// `@layer <name>`
    Layer(String),
    /// `@scope <prelude>`
    Scope(String),
    /// `@starting-style`
    StartingStyle,
    /// Any other conditional at-rule.
    Other {
        /// At-rule name without leading `@`.
        name: String,
        /// Prelude text.
        prelude: String,
    },
}

impl AtRuleCondition {
    /// Constructs an `AtRuleCondition` from an at-rule name and prelude.
    pub fn from_parts(name: &str, prelude: &str) -> Self {
        let lower = name.trim().trim_start_matches('@').to_ascii_lowercase();
        let prel = prelude.trim().to_string();
        match lower.as_str() {
            "media" => Self::Media(prel),
            "supports" => Self::Supports(prel),
            "container" => Self::Container(prel),
            "layer" => Self::Layer(prel),
            "scope" => Self::Scope(prel),
            "starting-style" => Self::StartingStyle,
            _ => Self::Other {
                name: lower,
                prelude: prel,
            },
        }
    }
}

/// Tree representation of a CSS Nesting Level 1 rule (style rule or conditional at-rule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedRule {
    /// A style rule with a selector list, declarations, and nested child rules.
    Style {
        /// Selector list (may contain `&`, relative combinators, or implicit descendants).
        selector: String,
        /// Declarations directly inside this rule.
        declarations: Vec<CssDeclaration>,
        /// Nested style rules and conditional at-rules.
        children: Vec<NestedRule>,
    },
    /// A conditional at-rule (`@media`, `@supports`, `@container`, `@layer`, `@scope`, etc.).
    AtRule {
        /// At-rule name without leading `@` (e.g., `"media"`, `"container"`).
        name: String,
        /// At-rule prelude (e.g., `"(min-width: 600px)"`).
        prelude: String,
        /// Declarations directly inside this at-rule (inherit enclosing style selector).
        declarations: Vec<CssDeclaration>,
        /// Nested child rules inside this at-rule.
        children: Vec<NestedRule>,
    },
}

impl NestedRule {
    /// Convenience constructor for a style rule.
    pub fn style(
        selector: impl Into<String>,
        declarations: Vec<CssDeclaration>,
        children: Vec<Self>,
    ) -> Self {
        Self::Style {
            selector: selector.into(),
            declarations,
            children,
        }
    }

    /// Convenience constructor for a conditional at-rule.
    pub fn at_rule(
        name: impl Into<String>,
        prelude: impl Into<String>,
        declarations: Vec<CssDeclaration>,
        children: Vec<Self>,
    ) -> Self {
        Self::AtRule {
            name: name.into(),
            prelude: prelude.into(),
            declarations,
            children,
        }
    }
}

/// Flattened, desugared CSS rule produced by `CssNestingDesugarer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesugaredRule {
    /// Fully expanded top-level selector list with `&` resolved and `:is()` specificity preserved.
    pub selector: String,
    /// Declarations belonging to this rule.
    pub declarations: Vec<CssDeclaration>,
    /// Outer-to-inner stack of bubbled conditional at-rules (`@media`, `@supports`, `@container`, etc.).
    pub conditions: Vec<AtRuleCondition>,
    /// Computed maximum specificity of `selector`.
    pub specificity: CssSpecificity,
}

/// CSS Nesting Level 1 desugarer supporting `&` substitution, implicit descendant prefixing,
/// `:is()` specificity-preserving wrapping, and nested `@media`/`@supports`/`@container` bubbling.
#[derive(Debug, Clone)]
pub struct CssNestingDesugarer {
    /// Maximum allowed nesting depth to prevent stack/memory exhaustion on adversarial CSS.
    pub max_depth: usize,
}

impl Default for CssNestingDesugarer {
    fn default() -> Self {
        Self::new()
    }
}

impl CssNestingDesugarer {
    /// Creates a new `CssNestingDesugarer` with a default maximum nesting depth of `128`.
    pub const fn new() -> Self {
        Self { max_depth: 128 }
    }

    /// Creates a `CssNestingDesugarer` with a custom maximum nesting depth.
    pub const fn with_max_depth(max_depth: usize) -> Self {
        Self { max_depth }
    }

    /// Desugars a list of `NestedRule`s into flat `DesugaredRule`s.
    pub fn desugar_rules(
        &self,
        rules: &[NestedRule],
    ) -> Result<Vec<DesugaredRule>, ContainerScrollAnimError> {
        let mut out = Vec::new();
        let mut conditions = Vec::new();
        for rule in rules {
            self.desugar_node(rule, None, &mut conditions, 0, &mut out)?;
        }
        Ok(out)
    }

    /// Parses a nested CSS stylesheet string and desugars it into flat `DesugaredRule`s.
    pub fn parse_and_desugar(
        &self,
        css: &str,
    ) -> Result<Vec<DesugaredRule>, ContainerScrollAnimError> {
        let nested = self.parse_nested_stylesheet(css)?;
        self.desugar_rules(&nested)
    }

    /// Resolves a child selector list against a parent selector list per CSS Nesting Level 1.
    pub fn combine_selectors(&self, parent: &str, child: &str) -> String {
        let parent_trimmed = parent.trim();
        let child_parts = split_top_level_commas(child);
        let parent_wrapped = wrap_parent_for_nesting(parent_trimmed);

        let mut combined = Vec::with_capacity(child_parts.len());
        for raw_part in child_parts {
            let part = raw_part.trim();
            if part.is_empty() {
                continue;
            }
            if contains_top_level_ampersand(part) {
                let replaced = substitute_top_level_ampersand(part, &parent_wrapped);
                combined.push(replaced);
            } else if starts_with_combinator(part) {
                // Relative selector starting with `>`, `+`, or `~`: `<parent> > .child`.
                combined.push(format!("{parent_wrapped} {part}"));
            } else {
                // Implicit descendant combinator: `<parent> .child`.
                combined.push(format!("{parent_wrapped} {part}"));
            }
        }
        combined.join(", ")
    }

    fn desugar_node(
        &self,
        rule: &NestedRule,
        parent_selector: Option<&str>,
        conditions: &mut Vec<AtRuleCondition>,
        depth: usize,
        out: &mut Vec<DesugaredRule>,
    ) -> Result<(), ContainerScrollAnimError> {
        if depth > self.max_depth {
            return Err(ContainerScrollAnimError::NestingDepthExceeded {
                limit: self.max_depth,
            });
        }

        match rule {
            NestedRule::Style {
                selector,
                declarations,
                children,
            } => {
                let resolved_selector = match parent_selector {
                    Some(parent) => self.combine_selectors(parent, selector),
                    None => normalize_selector_list(selector),
                };

                if !declarations.is_empty() && !resolved_selector.is_empty() {
                    let specificity = CssSpecificity::compute_selector_list(&resolved_selector);
                    out.push(DesugaredRule {
                        selector: resolved_selector.clone(),
                        declarations: declarations.clone(),
                        conditions: conditions.clone(),
                        specificity,
                    });
                }

                for child in children {
                    self.desugar_node(
                        child,
                        Some(&resolved_selector),
                        conditions,
                        depth + 1,
                        out,
                    )?;
                }
            }
            NestedRule::AtRule {
                name,
                prelude,
                declarations,
                children,
            } => {
                conditions.push(AtRuleCondition::from_parts(name, prelude));

                // Declarations directly inside a nested at-rule apply to the enclosing selector.
                if !declarations.is_empty()
                    && let Some(parent) = parent_selector
                {
                    let specificity = CssSpecificity::compute_selector_list(parent);
                    out.push(DesugaredRule {
                        selector: parent.to_string(),
                        declarations: declarations.clone(),
                        conditions: conditions.clone(),
                        specificity,
                    });
                }

                for child in children {
                    self.desugar_node(child, parent_selector, conditions, depth + 1, out)?;
                }

                conditions.pop();
            }
        }
        Ok(())
    }

    /// Parses a CSS string containing nested style rules and conditional at-rules into a
    /// `Vec<NestedRule>` AST.
    pub fn parse_nested_stylesheet(
        &self,
        css: &str,
    ) -> Result<Vec<NestedRule>, ContainerScrollAnimError> {
        let stripped = strip_css_comments(css);
        let (_, rules) = self.parse_block_contents(&stripped, 0)?;
        Ok(rules)
    }

    fn parse_block_contents(
        &self,
        input: &str,
        depth: usize,
    ) -> Result<(Vec<CssDeclaration>, Vec<NestedRule>), ContainerScrollAnimError> {
        if depth > self.max_depth {
            return Err(ContainerScrollAnimError::NestingDepthExceeded {
                limit: self.max_depth,
            });
        }
        let mut declarations = Vec::new();
        let mut children = Vec::new();
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }

            // Scan until top-level `;` or `{` (respecting quotes, parens, brackets).
            let stmt_start = i;
            let mut paren_depth = 0usize;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            let mut found_brace = false;
            let mut found_semi = false;

            while i < len {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                    i += 1;
                    continue;
                }
                match b {
                    b'"' | b'\'' => quote = Some(b),
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = paren_depth.saturating_sub(1),
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = bracket_depth.saturating_sub(1),
                    b'{' if paren_depth == 0 && bracket_depth == 0 => {
                        found_brace = true;
                        break;
                    }
                    b';' if paren_depth == 0 && bracket_depth == 0 => {
                        found_semi = true;
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }

            let header = input[stmt_start..i].trim();
            if found_brace {
                // Find matching closing `}`.
                let body_start = i + 1;
                let mut brace_depth = 1usize;
                let mut bq: Option<u8> = None;
                let mut j = body_start;
                while j < len && brace_depth > 0 {
                    let b = bytes[j];
                    if let Some(q) = bq {
                        if b == b'\\' && j + 1 < len {
                            j += 2;
                            continue;
                        }
                        if b == q {
                            bq = None;
                        }
                        j += 1;
                        continue;
                    }
                    match b {
                        b'"' | b'\'' => bq = Some(b),
                        b'{' => brace_depth += 1,
                        b'}' => brace_depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                if brace_depth != 0 {
                    return Err(ContainerScrollAnimError::ParseError {
                        context: "CssNestingDesugarer".to_string(),
                        message: "unclosed `{` block".to_string(),
                        offset: i,
                    });
                }
                let body = &input[body_start..j - 1];
                let (child_decls, child_rules) = self.parse_block_contents(body, depth + 1)?;
                if let Some(rest) = header.strip_prefix('@') {
                    let mut parts = rest.splitn(2, char::is_whitespace);
                    let name = parts.next().unwrap_or("").trim().to_string();
                    let prelude = parts.next().unwrap_or("").trim().to_string();
                    children.push(NestedRule::AtRule {
                        name,
                        prelude,
                        declarations: child_decls,
                        children: child_rules,
                    });
                } else if !header.is_empty() {
                    children.push(NestedRule::Style {
                        selector: header.to_string(),
                        declarations: child_decls,
                        children: child_rules,
                    });
                }
                i = j;
            } else {
                if found_semi {
                    i += 1;
                }
                if !header.is_empty()
                    && !header.starts_with('@')
                    && let Some((prop, val_raw)) = header.split_once(':')
                {
                    let prop_clean = prop.trim();
                    if !prop_clean.is_empty() {
                        let val_trim = val_raw.trim();
                        let (val_clean, important) =
                            if let Some(stripped) = val_trim.strip_suffix("!important") {
                                (stripped.trim(), true)
                            } else {
                                (val_trim, false)
                            };
                        declarations.push(CssDeclaration {
                            property: prop_clean.to_string(),
                            value: val_clean.to_string(),
                            important,
                        });
                    }
                }
            }
        }

        Ok((declarations, children))
    }
}

/// Wraps a parent selector in `:is(...)` when it is a selector list or contains combinators,
/// preserving CSS Nesting Level 1 specificity and combinator precedence.
fn wrap_parent_for_nesting(parent: &str) -> String {
    let trimmed = parent.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let parts = split_top_level_commas(trimmed);
    if parts.len() > 1 || contains_top_level_combinator(trimmed) {
        format!(":is({trimmed})")
    } else {
        trimmed.to_string()
    }
}

fn normalize_selector_list(selector: &str) -> String {
    split_top_level_commas(selector)
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 => {
                parts.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&input[start..]);
    parts
}

fn contains_top_level_combinator(selector: &str) -> bool {
    let bytes = selector.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' if paren == 0 && bracket == 0 => {
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn contains_top_level_ampersand(selector: &str) -> bool {
    let bytes = selector.as_bytes();
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'&' if bracket == 0 => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn substitute_top_level_ampersand(selector: &str, replacement: &str) -> String {
    let bytes = selector.as_bytes();
    let mut out = String::with_capacity(selector.len() + replacement.len());
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(b as char);
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                out.push(b as char);
            }
            b'[' => {
                bracket += 1;
                out.push('[');
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                out.push(']');
            }
            b'&' if bracket == 0 => out.push_str(replacement),
            _ => {
                let ch = selector[i..].chars().next().unwrap_or('\0');
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
        }
        i += 1;
    }
    out
}

fn starts_with_combinator(selector: &str) -> bool {
    matches!(selector.as_bytes().first(), Some(b'>' | b'+' | b'~'))
}

fn strip_css_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(b as char);
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn skip_balanced_bracket(s: &str, open_idx: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = open_idx + 1;
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

fn read_balanced_paren_slice(s: &str, open_idx: usize) -> (&str, usize) {
    let bytes = s.as_bytes();
    let start = open_idx + 1;
    let mut i = start;
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    let end = if depth == 0 { i - 1 } else { i };
    (&s[start..end], i)
}

// ----------------------------------------------------------------------------
// Selectors Level 4 `:has()` Reverse Dependency & Invalidation Graph
// ----------------------------------------------------------------------------

/// Traversal axis required to find `:has()` anchor elements affected by a DOM mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HasDependencyKind {
    /// Any descendant inside `:has(.foo)` -> walk all ancestors of mutated node.
    Descendant,
    /// Direct child inside `:has(> .foo)` -> check only direct parent of mutated node.
    Child,
    /// Immediate next sibling inside `:has(+ .foo)` -> check only `prev_sibling` of mutated node.
    NextSibling,
    /// Subsequent sibling inside `:has(~ .foo)` -> walk all preceding siblings of mutated node.
    SubsequentSibling,
    /// Descendant of immediate next sibling inside `:has(+ .wrap .foo)` -> walk mutated node's
    /// ancestors and check each ancestor's `prev_sibling`.
    NextSiblingDescendant,
    /// Descendant of subsequent sibling inside `:has(~ .wrap .foo)` -> walk mutated node's
    /// ancestors and check all preceding siblings of each ancestor.
    SubsequentSiblingDescendant,
}

/// Feature key extracted from the subject compound of a `:has()` relative selector.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HasFeatureKey {
    /// Element tag name (lowercase, e.g., `"img"`, `"input"`).
    Tag(String),
    /// Class token (e.g., `"active"`, `"badge"`).
    Class(String),
    /// Element ID (e.g., `"hero"`).
    Id(String),
    /// Attribute name (lowercase, e.g., `"disabled"`, `"data-open"`).
    Attribute(String),
    /// Dynamic pseudo-class name (lowercase, e.g., `"checked"`, `"hover"`, `"invalid"`).
    PseudoClass(String),
    /// Universal trigger (`*`), fired on any structural insertion/removal.
    Universal,
}

/// Lightweight parsed compound selector for fast element matching on `HasDomTree`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SimpleCompoundMatcher {
    /// Optional tag name requirement (lowercase).
    pub tag: Option<String>,
    /// Optional ID requirement.
    pub id: Option<String>,
    /// Required class names.
    pub classes: Vec<String>,
    /// Required attribute names (presence check, or `(name, Some(expected_val))`).
    pub attributes: Vec<(String, Option<String>)>,
    /// Required pseudo-classes (e.g. `checked`, `hover`, `focus`, `invalid`).
    pub pseudo_classes: Vec<String>,
}

impl SimpleCompoundMatcher {
    /// Parses a single compound selector (e.g., `"input#email.valid[required]:focus"`).
    pub fn parse(compound: &str) -> Self {
        let mut m = Self::default();
        let bytes = compound.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() || b == b'*' {
                i += 1;
                continue;
            }
            if b == b'#' {
                i += 1;
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                if i > start {
                    m.id = Some(compound[start..i].to_string());
                }
                continue;
            }
            if b == b'.' {
                i += 1;
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                if i > start {
                    m.classes.push(compound[start..i].to_string());
                }
                continue;
            }
            if b == b'[' {
                let end = skip_balanced_bracket(compound, i);
                let inner = compound[i + 1..end.saturating_sub(1)].trim();
                if let Some((attr_name, attr_val)) = inner.split_once('=') {
                    let clean_name = attr_name
                        .trim()
                        .trim_end_matches(['~', '|', '^', '$', '*'])
                        .trim()
                        .to_ascii_lowercase();
                    let clean_val = attr_val
                        .trim()
                        .trim_matches(['"', '\''])
                        .to_string();
                    if !clean_name.is_empty() {
                        m.attributes.push((clean_name, Some(clean_val)));
                    }
                } else if !inner.is_empty() {
                    m.attributes.push((inner.to_ascii_lowercase(), None));
                }
                i = end;
                continue;
            }
            if b == b':' {
                let is_double = i + 1 < len && bytes[i + 1] == b':';
                i += if is_double { 2 } else { 1 };
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                let name = compound[start..i].to_ascii_lowercase();
                if i < len && bytes[i] == b'(' {
                    let (_, next_i) = read_balanced_paren_slice(compound, i);
                    i = next_i;
                } else if !is_double && !name.is_empty() {
                    m.pseudo_classes.push(name);
                }
                continue;
            }
            if is_ident_byte(b) {
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                m.tag = Some(compound[start..i].to_ascii_lowercase());
                continue;
            }
            i += 1;
        }
        m
    }

    /// Returns `true` if `node` satisfies all requirements of this compound selector.
    pub fn matches(&self, node: &HasDomNode) -> bool {
        if let Some(ref tag) = self.tag
            && node.tag != *tag
        {
            return false;
        }
        if let Some(ref id) = self.id
            && node.id.as_deref() != Some(id.as_str())
        {
            return false;
        }
        for cls in &self.classes {
            if !node.classes.contains(cls) {
                return false;
            }
        }
        for (attr, expected) in &self.attributes {
            match node.attributes.get(attr) {
                None => return false,
                Some(actual) => {
                    if let Some(exp) = expected
                        && actual != exp
                    {
                        return false;
                    }
                }
            }
        }
        for pseudo in &self.pseudo_classes {
            if !node.pseudo_classes.contains(pseudo) {
                return false;
            }
        }
        true
    }

    /// Extracts all `HasFeatureKey`s from this compound selector for reverse indexing.
    pub fn extract_feature_keys(&self) -> Vec<HasFeatureKey> {
        let mut keys = Vec::new();
        if let Some(ref id) = self.id {
            keys.push(HasFeatureKey::Id(id.clone()));
        }
        for cls in &self.classes {
            keys.push(HasFeatureKey::Class(cls.clone()));
        }
        for (attr, _) in &self.attributes {
            keys.push(HasFeatureKey::Attribute(attr.clone()));
        }
        for pseudo in &self.pseudo_classes {
            keys.push(HasFeatureKey::PseudoClass(pseudo.clone()));
        }
        if let Some(ref tag) = self.tag {
            keys.push(HasFeatureKey::Tag(tag.clone()));
        }
        if keys.is_empty() {
            keys.push(HasFeatureKey::Universal);
        }
        keys
    }
}

/// Indexed `:has(...)` dependency entry stored in `HasInvalidationGraph`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HasRuleEntry {
    /// Source rule ID.
    pub rule_id: u32,
    /// Full original selector containing `:has(...)`.
    pub full_selector: String,
    /// Anchor compound selector directly owning `:has(...)` (e.g., `.card` in `.card:has(> .badge)`).
    pub anchor_selector: String,
    /// Pre-parsed anchor matcher for fast pruning during ancestor/sibling walks.
    pub anchor_matcher: SimpleCompoundMatcher,
    /// Individual relative selector inside `:has(...)` (e.g., `> .badge.active`).
    pub relative_selector: String,
    /// Traversal axis from mutated node back to candidate anchor(s).
    pub dependency_kind: HasDependencyKind,
    /// Feature keys that can trigger this `:has()` dependency.
    pub trigger_keys: Vec<HasFeatureKey>,
    /// `true` when the `:has()` anchor is an ancestor/sibling of the actual rule subject
    /// (e.g., `.form:has(:invalid) .submit-btn`), requiring subtree restyle on anchor change.
    pub requires_subtree_restyle: bool,
}

/// Per-node bitflag hints accelerating `:has()` invalidation pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HasNodeHints(u8);

impl HasNodeHints {
    /// Node is inside a subtree rooted at an anchor with a `Descendant` or `Child` `:has()` rule.
    pub const IN_ANCESTOR_HAS_SUBTREE: u8 = 1 << 0;
    /// Node has a preceding sibling that is an anchor with a sibling `:has()` rule.
    pub const HAS_SIBLING_ANCHOR: u8 = 1 << 1;
    /// Node itself matches a registered `:has()` anchor selector.
    pub const IS_HAS_ANCHOR: u8 = 1 << 2;

    /// Returns `true` if `flag` is set.
    #[inline]
    pub const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }

    /// Sets `flag`.
    #[inline]
    pub fn insert(&mut self, flag: u8) {
        self.0 |= flag;
    }

    /// Clears all flags.
    #[inline]
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

/// A DOM element node in `HasDomTree` with O(1) parent/sibling/child links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HasDomNode {
    /// Element identifier.
    pub id_key: ElementId,
    /// Lowercase tag name (e.g., `"div"`, `"section"`, `"input"`).
    pub tag: String,
    /// Optional HTML `id` attribute.
    pub id: Option<String>,
    /// Set of CSS class tokens.
    pub classes: HashSet<String>,
    /// Lowercase HTML attributes.
    pub attributes: HashMap<String, String>,
    /// Active dynamic pseudo-classes (`"checked"`, `"hover"`, `"focus"`, `"invalid"`, etc.).
    pub pseudo_classes: HashSet<String>,
    /// Parent element.
    pub parent: Option<ElementId>,
    /// Immediate previous sibling.
    pub prev_sibling: Option<ElementId>,
    /// Immediate next sibling.
    pub next_sibling: Option<ElementId>,
    /// First child element.
    pub first_child: Option<ElementId>,
    /// Last child element.
    pub last_child: Option<ElementId>,
    /// Cached `:has()` invalidation hints.
    pub hints: HasNodeHints,
}

impl HasDomNode {
    /// Creates a new detached DOM node with the given element ID and tag name.
    pub fn new(id_key: ElementId, tag: impl Into<String>) -> Self {
        Self {
            id_key,
            tag: tag.into().to_ascii_lowercase(),
            id: None,
            classes: HashSet::new(),
            attributes: HashMap::new(),
            pseudo_classes: HashSet::new(),
            parent: None,
            prev_sibling: None,
            next_sibling: None,
            first_child: None,
            last_child: None,
            hints: HasNodeHints::default(),
        }
    }
}

/// Arena-backed DOM tree tailored for fast `:has()` invalidation and forward evaluation.
#[derive(Debug, Clone, Default)]
pub struct HasDomTree {
    nodes: HashMap<ElementId, HasDomNode>,
    root: Option<ElementId>,
    hints_indexed: bool,
}

impl HasDomTree {
    /// Creates an empty `HasDomTree`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a root element into the tree.
    pub fn set_root(&mut self, node: HasDomNode) {
        let id = node.id_key;
        self.nodes.insert(id, node);
        self.root = Some(id);
        self.hints_indexed = false;
    }

    /// Appends `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: ElementId, mut child: HasDomNode) {
        let child_id = child.id_key;
        let prev_last = self.nodes.get(&parent).and_then(|p| p.last_child);
        child.parent = Some(parent);
        child.prev_sibling = prev_last;
        child.next_sibling = None;

        if let Some(prev_id) = prev_last
            && let Some(prev_node) = self.nodes.get_mut(&prev_id)
        {
            prev_node.next_sibling = Some(child_id);
        }
        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            if parent_node.first_child.is_none() {
                parent_node.first_child = Some(child_id);
            }
            parent_node.last_child = Some(child_id);
        }
        self.nodes.insert(child_id, child);
    }

    /// Detaches `node_id` from its parent and siblings, returning `(former_parent, former_prev_sibling)`.
    pub fn remove_node(
        &mut self,
        node_id: ElementId,
    ) -> Option<(ElementId, Option<ElementId>)> {
        let (parent, prev, next) = {
            let n = self.nodes.get(&node_id)?;
            (n.parent?, n.prev_sibling, n.next_sibling)
        };
        if let Some(p_id) = prev
            && let Some(p_node) = self.nodes.get_mut(&p_id)
        {
            p_node.next_sibling = next;
        }
        if let Some(n_id) = next
            && let Some(n_node) = self.nodes.get_mut(&n_id)
        {
            n_node.prev_sibling = prev;
        }
        if let Some(par) = self.nodes.get_mut(&parent) {
            if par.first_child == Some(node_id) {
                par.first_child = next;
            }
            if par.last_child == Some(node_id) {
                par.last_child = prev;
            }
        }
        if let Some(n) = self.nodes.get_mut(&node_id) {
            n.parent = None;
            n.prev_sibling = None;
            n.next_sibling = None;
        }
        Some((parent, prev))
    }

    /// Returns a shared reference to a node.
    #[inline]
    pub fn get(&self, id: ElementId) -> Option<&HasDomNode> {
        self.nodes.get(&id)
    }

    /// Returns a mutable reference to a node.
    #[inline]
    pub fn get_mut(&mut self, id: ElementId) -> Option<&mut HasDomNode> {
        self.nodes.get_mut(&id)
    }

    /// Total number of nodes in the tree.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if the tree is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns the root element ID, if set.
    #[inline]
    pub const fn root(&self) -> Option<ElementId> {
        self.root
    }
}

/// DOM or style-state mutation fed into `HasInvalidationGraph::compute_invalidation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HasMutation {
    /// A class token was added to `node`.
    ClassAdded(ElementId, String),
    /// A class token was removed from `node`.
    ClassRemoved(ElementId, String),
    /// An attribute on `node` was added, changed, or removed.
    AttributeChanged(ElementId, String),
    /// An element's `id` attribute changed from `old_id` to `new_id`.
    IdChanged(ElementId, Option<String>, Option<String>),
    /// A dynamic pseudo-class (e.g., `"checked"`, `"hover"`, `"invalid"`) toggled on `node`.
    PseudoClassToggled(ElementId, String),
    /// `node` was inserted as a child of `parent`.
    NodeInserted {
        /// Newly inserted element.
        node: ElementId,
        /// Parent element receiving `node`.
        parent: ElementId,
    },
    /// `node` was removed from `former_parent`.
    NodeRemoved {
        /// Removed element (still queryable in `tree` or carrying its features).
        node: ElementId,
        /// Former parent element.
        former_parent: ElementId,
        /// Former immediate previous sibling, if any.
        former_prev_sibling: Option<ElementId>,
    },
}

/// Performance and diagnostic counters for a single `:has()` invalidation pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HasInvalidationStats {
    /// Number of candidate `:has()` rule entries retrieved from the reverse index.
    pub candidate_rules_checked: usize,
    /// Number of DOM nodes inspected during ancestor/sibling walks.
    pub nodes_visited: usize,
    /// Number of unique anchor elements invalidated.
    pub anchors_invalidated: usize,
    /// Number of walks pruned early via `HasNodeHints`.
    pub hints_pruned: usize,
}

/// Output of `HasInvalidationGraph::compute_invalidation`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HasInvalidationResult {
    /// Anchor elements whose `:has()` match state must be re-evaluated.
    pub invalidated_anchors: Vec<ElementId>,
    /// Anchor elements whose descendant subtrees also need restyling (non-subject `:has()`).
    pub subtree_restyle_roots: Vec<ElementId>,
    /// Rule IDs implicated by this mutation.
    pub affected_rule_ids: Vec<u32>,
    /// Instrumentation counters.
    pub stats: HasInvalidationStats,
}

/// Fast reverse dependency graph for incremental Selectors Level 4 `:has()` invalidation,
/// paired with a forward `:has()` evaluator.
#[derive(Debug, Clone, Default)]
pub struct HasInvalidationGraph {
    entries: Vec<HasRuleEntry>,
    reverse_index: HashMap<HasFeatureKey, Vec<usize>>,
    has_universal_entries: Vec<usize>,
}

impl HasInvalidationGraph {
    /// Creates an empty `HasInvalidationGraph`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of indexed `:has()` dependency entries.
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Returns all indexed `HasRuleEntry` items.
    #[inline]
    pub fn entries(&self) -> &[HasRuleEntry] {
        &self.entries
    }

    /// Parses all `:has(...)` clauses in `selector` and registers their reverse dependencies.
    /// Returns the number of `:has()` dependency entries added.
    pub fn register_selector(&mut self, rule_id: u32, selector: &str) -> usize {
        let mut added = 0usize;
        for single in split_top_level_commas(selector) {
            let trimmed = single.trim();
            if trimmed.is_empty() {
                continue;
            }
            added += self.register_single_complex_selector(rule_id, trimmed);
        }
        added
    }

    fn register_single_complex_selector(&mut self, rule_id: u32, selector: &str) -> usize {
        let mut added = 0usize;
        let bytes = selector.as_bytes();
        let mut search_from = 0usize;

        while let Some(rel_pos) = selector[search_from..].find(":has(") {
            let has_start = search_from + rel_pos;
            let paren_open = has_start + 4;
            let (inner, after_paren) = read_balanced_paren_slice(selector, paren_open);

            // Determine the anchor compound selector immediately preceding `:has(`.
            let anchor_selector = extract_anchor_compound(selector, has_start);
            let anchor_matcher = SimpleCompoundMatcher::parse(&anchor_selector);

            // If there is a combinator after `:has(...)` (e.g. `.form:has(:invalid) .btn`),
            // invalidating the anchor also requires restyling its descendant/sibling subtree.
            let trailing = selector[after_paren..].trim();
            let requires_subtree_restyle = !trailing.is_empty()
                && (trailing.starts_with('>')
                    || trailing.starts_with('+')
                    || trailing.starts_with('~')
                    || selector[after_paren..].starts_with(char::is_whitespace));

            for rel_sel_raw in split_top_level_commas(inner) {
                let rel_sel = rel_sel_raw.trim();
                if rel_sel.is_empty() {
                    continue;
                }
                let dep_kind = classify_relative_selector_dependency(rel_sel);
                let subject_compound = extract_rightmost_compound(rel_sel);
                let subject_matcher = SimpleCompoundMatcher::parse(&subject_compound);
                let trigger_keys = subject_matcher.extract_feature_keys();

                let entry_idx = self.entries.len();
                let entry = HasRuleEntry {
                    rule_id,
                    full_selector: selector.to_string(),
                    anchor_selector: anchor_selector.clone(),
                    anchor_matcher: anchor_matcher.clone(),
                    relative_selector: rel_sel.to_string(),
                    dependency_kind: dep_kind,
                    trigger_keys: trigger_keys.clone(),
                    requires_subtree_restyle,
                };
                self.entries.push(entry);

                for key in trigger_keys {
                    if key == HasFeatureKey::Universal {
                        self.has_universal_entries.push(entry_idx);
                    } else {
                        self.reverse_index.entry(key).or_default().push(entry_idx);
                    }
                }
                added += 1;
            }

            if after_paren <= has_start || after_paren >= bytes.len() {
                break;
            }
            search_from = after_paren;
        }
        added
    }

    /// Indexes per-node `HasNodeHints` across `tree` so mutations in subtrees with no
    /// `:has()` anchors bail out in O(1).
    pub fn index_tree_hints(&self, tree: &mut HasDomTree) {
        let all_ids: Vec<ElementId> = tree.nodes.keys().copied().collect();
        for id in &all_ids {
            if let Some(n) = tree.nodes.get_mut(id) {
                n.hints.clear();
            }
        }

        // Identify all nodes matching at least one anchor and mark their affected regions.
        let mut ancestor_roots = Vec::new();
        let mut sibling_anchors = Vec::new();

        for id in &all_ids {
            let Some(node) = tree.nodes.get(id) else {
                continue;
            };
            let mut is_ancestor_anchor = false;
            let mut is_sibling_anchor = false;
            for entry in &self.entries {
                if entry.anchor_matcher.matches(node) {
                    match entry.dependency_kind {
                        HasDependencyKind::Descendant | HasDependencyKind::Child => {
                            is_ancestor_anchor = true;
                        }
                        HasDependencyKind::NextSibling
                        | HasDependencyKind::SubsequentSibling
                        | HasDependencyKind::NextSiblingDescendant
                        | HasDependencyKind::SubsequentSiblingDescendant => {
                            is_sibling_anchor = true;
                        }
                    }
                }
            }
            if (is_ancestor_anchor || is_sibling_anchor)
                && let Some(n) = tree.nodes.get_mut(id)
            {
                n.hints.insert(HasNodeHints::IS_HAS_ANCHOR);
            }
            if is_ancestor_anchor {
                ancestor_roots.push(*id);
            }
            if is_sibling_anchor {
                sibling_anchors.push(*id);
            }
        }

        // Propagate `IN_ANCESTOR_HAS_SUBTREE` down from ancestor anchors.
        let mut stack = Vec::new();
        for root_id in ancestor_roots {
            if let Some(first_child) = tree.nodes.get(&root_id).and_then(|n| n.first_child) {
                stack.push(first_child);
            }
            while let Some(curr) = stack.pop() {
                let (already_marked, first_child, next_sib) = match tree.nodes.get_mut(&curr) {
                    Some(n) => {
                        let already = n.hints.contains(HasNodeHints::IN_ANCESTOR_HAS_SUBTREE);
                        n.hints.insert(HasNodeHints::IN_ANCESTOR_HAS_SUBTREE);
                        (already, n.first_child, n.next_sibling)
                    }
                    None => continue,
                };
                if let Some(ns) = next_sib {
                    stack.push(ns);
                }
                if !already_marked
                    && let Some(fc) = first_child
                {
                    stack.push(fc);
                }
            }
        }

        // Propagate `HAS_SIBLING_ANCHOR` forward across following siblings and their subtrees.
        for anchor_id in sibling_anchors {
            let mut sib = tree.nodes.get(&anchor_id).and_then(|n| n.next_sibling);
            while let Some(sid) = sib {
                let (next_s, first_c) = match tree.nodes.get_mut(&sid) {
                    Some(n) => {
                        n.hints.insert(HasNodeHints::HAS_SIBLING_ANCHOR);
                        (n.next_sibling, n.first_child)
                    }
                    None => break,
                };
                if let Some(fc) = first_c {
                    stack.push(fc);
                    while let Some(curr) = stack.pop() {
                        if let Some(n) = tree.nodes.get_mut(&curr) {
                            let already = n.hints.contains(HasNodeHints::HAS_SIBLING_ANCHOR);
                            n.hints.insert(HasNodeHints::HAS_SIBLING_ANCHOR);
                            if let Some(ns) = n.next_sibling {
                                stack.push(ns);
                            }
                            if !already
                                && let Some(c) = n.first_child
                            {
                                stack.push(c);
                            }
                        }
                    }
                }
                sib = next_s;
            }
        }

        tree.hints_indexed = true;
    }

    /// Computes the exact set of `:has()` anchor elements invalidated by `mutation`.
    pub fn compute_invalidation(
        &self,
        tree: &HasDomTree,
        mutation: &HasMutation,
    ) -> HasInvalidationResult {
        let mut result = HasInvalidationResult::default();
        if self.entries.is_empty() {
            return result;
        }

        // Step 1: Collect feature keys affected by this mutation and the starting node context.
        let mut lookup_keys = Vec::new();
        let (target_node, explicit_parent, explicit_prev_sib) = match mutation {
            HasMutation::ClassAdded(id, cls) | HasMutation::ClassRemoved(id, cls) => {
                lookup_keys.push(HasFeatureKey::Class(cls.clone()));
                (*id, None, None)
            }
            HasMutation::AttributeChanged(id, attr) => {
                lookup_keys.push(HasFeatureKey::Attribute(attr.to_ascii_lowercase()));
                (*id, None, None)
            }
            HasMutation::IdChanged(id, old_id, new_id) => {
                if let Some(o) = old_id {
                    lookup_keys.push(HasFeatureKey::Id(o.clone()));
                }
                if let Some(n) = new_id {
                    lookup_keys.push(HasFeatureKey::Id(n.clone()));
                }
                (*id, None, None)
            }
            HasMutation::PseudoClassToggled(id, pseudo) => {
                lookup_keys.push(HasFeatureKey::PseudoClass(pseudo.to_ascii_lowercase()));
                (*id, None, None)
            }
            HasMutation::NodeInserted { node, parent } => {
                if let Some(n) = tree.get(*node) {
                    collect_node_feature_keys(n, &mut lookup_keys);
                }
                lookup_keys.push(HasFeatureKey::Universal);
                (*node, Some(*parent), tree.get(*node).and_then(|n| n.prev_sibling))
            }
            HasMutation::NodeRemoved {
                node,
                former_parent,
                former_prev_sibling,
            } => {
                if let Some(n) = tree.get(*node) {
                    collect_node_feature_keys(n, &mut lookup_keys);
                }
                lookup_keys.push(HasFeatureKey::Universal);
                (*node, Some(*former_parent), *former_prev_sibling)
            }
        };

        // Step 2: Gather deduplicated candidate entry indices from the reverse index.
        let mut candidate_indices = Vec::new();
        let mut seen_entry = HashSet::new();
        for key in &lookup_keys {
            if *key == HasFeatureKey::Universal {
                for &idx in &self.has_universal_entries {
                    if seen_entry.insert(idx) {
                        candidate_indices.push(idx);
                    }
                }
            } else if let Some(indices) = self.reverse_index.get(key) {
                for &idx in indices {
                    if seen_entry.insert(idx) {
                        candidate_indices.push(idx);
                    }
                }
            }
        }
        result.stats.candidate_rules_checked = candidate_indices.len();
        if candidate_indices.is_empty() {
            return result;
        }

        // Step 3: Walk the required DOM axes for each candidate entry.
        let node_hints = tree.get(target_node).map(|n| n.hints);
        let mut invalidated_set = HashSet::new();
        let mut subtree_set = HashSet::new();
        let mut rule_id_set = HashSet::new();

        let direct_parent = explicit_parent.or_else(|| tree.get(target_node).and_then(|n| n.parent));
        let direct_prev_sib =
            explicit_prev_sib.or_else(|| tree.get(target_node).and_then(|n| n.prev_sibling));

        for entry_idx in candidate_indices {
            let entry = &self.entries[entry_idx];

            // Fast O(1) hint pruning when tree hints are up-to-date.
            if tree.hints_indexed
                && let Some(hints) = node_hints
            {
                let pruned = match entry.dependency_kind {
                    HasDependencyKind::Descendant | HasDependencyKind::Child => {
                        !hints.contains(HasNodeHints::IN_ANCESTOR_HAS_SUBTREE)
                    }
                    HasDependencyKind::NextSibling
                    | HasDependencyKind::SubsequentSibling
                    | HasDependencyKind::NextSiblingDescendant
                    | HasDependencyKind::SubsequentSiblingDescendant => {
                        !hints.contains(HasNodeHints::HAS_SIBLING_ANCHOR)
                    }
                };
                if pruned && explicit_parent.is_none() {
                    result.stats.hints_pruned += 1;
                    continue;
                }
            }

            let mut check_anchor = |cand_id: ElementId| {
                result.stats.nodes_visited += 1;
                if let Some(cand_node) = tree.get(cand_id)
                    && entry.anchor_matcher.matches(cand_node)
                {
                    if invalidated_set.insert(cand_id) {
                        result.invalidated_anchors.push(cand_id);
                    }
                    if entry.requires_subtree_restyle && subtree_set.insert(cand_id) {
                        result.subtree_restyle_roots.push(cand_id);
                    }
                    if rule_id_set.insert(entry.rule_id) {
                        result.affected_rule_ids.push(entry.rule_id);
                    }
                }
            };

            match entry.dependency_kind {
                HasDependencyKind::Child => {
                    if let Some(par) = direct_parent {
                        check_anchor(par);
                    }
                }
                HasDependencyKind::Descendant => {
                    let mut cur = direct_parent;
                    let mut guard = 0usize;
                    while let Some(anc) = cur {
                        check_anchor(anc);
                        guard += 1;
                        if guard > 4096 {
                            break;
                        }
                        cur = tree.get(anc).and_then(|n| n.parent);
                    }
                }
                HasDependencyKind::NextSibling => {
                    if let Some(ps) = direct_prev_sib {
                        check_anchor(ps);
                    }
                }
                HasDependencyKind::SubsequentSibling => {
                    let mut cur = direct_prev_sib;
                    let mut guard = 0usize;
                    while let Some(ps) = cur {
                        check_anchor(ps);
                        guard += 1;
                        if guard > 65_536 {
                            break;
                        }
                        cur = tree.get(ps).and_then(|n| n.prev_sibling);
                    }
                }
                HasDependencyKind::NextSiblingDescendant => {
                    // Check `prev_sibling` of target AND `prev_sibling` of every ancestor.
                    if let Some(ps) = direct_prev_sib {
                        check_anchor(ps);
                    }
                    let mut cur = direct_parent;
                    let mut guard = 0usize;
                    while let Some(anc) = cur {
                        if let Some(ps) = tree.get(anc).and_then(|n| n.prev_sibling) {
                            check_anchor(ps);
                        }
                        guard += 1;
                        if guard > 4096 {
                            break;
                        }
                        cur = tree.get(anc).and_then(|n| n.parent);
                    }
                }
                HasDependencyKind::SubsequentSiblingDescendant => {
                    // Check all preceding siblings of target AND all preceding siblings of every ancestor.
                    let mut ps_cur = direct_prev_sib;
                    while let Some(ps) = ps_cur {
                        check_anchor(ps);
                        ps_cur = tree.get(ps).and_then(|n| n.prev_sibling);
                    }
                    let mut anc_cur = direct_parent;
                    let mut guard = 0usize;
                    while let Some(anc) = anc_cur {
                        let mut p = tree.get(anc).and_then(|n| n.prev_sibling);
                        while let Some(ps) = p {
                            check_anchor(ps);
                            p = tree.get(ps).and_then(|n| n.prev_sibling);
                        }
                        guard += 1;
                        if guard > 4096 {
                            break;
                        }
                        anc_cur = tree.get(anc).and_then(|n| n.parent);
                    }
                }
            }
        }

        result.stats.anchors_invalidated = result.invalidated_anchors.len();
        result
    }

    /// Evaluates whether `anchor` currently matches `:has(<relative_selector_list>)` in `tree`.
    pub fn evaluate_has(
        &self,
        tree: &HasDomTree,
        anchor: ElementId,
        relative_selector_list: &str,
    ) -> bool {
        for rel in split_top_level_commas(relative_selector_list) {
            let trimmed = rel.trim();
            if trimmed.is_empty() {
                continue;
            }
            let steps = parse_relative_selector_chain(trimmed);
            if !steps.is_empty() && eval_relative_chain(tree, anchor, &steps) {
                return true;
            }
        }
        false
    }
}

/// Combinator step inside a `:has()` relative selector chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelativeCombinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Debug, Clone)]
struct RelativeStep {
    combinator: RelativeCombinator,
    matcher: SimpleCompoundMatcher,
}

fn parse_relative_selector_chain(rel_sel: &str) -> Vec<RelativeStep> {
    let mut steps = Vec::new();
    let bytes = rel_sel.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut next_comb = RelativeCombinator::Descendant;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        match bytes[i] {
            b'>' => {
                next_comb = RelativeCombinator::Child;
                i += 1;
                continue;
            }
            b'+' => {
                next_comb = RelativeCombinator::NextSibling;
                i += 1;
                continue;
            }
            b'~' => {
                next_comb = RelativeCombinator::SubsequentSibling;
                i += 1;
                continue;
            }
            _ => {}
        }

        // Read compound selector until whitespace or combinator at depth 0.
        let start = i;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut quote: Option<u8> = None;
        while i < len {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b'[' => bracket += 1,
                b']' => bracket = bracket.saturating_sub(1),
                b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' if paren == 0 && bracket == 0 => {
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let compound = rel_sel[start..i].trim();
        if !compound.is_empty() {
            steps.push(RelativeStep {
                combinator: next_comb,
                matcher: SimpleCompoundMatcher::parse(compound),
            });
            next_comb = RelativeCombinator::Descendant;
        }
    }
    steps
}

fn eval_relative_chain(tree: &HasDomTree, current: ElementId, steps: &[RelativeStep]) -> bool {
    let Some((first, rest)) = steps.split_first() else {
        return true;
    };
    let check_candidate = |cand: ElementId| -> bool {
        let Some(node) = tree.get(cand) else {
            return false;
        };
        if !first.matcher.matches(node) {
            return false;
        }
        if rest.is_empty() {
            true
        } else {
            eval_relative_chain(tree, cand, rest)
        }
    };

    match first.combinator {
        RelativeCombinator::Child => {
            let mut cur = tree.get(current).and_then(|n| n.first_child);
            while let Some(cid) = cur {
                if check_candidate(cid) {
                    return true;
                }
                cur = tree.get(cid).and_then(|n| n.next_sibling);
            }
            false
        }
        RelativeCombinator::Descendant => {
            let mut stack = Vec::new();
            if let Some(fc) = tree.get(current).and_then(|n| n.first_child) {
                stack.push(fc);
            }
            while let Some(cid) = stack.pop() {
                if check_candidate(cid) {
                    return true;
                }
                if let Some(n) = tree.get(cid) {
                    if let Some(ns) = n.next_sibling {
                        stack.push(ns);
                    }
                    if let Some(fc) = n.first_child {
                        stack.push(fc);
                    }
                }
            }
            false
        }
        RelativeCombinator::NextSibling => {
            if let Some(ns) = tree.get(current).and_then(|n| n.next_sibling) {
                check_candidate(ns)
            } else {
                false
            }
        }
        RelativeCombinator::SubsequentSibling => {
            let mut cur = tree.get(current).and_then(|n| n.next_sibling);
            while let Some(sid) = cur {
                if check_candidate(sid) {
                    return true;
                }
                cur = tree.get(sid).and_then(|n| n.next_sibling);
            }
            false
        }
    }
}

fn collect_node_feature_keys(node: &HasDomNode, out: &mut Vec<HasFeatureKey>) {
    out.push(HasFeatureKey::Tag(node.tag.clone()));
    if let Some(ref id) = node.id {
        out.push(HasFeatureKey::Id(id.clone()));
    }
    for cls in &node.classes {
        out.push(HasFeatureKey::Class(cls.clone()));
    }
    for attr in node.attributes.keys() {
        out.push(HasFeatureKey::Attribute(attr.clone()));
    }
    for pseudo in &node.pseudo_classes {
        out.push(HasFeatureKey::PseudoClass(pseudo.clone()));
    }
}

fn extract_anchor_compound(selector: &str, has_pos: usize) -> String {
    let prefix = selector[..has_pos].trim_end();
    if prefix.is_empty() {
        return "*".to_string();
    }
    let bytes = prefix.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => paren += 1,
            b'(' => paren = paren.saturating_sub(1),
            b']' => bracket += 1,
            b'[' => bracket = bracket.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' if paren == 0 && bracket == 0 => {
                let comp = prefix[i + 1..].trim();
                return if comp.is_empty() {
                    "*".to_string()
                } else {
                    comp.to_string()
                };
            }
            _ => {}
        }
    }
    prefix.to_string()
}

fn classify_relative_selector_dependency(rel_sel: &str) -> HasDependencyKind {
    let steps = parse_relative_selector_chain(rel_sel);
    if steps.is_empty() {
        return HasDependencyKind::Descendant;
    }
    let first_comb = steps[0].combinator;
    let has_descendant_tail = steps.len() > 1
        && steps[1..].iter().any(|s| {
            matches!(
                s.combinator,
                RelativeCombinator::Child | RelativeCombinator::Descendant
            )
        });

    match first_comb {
        RelativeCombinator::Child => {
            if steps.len() == 1 {
                HasDependencyKind::Child
            } else {
                HasDependencyKind::Descendant
            }
        }
        RelativeCombinator::Descendant => HasDependencyKind::Descendant,
        RelativeCombinator::NextSibling => {
            if has_descendant_tail {
                HasDependencyKind::NextSiblingDescendant
            } else if steps.len() == 1 {
                HasDependencyKind::NextSibling
            } else {
                HasDependencyKind::SubsequentSibling
            }
        }
        RelativeCombinator::SubsequentSibling => {
            if has_descendant_tail {
                HasDependencyKind::SubsequentSiblingDescendant
            } else {
                HasDependencyKind::SubsequentSibling
            }
        }
    }
}

fn extract_rightmost_compound(rel_sel: &str) -> String {
    let trimmed = rel_sel.trim();
    let bytes = trimmed.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => paren += 1,
            b'(' => paren = paren.saturating_sub(1),
            b']' => bracket += 1,
            b'[' => bracket = bracket.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' if paren == 0 && bracket == 0 => {
                return trimmed[i + 1..].trim().to_string();
            }
            _ => {}
        }
    }
    trimmed.to_string()
}
