//! Phase 7/10 Part A — Modern CSS Layout Engine (`C-11..C-24`).
//!
//! Implements seven self-contained, `f64`-precision, overflow-safe modern CSS layout
//! subsystems designed for the Nirvana Browser Engine:
//!
//! 1. **CSS Grid Level 2 `subgrid`** (`SubgridSolver`, `ParentGridTracks`,
//!    `SubgridDefinition`, `SubgridItem`, `ResolvedSubgrid`) — parent track inheritance,
//!    merged named line sets with `repeat(auto-fill, ...)` expansion, edge margin/border/
//!    padding (MBE) contributions, `gap` overrides, intrinsic feedback, and nested subgrids.
//! 2. **`flex-basis: content` & `aspect-ratio` Flex Sizing** (`FlexBasisContentSolver`,
//!    `FlexItemSpec`, `ResolvedFlexLine`) — intrinsic `min-content`/`max-content` basis,
//!    cross-axis `aspect-ratio` transfer, `min-width: auto` clamping, iterative
//!    `flex-grow`/`flex-shrink` freezing loop, and multi-line `gap`.
//! 3. **Multi-Axis `position: sticky`** (`MultiAxisStickyResolver`, `StickyBoxSpec`,
//!    `ScrollContainerClip`) — simultaneous `top`/`bottom`/`left`/`right` insets, nested
//!    scrollport chains, containing-block clamping, and 2D table sticky headers.
//! 4. **`display: contents` Box Splicer** (`DisplayContentsSplicer`, `LogicalBoxNode`,
//!    `SplicedChild`) — splicing descendants directly into parent flex/grid/block/table/ruby
//!    formatting contexts while preserving CSS inheritance, pseudo-elements, and counters.
//! 5. **CSS `text-wrap: balance` & `text-wrap: pretty`** (`BalancedLineBreaker`,
//!    `WordToken`, `LineBreakMode`, `BalancedLines`) — Knuth-Plass-style dynamic programming
//!    line breaking minimizing sum-of-squared-slack (`balance`, up to 6 lines) and avoiding
//!    short last-line orphans (`pretty`).
//! 6. **CSS `<ruby>` Layout** (`RubyLayoutEngine`, `RubyPair`, `RubyPosition`, `RubyAlign`,
//!    `LaidOutRuby`) — ruby base/annotation pairing, `over`/`under`/`alternate`/`inter-character`
//!    placement, `start`/`center`/`space-between`/`space-around` distribution, and overhang
//!    clamping.
//! 7. **`f64` Overflow-Safe Layout Audit** (`LayoutF64Auditor`) — recursive validation and
//!    sanitization for `NaN`, `±Inf`, `f32` saturation overflow, subnormals, and negative
//!    dimensions across layout trees and all modern layout outputs.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

// ============================================================================
// Shared Geometry, Alignment, and Numeric Safety Primitives
// ============================================================================

/// Default upper bound for layout coordinates that remain safely representable
/// in `f32` GPU/compositor pipelines without precision collapse or `f32::INFINITY`.
pub const DEFAULT_SAFE_COORD_LIMIT: f64 = 1.0e7;

/// Hard upper bound corresponding to `f32::MAX` (~3.4028e38), beyond which casting
/// `f64 as f32` saturates to `±inf`.
pub const F32_SATURATION_LIMIT: f64 = 3.4e38;

/// Numeric comparison epsilon used across track sizing and line-breaking solvers.
pub const LAYOUT_EPSILON: f64 = 1.0e-6;

/// An axis-aligned 2D point in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutPoint {
    pub x: f64,
    pub y: f64,
}

impl LayoutPoint {
    /// Creates a new point.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Returns the origin `(0.0, 0.0)`.
    #[inline]
    pub const fn zero() -> Self {
        Self { x: 0.0, y: 0.0 }
    }

    /// Translates the point by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }

    /// Returns true if both coordinates are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A 2D size in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutSize {
    pub width: f64,
    pub height: f64,
}

impl LayoutSize {
    /// Creates a new size.
    #[inline]
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }

    /// Returns a zero size `(0.0, 0.0)`.
    #[inline]
    pub const fn zero() -> Self {
        Self {
            width: 0.0,
            height: 0.0,
        }
    }

    /// Clamps negative dimensions to zero.
    #[inline]
    pub fn non_negative(self) -> Self {
        Self {
            width: if self.width.is_finite() {
                self.width.max(0.0)
            } else {
                0.0
            },
            height: if self.height.is_finite() {
                self.height.max(0.0)
            } else {
                0.0
            },
        }
    }

    /// Returns true if both dimensions are finite and non-negative.
    #[inline]
    pub fn is_valid(self) -> bool {
        self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
    }
}

/// An axis-aligned rectangle in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LayoutRect {
    /// Creates a new rectangle from origin and dimensions.
    #[inline]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a rectangle from left, top, right, bottom coordinates.
    #[inline]
    pub fn from_ltrb(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        }
    }

    /// Returns the zero rectangle at the origin.
    #[inline]
    pub const fn zero() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        }
    }

    /// Left edge (`x`).
    #[inline]
    pub fn left(self) -> f64 {
        self.x
    }

    /// Top edge (`y`).
    #[inline]
    pub fn top(self) -> f64 {
        self.y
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

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    /// Shrinks the rectangle inward by `edges`, clamping dimensions to zero.
    #[inline]
    pub fn inset_by(self, edges: BoxEdges) -> Self {
        let new_w = (self.width - edges.horizontal()).max(0.0);
        let new_h = (self.height - edges.vertical()).max(0.0);
        Self {
            x: self.x + edges.left,
            y: self.y + edges.top,
            width: new_w,
            height: new_h,
        }
    }

    /// Expands the rectangle outward by `edges`.
    #[inline]
    pub fn outset_by(self, edges: BoxEdges) -> Self {
        Self {
            x: self.x - edges.left,
            y: self.y - edges.top,
            width: (self.width + edges.horizontal()).max(0.0),
            height: (self.height + edges.vertical()).max(0.0),
        }
    }

    /// Computes the intersection of two rectangles, returning `None` if disjoint.
    #[inline]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right >= left && bottom >= top {
            Some(Self::from_ltrb(left, top, right, bottom))
        } else {
            None
        }
    }

    /// Computes the bounding union of two rectangles.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        let left = self.left().min(other.left());
        let top = self.top().min(other.top());
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::from_ltrb(left, top, right, bottom)
    }

    /// Returns true if all fields are finite and dimensions are non-negative.
    #[inline]
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
    }
}

/// Physical four-sided box edge sizes (margin, border, or padding) in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoxEdges {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl BoxEdges {
    /// Creates uniform edge sizes on all four sides.
    #[inline]
    pub const fn uniform(v: f64) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Creates explicit edge sizes in CSS TRBL order.
    #[inline]
    pub const fn new(top: f64, right: f64, bottom: f64, left: f64) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Returns zero edges.
    #[inline]
    pub const fn zero() -> Self {
        Self::uniform(0.0)
    }

    /// Sum of left and right edges.
    #[inline]
    pub fn horizontal(self) -> f64 {
        self.left + self.right
    }

    /// Sum of top and bottom edges.
    #[inline]
    pub fn vertical(self) -> f64 {
        self.top + self.bottom
    }

    /// Component-wise addition of two `BoxEdges`.
    #[inline]
    pub fn add(self, other: Self) -> Self {
        Self {
            top: self.top + other.top,
            right: self.right + other.right,
            bottom: self.bottom + other.bottom,
            left: self.left + other.left,
        }
    }

    /// Returns start and end edge amounts along a given physical axis.
    #[inline]
    pub fn along_axis(self, horizontal: bool) -> (f64, f64) {
        if horizontal {
            (self.left, self.right)
        } else {
            (self.top, self.bottom)
        }
    }
}

/// Standard CSS Box Alignment keyword for single-axis item placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemAlignment {
    /// Align to the start edge of the alignment container.
    Start,
    /// Align to the end edge of the alignment container.
    End,
    /// Center within the alignment container.
    Center,
    /// Stretch to fill the alignment container.
    #[default]
    Stretch,
    /// Align to shared baseline.
    Baseline,
}

/// Clamps a potentially non-finite `f64` into `[-limit, limit]`.
#[inline]
pub fn sanitize_f64(value: f64, limit: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else if value == f64::INFINITY {
        limit.abs()
    } else if value == f64::NEG_INFINITY {
        -limit.abs()
    } else {
        let bound = limit.abs();
        let clamped = value.clamp(-bound, bound);
        if clamped.abs() < 1.0e-300 && clamped != 0.0 {
            0.0
        } else {
            clamped
        }
    }
}

/// Clamps a dimension value to `[0.0, limit]`, treating `NaN` or negative values as `0.0`.
#[inline]
pub fn sanitize_non_negative_f64(value: f64, limit: f64) -> f64 {
    let s = sanitize_f64(value, limit);
    s.max(0.0)
}

/// Errors that can occur in strict validation paths of modern CSS layout solvers.
#[derive(Debug, Clone, PartialEq)]
pub enum ModernLayoutError {
    /// A subgrid requested a track span outside the parent grid's resolved tracks.
    SubgridSpanOutOfBounds {
        subgrid_id: u64,
        axis: &'static str,
        start: usize,
        end: usize,
        parent_tracks: usize,
    },
    /// Maximum nesting depth exceeded (prevents stack overflow on cyclic inputs).
    MaxNestingDepthExceeded { max_depth: usize },
    /// A scroll container reference was not found in the resolver table.
    MissingScrollContainer { scroll_container_id: u64 },
    /// Invalid configuration parameter.
    InvalidConfiguration { message: String },
}

impl fmt::Display for ModernLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SubgridSpanOutOfBounds {
                subgrid_id,
                axis,
                start,
                end,
                parent_tracks,
            } => write!(
                f,
                "subgrid {subgrid_id} {axis} span ({start}..{end}) exceeds parent track count {parent_tracks}"
            ),
            Self::MaxNestingDepthExceeded { max_depth } => {
                write!(f, "layout nesting depth exceeded maximum of {max_depth}")
            }
            Self::MissingScrollContainer {
                scroll_container_id,
            } => write!(
                f,
                "scroll container {scroll_container_id} not registered in sticky resolver"
            ),
            Self::InvalidConfiguration { message } => {
                write!(f, "invalid layout configuration: {message}")
            }
        }
    }
}

impl std::error::Error for ModernLayoutError {}

// ============================================================================
// SUBSYSTEM 1: CSS Grid Level 2 `subgrid`
// ============================================================================

/// A single resolved track (column or row) from a parent CSS Grid container.
#[derive(Debug, Clone, PartialEq)]
pub struct ParentTrack {
    /// Start offset of this track relative to the parent grid content box.
    pub position: f64,
    /// Resolved breadth of this track in CSS pixels.
    pub size: f64,
    /// Minimum sizing function contribution (for intrinsic feedback).
    pub min_size: f64,
    /// Maximum growth limit (if definite).
    pub max_size: Option<f64>,
    /// Whether this track uses an intrinsic sizing function (`auto`, `min-content`, `max-content`).
    pub is_intrinsic: bool,
    /// Whether this track uses a flexible (`fr`) sizing function.
    pub is_flexible: bool,
    /// Named lines declared on the start edge of this track in the parent grid.
    pub start_line_names: Vec<String>,
    /// Named lines declared on the end edge of this track in the parent grid.
    pub end_line_names: Vec<String>,
}

impl ParentTrack {
    /// Creates a fixed-size resolved parent track at `position` with `size`.
    pub fn fixed(position: f64, size: f64) -> Self {
        Self {
            position,
            size: size.max(0.0),
            min_size: size.max(0.0),
            max_size: Some(size.max(0.0)),
            is_intrinsic: false,
            is_flexible: false,
            start_line_names: Vec::new(),
            end_line_names: Vec::new(),
        }
    }

    /// Creates an intrinsic parent track (e.g., `auto` or `minmax(min-content, max-content)`).
    pub fn intrinsic(position: f64, size: f64) -> Self {
        Self {
            position,
            size: size.max(0.0),
            min_size: 0.0,
            max_size: None,
            is_intrinsic: true,
            is_flexible: false,
            start_line_names: Vec::new(),
            end_line_names: Vec::new(),
        }
    }

    /// Attaches named lines to the start edge of this track.
    pub fn with_start_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.start_line_names = names.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches named lines to the end edge of this track.
    pub fn with_end_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.end_line_names = names.into_iter().map(Into::into).collect();
        self
    }
}

/// Complete parent grid track geometry along both column and row axes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParentGridTracks {
    /// Resolved column tracks in logical inline order.
    pub columns: Vec<ParentTrack>,
    /// Resolved row tracks in logical block order.
    pub rows: Vec<ParentTrack>,
    /// Parent grid `column-gap` in CSS pixels.
    pub column_gap: f64,
    /// Parent grid `row-gap` in CSS pixels.
    pub row_gap: f64,
    /// Optional explicit line names indexed by 1-based CSS line number for columns.
    pub extra_column_line_names: BTreeMap<usize, Vec<String>>,
    /// Optional explicit line names indexed by 1-based CSS line number for rows.
    pub extra_row_line_names: BTreeMap<usize, Vec<String>>,
}

impl ParentGridTracks {
    /// Constructs `ParentGridTracks` from uniform column and row size arrays plus gaps.
    pub fn from_sizes(
        col_sizes: &[f64],
        row_sizes: &[f64],
        column_gap: f64,
        row_gap: f64,
    ) -> Self {
        let mut columns = Vec::with_capacity(col_sizes.len());
        let mut x = 0.0;
        for (i, &w) in col_sizes.iter().enumerate() {
            let safe_w = w.max(0.0);
            columns.push(ParentTrack::fixed(x, safe_w));
            x += safe_w;
            if i + 1 < col_sizes.len() {
                x += column_gap.max(0.0);
            }
        }

        let mut rows = Vec::with_capacity(row_sizes.len());
        let mut y = 0.0;
        for (i, &h) in row_sizes.iter().enumerate() {
            let safe_h = h.max(0.0);
            rows.push(ParentTrack::fixed(y, safe_h));
            y += safe_h;
            if i + 1 < row_sizes.len() {
                y += row_gap.max(0.0);
            }
        }

        Self {
            columns,
            rows,
            column_gap: column_gap.max(0.0),
            row_gap: row_gap.max(0.0),
            extra_column_line_names: BTreeMap::new(),
            extra_row_line_names: BTreeMap::new(),
        }
    }

    /// Registers a named column line at a 1-based CSS line index.
    pub fn add_column_line_name(&mut self, line_1based: usize, name: impl Into<String>) {
        if line_1based == 0 {
            return;
        }
        let entry = self.extra_column_line_names.entry(line_1based).or_default();
        let s = name.into();
        if !entry.contains(&s) {
            entry.push(s);
        }
    }

    /// Registers a named row line at a 1-based CSS line index.
    pub fn add_row_line_name(&mut self, line_1based: usize, name: impl Into<String>) {
        if line_1based == 0 {
            return;
        }
        let entry = self.extra_row_line_names.entry(line_1based).or_default();
        let s = name.into();
        if !entry.contains(&s) {
            entry.push(s);
        }
    }

    /// Total width spanned by all column tracks and gaps.
    pub fn total_column_span(&self) -> f64 {
        match (self.columns.first(), self.columns.last()) {
            (Some(first), Some(last)) => (last.position + last.size - first.position).max(0.0),
            _ => 0.0,
        }
    }

    /// Total height spanned by all row tracks and gaps.
    pub fn total_row_span(&self) -> f64 {
        match (self.rows.first(), self.rows.last()) {
            (Some(first), Some(last)) => (last.position + last.size - first.position).max(0.0),
            _ => 0.0,
        }
    }
}

/// Specifies whether a subgrid axis inherits parent tracks (`subgrid`) or defines
/// its own independent track list.
#[derive(Debug, Clone, PartialEq)]
pub enum SubgridAxisMode {
    /// `grid-template-columns: subgrid <line-name-list>?` / `grid-template-rows: subgrid ...`.
    Subgrid {
        /// Explicit `[name1 name2]` line name lists declared on the subgrid itself,
        /// ordered from local line 1 upward.
        extra_line_names: Vec<Vec<String>>,
        /// Optional `repeat(auto-fill, [a] [b])` pattern repeating across remaining lines.
        repeat_line_names: Vec<Vec<String>>,
    },
    /// Independent (non-subgrid) axis with its own resolved track sizes.
    Independent {
        /// Explicit track sizes for this axis.
        track_sizes: Vec<f64>,
        /// Line names for each 1-based line (`track_sizes.len() + 1` entries max).
        line_names: Vec<Vec<String>>,
    },
}

impl SubgridAxisMode {
    /// Convenience constructor for plain `subgrid` with no extra line names.
    pub fn subgrid() -> Self {
        Self::Subgrid {
            extra_line_names: Vec::new(),
            repeat_line_names: Vec::new(),
        }
    }

    /// Convenience constructor for `subgrid` with explicit extra line name sets.
    pub fn subgrid_with_names(extra_line_names: Vec<Vec<String>>) -> Self {
        Self::Subgrid {
            extra_line_names,
            repeat_line_names: Vec::new(),
        }
    }

    /// Convenience constructor for an independent axis with fixed track sizes.
    pub fn independent(track_sizes: Vec<f64>) -> Self {
        Self::Independent {
            track_sizes,
            line_names: Vec::new(),
        }
    }

    /// Returns true if this axis is in subgrid mode.
    #[inline]
    pub fn is_subgrid(&self) -> bool {
        matches!(self, Self::Subgrid { .. })
    }
}

/// CSS grid line placement specification for one edge (start or end) of an item.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GridLineSpec {
    /// Automatic placement.
    #[default]
    Auto,
    /// Explicit signed 1-based line number (positive from start, negative from end).
    Line(isize),
    /// Named line lookup (with optional 1-based occurrence count, positive or negative).
    Named(String, isize),
    /// Relative span of `N` tracks (minimum 1).
    Span(usize),
    /// Span until the `N`-th occurrence of a named line.
    SpanNamed(usize, String),
}

/// Complete placement along one axis (start and end line specs).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GridAxisPlacement {
    pub start: GridLineSpec,
    pub end: GridLineSpec,
}

impl GridAxisPlacement {
    /// Automatic placement spanning 1 track.
    pub fn auto() -> Self {
        Self {
            start: GridLineSpec::Auto,
            end: GridLineSpec::Auto,
        }
    }

    /// Explicit 1-based start and end lines (e.g. `1 / 3` spans tracks 0 and 1).
    pub fn lines(start: isize, end: isize) -> Self {
        Self {
            start: GridLineSpec::Line(start),
            end: GridLineSpec::Line(end),
        }
    }

    /// Explicit start line with a track span.
    pub fn line_span(start: isize, span: usize) -> Self {
        Self {
            start: GridLineSpec::Line(start),
            end: GridLineSpec::Span(span.max(1)),
        }
    }

    /// Named start and end lines.
    pub fn named(start_name: impl Into<String>, end_name: impl Into<String>) -> Self {
        Self {
            start: GridLineSpec::Named(start_name.into(), 1),
            end: GridLineSpec::Named(end_name.into(), 1),
        }
    }
}

/// Bidirectional lookup table for merged CSS Grid named lines (1-based indices).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergedLineNameMap {
    /// Maps a line name to sorted unique 1-based line numbers.
    pub name_to_lines: BTreeMap<String, Vec<usize>>,
    /// Maps a 1-based line number to unique line names in declaration order.
    pub line_to_names: BTreeMap<usize, Vec<String>>,
    /// Total number of grid lines (`track_count + 1`).
    pub line_count: usize,
}

impl MergedLineNameMap {
    /// Creates an empty map for a grid with `track_count` tracks.
    pub fn new(track_count: usize) -> Self {
        Self {
            name_to_lines: BTreeMap::new(),
            line_to_names: BTreeMap::new(),
            line_count: track_count + 1,
        }
    }

    /// Inserts `name` at 1-based `line_index`, deduplicating both directions.
    pub fn insert(&mut self, line_index: usize, name: &str) {
        if line_index == 0 || line_index > self.line_count || name.is_empty() {
            return;
        }
        let lines = self.name_to_lines.entry(name.to_string()).or_default();
        if let Err(pos) = lines.binary_search(&line_index) {
            lines.insert(pos, line_index);
        }
        let names = self.line_to_names.entry(line_index).or_default();
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }

    /// Resolves the `occurrence`-th line (1-based; negative counts from the end)
    /// carrying `name`. Returns a 1-based line index if found.
    pub fn resolve_named_line(&self, name: &str, occurrence: isize) -> Option<usize> {
        let lines = self.name_to_lines.get(name)?;
        if lines.is_empty() {
            return None;
        }
        if occurrence > 0 {
            let idx = (occurrence as usize).saturating_sub(1);
            lines.get(idx).copied()
        } else if occurrence < 0 {
            let from_end = occurrence.unsigned_abs();
            if from_end == 0 || from_end > lines.len() {
                None
            } else {
                Some(lines[lines.len() - from_end])
            }
        } else {
            lines.first().copied()
        }
    }

    /// Finds the `count`-th named line strictly after `start_line` (1-based).
    pub fn resolve_span_named_after(
        &self,
        start_line: usize,
        name: &str,
        count: usize,
    ) -> Option<usize> {
        let lines = self.name_to_lines.get(name)?;
        let target = count.max(1);
        let mut seen = 0usize;
        for &line in lines {
            if line > start_line {
                seen += 1;
                if seen == target {
                    return Some(line);
                }
            }
        }
        None
    }

    /// Finds the `count`-th named line strictly before `end_line` (1-based).
    pub fn resolve_span_named_before(
        &self,
        end_line: usize,
        name: &str,
        count: usize,
    ) -> Option<usize> {
        let lines = self.name_to_lines.get(name)?;
        let target = count.max(1);
        let mut seen = 0usize;
        for &line in lines.iter().rev() {
            if line < end_line {
                seen += 1;
                if seen == target {
                    return Some(line);
                }
            }
        }
        None
    }

    /// Returns all names attached to a 1-based line index.
    pub fn names_at(&self, line_index: usize) -> &[String] {
        self.line_to_names
            .get(&line_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// An item placed directly inside a subgrid container.
#[derive(Debug, Clone, PartialEq)]
pub struct SubgridItem {
    /// Unique node identifier.
    pub id: u64,
    /// Column placement specification.
    pub column: GridAxisPlacement,
    /// Row placement specification.
    pub row: GridAxisPlacement,
    /// Intrinsic `min-content` size `(width, height)`.
    pub min_content_size: LayoutSize,
    /// Intrinsic `max-content` size `(width, height)`.
    pub max_content_size: LayoutSize,
    /// Optional explicit preferred width/height.
    pub preferred_width: Option<f64>,
    pub preferred_height: Option<f64>,
    /// Minimum and maximum size constraints.
    pub min_width: f64,
    pub max_width: Option<f64>,
    pub min_height: f64,
    pub max_height: Option<f64>,
    /// Item margin, border, and padding edges.
    pub margin: BoxEdges,
    pub border: BoxEdges,
    pub padding: BoxEdges,
    /// Inline-axis alignment (`justify-self`).
    pub justify_self: Option<ItemAlignment>,
    /// Block-axis alignment (`align-self`).
    pub align_self: Option<ItemAlignment>,
    /// First-baseline offset from the item's top border edge (for baseline alignment).
    pub baseline_offset: f64,
    /// CSS `order` property.
    pub order: i32,
}

impl SubgridItem {
    /// Creates a basic auto-placed subgrid item with intrinsic sizes.
    pub fn new(id: u64, min_content: LayoutSize, max_content: LayoutSize) -> Self {
        Self {
            id,
            column: GridAxisPlacement::auto(),
            row: GridAxisPlacement::auto(),
            min_content_size: min_content,
            max_content_size: max_content,
            preferred_width: None,
            preferred_height: None,
            min_width: 0.0,
            max_width: None,
            min_height: 0.0,
            max_height: None,
            margin: BoxEdges::zero(),
            border: BoxEdges::zero(),
            padding: BoxEdges::zero(),
            justify_self: None,
            align_self: None,
            baseline_offset: 0.0,
            order: 0,
        }
    }

    /// Returns total outer horizontal chrome (`margin + border + padding`).
    #[inline]
    pub fn outer_horizontal_mbe(&self) -> f64 {
        self.margin.horizontal() + self.border.horizontal() + self.padding.horizontal()
    }

    /// Returns total outer vertical chrome (`margin + border + padding`).
    #[inline]
    pub fn outer_vertical_mbe(&self) -> f64 {
        self.margin.vertical() + self.border.vertical() + self.padding.vertical()
    }

    /// Computes this item's outer min-content contribution along columns.
    #[inline]
    pub fn outer_min_content_width(&self) -> f64 {
        let base = self
            .preferred_width
            .unwrap_or(self.min_content_size.width)
            .max(self.min_width);
        let clamped = self.max_width.map_or(base, |mx| base.min(mx));
        (clamped + self.outer_horizontal_mbe()).max(0.0)
    }

    /// Computes this item's outer max-content contribution along columns.
    #[inline]
    pub fn outer_max_content_width(&self) -> f64 {
        let base = self
            .preferred_width
            .unwrap_or(self.max_content_size.width)
            .max(self.min_width);
        let clamped = self.max_width.map_or(base, |mx| base.min(mx));
        (clamped + self.outer_horizontal_mbe()).max(0.0)
    }

    /// Computes this item's outer min-content contribution along rows.
    #[inline]
    pub fn outer_min_content_height(&self) -> f64 {
        let base = self
            .preferred_height
            .unwrap_or(self.min_content_size.height)
            .max(self.min_height);
        let clamped = self.max_height.map_or(base, |mx| base.min(mx));
        (clamped + self.outer_vertical_mbe()).max(0.0)
    }

    /// Computes this item's outer max-content contribution along rows.
    #[inline]
    pub fn outer_max_content_height(&self) -> f64 {
        let base = self
            .preferred_height
            .unwrap_or(self.max_content_size.height)
            .max(self.min_height);
        let clamped = self.max_height.map_or(base, |mx| base.min(mx));
        (clamped + self.outer_vertical_mbe()).max(0.0)
    }
}

/// Definition of a CSS Grid Level 2 subgrid container (which may itself contain nested subgrids).
#[derive(Debug, Clone, PartialEq)]
pub struct SubgridDefinition {
    /// Unique identifier for this subgrid container.
    pub id: u64,
    /// 0-based half-open column track range `(start_track, end_track)` spanned in the parent grid.
    pub parent_col_span: (usize, usize),
    /// 0-based half-open row track range `(start_track, end_track)` spanned in the parent grid.
    pub parent_row_span: (usize, usize),
    /// Column axis mode (`subgrid` or independent tracks).
    pub col_mode: SubgridAxisMode,
    /// Row axis mode (`subgrid` or independent tracks).
    pub row_mode: SubgridAxisMode,
    /// Subgrid container margin (contributes to outer edge tracks per CSS Grid L2 §2.5).
    pub margin: BoxEdges,
    /// Subgrid container border.
    pub border: BoxEdges,
    /// Subgrid container padding.
    pub padding: BoxEdges,
    /// Optional `column-gap` override on the subgrid itself.
    pub column_gap_override: Option<f64>,
    /// Optional `row-gap` override on the subgrid itself.
    pub row_gap_override: Option<f64>,
    /// Default inline alignment for items (`justify-items`).
    pub justify_items: ItemAlignment,
    /// Default block alignment for items (`align-items`).
    pub align_items: ItemAlignment,
    /// Whether auto-placement uses dense packing (`grid-auto-flow: dense`).
    pub dense_auto_flow: bool,
    /// Whether auto-placement fills columns first (`grid-auto-flow: column`).
    pub auto_flow_column: bool,
    /// Direct grid items inside this subgrid.
    pub items: Vec<SubgridItem>,
    /// Nested subgrids spanned within this subgrid's tracks.
    pub nested_subgrids: Vec<SubgridDefinition>,
}

impl SubgridDefinition {
    /// Creates a new subgrid inheriting both column and row tracks across the given parent spans.
    pub fn new(id: u64, parent_col_span: (usize, usize), parent_row_span: (usize, usize)) -> Self {
        Self {
            id,
            parent_col_span,
            parent_row_span,
            col_mode: SubgridAxisMode::subgrid(),
            row_mode: SubgridAxisMode::subgrid(),
            margin: BoxEdges::zero(),
            border: BoxEdges::zero(),
            padding: BoxEdges::zero(),
            column_gap_override: None,
            row_gap_override: None,
            justify_items: ItemAlignment::Stretch,
            align_items: ItemAlignment::Stretch,
            dense_auto_flow: false,
            auto_flow_column: false,
            items: Vec::new(),
            nested_subgrids: Vec::new(),
        }
    }

    /// Total edge inset (`margin + border + padding`) on all four sides.
    #[inline]
    pub fn total_mbe(&self) -> BoxEdges {
        self.margin.add(self.border).add(self.padding)
    }
}

/// Resolved local geometry of one subgrid track.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSubgridTrack {
    /// Local 0-based track index inside the subgrid.
    pub local_index: usize,
    /// Corresponding parent track index if inherited, or `None` if independent.
    pub parent_index: Option<usize>,
    /// Offset from the subgrid's content box start edge.
    pub local_position: f64,
    /// Offset from the root parent grid's content box start edge.
    pub parent_position: f64,
    /// Available track size after subgrid edge MBE and gap override adjustments.
    pub size: f64,
    /// MBE deducted from the start of this track (non-zero on track 0).
    pub start_mbe_deduction: f64,
    /// MBE deducted from the end of this track (non-zero on last track).
    pub end_mbe_deduction: f64,
    /// Gap override half-delta applied at interior track boundaries.
    pub gap_delta_applied: f64,
}

/// Intrinsic size contribution fed back from a subgrid (and its nested subgrids) into
/// a parent grid track during track sizing.
#[derive(Debug, Clone, PartialEq)]
pub struct ParentTrackIntrinsicContribution {
    /// 0-based parent track index.
    pub parent_track_index: usize,
    /// Required minimum size contribution (including subgrid edge MBE where applicable).
    pub min_content_contribution: f64,
    /// Preferred max-content size contribution (including subgrid edge MBE where applicable).
    pub max_content_contribution: f64,
    /// Portion of the contribution attributable to subgrid container MBE.
    pub mbe_contribution: f64,
}

/// A placed item inside a resolved subgrid.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedSubgridItem {
    /// Item identifier.
    pub item_id: u64,
    /// Resolved 0-based half-open column track range.
    pub col_range: (usize, usize),
    /// Resolved 0-based half-open row track range.
    pub row_range: (usize, usize),
    /// Cell bounding rectangle in subgrid local coordinates.
    pub cell_rect: LayoutRect,
    /// Item border-box rectangle in subgrid local coordinates.
    pub local_rect: LayoutRect,
    /// Item border-box rectangle in root parent grid coordinates.
    pub parent_space_rect: LayoutRect,
    /// Additional vertical offset applied for shared-row baseline alignment.
    pub baseline_shift: f64,
}

/// Complete resolved output for a subgrid container (and any nested subgrids).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSubgrid {
    /// Subgrid identifier.
    pub id: u64,
    /// Nesting depth (`0` for direct child of root parent grid).
    pub nesting_depth: usize,
    /// Resolved column tracks.
    pub col_tracks: Vec<ResolvedSubgridTrack>,
    /// Resolved row tracks.
    pub row_tracks: Vec<ResolvedSubgridTrack>,
    /// Effective `column-gap` used inside this subgrid.
    pub effective_column_gap: f64,
    /// Effective `row-gap` used inside this subgrid.
    pub effective_row_gap: f64,
    /// Merged column named lines (parent slice + subgrid explicit + repeat).
    pub merged_col_lines: MergedLineNameMap,
    /// Merged row named lines (parent slice + subgrid explicit + repeat).
    pub merged_row_lines: MergedLineNameMap,
    /// Subgrid border-box rectangle in root parent grid coordinates.
    pub border_box_in_parent: LayoutRect,
    /// Subgrid content-box rectangle in root parent grid coordinates.
    pub content_box_in_parent: LayoutRect,
    /// Placed direct items.
    pub placed_items: Vec<PlacedSubgridItem>,
    /// Recursively resolved nested subgrids.
    pub nested_subgrids: Vec<ResolvedSubgrid>,
    /// Intrinsic column size contributions to feed back into parent tracks.
    pub parent_col_contributions: Vec<ParentTrackIntrinsicContribution>,
    /// Intrinsic row size contributions to feed back into parent tracks.
    pub parent_row_contributions: Vec<ParentTrackIntrinsicContribution>,
}

impl ResolvedSubgrid {
    /// Finds a placed item by its `item_id`, searching direct items and nested subgrids.
    pub fn find_item(&self, item_id: u64) -> Option<&PlacedSubgridItem> {
        if let Some(found) = self.placed_items.iter().find(|it| it.item_id == item_id) {
            return Some(found);
        }
        for nested in &self.nested_subgrids {
            if let Some(found) = nested.find_item(item_id) {
                return Some(found);
            }
        }
        None
    }

    /// Finds a nested subgrid by its `id`.
    pub fn find_nested(&self, subgrid_id: u64) -> Option<&ResolvedSubgrid> {
        for nested in &self.nested_subgrids {
            if nested.id == subgrid_id {
                return Some(nested);
            }
            if let Some(deeper) = nested.find_nested(subgrid_id) {
                return Some(deeper);
            }
        }
        None
    }
}

/// Solver for W3C CSS Grid Layout Module Level 2 `subgrid`.
#[derive(Debug, Clone)]
pub struct SubgridSolver {
    /// Maximum allowed subgrid nesting depth to guard against cyclic/pathological trees.
    pub max_nesting_depth: usize,
}

impl Default for SubgridSolver {
    fn default() -> Self {
        Self {
            max_nesting_depth: 32,
        }
    }
}

impl SubgridSolver {
    /// Creates a new `SubgridSolver` with default limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `SubgridSolver` with a custom maximum nesting depth.
    pub fn with_max_nesting_depth(max_nesting_depth: usize) -> Self {
        Self {
            max_nesting_depth: max_nesting_depth.max(1),
        }
    }

    /// Resolves a subgrid (and all nested subgrids) against `parent_tracks`.
    pub fn solve(
        &self,
        parent_tracks: &ParentGridTracks,
        definition: &SubgridDefinition,
    ) -> Result<ResolvedSubgrid, ModernLayoutError> {
        self.solve_recursive(parent_tracks, definition, 0, LayoutPoint::zero())
    }

    fn solve_recursive(
        &self,
        parent: &ParentGridTracks,
        def: &SubgridDefinition,
        depth: usize,
        parent_content_origin: LayoutPoint,
    ) -> Result<ResolvedSubgrid, ModernLayoutError> {
        if depth > self.max_nesting_depth {
            return Err(ModernLayoutError::MaxNestingDepthExceeded {
                max_depth: self.max_nesting_depth,
            });
        }

        let mbe = def.total_mbe();

        // 1. Resolve column axis (subgrid inheritance vs independent).
        let (col_tracks, effective_col_gap, merged_col_lines, col_span_origin, col_span_extent) =
            self.resolve_axis(
                def.id,
                "column",
                &parent.columns,
                parent.column_gap,
                &parent.extra_column_line_names,
                def.parent_col_span,
                &def.col_mode,
                def.column_gap_override,
                mbe.left,
                mbe.right,
                parent_content_origin.x,
            )?;

        // 2. Resolve row axis (subgrid inheritance vs independent).
        let (row_tracks, effective_row_gap, merged_row_lines, row_span_origin, row_span_extent) =
            self.resolve_axis(
                def.id,
                "row",
                &parent.rows,
                parent.row_gap,
                &parent.extra_row_line_names,
                def.parent_row_span,
                &def.row_mode,
                def.row_gap_override,
                mbe.top,
                mbe.bottom,
                parent_content_origin.y,
            )?;

        // Compute subgrid's border box and content box in root parent coordinates.
        let border_box_in_parent = LayoutRect::new(
            col_span_origin + def.margin.left,
            row_span_origin + def.margin.top,
            (col_span_extent - def.margin.horizontal()).max(0.0),
            (row_span_extent - def.margin.vertical()).max(0.0),
        );
        let content_box_in_parent = border_box_in_parent
            .inset_by(def.border)
            .inset_by(def.padding);

        // 3. Place direct items (explicit, named, span, and auto-placement) clamped to
        //    the explicit subgrid track count per CSS Grid Level 2 §2.2.
        let placed_items = self.place_and_align_items(
            def,
            &col_tracks,
            &row_tracks,
            &merged_col_lines,
            &merged_row_lines,
            LayoutPoint::new(content_box_in_parent.x, content_box_in_parent.y),
        );

        // 4. Recursively resolve nested subgrids by projecting this subgrid's resolved
        //    tracks as the child's parent tracks.
        let mut nested_resolved = Vec::with_capacity(def.nested_subgrids.len());
        if !def.nested_subgrids.is_empty() {
            let child_parent = self.build_child_parent_tracks(
                &col_tracks,
                &row_tracks,
                effective_col_gap,
                effective_row_gap,
                &merged_col_lines,
                &merged_row_lines,
            );
            let child_origin = LayoutPoint::new(content_box_in_parent.x, content_box_in_parent.y);
            for child_def in &def.nested_subgrids {
                let resolved_child =
                    self.solve_recursive(&child_parent, child_def, depth + 1, child_origin)?;
                nested_resolved.push(resolved_child);
            }
        }

        // 5. Compute intrinsic size contributions to feed back into parent tracks,
        //    including MBE on first/last edge tracks and nested subgrid contributions.
        let parent_col_contributions = if def.col_mode.is_subgrid() {
            self.compute_parent_contributions(
                &col_tracks,
                def.parent_col_span,
                &placed_items,
                &def.items,
                &nested_resolved,
                true,
                mbe.left,
                mbe.right,
                effective_col_gap,
            )
        } else {
            Vec::new()
        };

        let parent_row_contributions = if def.row_mode.is_subgrid() {
            self.compute_parent_contributions(
                &row_tracks,
                def.parent_row_span,
                &placed_items,
                &def.items,
                &nested_resolved,
                false,
                mbe.top,
                mbe.bottom,
                effective_row_gap,
            )
        } else {
            Vec::new()
        };

        Ok(ResolvedSubgrid {
            id: def.id,
            nesting_depth: depth,
            col_tracks,
            row_tracks,
            effective_column_gap: effective_col_gap,
            effective_row_gap,
            merged_col_lines,
            merged_row_lines,
            border_box_in_parent,
            content_box_in_parent,
            placed_items,
            nested_subgrids: nested_resolved,
            parent_col_contributions,
            parent_row_contributions,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_axis(
        &self,
        subgrid_id: u64,
        axis_label: &'static str,
        parent_tracks: &[ParentTrack],
        parent_gap: f64,
        parent_extra_names: &BTreeMap<usize, Vec<String>>,
        span: (usize, usize),
        mode: &SubgridAxisMode,
        gap_override: Option<f64>,
        start_mbe: f64,
        end_mbe: f64,
        parent_origin_offset: f64,
    ) -> Result<
        (
            Vec<ResolvedSubgridTrack>,
            f64,
            MergedLineNameMap,
            f64,
            f64,
        ),
        ModernLayoutError,
    > {
        let (start_idx, end_idx) = span;
        if start_idx >= end_idx || end_idx > parent_tracks.len() {
            return Err(ModernLayoutError::SubgridSpanOutOfBounds {
                subgrid_id,
                axis: axis_label,
                start: start_idx,
                end: end_idx,
                parent_tracks: parent_tracks.len(),
            });
        }

        let slice = &parent_tracks[start_idx..end_idx];
        let span_origin = parent_origin_offset + slice[0].position;
        let last = &slice[slice.len() - 1];
        let span_extent = (last.position + last.size - slice[0].position).max(0.0);

        match mode {
            SubgridAxisMode::Subgrid {
                extra_line_names,
                repeat_line_names,
            } => {
                let count = slice.len();
                let effective_gap = gap_override.unwrap_or(parent_gap).max(0.0);
                // Per CSS Grid Level 2 §2.5, a difference between subgrid's gap and parent's
                // gap acts like half-gap extra margin on interior edges of spanned tracks.
                let gap_delta_half = (effective_gap - parent_gap) * 0.5;
                let base_origin = slice[0].position;

                let mut resolved = Vec::with_capacity(count);
                for (i, pt) in slice.iter().enumerate() {
                    let is_first = i == 0;
                    let is_last = i + 1 == count;

                    let start_mbe_ded = if is_first { start_mbe } else { 0.0 };
                    let end_mbe_ded = if is_last { end_mbe } else { 0.0 };
                    let start_gap_shift = if is_first { 0.0 } else { gap_delta_half };
                    let end_gap_shift = if is_last { 0.0 } else { gap_delta_half };

                    // Track position relative to subgrid content box starts at 0.0 for track 0
                    // (since subgrid content box is already inset by start_mbe).
                    let local_pos = (pt.position - base_origin) + start_mbe_ded + start_gap_shift
                        - start_mbe;
                    let parent_pos = parent_origin_offset + pt.position + start_mbe_ded + start_gap_shift;
                    let size = (pt.size - start_mbe_ded - end_mbe_ded - start_gap_shift - end_gap_shift)
                        .max(0.0);

                    resolved.push(ResolvedSubgridTrack {
                        local_index: i,
                        parent_index: Some(start_idx + i),
                        local_position: local_pos,
                        parent_position: parent_pos,
                        size,
                        start_mbe_deduction: start_mbe_ded,
                        end_mbe_deduction: end_mbe_ded,
                        gap_delta_applied: start_gap_shift + end_gap_shift,
                    });
                }

                // Merge parent line names with subgrid's own line names + repeat(auto-fill).
                let mut merged = MergedLineNameMap::new(count);
                for (i, pt) in slice.iter().enumerate() {
                    let local_start_line = i + 1;
                    let local_end_line = i + 2;
                    for name in &pt.start_line_names {
                        merged.insert(local_start_line, name);
                    }
                    for name in &pt.end_line_names {
                        merged.insert(local_end_line, name);
                    }
                }
                // Include parent's explicit extra_line_names that fall within the spanned range.
                for local_line in 1..=(count + 1) {
                    let parent_line = start_idx + local_line;
                    if let Some(names) = parent_extra_names.get(&parent_line) {
                        for name in names {
                            merged.insert(local_line, name);
                        }
                    }
                }
                // Overlay subgrid's explicit `[line-name]` declarations.
                for (line_idx0, names) in extra_line_names.iter().enumerate() {
                    let local_line = line_idx0 + 1;
                    if local_line > count + 1 {
                        break;
                    }
                    for name in names {
                        merged.insert(local_line, name);
                    }
                }
                // Expand `repeat(auto-fill, [a] [b])` across remaining lines after explicit names.
                if !repeat_line_names.is_empty() {
                    let repeat_start = extra_line_names.len();
                    let pat_len = repeat_line_names.len();
                    for line_idx0 in repeat_start..=(count) {
                        let local_line = line_idx0 + 1;
                        let pat = &repeat_line_names[(line_idx0 - repeat_start) % pat_len];
                        for name in pat {
                            merged.insert(local_line, name);
                        }
                    }
                }

                Ok((resolved, effective_gap, merged, span_origin, span_extent))
            }
            SubgridAxisMode::Independent {
                track_sizes,
                line_names,
            } => {
                let effective_gap = gap_override.unwrap_or(parent_gap).max(0.0);
                let count = track_sizes.len();
                let mut resolved = Vec::with_capacity(count);
                let mut cursor = 0.0;
                for (i, &raw_size) in track_sizes.iter().enumerate() {
                    let size = raw_size.max(0.0);
                    resolved.push(ResolvedSubgridTrack {
                        local_index: i,
                        parent_index: None,
                        local_position: cursor,
                        parent_position: span_origin + start_mbe + cursor,
                        size,
                        start_mbe_deduction: 0.0,
                        end_mbe_deduction: 0.0,
                        gap_delta_applied: 0.0,
                    });
                    cursor += size;
                    if i + 1 < count {
                        cursor += effective_gap;
                    }
                }

                let mut merged = MergedLineNameMap::new(count);
                for (line_idx0, names) in line_names.iter().enumerate() {
                    let local_line = line_idx0 + 1;
                    for name in names {
                        merged.insert(local_line, name);
                    }
                }

                Ok((resolved, effective_gap, merged, span_origin, span_extent))
            }
        }
    }

    fn place_and_align_items(
        &self,
        def: &SubgridDefinition,
        col_tracks: &[ResolvedSubgridTrack],
        row_tracks: &[ResolvedSubgridTrack],
        col_lines: &MergedLineNameMap,
        row_lines: &MergedLineNameMap,
        content_origin: LayoutPoint,
    ) -> Vec<PlacedSubgridItem> {
        let num_cols = col_tracks.len().max(1);
        let num_rows = row_tracks.len().max(1);

        // Sort items stably by CSS `order`.
        let mut sorted_indices: Vec<usize> = (0..def.items.len()).collect();
        sorted_indices.sort_by_key(|&idx| def.items[idx].order);

        let mut occupancy = vec![vec![false; num_cols]; num_rows];
        let mut raw_placements: Vec<(usize, (usize, usize), (usize, usize))> =
            Vec::with_capacity(def.items.len());

        // Pass A: Place items with definite positions on both axes first.
        let mut auto_indices = Vec::new();
        for &idx in &sorted_indices {
            let item = &def.items[idx];
            let col_res = resolve_axis_placement(&item.column, num_cols, col_lines);
            let row_res = resolve_axis_placement(&item.row, num_rows, row_lines);
            match (col_res, row_res) {
                (AxisPlacementOutcome::Definite(cr), AxisPlacementOutcome::Definite(rr)) => {
                    mark_occupied(&mut occupancy, cr, rr);
                    raw_placements.push((idx, cr, rr));
                }
                _ => auto_indices.push(idx),
            }
        }

        // Pass B: Place remaining items using sparse or dense auto-placement,
        // clamping to the explicit subgrid track count (CSS Grid L2 §2.2: subgrids
        // never create implicit tracks along subgridded axes).
        let mut cursor_row = 0usize;
        let mut cursor_col = 0usize;

        for idx in auto_indices {
            let item = &def.items[idx];
            let col_res = resolve_axis_placement(&item.column, num_cols, col_lines);
            let row_res = resolve_axis_placement(&item.row, num_rows, row_lines);

            let (cr, rr) = match (col_res, row_res) {
                (AxisPlacementOutcome::Definite(cr), AxisPlacementOutcome::AutoSpan(r_span)) => {
                    let span = r_span.min(num_rows).max(1);
                    let start_r = find_free_slot_fixed_col(&occupancy, cr, span, num_rows);
                    (cr, (start_r, (start_r + span).min(num_rows)))
                }
                (AxisPlacementOutcome::AutoSpan(c_span), AxisPlacementOutcome::Definite(rr)) => {
                    let span = c_span.min(num_cols).max(1);
                    let start_c = find_free_slot_fixed_row(&occupancy, rr, span, num_cols);
                    ((start_c, (start_c + span).min(num_cols)), rr)
                }
                (AxisPlacementOutcome::AutoSpan(c_span), AxisPlacementOutcome::AutoSpan(r_span)) => {
                    let cs = c_span.min(num_cols).max(1);
                    let rs = r_span.min(num_rows).max(1);
                    let (start_r, start_c) = if def.dense_auto_flow {
                        find_free_2d_slot(&occupancy, 0, 0, cs, rs, def.auto_flow_column)
                    } else {
                        let slot = find_free_2d_slot(
                            &occupancy,
                            cursor_row,
                            cursor_col,
                            cs,
                            rs,
                            def.auto_flow_column,
                        );
                        cursor_row = slot.0;
                        cursor_col = slot.1;
                        slot
                    };
                    (
                        (start_c, (start_c + cs).min(num_cols)),
                        (start_r, (start_r + rs).min(num_rows)),
                    )
                }
                (AxisPlacementOutcome::Definite(cr), AxisPlacementOutcome::Definite(rr)) => (cr, rr),
            };

            mark_occupied(&mut occupancy, cr, rr);
            raw_placements.push((idx, cr, rr));
        }

        // Compute shared-row baseline maxima for items with `align-self: baseline`.
        let mut row_max_baseline: HashMap<usize, f64> = HashMap::new();
        for &(idx, _cr, rr) in &raw_placements {
            let item = &def.items[idx];
            let align = item.align_self.unwrap_or(def.align_items);
            if align == ItemAlignment::Baseline {
                let effective_bl = item.margin.top + item.baseline_offset;
                let entry = row_max_baseline.entry(rr.0).or_insert(0.0);
                if effective_bl > *entry {
                    *entry = effective_bl;
                }
            }
        }

        // Compute cell rects and aligned item rects.
        let mut placed = Vec::with_capacity(raw_placements.len());
        for (idx, cr, rr) in raw_placements {
            let item = &def.items[idx];
            let cell_x = col_tracks
                .get(cr.0)
                .map(|t| t.local_position)
                .unwrap_or(0.0);
            let cell_right = col_tracks
                .get(cr.1.saturating_sub(1))
                .map(|t| t.local_position + t.size)
                .unwrap_or(cell_x);
            let cell_y = row_tracks
                .get(rr.0)
                .map(|t| t.local_position)
                .unwrap_or(0.0);
            let cell_bottom = row_tracks
                .get(rr.1.saturating_sub(1))
                .map(|t| t.local_position + t.size)
                .unwrap_or(cell_y);

            let cell_rect = LayoutRect::new(
                cell_x,
                cell_y,
                (cell_right - cell_x).max(0.0),
                (cell_bottom - cell_y).max(0.0),
            );

            let justify = item.justify_self.unwrap_or(def.justify_items);
            let align = item.align_self.unwrap_or(def.align_items);

            let avail_w = (cell_rect.width - item.margin.horizontal()).max(0.0);
            let avail_h = (cell_rect.height - item.margin.vertical()).max(0.0);

            let item_w = resolve_aligned_dimension(
                avail_w,
                item.preferred_width,
                item.max_content_size.width + item.border.horizontal() + item.padding.horizontal(),
                item.min_width,
                item.max_width,
                justify,
            );
            let item_h = resolve_aligned_dimension(
                avail_h,
                item.preferred_height,
                item.max_content_size.height + item.border.vertical() + item.padding.vertical(),
                item.min_height,
                item.max_height,
                align,
            );

            let local_x = match justify {
                ItemAlignment::Start | ItemAlignment::Stretch | ItemAlignment::Baseline => {
                    cell_rect.x + item.margin.left
                }
                ItemAlignment::End => cell_rect.right() - item.margin.right - item_w,
                ItemAlignment::Center => {
                    cell_rect.x + item.margin.left + ((avail_w - item_w) * 0.5)
                }
            };

            let mut baseline_shift = 0.0;
            let local_y = match align {
                ItemAlignment::Start | ItemAlignment::Stretch => cell_rect.y + item.margin.top,
                ItemAlignment::End => cell_rect.bottom() - item.margin.bottom - item_h,
                ItemAlignment::Center => {
                    cell_rect.y + item.margin.top + ((avail_h - item_h) * 0.5)
                }
                ItemAlignment::Baseline => {
                    let target_bl = row_max_baseline.get(&rr.0).copied().unwrap_or(0.0);
                    let own_bl = item.margin.top + item.baseline_offset;
                    baseline_shift = (target_bl - own_bl).max(0.0);
                    cell_rect.y + item.margin.top + baseline_shift
                }
            };

            let local_rect = LayoutRect::new(local_x, local_y, item_w, item_h);
            let parent_space_rect = local_rect.translate(content_origin.x, content_origin.y);

            placed.push(PlacedSubgridItem {
                item_id: item.id,
                col_range: cr,
                row_range: rr,
                cell_rect,
                local_rect,
                parent_space_rect,
                baseline_shift,
            });
        }

        placed
    }

    fn build_child_parent_tracks(
        &self,
        col_tracks: &[ResolvedSubgridTrack],
        row_tracks: &[ResolvedSubgridTrack],
        col_gap: f64,
        row_gap: f64,
        col_lines: &MergedLineNameMap,
        row_lines: &MergedLineNameMap,
    ) -> ParentGridTracks {
        let columns = col_tracks
            .iter()
            .enumerate()
            .map(|(i, t)| ParentTrack {
                position: t.local_position,
                size: t.size,
                min_size: t.size,
                max_size: Some(t.size),
                is_intrinsic: false,
                is_flexible: false,
                start_line_names: col_lines.names_at(i + 1).to_vec(),
                end_line_names: col_lines.names_at(i + 2).to_vec(),
            })
            .collect();

        let rows = row_tracks
            .iter()
            .enumerate()
            .map(|(i, t)| ParentTrack {
                position: t.local_position,
                size: t.size,
                min_size: t.size,
                max_size: Some(t.size),
                is_intrinsic: false,
                is_flexible: false,
                start_line_names: row_lines.names_at(i + 1).to_vec(),
                end_line_names: row_lines.names_at(i + 2).to_vec(),
            })
            .collect();

        ParentGridTracks {
            columns,
            rows,
            column_gap: col_gap,
            row_gap,
            extra_column_line_names: col_lines.line_to_names.clone(),
            extra_row_line_names: row_lines.line_to_names.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_parent_contributions(
        &self,
        resolved_tracks: &[ResolvedSubgridTrack],
        parent_span: (usize, usize),
        placed_items: &[PlacedSubgridItem],
        raw_items: &[SubgridItem],
        nested: &[ResolvedSubgrid],
        is_column: bool,
        start_mbe: f64,
        end_mbe: f64,
        effective_gap: f64,
    ) -> Vec<ParentTrackIntrinsicContribution> {
        let count = resolved_tracks.len();
        if count == 0 {
            return Vec::new();
        }
        let mut min_contrib = vec![0.0_f64; count];
        let mut max_contrib = vec![0.0_f64; count];
        let mut mbe_contrib = vec![0.0_f64; count];

        // Subgrid container's own start/end MBE contributes directly to first/last tracks.
        mbe_contrib[0] += start_mbe;
        mbe_contrib[count - 1] += end_mbe;

        let item_lookup: HashMap<u64, &SubgridItem> =
            raw_items.iter().map(|it| (it.id, it)).collect();

        // Direct items contribute their intrinsic sizes across their spanned tracks.
        for placed in placed_items {
            let Some(spec) = item_lookup.get(&placed.item_id) else {
                continue;
            };
            let range = if is_column {
                placed.col_range
            } else {
                placed.row_range
            };
            let span_len = range.1.saturating_sub(range.0).max(1);
            let item_min = if is_column {
                spec.outer_min_content_width()
            } else {
                spec.outer_min_content_height()
            };
            let item_max = if is_column {
                spec.outer_max_content_width()
            } else {
                spec.outer_max_content_height()
            };

            let gaps_spanned = (span_len.saturating_sub(1) as f64) * effective_gap;
            let per_track_min = ((item_min - gaps_spanned).max(0.0)) / (span_len as f64);
            let per_track_max = ((item_max - gaps_spanned).max(0.0)) / (span_len as f64);

            for t in range.0..range.1.min(count) {
                min_contrib[t] = min_contrib[t].max(per_track_min);
                max_contrib[t] = max_contrib[t].max(per_track_max);
            }
        }

        // Propagate nested subgrid contributions upward into this subgrid's tracks.
        for child in nested {
            let child_contribs = if is_column {
                &child.parent_col_contributions
            } else {
                &child.parent_row_contributions
            };
            for cc in child_contribs {
                if cc.parent_track_index < count {
                    let t = cc.parent_track_index;
                    min_contrib[t] = min_contrib[t].max(cc.min_content_contribution);
                    max_contrib[t] = max_contrib[t].max(cc.max_content_contribution);
                }
            }
        }

        (0..count)
            .map(|i| ParentTrackIntrinsicContribution {
                parent_track_index: parent_span.0 + i,
                min_content_contribution: min_contrib[i] + mbe_contrib[i],
                max_content_contribution: max_contrib[i] + mbe_contrib[i],
                mbe_contribution: mbe_contrib[i],
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AxisPlacementOutcome {
    Definite((usize, usize)),
    AutoSpan(usize),
}

fn resolve_signed_line(line: isize, track_count: usize) -> usize {
    let total_lines = (track_count + 1) as isize;
    if line > 0 {
        (line as usize).clamp(1, track_count + 1)
    } else if line < 0 {
        let resolved = total_lines + 1 + line;
        resolved.clamp(1, total_lines) as usize
    } else {
        1
    }
}

fn resolve_axis_placement(
    placement: &GridAxisPlacement,
    track_count: usize,
    lines: &MergedLineNameMap,
) -> AxisPlacementOutcome {
    let start_line: Option<usize> = match &placement.start {
        GridLineSpec::Auto => None,
        GridLineSpec::Line(n) => Some(resolve_signed_line(*n, track_count)),
        GridLineSpec::Named(name, occ) => lines.resolve_named_line(name, *occ),
        GridLineSpec::Span(_) | GridLineSpec::SpanNamed(_, _) => None,
    };

    let end_line: Option<usize> = match &placement.end {
        GridLineSpec::Auto => None,
        GridLineSpec::Line(n) => Some(resolve_signed_line(*n, track_count)),
        GridLineSpec::Named(name, occ) => lines.resolve_named_line(name, *occ),
        GridLineSpec::Span(_) | GridLineSpec::SpanNamed(_, _) => None,
    };

    match (start_line, end_line) {
        (Some(s), Some(e)) => {
            let (lo, hi) = if s < e {
                (s, e)
            } else if e < s {
                (e, s)
            } else {
                (s, (s + 1).min(track_count + 1))
            };
            let t0 = lo.saturating_sub(1).min(track_count.saturating_sub(1));
            let t1 = hi.saturating_sub(1).max(t0 + 1).min(track_count);
            AxisPlacementOutcome::Definite((t0, t1))
        }
        (Some(s), None) => {
            let e = match &placement.end {
                GridLineSpec::Span(n) => (s + (*n).max(1)).min(track_count + 1),
                GridLineSpec::SpanNamed(n, name) => lines
                    .resolve_span_named_after(s, name, *n)
                    .unwrap_or((s + (*n).max(1)).min(track_count + 1)),
                _ => (s + 1).min(track_count + 1),
            };
            let t0 = s.saturating_sub(1).min(track_count.saturating_sub(1));
            let t1 = e.saturating_sub(1).max(t0 + 1).min(track_count);
            AxisPlacementOutcome::Definite((t0, t1))
        }
        (None, Some(e)) => {
            let s = match &placement.start {
                GridLineSpec::Span(n) => e.saturating_sub((*n).max(1)).max(1),
                GridLineSpec::SpanNamed(n, name) => lines
                    .resolve_span_named_before(e, name, *n)
                    .unwrap_or_else(|| e.saturating_sub((*n).max(1)).max(1)),
                _ => e.saturating_sub(1).max(1),
            };
            let t0 = s.saturating_sub(1).min(track_count.saturating_sub(1));
            let t1 = e.saturating_sub(1).max(t0 + 1).min(track_count);
            AxisPlacementOutcome::Definite((t0, t1))
        }
        (None, None) => {
            let span = match (&placement.start, &placement.end) {
                (GridLineSpec::Span(n), _) | (_, GridLineSpec::Span(n)) => (*n).max(1),
                (GridLineSpec::SpanNamed(n, _), _) | (_, GridLineSpec::SpanNamed(n, _)) => {
                    (*n).max(1)
                }
                _ => 1,
            };
            AxisPlacementOutcome::AutoSpan(span)
        }
    }
}

fn mark_occupied(occupancy: &mut [Vec<bool>], cr: (usize, usize), rr: (usize, usize)) {
    for row in occupancy.iter_mut().take(rr.1).skip(rr.0) {
        for cell in row.iter_mut().take(cr.1).skip(cr.0) {
            *cell = true;
        }
    }
}

fn is_rect_free(occupancy: &[Vec<bool>], r0: usize, c0: usize, rs: usize, cs: usize) -> bool {
    let num_rows = occupancy.len();
    let num_cols = occupancy.first().map_or(0, Vec::len);
    if r0 + rs > num_rows || c0 + cs > num_cols {
        return false;
    }
    for row in occupancy.iter().take(r0 + rs).skip(r0) {
        for &cell in row.iter().take(c0 + cs).skip(c0) {
            if cell {
                return false;
            }
        }
    }
    true
}

fn find_free_slot_fixed_col(
    occupancy: &[Vec<bool>],
    cr: (usize, usize),
    r_span: usize,
    num_rows: usize,
) -> usize {
    let cs = cr.1.saturating_sub(cr.0).max(1);
    for r in 0..=num_rows.saturating_sub(r_span) {
        if is_rect_free(occupancy, r, cr.0, r_span, cs) {
            return r;
        }
    }
    num_rows.saturating_sub(r_span)
}

fn find_free_slot_fixed_row(
    occupancy: &[Vec<bool>],
    rr: (usize, usize),
    c_span: usize,
    num_cols: usize,
) -> usize {
    let rs = rr.1.saturating_sub(rr.0).max(1);
    for c in 0..=num_cols.saturating_sub(c_span) {
        if is_rect_free(occupancy, rr.0, c, rs, c_span) {
            return c;
        }
    }
    num_cols.saturating_sub(c_span)
}

fn find_free_2d_slot(
    occupancy: &[Vec<bool>],
    start_r: usize,
    start_c: usize,
    cs: usize,
    rs: usize,
    column_major: bool,
) -> (usize, usize) {
    let num_rows = occupancy.len();
    let num_cols = occupancy.first().map_or(0, Vec::len);
    if column_major {
        for c in start_c..=num_cols.saturating_sub(cs) {
            let r_begin = if c == start_c { start_r } else { 0 };
            for r in r_begin..=num_rows.saturating_sub(rs) {
                if is_rect_free(occupancy, r, c, rs, cs) {
                    return (r, c);
                }
            }
        }
    } else {
        for r in start_r..=num_rows.saturating_sub(rs) {
            let c_begin = if r == start_r { start_c } else { 0 };
            for c in c_begin..=num_cols.saturating_sub(cs) {
                if is_rect_free(occupancy, r, c, rs, cs) {
                    return (r, c);
                }
            }
        }
    }
    // Fallback: clamp to last valid position inside explicit subgrid tracks.
    (
        num_rows.saturating_sub(rs),
        num_cols.saturating_sub(cs),
    )
}

fn resolve_aligned_dimension(
    available: f64,
    preferred: Option<f64>,
    intrinsic: f64,
    min_dim: f64,
    max_dim: Option<f64>,
    alignment: ItemAlignment,
) -> f64 {
    let base = if let Some(pref) = preferred {
        pref
    } else if alignment == ItemAlignment::Stretch {
        available
    } else {
        intrinsic.min(available)
    };
    let clamped_min = base.max(min_dim);
    let clamped = max_dim.map_or(clamped_min, |mx| clamped_min.min(mx));
    clamped.max(0.0)
}

// ============================================================================
// SUBSYSTEM 2: `flex-basis: content` & `aspect-ratio` Flex Sizing
// ============================================================================

/// CSS `flex-direction` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

impl FlexDirection {
    /// Returns true if the main axis is horizontal (`Row` or `RowReverse`).
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Row | Self::RowReverse)
    }

    /// Returns true if items are laid out in reverse main-axis order.
    #[inline]
    pub const fn is_reversed(self) -> bool {
        matches!(self, Self::RowReverse | Self::ColumnReverse)
    }
}

/// CSS `flex-wrap` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

/// CSS `flex-basis` specification including `content` and intrinsic sizing keywords.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FlexBasisSpec {
    /// `flex-basis: content` — sizes from item's content (or aspect-ratio transfer).
    #[default]
    Content,
    /// `flex-basis: auto` — uses main-size property if definite, else falls back to `content`.
    Auto,
    /// Definite length in CSS pixels.
    Length(f64),
    /// Percentage of the flex container's definite inner main size (`0.0..=100.0`).
    Percent(f64),
    /// `flex-basis: min-content`.
    MinContent,
    /// `flex-basis: max-content`.
    MaxContent,
    /// `flex-basis: fit-content(<length>)`.
    FitContent(f64),
}

/// CSS `aspect-ratio` specification (`width / height`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AspectRatioSpec {
    /// No preferred aspect ratio (`aspect-ratio: auto`).
    #[default]
    None,
    /// Explicit preferred ratio `width / height` (e.g. `16.0 / 9.0`).
    Ratio(f64),
    /// `aspect-ratio: auto <ratio>` — uses natural ratio for replaced elements, else `<ratio>`.
    AutoOrRatio {
        natural_ratio: Option<f64>,
        fallback_ratio: f64,
    },
}

impl AspectRatioSpec {
    /// Resolves the effective `width / height` ratio if positive and finite.
    #[inline]
    pub fn effective_ratio(self, is_replaced: bool) -> Option<f64> {
        let raw = match self {
            Self::None => None,
            Self::Ratio(r) => Some(r),
            Self::AutoOrRatio {
                natural_ratio,
                fallback_ratio,
            } => {
                if is_replaced {
                    natural_ratio.or(Some(fallback_ratio))
                } else {
                    Some(fallback_ratio)
                }
            }
        };
        raw.filter(|r| r.is_finite() && *r > LAYOUT_EPSILON)
    }
}

/// CSS `justify-content` values along the flex main axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexJustifyContent {
    #[default]
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// CSS `align-content` values for multi-line flex containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexAlignContent {
    #[default]
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Flex container specification passed to [`FlexBasisContentSolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlexContainerSpec {
    pub direction: FlexDirection,
    pub wrap: FlexWrap,
    /// Definite inner main size (or available upper bound if indefinite).
    pub main_size: f64,
    /// Whether `main_size` is definite (allows percentage `flex-basis` and free-space flexing).
    pub main_size_definite: bool,
    /// Definite inner cross size (if specified).
    pub cross_size: Option<f64>,
    /// Gap between adjacent items along the main axis (`column-gap` for row, `row-gap` for col).
    pub main_gap: f64,
    /// Gap between adjacent flex lines along the cross axis.
    pub cross_gap: f64,
    /// Main-axis packing alignment.
    pub justify_content: FlexJustifyContent,
    /// Default cross-axis item alignment (`align-items`).
    pub align_items: ItemAlignment,
    /// Multi-line cross-axis distribution (`align-content`).
    pub align_content: FlexAlignContent,
    /// Container padding and border edges.
    pub padding: BoxEdges,
    pub border: BoxEdges,
}

impl Default for FlexContainerSpec {
    fn default() -> Self {
        Self {
            direction: FlexDirection::Row,
            wrap: FlexWrap::NoWrap,
            main_size: 800.0,
            main_size_definite: true,
            cross_size: None,
            main_gap: 0.0,
            cross_gap: 0.0,
            justify_content: FlexJustifyContent::FlexStart,
            align_items: ItemAlignment::Stretch,
            align_content: FlexAlignContent::Stretch,
            padding: BoxEdges::zero(),
            border: BoxEdges::zero(),
        }
    }
}

/// Specification of a single flex item for [`FlexBasisContentSolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlexItemSpec {
    /// Unique item identifier.
    pub id: u64,
    /// CSS `order` property.
    pub order: i32,
    /// `flex-grow` factor (non-negative).
    pub flex_grow: f64,
    /// `flex-shrink` factor (non-negative).
    pub flex_shrink: f64,
    /// `flex-basis` specification.
    pub flex_basis: FlexBasisSpec,
    /// `aspect-ratio` (`width / height`).
    pub aspect_ratio: AspectRatioSpec,
    /// Optional explicit main-axis size (`width` in row, `height` in column).
    pub specified_main_size: Option<f64>,
    /// Optional explicit cross-axis size (`height` in row, `width` in column).
    pub specified_cross_size: Option<f64>,
    /// Explicit minimum main size (overrides `min-width: auto` when `Some`).
    pub min_main_size: Option<f64>,
    /// Explicit maximum main size.
    pub max_main_size: Option<f64>,
    /// Explicit minimum cross size.
    pub min_cross_size: Option<f64>,
    /// Explicit maximum cross size.
    pub max_cross_size: Option<f64>,
    /// Whether `min-width: auto` / `min-height: auto` applies (true when `overflow: visible`
    /// and `min_main_size.is_none()`).
    pub min_main_auto: bool,
    /// Intrinsic `min-content` size along main axis (content-box).
    pub min_content_main: f64,
    /// Intrinsic `max-content` size along main axis (content-box).
    pub max_content_main: f64,
    /// Intrinsic `min-content` size along cross axis (content-box).
    pub min_content_cross: f64,
    /// Intrinsic `max-content` size along cross axis (content-box).
    pub max_content_cross: f64,
    /// Item margin, border, and padding edges.
    pub margin: BoxEdges,
    pub border: BoxEdges,
    pub padding: BoxEdges,
    /// Whether `auto` margin is set on main-start / main-end / cross-start / cross-end.
    pub margin_main_start_auto: bool,
    pub margin_main_end_auto: bool,
    pub margin_cross_start_auto: bool,
    pub margin_cross_end_auto: bool,
    /// Whether `box-sizing: border-box` is active.
    pub box_sizing_border_box: bool,
    /// Item-specific cross-axis alignment override (`align-self`).
    pub align_self: Option<ItemAlignment>,
    /// Baseline offset from cross-start border edge.
    pub baseline: f64,
    /// Whether this item is a replaced element (affects `aspect-ratio: auto <r>` and
    /// automatic minimum size).
    pub is_replaced: bool,
    /// Whether `visibility: collapse` is set (generates a cross-size strut with 0 main size).
    pub visibility_collapse: bool,
}

impl FlexItemSpec {
    /// Creates a flex item with `flex-basis: content` and intrinsic sizes.
    pub fn content_sized(
        id: u64,
        min_content_main: f64,
        max_content_main: f64,
        intrinsic_cross: f64,
    ) -> Self {
        Self {
            id,
            order: 0,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: FlexBasisSpec::Content,
            aspect_ratio: AspectRatioSpec::None,
            specified_main_size: None,
            specified_cross_size: None,
            min_main_size: None,
            max_main_size: None,
            min_cross_size: None,
            max_cross_size: None,
            min_main_auto: true,
            min_content_main: min_content_main.max(0.0),
            max_content_main: max_content_main.max(min_content_main.max(0.0)),
            min_content_cross: intrinsic_cross.max(0.0),
            max_content_cross: intrinsic_cross.max(0.0),
            margin: BoxEdges::zero(),
            border: BoxEdges::zero(),
            padding: BoxEdges::zero(),
            margin_main_start_auto: false,
            margin_main_end_auto: false,
            margin_cross_start_auto: false,
            margin_cross_end_auto: false,
            box_sizing_border_box: false,
            align_self: None,
            baseline: intrinsic_cross.max(0.0) * 0.8,
            is_replaced: false,
            visibility_collapse: false,
        }
    }

    /// Returns `(main_chrome, cross_chrome)` for border + padding.
    #[inline]
    pub fn border_padding_axes(&self, horizontal: bool) -> (f64, f64) {
        let bp = self.border.add(self.padding);
        if horizontal {
            (bp.horizontal(), bp.vertical())
        } else {
            (bp.vertical(), bp.horizontal())
        }
    }

    /// Returns `(main_margin, cross_margin)` for non-auto margins.
    #[inline]
    pub fn margin_axes(&self, horizontal: bool) -> (f64, f64) {
        if horizontal {
            (self.margin.horizontal(), self.margin.vertical())
        } else {
            (self.margin.vertical(), self.margin.horizontal())
        }
    }
}

/// Resolved sizing and placement of a single flex item on a [`ResolvedFlexLine`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFlexItem {
    /// Item identifier.
    pub id: u64,
    /// Computed flex base size (content-box along main axis).
    pub flex_base_size: f64,
    /// Automatic minimum main size computed for `min-width: auto` / `min-height: auto`.
    pub automatic_min_main: f64,
    /// Hypothetical main size (flex base size clamped to `[min_main, max_main]`).
    pub hypothetical_main_size: f64,
    /// Final resolved content-box main size after flexible length freezing loop.
    pub resolved_main_size: f64,
    /// Final resolved content-box cross size after aspect-ratio & stretch pass.
    pub resolved_cross_size: f64,
    /// Final border-box rectangle in container content-box coordinates.
    pub border_box_rect: LayoutRect,
    /// Final content-box rectangle in container content-box coordinates.
    pub content_box_rect: LayoutRect,
    /// Whether this item was frozen due to hitting its minimum main size.
    pub frozen_at_min: bool,
    /// Whether this item was frozen due to hitting its maximum main size.
    pub frozen_at_max: bool,
    /// Whether `aspect-ratio` was actively used to transfer main or cross size.
    pub used_aspect_ratio: bool,
}

/// A single resolved flex line produced by [`FlexBasisContentSolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFlexLine {
    /// 0-based line index.
    pub line_index: usize,
    /// Items laid out on this line in visual order.
    pub items: Vec<ResolvedFlexItem>,
    /// Sum of outer main sizes + gaps on this line.
    pub used_main_size: f64,
    /// Remaining main-axis free space after flexing (before `justify-content`).
    pub remaining_free_space: f64,
    /// Cross-axis position of this line relative to container content-box.
    pub cross_position: f64,
    /// Resolved cross-axis breadth of this line.
    pub cross_size: f64,
    /// Shared baseline offset for baseline-aligned items on this line.
    pub line_baseline: f64,
    /// Number of freezing loop iterations executed to resolve flexible lengths.
    pub freeze_iterations: usize,
    /// Total `flex-grow` factor sum across items on this line.
    pub total_flex_grow: f64,
    /// Total scaled `flex-shrink` factor sum across items on this line.
    pub total_scaled_flex_shrink: f64,
}

/// Complete resolved flex layout across all lines.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFlexLayout {
    /// Resolved flex lines.
    pub lines: Vec<ResolvedFlexLine>,
    /// Resolved container inner main size.
    pub container_inner_main: f64,
    /// Resolved container inner cross size.
    pub container_inner_cross: f64,
    /// Cross-size struts recorded from `visibility: collapse` items.
    pub collapsed_struts: Vec<(u64, f64)>,
}

impl ResolvedFlexLayout {
    /// Looks up a resolved item across all flex lines by `id`.
    pub fn find_item(&self, item_id: u64) -> Option<&ResolvedFlexItem> {
        for line in &self.lines {
            if let Some(found) = line.items.iter().find(|it| it.id == item_id) {
                return Some(found);
            }
        }
        None
    }
}

/// Internal working state for an item during CSS Flexbox §9.2–9.7 resolution.
#[derive(Debug, Clone)]
struct FlexWorkingItem {
    spec_index: usize,
    flex_base_size: f64,
    automatic_min_main: f64,
    eff_min_main: f64,
    eff_max_main: f64,
    hypothetical_main: f64,
    target_main: f64,
    resolved_cross: f64,
    main_bp: f64,
    cross_bp: f64,
    main_margin: f64,
    cross_margin: f64,
    frozen: bool,
    frozen_at_min: bool,
    frozen_at_max: bool,
    used_aspect_ratio: bool,
}

/// Solver for CSS Flexbox Level 1 `flex-basis: content`, `aspect-ratio` axis transfer,
/// `min-width: auto` clamping, iterative `flex-grow`/`flex-shrink` freezing, and multi-line `gap`.
#[derive(Debug, Clone)]
pub struct FlexBasisContentSolver {
    /// Maximum freezing loop iterations per flex line (guards against floating-point oscillation).
    pub max_freeze_iterations: usize,
}

impl Default for FlexBasisContentSolver {
    fn default() -> Self {
        Self {
            max_freeze_iterations: 64,
        }
    }
}

impl FlexBasisContentSolver {
    /// Creates a new solver with default parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Transfers a content-box dimension across axes using `aspect_ratio` (`width / height`).
    ///
    /// When `horizontal_main` is true:
    /// - `cross_to_main`: `width = height * ratio`
    /// - `main_to_cross`: `height = width / ratio`
    ///
    /// When `horizontal_main` is false (column flex):
    /// - `cross_to_main`: `height = width / ratio`
    /// - `main_to_cross`: `width = height * ratio`
    #[inline]
    pub fn transfer_cross_to_main(cross_content: f64, ratio: f64, horizontal_main: bool) -> f64 {
        if !ratio.is_finite() || ratio <= LAYOUT_EPSILON {
            return cross_content.max(0.0);
        }
        if horizontal_main {
            (cross_content * ratio).max(0.0)
        } else {
            (cross_content / ratio).max(0.0)
        }
    }

    /// Transfers a main-axis content-box dimension to the cross axis using `aspect_ratio`.
    #[inline]
    pub fn transfer_main_to_cross(main_content: f64, ratio: f64, horizontal_main: bool) -> f64 {
        if !ratio.is_finite() || ratio <= LAYOUT_EPSILON {
            return main_content.max(0.0);
        }
        if horizontal_main {
            (main_content / ratio).max(0.0)
        } else {
            (main_content * ratio).max(0.0)
        }
    }

    /// Resolves all flex lines and item rectangles for `container` and `items`.
    pub fn solve(
        &self,
        container: &FlexContainerSpec,
        items: &[FlexItemSpec],
    ) -> ResolvedFlexLayout {
        let horizontal = container.direction.is_horizontal();
        let main_gap = container.main_gap.max(0.0);
        let cross_gap = container.cross_gap.max(0.0);
        let container_main = container.main_size.max(0.0);

        // Sort items stably by CSS `order`.
        let mut ordered_indices: Vec<usize> = (0..items.len()).collect();
        ordered_indices.sort_by_key(|&idx| items[idx].order);

        // Separate visibility: collapse struts while recording their hypothetical cross sizes.
        let mut collapsed_struts = Vec::new();
        let mut working: Vec<FlexWorkingItem> = Vec::with_capacity(ordered_indices.len());

        for idx in ordered_indices {
            let item = &items[idx];
            let (main_bp, cross_bp) = item.border_padding_axes(horizontal);
            let (main_margin, cross_margin) = item.margin_axes(horizontal);

            if item.visibility_collapse {
                let strut_cross = item
                    .specified_cross_size
                    .unwrap_or(item.max_content_cross)
                    .max(item.min_cross_size.unwrap_or(0.0))
                    + cross_bp
                    + cross_margin;
                collapsed_struts.push((item.id, strut_cross.max(0.0)));
                continue;
            }

            let ratio = item.aspect_ratio.effective_ratio(item.is_replaced);
            let definite_cross_content = self.resolve_definite_cross_content(
                item,
                container,
                cross_bp,
                cross_margin,
            );

            // Step 1: Compute Flex Base Size (CSS Flexbox §9.2.3).
            let (flex_base_size, used_ratio_for_basis) = self.compute_flex_base_size(
                item,
                container,
                horizontal,
                main_bp,
                definite_cross_content,
                ratio,
            );

            // Step 2: Compute Automatic Minimum Size (`min-width: auto` / `min-height: auto`,
            // CSS Flexbox §4.5).
            let automatic_min_main = self.compute_automatic_min_main(
                item,
                horizontal,
                main_bp,
                cross_bp,
                definite_cross_content,
                ratio,
            );

            let eff_min_main = if let Some(explicit_min) = item.min_main_size {
                self.to_content_box(explicit_min, main_bp, item.box_sizing_border_box)
            } else if item.min_main_auto {
                automatic_min_main
            } else {
                0.0
            };

            let eff_max_main = item
                .max_main_size
                .map(|mx| self.to_content_box(mx, main_bp, item.box_sizing_border_box))
                .unwrap_or(f64::INFINITY)
                .max(eff_min_main);

            // Step 3: Hypothetical main size = clamp(flex_base_size, eff_min_main, eff_max_main).
            let hypothetical_main = flex_base_size.clamp(eff_min_main, eff_max_main);

            working.push(FlexWorkingItem {
                spec_index: idx,
                flex_base_size,
                automatic_min_main,
                eff_min_main,
                eff_max_main,
                hypothetical_main,
                target_main: hypothetical_main,
                resolved_cross: definite_cross_content.unwrap_or(item.max_content_cross),
                main_bp,
                cross_bp,
                main_margin,
                cross_margin,
                frozen: false,
                frozen_at_min: false,
                frozen_at_max: false,
                used_aspect_ratio: used_ratio_for_basis,
            });
        }

        if working.is_empty() {
            let max_strut = collapsed_struts
                .iter()
                .map(|(_, s)| *s)
                .fold(0.0_f64, f64::max);
            return ResolvedFlexLayout {
                lines: Vec::new(),
                container_inner_main: container_main,
                container_inner_cross: container.cross_size.unwrap_or(max_strut).max(0.0),
                collapsed_struts,
            };
        }

        // Step 4: Collect flex items into flex lines accounting for `main_gap`.
        let mut line_slices: Vec<Vec<FlexWorkingItem>> = Vec::new();
        if container.wrap == FlexWrap::NoWrap || !container.main_size_definite {
            line_slices.push(working);
        } else {
            let mut current_line: Vec<FlexWorkingItem> = Vec::new();
            let mut current_used = 0.0;
            for item in working {
                let outer_hyp = item.hypothetical_main + item.main_bp + item.main_margin;
                let gap_needed = if current_line.is_empty() {
                    0.0
                } else {
                    main_gap
                };
                if !current_line.is_empty()
                    && current_used + gap_needed + outer_hyp > container_main + LAYOUT_EPSILON
                {
                    line_slices.push(current_line);
                    current_line = vec![item];
                    current_used = outer_hyp;
                } else {
                    current_used += gap_needed + outer_hyp;
                    current_line.push(item);
                }
            }
            if !current_line.is_empty() {
                line_slices.push(current_line);
            }
        }

        let single_line = line_slices.len() == 1;

        // Step 5 & 6: Resolve flexible lengths via iterative freezing loop per line, then
        // compute cross sizes and baselines.
        let mut resolved_lines: Vec<ResolvedFlexLine> = Vec::with_capacity(line_slices.len());
        for (line_idx, mut line_items) in line_slices.into_iter().enumerate() {
            let (freeze_iters, remaining_free, total_grow, total_scaled_shrink) =
                self.resolve_flexible_lengths(
                    &mut line_items,
                    items,
                    container_main,
                    container.main_size_definite,
                    main_gap,
                );

            // Resolve hypothetical cross size for each item (re-evaluating aspect-ratio
            // now that `target_main` is final).
            let mut line_cross = 0.0_f64;
            let mut max_ascent = 0.0_f64;
            let mut max_descent = 0.0_f64;

            for wi in &mut line_items {
                let spec = &items[wi.spec_index];
                let ratio = spec.aspect_ratio.effective_ratio(spec.is_replaced);
                let cross_min = spec
                    .min_cross_size
                    .map(|m| self.to_content_box(m, wi.cross_bp, spec.box_sizing_border_box))
                    .unwrap_or(0.0);
                let cross_max = spec
                    .max_cross_size
                    .map(|m| self.to_content_box(m, wi.cross_bp, spec.box_sizing_border_box))
                    .unwrap_or(f64::INFINITY)
                    .max(cross_min);

                let cross_content = if let Some(explicit_cross) = spec.specified_cross_size {
                    self.to_content_box(explicit_cross, wi.cross_bp, spec.box_sizing_border_box)
                } else if let Some(r) = ratio {
                    wi.used_aspect_ratio = true;
                    Self::transfer_main_to_cross(wi.target_main, r, horizontal)
                } else {
                    spec.max_content_cross
                };

                wi.resolved_cross = cross_content.clamp(cross_min, cross_max);
                let outer_cross = wi.resolved_cross + wi.cross_bp + wi.cross_margin;
                line_cross = line_cross.max(outer_cross);

                let align = spec.align_self.unwrap_or(container.align_items);
                if align == ItemAlignment::Baseline {
                    let cross_start_margin = if horizontal {
                        spec.margin.top
                    } else {
                        spec.margin.left
                    };
                    let ascent = cross_start_margin + spec.baseline;
                    let descent = (outer_cross - ascent).max(0.0);
                    max_ascent = max_ascent.max(ascent);
                    max_descent = max_descent.max(descent);
                }
            }

            if max_ascent + max_descent > line_cross {
                line_cross = max_ascent + max_descent;
            }
            if single_line && let Some(def_cross) = container.cross_size {
                line_cross = def_cross.max(0.0);
            }

            // Apply `align-items: stretch` to items without explicit cross size or auto cross margins.
            for wi in &mut line_items {
                let spec = &items[wi.spec_index];
                let align = spec.align_self.unwrap_or(container.align_items);
                let can_stretch = align == ItemAlignment::Stretch
                    && spec.specified_cross_size.is_none()
                    && !spec.margin_cross_start_auto
                    && !spec.margin_cross_end_auto;
                if can_stretch {
                    let cross_min = spec
                        .min_cross_size
                        .map(|m| self.to_content_box(m, wi.cross_bp, spec.box_sizing_border_box))
                        .unwrap_or(0.0);
                    let cross_max = spec
                        .max_cross_size
                        .map(|m| self.to_content_box(m, wi.cross_bp, spec.box_sizing_border_box))
                        .unwrap_or(f64::INFINITY)
                        .max(cross_min);
                    let stretched = (line_cross - wi.cross_bp - wi.cross_margin).max(0.0);
                    wi.resolved_cross = stretched.clamp(cross_min, cross_max);
                }
            }

            // Compute main-axis positions (auto margins + justify-content + direction reversal).
            let used_main_without_free = line_items
                .iter()
                .map(|wi| wi.target_main + wi.main_bp + wi.main_margin)
                .sum::<f64>()
                + (line_items.len().saturating_sub(1) as f64) * main_gap;

            let eff_main_container = if container.main_size_definite {
                container_main
            } else {
                used_main_without_free
            };
            let free_for_justify = (eff_main_container - used_main_without_free).max(0.0);

            let auto_margin_count: usize = line_items
                .iter()
                .map(|wi| {
                    let s = &items[wi.spec_index];
                    usize::from(s.margin_main_start_auto) + usize::from(s.margin_main_end_auto)
                })
                .sum();

            let (initial_offset, extra_between, auto_margin_share) = if auto_margin_count > 0 {
                (0.0, 0.0, free_for_justify / (auto_margin_count as f64))
            } else {
                let n = line_items.len();
                let (init, between) = match container.justify_content {
                    FlexJustifyContent::FlexStart => (0.0, 0.0),
                    FlexJustifyContent::FlexEnd => (free_for_justify, 0.0),
                    FlexJustifyContent::Center => (free_for_justify * 0.5, 0.0),
                    FlexJustifyContent::SpaceBetween => {
                        if n > 1 {
                            (0.0, free_for_justify / ((n - 1) as f64))
                        } else {
                            (0.0, 0.0)
                        }
                    }
                    FlexJustifyContent::SpaceAround => {
                        let slot = free_for_justify / (n as f64);
                        (slot * 0.5, slot)
                    }
                    FlexJustifyContent::SpaceEvenly => {
                        let slot = free_for_justify / ((n + 1) as f64);
                        (slot, slot)
                    }
                };
                (init, between, 0.0)
            };

            let mut cursor_main = initial_offset;
            let mut built_items = Vec::with_capacity(line_items.len());
            for (idx_in_line, wi) in line_items.iter().enumerate() {
                let spec = &items[wi.spec_index];
                let m_start = if spec.margin_main_start_auto {
                    auto_margin_share
                } else if horizontal {
                    spec.margin.left
                } else {
                    spec.margin.top
                };
                let m_end = if spec.margin_main_end_auto {
                    auto_margin_share
                } else if horizontal {
                    spec.margin.right
                } else {
                    spec.margin.bottom
                };

                let border_main_size = wi.target_main + wi.main_bp;
                let border_main_pos = if container.direction.is_reversed() {
                    eff_main_container - (cursor_main + m_start + border_main_size)
                } else {
                    cursor_main + m_start
                };

                // Cross-axis local offset within the line (finalized with line cross_position below).
                let border_cross_size = wi.resolved_cross + wi.cross_bp;
                let align = spec.align_self.unwrap_or(container.align_items);
                let c_start_fixed = if horizontal {
                    spec.margin.top
                } else {
                    spec.margin.left
                };
                let c_end_fixed = if horizontal {
                    spec.margin.bottom
                } else {
                    spec.margin.right
                };
                let cross_free = (line_cross - border_cross_size - c_start_fixed - c_end_fixed).max(0.0);
                let local_cross_pos = match (spec.margin_cross_start_auto, spec.margin_cross_end_auto) {
                    (true, true) => c_start_fixed + cross_free * 0.5,
                    (true, false) => line_cross - border_cross_size - c_end_fixed,
                    (false, true) => c_start_fixed,
                    (false, false) => match align {
                        ItemAlignment::Start | ItemAlignment::Stretch => c_start_fixed,
                        ItemAlignment::End => line_cross - border_cross_size - c_end_fixed,
                        ItemAlignment::Center => c_start_fixed + cross_free * 0.5,
                        ItemAlignment::Baseline => (max_ascent - spec.baseline).max(c_start_fixed),
                    },
                };

                let border_box_rect = if horizontal {
                    LayoutRect::new(
                        border_main_pos,
                        local_cross_pos,
                        border_main_size,
                        border_cross_size,
                    )
                } else {
                    LayoutRect::new(
                        local_cross_pos,
                        border_main_pos,
                        border_cross_size,
                        border_main_size,
                    )
                };
                let content_box_rect = border_box_rect.inset_by(spec.border).inset_by(spec.padding);

                built_items.push(ResolvedFlexItem {
                    id: spec.id,
                    flex_base_size: wi.flex_base_size,
                    automatic_min_main: wi.automatic_min_main,
                    hypothetical_main_size: wi.hypothetical_main,
                    resolved_main_size: wi.target_main,
                    resolved_cross_size: wi.resolved_cross,
                    border_box_rect,
                    content_box_rect,
                    frozen_at_min: wi.frozen_at_min,
                    frozen_at_max: wi.frozen_at_max,
                    used_aspect_ratio: wi.used_aspect_ratio,
                });

                cursor_main += m_start + border_main_size + m_end;
                if idx_in_line + 1 < line_items.len() {
                    cursor_main += main_gap + extra_between;
                }
            }

            resolved_lines.push(ResolvedFlexLine {
                line_index: line_idx,
                items: built_items,
                used_main_size: used_main_without_free,
                remaining_free_space: remaining_free,
                cross_position: 0.0,
                cross_size: line_cross,
                line_baseline: max_ascent,
                freeze_iterations: freeze_iters,
                total_flex_grow: total_grow,
                total_scaled_flex_shrink: total_scaled_shrink,
            });
        }

        // Step 7: Align flex lines along the cross axis (`align-content`, `cross_gap`, `wrap-reverse`).
        let num_lines = resolved_lines.len();
        let sum_line_cross: f64 = resolved_lines.iter().map(|l| l.cross_size).sum();
        let total_cross_gaps = (num_lines.saturating_sub(1) as f64) * cross_gap;
        let max_strut = collapsed_struts
            .iter()
            .map(|(_, s)| *s)
            .fold(0.0_f64, f64::max);
        let natural_cross = (sum_line_cross + total_cross_gaps).max(max_strut);
        let container_inner_cross = container
            .cross_size
            .map(|c| c.max(0.0))
            .unwrap_or(natural_cross);

        let cross_free = (container_inner_cross - (sum_line_cross + total_cross_gaps)).max(0.0);
        let (cross_init, cross_between, extra_stretch_per_line) = if num_lines > 0 && cross_free > 0.0 {
            match container.align_content {
                FlexAlignContent::Stretch => (0.0, 0.0, cross_free / (num_lines as f64)),
                FlexAlignContent::FlexStart => (0.0, 0.0, 0.0),
                FlexAlignContent::FlexEnd => (cross_free, 0.0, 0.0),
                FlexAlignContent::Center => (cross_free * 0.5, 0.0, 0.0),
                FlexAlignContent::SpaceBetween => {
                    if num_lines > 1 {
                        (0.0, cross_free / ((num_lines - 1) as f64), 0.0)
                    } else {
                        (0.0, 0.0, 0.0)
                    }
                }
                FlexAlignContent::SpaceAround => {
                    let slot = cross_free / (num_lines as f64);
                    (slot * 0.5, slot, 0.0)
                }
                FlexAlignContent::SpaceEvenly => {
                    let slot = cross_free / ((num_lines + 1) as f64);
                    (slot, slot, 0.0)
                }
            }
        } else {
            (0.0, 0.0, 0.0)
        };

        let mut cross_cursor = cross_init;
        for (i, line) in resolved_lines.iter_mut().enumerate() {
            line.cross_size += extra_stretch_per_line;
            let line_pos = if container.wrap == FlexWrap::WrapReverse {
                container_inner_cross - (cross_cursor + line.cross_size)
            } else {
                cross_cursor
            };
            line.cross_position = line_pos;

            for item in &mut line.items {
                if horizontal {
                    item.border_box_rect.y += line_pos;
                    item.content_box_rect.y += line_pos;
                } else {
                    item.border_box_rect.x += line_pos;
                    item.content_box_rect.x += line_pos;
                }
            }

            cross_cursor += line.cross_size;
            if i + 1 < num_lines {
                cross_cursor += cross_gap + cross_between;
            }
        }

        let resolved_main = if container.main_size_definite {
            container_main
        } else {
            resolved_lines
                .iter()
                .map(|l| l.used_main_size)
                .fold(0.0_f64, f64::max)
        };

        ResolvedFlexLayout {
            lines: resolved_lines,
            container_inner_main: resolved_main,
            container_inner_cross,
            collapsed_struts,
        }
    }

    #[inline]
    fn to_content_box(&self, dim: f64, bp: f64, border_box: bool) -> f64 {
        if border_box {
            (dim - bp).max(0.0)
        } else {
            dim.max(0.0)
        }
    }

    fn resolve_definite_cross_content(
        &self,
        item: &FlexItemSpec,
        container: &FlexContainerSpec,
        cross_bp: f64,
        cross_margin: f64,
    ) -> Option<f64> {
        if let Some(explicit_cross) = item.specified_cross_size {
            let mut val = self.to_content_box(explicit_cross, cross_bp, item.box_sizing_border_box);
            if let Some(mn) = item.min_cross_size {
                val = val.max(self.to_content_box(mn, cross_bp, item.box_sizing_border_box));
            }
            if let Some(mx) = item.max_cross_size {
                val = val.min(self.to_content_box(mx, cross_bp, item.box_sizing_border_box));
            }
            return Some(val.max(0.0));
        }

        // Single-line stretched flex container with definite cross size gives stretched items
        // a definite cross size (CSS Flexbox §9.8).
        let align = item.align_self.unwrap_or(container.align_items);
        if container.wrap == FlexWrap::NoWrap
            && align == ItemAlignment::Stretch
            && !item.margin_cross_start_auto
            && !item.margin_cross_end_auto
            && let Some(container_cross) = container.cross_size
        {
            let stretched = (container_cross - cross_bp - cross_margin).max(0.0);
            let mut val = stretched;
            if let Some(mn) = item.min_cross_size {
                val = val.max(self.to_content_box(mn, cross_bp, item.box_sizing_border_box));
            }
            if let Some(mx) = item.max_cross_size {
                val = val.min(self.to_content_box(mx, cross_bp, item.box_sizing_border_box));
            }
            return Some(val.max(0.0));
        }

        None
    }

    fn compute_flex_base_size(
        &self,
        item: &FlexItemSpec,
        container: &FlexContainerSpec,
        horizontal: bool,
        main_bp: f64,
        definite_cross_content: Option<f64>,
        ratio: Option<f64>,
    ) -> (f64, bool) {
        match item.flex_basis {
            FlexBasisSpec::Length(len) => (
                self.to_content_box(len, main_bp, item.box_sizing_border_box),
                false,
            ),
            FlexBasisSpec::Percent(pct) => {
                if container.main_size_definite {
                    let px = container.main_size * (pct / 100.0);
                    (
                        self.to_content_box(px, main_bp, item.box_sizing_border_box),
                        false,
                    )
                } else {
                    // Indefinite container percentage falls back to `content`.
                    self.resolve_content_basis(item, horizontal, definite_cross_content, ratio)
                }
            }
            FlexBasisSpec::MinContent => (item.min_content_main, false),
            FlexBasisSpec::MaxContent => (item.max_content_main, false),
            FlexBasisSpec::FitContent(limit) => {
                let target = limit.max(0.0).min(item.max_content_main).max(item.min_content_main);
                (target, false)
            }
            FlexBasisSpec::Auto => {
                if let Some(spec_main) = item.specified_main_size {
                    (
                        self.to_content_box(spec_main, main_bp, item.box_sizing_border_box),
                        false,
                    )
                } else {
                    self.resolve_content_basis(item, horizontal, definite_cross_content, ratio)
                }
            }
            FlexBasisSpec::Content => {
                self.resolve_content_basis(item, horizontal, definite_cross_content, ratio)
            }
        }
    }

    fn resolve_content_basis(
        &self,
        item: &FlexItemSpec,
        horizontal: bool,
        definite_cross_content: Option<f64>,
        ratio: Option<f64>,
    ) -> (f64, bool) {
        // Per CSS Flexbox §9.2.3.B: if the item has an aspect ratio, a definite cross size,
        // and `flex-basis: content`, the flex base size is calculated from the definite cross
        // size and the aspect ratio.
        if let (Some(r), Some(cross)) = (ratio, definite_cross_content) {
            let transferred = Self::transfer_cross_to_main(cross, r, horizontal);
            return (transferred, true);
        }
        (item.max_content_main, false)
    }

    fn compute_automatic_min_main(
        &self,
        item: &FlexItemSpec,
        horizontal: bool,
        main_bp: f64,
        cross_bp: f64,
        definite_cross_content: Option<f64>,
        ratio: Option<f64>,
    ) -> f64 {
        // CSS Flexbox §4.5 Content-based minimum size:
        // `min(content_size_suggestion, specified_size_suggestion, transferred_size_suggestion)`
        // where each suggestion is clamped by explicit `max_main_size` if present.
        let max_clamp = item
            .max_main_size
            .map(|mx| self.to_content_box(mx, main_bp, item.box_sizing_border_box));

        let clamp_suggestion = |v: f64| -> f64 {
            let v = v.max(0.0);
            max_clamp.map_or(v, |mx| v.min(mx))
        };

        let content_suggestion = clamp_suggestion(item.min_content_main);

        let specified_suggestion = item
            .specified_main_size
            .map(|s| clamp_suggestion(self.to_content_box(s, main_bp, item.box_sizing_border_box)));

        let transferred_suggestion = if let Some(r) = ratio {
            // Transfer min/max cross constraints through the aspect ratio.
            let mut transferred = definite_cross_content
                .map(|c| Self::transfer_cross_to_main(c, r, horizontal))
                .unwrap_or(content_suggestion);
            if let Some(min_c) = item.min_cross_size {
                let min_c_content = self.to_content_box(min_c, cross_bp, item.box_sizing_border_box);
                transferred = transferred.max(Self::transfer_cross_to_main(min_c_content, r, horizontal));
            }
            if let Some(max_c) = item.max_cross_size {
                let max_c_content = self.to_content_box(max_c, cross_bp, item.box_sizing_border_box);
                transferred = transferred.min(Self::transfer_cross_to_main(max_c_content, r, horizontal));
            }
            Some(clamp_suggestion(transferred))
        } else {
            None
        };

        let mut auto_min = content_suggestion;
        if let Some(spec_sug) = specified_suggestion {
            auto_min = auto_min.min(spec_sug);
        }
        if let Some(trans_sug) = transferred_suggestion {
            auto_min = auto_min.min(trans_sug);
        }
        auto_min.max(0.0)
    }

    /// Executes the CSS Flexbox §9.7 Resolve Flexible Lengths iterative freezing algorithm.
    fn resolve_flexible_lengths(
        &self,
        line: &mut [FlexWorkingItem],
        specs: &[FlexItemSpec],
        container_main: f64,
        container_definite: bool,
        main_gap: f64,
    ) -> (usize, f64, f64, f64) {
        let total_gaps = (line.len().saturating_sub(1) as f64) * main_gap;
        let sum_hyp_outer: f64 = line
            .iter()
            .map(|wi| wi.hypothetical_main + wi.main_bp + wi.main_margin)
            .sum();

        let total_grow: f64 = line
            .iter()
            .map(|wi| specs[wi.spec_index].flex_grow.max(0.0))
            .sum();
        let total_scaled_shrink: f64 = line
            .iter()
            .map(|wi| specs[wi.spec_index].flex_shrink.max(0.0) * wi.flex_base_size)
            .sum();

        if !container_definite {
            for wi in line.iter_mut() {
                wi.target_main = wi.hypothetical_main;
                wi.frozen = true;
            }
            return (0, 0.0, total_grow, total_scaled_shrink);
        }

        // Determine whether we are growing or shrinking.
        let growing = (sum_hyp_outer + total_gaps) < container_main;

        // Initial freeze pass (CSS Flexbox §9.7 Step 2).
        for wi in line.iter_mut() {
            let spec = &specs[wi.spec_index];
            let flex_factor = if growing {
                spec.flex_grow.max(0.0)
            } else {
                spec.flex_shrink.max(0.0)
            };
            if flex_factor == 0.0
                || (growing && wi.flex_base_size > wi.hypothetical_main)
                || (!growing && wi.flex_base_size < wi.hypothetical_main)
            {
                wi.target_main = wi.hypothetical_main;
                wi.frozen = true;
            } else {
                wi.target_main = wi.flex_base_size;
                wi.frozen = false;
            }
        }

        let compute_free_space = |items_slice: &[FlexWorkingItem]| -> f64 {
            let used: f64 = items_slice
                .iter()
                .map(|wi| {
                    let main_sz = if wi.frozen {
                        wi.target_main
                    } else {
                        wi.flex_base_size
                    };
                    main_sz + wi.main_bp + wi.main_margin
                })
                .sum();
            container_main - total_gaps - used
        };

        let initial_free_space = compute_free_space(line);
        let mut iterations = 0usize;

        while iterations < self.max_freeze_iterations {
            let unfrozen_count = line.iter().filter(|wi| !wi.frozen).count();
            if unfrozen_count == 0 {
                break;
            }
            iterations += 1;

            let mut remaining_free = compute_free_space(line);
            let sum_unfrozen_factors: f64 = line
                .iter()
                .filter(|wi| !wi.frozen)
                .map(|wi| {
                    let s = &specs[wi.spec_index];
                    if growing {
                        s.flex_grow.max(0.0)
                    } else {
                        s.flex_shrink.max(0.0)
                    }
                })
                .sum();

            // Per CSS Flexbox §9.7 Step 4.c: if sum of unfrozen flex factors < 1,
            // cap distributed free space to `initial_free_space * sum_unfrozen_factors`.
            if sum_unfrozen_factors < 1.0 {
                let capped = initial_free_space * sum_unfrozen_factors;
                if capped.abs() < remaining_free.abs() {
                    remaining_free = capped;
                }
            }

            if remaining_free.abs() > LAYOUT_EPSILON {
                if growing && remaining_free > 0.0 {
                    let grow_sum: f64 = line
                        .iter()
                        .filter(|wi| !wi.frozen)
                        .map(|wi| specs[wi.spec_index].flex_grow.max(0.0))
                        .sum();
                    if grow_sum > 0.0 {
                        for wi in line.iter_mut().filter(|wi| !wi.frozen) {
                            let share = specs[wi.spec_index].flex_grow.max(0.0) / grow_sum;
                            wi.target_main = wi.flex_base_size + remaining_free * share;
                        }
                    }
                } else if !growing && remaining_free < 0.0 {
                    let scaled_shrink_sum: f64 = line
                        .iter()
                        .filter(|wi| !wi.frozen)
                        .map(|wi| specs[wi.spec_index].flex_shrink.max(0.0) * wi.flex_base_size)
                        .sum();
                    if scaled_shrink_sum > LAYOUT_EPSILON {
                        for wi in line.iter_mut().filter(|wi| !wi.frozen) {
                            let scaled =
                                specs[wi.spec_index].flex_shrink.max(0.0) * wi.flex_base_size;
                            let ratio = scaled / scaled_shrink_sum;
                            wi.target_main = wi.flex_base_size + remaining_free * ratio;
                        }
                    }
                }
            }

            // Clamp violations and compute total violation sign (CSS Flexbox §9.7 Step 4.d).
            let mut total_violation = 0.0;
            let mut min_violators = Vec::new();
            let mut max_violators = Vec::new();

            for (i, wi) in line.iter_mut().enumerate() {
                if wi.frozen {
                    continue;
                }
                let unclamped = wi.target_main;
                let clamped = unclamped.clamp(wi.eff_min_main, wi.eff_max_main);
                let delta = clamped - unclamped;
                wi.target_main = clamped;
                total_violation += delta;
                if delta > LAYOUT_EPSILON {
                    min_violators.push(i);
                } else if delta < -LAYOUT_EPSILON {
                    max_violators.push(i);
                }
            }

            if total_violation.abs() <= LAYOUT_EPSILON {
                // No net violation — freeze all remaining items and exit loop.
                for (i, wi) in line.iter_mut().enumerate() {
                    if !wi.frozen {
                        wi.frozen = true;
                        if (wi.target_main - wi.eff_min_main).abs() <= LAYOUT_EPSILON
                            && min_violators.contains(&i)
                        {
                            wi.frozen_at_min = true;
                        }
                    }
                }
                break;
            } else if total_violation > 0.0 {
                // Freeze all min violators.
                for idx in min_violators {
                    line[idx].frozen = true;
                    line[idx].frozen_at_min = true;
                }
            } else {
                // Freeze all max violators.
                for idx in max_violators {
                    line[idx].frozen = true;
                    line[idx].frozen_at_max = true;
                }
            }
        }

        let final_used: f64 = line
            .iter()
            .map(|wi| wi.target_main + wi.main_bp + wi.main_margin)
            .sum::<f64>()
            + total_gaps;
        let final_free = container_main - final_used;

        (iterations, final_free, total_grow, total_scaled_shrink)
    }
}

// ============================================================================
// SUBSYSTEM 3: Multi-Axis `position: sticky`
// ============================================================================

/// Four-sided optional sticky inset constraints (`top`, `right`, `bottom`, `left`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StickyInsets {
    pub top: Option<f64>,
    pub right: Option<f64>,
    pub bottom: Option<f64>,
    pub left: Option<f64>,
}

impl StickyInsets {
    /// Creates sticky insets with all four sides specified.
    pub const fn new(
        top: Option<f64>,
        right: Option<f64>,
        bottom: Option<f64>,
        left: Option<f64>,
    ) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Creates a top-only sticky inset.
    pub const fn top_only(top: f64) -> Self {
        Self {
            top: Some(top),
            right: None,
            bottom: None,
            left: None,
        }
    }

    /// Creates a top-left 2D sticky inset (common for table corner headers).
    pub const fn top_left(top: f64, left: f64) -> Self {
        Self {
            top: Some(top),
            right: None,
            bottom: None,
            left: Some(left),
        }
    }

    /// Returns true if at least one sticky edge inset is active.
    #[inline]
    pub const fn has_any(self) -> bool {
        self.top.is_some()
            || self.right.is_some()
            || self.bottom.is_some()
            || self.left.is_some()
    }
}

/// Semantic role of a sticky box (affects containing-block clamping rules for tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StickyBoxRole {
    /// Standard flow sticky element constrained to its containing block.
    #[default]
    Normal,
    /// Sticky `<thead>` or `<th>` row header constrained to the table or row-group box.
    TableHeader,
    /// Sticky `<tfoot>` footer constrained to the table box.
    TableFooter,
    /// Sticky first/last column `<th>`/`<td>` constrained to the table's horizontal extent.
    TableColumnCell,
    /// Sticky 2D corner cell (`top` + `left` simultaneously inside a scrollable table).
    TableCornerCell,
}

/// Scroll container clip & scrollport geometry used by [`MultiAxisStickyResolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollContainerClip {
    /// Unique scroll container identifier.
    pub id: u64,
    /// Optional ancestor scroll container id (for nested scroll containers).
    pub parent_scroll_id: Option<u64>,
    /// Visual viewport rectangle of this scroll container in document coordinates
    /// (excluding borders, before scrollbars).
    pub viewport_rect: LayoutRect,
    /// Current horizontal scroll offset (`scrollLeft`).
    pub scroll_offset_x: f64,
    /// Current vertical scroll offset (`scrollTop`).
    pub scroll_offset_y: f64,
    /// Total scrollable content bounding box in this container's content space.
    pub content_bounds: LayoutRect,
    /// Whether this container scrolls horizontally (`overflow-x: auto|scroll|hidden`).
    pub clips_x: bool,
    /// Whether this container scrolls vertically (`overflow-y: auto|scroll|hidden`).
    pub clips_y: bool,
    /// Scrollbar gutter thickness on the right and bottom edges.
    pub scrollbar_right: f64,
    pub scrollbar_bottom: f64,
}

impl ScrollContainerClip {
    /// Creates a basic scrollable viewport clip at `(0, 0)` with the given size and scroll offset.
    pub fn new(
        id: u64,
        viewport_rect: LayoutRect,
        scroll_offset_x: f64,
        scroll_offset_y: f64,
    ) -> Self {
        Self {
            id,
            parent_scroll_id: None,
            viewport_rect,
            scroll_offset_x,
            scroll_offset_y,
            content_bounds: LayoutRect::new(0.0, 0.0, viewport_rect.width, viewport_rect.height),
            clips_x: true,
            clips_y: true,
            scrollbar_right: 0.0,
            scrollbar_bottom: 0.0,
        }
    }

    /// Computes the visible scrollport rectangle in this scroll container's content coordinates.
    pub fn visible_content_rect(&self) -> LayoutRect {
        let usable_w = (self.viewport_rect.width - self.scrollbar_right).max(0.0);
        let usable_h = (self.viewport_rect.height - self.scrollbar_bottom).max(0.0);
        LayoutRect::new(
            self.scroll_offset_x,
            self.scroll_offset_y,
            usable_w,
            usable_h,
        )
    }
}

/// Specification of a `position: sticky` element to resolve.
#[derive(Debug, Clone, PartialEq)]
pub struct StickyBoxSpec {
    /// Unique element identifier.
    pub id: u64,
    /// Semantic role (normal block vs table header/footer/column/corner).
    pub role: StickyBoxRole,
    /// Nearest ancestor scroll container ID.
    pub scroll_container_id: u64,
    /// Containing block rectangle in the nearest scroll container's content space.
    pub containing_block_rect: LayoutRect,
    /// Optional table box rectangle (for `TableHeader`/`TableFooter`/`TableColumnCell`/`TableCornerCell`).
    pub table_box_rect: Option<LayoutRect>,
    /// Element's normal-flow border-box rectangle in scroll container content space.
    pub normal_flow_rect: LayoutRect,
    /// Sticky inset constraints (`top`, `right`, `bottom`, `left`).
    pub insets: StickyInsets,
    /// Element's margins (CSS Positioned Layout 3 §3.6 uses margin box for CB clamping).
    pub margin: BoxEdges,
    /// Optional ancestor sticky box ID (if this sticky element is nested inside another sticky box).
    pub ancestor_sticky_id: Option<u64>,
}

impl StickyBoxSpec {
    /// Creates a standard sticky box inside `scroll_container_id`.
    pub fn new(
        id: u64,
        scroll_container_id: u64,
        containing_block_rect: LayoutRect,
        normal_flow_rect: LayoutRect,
        insets: StickyInsets,
    ) -> Self {
        Self {
            id,
            role: StickyBoxRole::Normal,
            scroll_container_id,
            containing_block_rect,
            table_box_rect: None,
            normal_flow_rect,
            insets,
            margin: BoxEdges::zero(),
            ancestor_sticky_id: None,
        }
    }
}

/// Single-axis sticky resolution diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StickyAxisDetail {
    /// Final translation applied along this axis (`resolved_pos - normal_pos`).
    pub offset: f64,
    /// Whether the start inset (`top` or `left`) actively pushed the box.
    pub stuck_start: bool,
    /// Whether the end inset (`bottom` or `right`) actively pushed the box.
    pub stuck_end: bool,
    /// Whether the containing block's start boundary clamped the sticky box.
    pub clamped_cb_start: bool,
    /// Whether the containing block's end boundary clamped the sticky box.
    pub clamped_cb_end: bool,
}

/// Resolved sticky positioning result for a single [`StickyBoxSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStickyBox {
    /// Element identifier.
    pub id: u64,
    /// Original normal-flow border-box rectangle.
    pub normal_flow_rect: LayoutRect,
    /// Resolved sticky border-box rectangle in scroll container content space.
    pub resolved_rect: LayoutRect,
    /// Net sticky translation `(dx, dy)` from normal flow.
    pub visual_offset: LayoutPoint,
    /// Horizontal axis detail (`left` / `right`).
    pub x_detail: StickyAxisDetail,
    /// Vertical axis detail (`top` / `bottom`).
    pub y_detail: StickyAxisDetail,
    /// Ordered list of ancestor scroll container IDs whose viewports constrained this box.
    pub contributing_scrollers: Vec<u64>,
    /// True if the box moved from its normal-flow position on either axis.
    pub is_stuck: bool,
    /// True if the resolved box lies completely outside the effective scrollport clip.
    pub is_clipped_out: bool,
}

/// Multi-axis `position: sticky` resolver supporting simultaneous `top`/`bottom`/`left`/`right`
/// insets, nested scroll container chains, containing-block clamping, nested sticky ancestors,
/// and 2D table sticky headers/columns/corners.
#[derive(Debug, Clone, Default)]
pub struct MultiAxisStickyResolver {
    scrollers: HashMap<u64, ScrollContainerClip>,
}

impl MultiAxisStickyResolver {
    /// Creates an empty sticky resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates a scroll container clip.
    pub fn register_scroller(&mut self, clip: ScrollContainerClip) {
        self.scrollers.insert(clip.id, clip);
    }

    /// Updates scroll offsets for an already-registered scroll container.
    pub fn set_scroll_offset(&mut self, scroll_id: u64, scroll_x: f64, scroll_y: f64) -> bool {
        if let Some(sc) = self.scrollers.get_mut(&scroll_id) {
            sc.scroll_offset_x = scroll_x;
            sc.scroll_offset_y = scroll_y;
            true
        } else {
            false
        }
    }

    /// Resolves a single sticky box (assuming no unresolved ancestor sticky boxes).
    pub fn resolve_one(
        &self,
        spec: &StickyBoxSpec,
    ) -> Result<ResolvedStickyBox, ModernLayoutError> {
        self.resolve_with_ancestor_offset(spec, LayoutPoint::zero())
    }

    /// Resolves a batch of sticky boxes in topological ancestor order, propagating
    /// resolved sticky offsets from sticky parents to nested sticky children.
    pub fn resolve_all(
        &self,
        specs: &[StickyBoxSpec],
    ) -> Result<Vec<ResolvedStickyBox>, ModernLayoutError> {
        let mut by_id: HashMap<u64, &StickyBoxSpec> = HashMap::with_capacity(specs.len());
        for s in specs {
            by_id.insert(s.id, s);
        }

        let mut resolved_map: HashMap<u64, ResolvedStickyBox> = HashMap::with_capacity(specs.len());
        let mut visiting: HashSet<u64> = HashSet::new();

        for spec in specs {
            self.resolve_recursive_batch(spec.id, &by_id, &mut resolved_map, &mut visiting)?;
        }

        let mut ordered = Vec::with_capacity(specs.len());
        for spec in specs {
            if let Some(res) = resolved_map.get(&spec.id) {
                ordered.push(res.clone());
            }
        }
        Ok(ordered)
    }

    fn resolve_recursive_batch(
        &self,
        id: u64,
        by_id: &HashMap<u64, &StickyBoxSpec>,
        resolved_map: &mut HashMap<u64, ResolvedStickyBox>,
        visiting: &mut HashSet<u64>,
    ) -> Result<LayoutPoint, ModernLayoutError> {
        if let Some(existing) = resolved_map.get(&id) {
            return Ok(existing.visual_offset);
        }
        let Some(&spec) = by_id.get(&id) else {
            return Ok(LayoutPoint::zero());
        };
        if !visiting.insert(id) {
            // Cycle guard: break cycle cleanly with zero ancestor offset.
            return Ok(LayoutPoint::zero());
        }

        let ancestor_offset = if let Some(anc_id) = spec.ancestor_sticky_id {
            self.resolve_recursive_batch(anc_id, by_id, resolved_map, visiting)?
        } else {
            LayoutPoint::zero()
        };

        let result = self.resolve_with_ancestor_offset(spec, ancestor_offset)?;
        let offset = result.visual_offset;
        resolved_map.insert(id, result);
        visiting.remove(&id);
        Ok(offset)
    }

    fn resolve_with_ancestor_offset(
        &self,
        spec: &StickyBoxSpec,
        ancestor_offset: LayoutPoint,
    ) -> Result<ResolvedStickyBox, ModernLayoutError> {
        let (effective_scrollport, contributing_scrollers) =
            self.compute_effective_scrollport(spec.scroll_container_id)?;

        // Shift normal-flow rect and containing block by any already-resolved ancestor sticky offset.
        let shifted_normal = spec
            .normal_flow_rect
            .translate(ancestor_offset.x, ancestor_offset.y);

        // Determine the effective containing block for clamping.
        // For table sticky roles, use the table box rect (if supplied) intersected or substituted
        // so headers/footers/columns never escape their table container.
        let base_cb = match spec.role {
            StickyBoxRole::Normal => spec.containing_block_rect,
            StickyBoxRole::TableHeader
            | StickyBoxRole::TableFooter
            | StickyBoxRole::TableColumnCell
            | StickyBoxRole::TableCornerCell => spec
                .table_box_rect
                .unwrap_or(spec.containing_block_rect),
        };
        let shifted_cb = base_cb.translate(ancestor_offset.x, ancestor_offset.y);

        // Resolve X axis (`left` / `right`) and Y axis (`top` / `bottom`) independently.
        let (resolved_x, x_detail) = Self::resolve_single_axis(
            shifted_normal.x,
            shifted_normal.width,
            spec.margin.left,
            spec.margin.right,
            shifted_cb.left(),
            shifted_cb.right(),
            effective_scrollport.left(),
            effective_scrollport.right(),
            spec.insets.left,
            spec.insets.right,
        );

        let (resolved_y, y_detail) = Self::resolve_single_axis(
            shifted_normal.y,
            shifted_normal.height,
            spec.margin.top,
            spec.margin.bottom,
            shifted_cb.top(),
            shifted_cb.bottom(),
            effective_scrollport.top(),
            effective_scrollport.bottom(),
            spec.insets.top,
            spec.insets.bottom,
        );

        let resolved_rect = LayoutRect::new(
            resolved_x,
            resolved_y,
            spec.normal_flow_rect.width,
            spec.normal_flow_rect.height,
        );
        let visual_offset = LayoutPoint::new(
            resolved_rect.x - spec.normal_flow_rect.x,
            resolved_rect.y - spec.normal_flow_rect.y,
        );
        let is_stuck = visual_offset.x.abs() > LAYOUT_EPSILON
            || visual_offset.y.abs() > LAYOUT_EPSILON;
        let is_clipped_out = resolved_rect.intersect(effective_scrollport).is_none();

        Ok(ResolvedStickyBox {
            id: spec.id,
            normal_flow_rect: spec.normal_flow_rect,
            resolved_rect,
            visual_offset,
            x_detail,
            y_detail,
            contributing_scrollers,
            is_stuck,
            is_clipped_out,
        })
    }

    /// Walks the ancestor scroll container chain from `scroll_container_id` up to the root
    /// viewport and computes the effective visible scrollport rectangle in the leaf scroller's
    /// content coordinate space.
    fn compute_effective_scrollport(
        &self,
        leaf_scroll_id: u64,
    ) -> Result<(LayoutRect, Vec<u64>), ModernLayoutError> {
        let leaf = self
            .scrollers
            .get(&leaf_scroll_id)
            .ok_or(ModernLayoutError::MissingScrollContainer {
                scroll_container_id: leaf_scroll_id,
            })?;

        let mut chain = vec![leaf];
        let mut visited = HashSet::new();
        visited.insert(leaf.id);

        let mut current = leaf;
        while let Some(parent_id) = current.parent_scroll_id {
            if !visited.insert(parent_id) {
                break;
            }
            if let Some(parent) = self.scrollers.get(&parent_id) {
                chain.push(parent);
                current = parent;
            } else {
                break;
            }
        }

        // Start with the leaf scrollport in leaf content coordinates.
        let mut eff_rect = leaf.visible_content_rect();
        let contributing_ids: Vec<u64> = chain.iter().map(|c| c.id).collect();

        // Intersect with each ancestor scroll container's visible viewport projected into
        // the leaf scroller's content space.
        // A point `(lx, ly)` in leaf content space maps to parent content space via:
        //   `px = leaf.viewport_rect.x + (lx - leaf.scroll_offset_x)`
        //   `py = leaf.viewport_rect.y + (ly - leaf.scroll_offset_y)`
        // Therefore an ancestor's visible rect `[ax0..ax1]` maps back into leaf content space
        // by subtracting the accumulated `(viewport_origin - scroll_offset)` shift.
        let mut shift_x = leaf.viewport_rect.x - leaf.scroll_offset_x;
        let mut shift_y = leaf.viewport_rect.y - leaf.scroll_offset_y;

        for ancestor in chain.iter().skip(1) {
            let anc_vis = ancestor.visible_content_rect();
            let projected_into_leaf = LayoutRect::new(
                anc_vis.x - shift_x,
                anc_vis.y - shift_y,
                anc_vis.width,
                anc_vis.height,
            );

            let new_left = if ancestor.clips_x {
                eff_rect.left().max(projected_into_leaf.left())
            } else {
                eff_rect.left()
            };
            let new_right = if ancestor.clips_x {
                eff_rect.right().min(projected_into_leaf.right())
            } else {
                eff_rect.right()
            };
            let new_top = if ancestor.clips_y {
                eff_rect.top().max(projected_into_leaf.top())
            } else {
                eff_rect.top()
            };
            let new_bottom = if ancestor.clips_y {
                eff_rect.bottom().min(projected_into_leaf.bottom())
            } else {
                eff_rect.bottom()
            };

            eff_rect = LayoutRect::from_ltrb(
                new_left,
                new_top,
                new_right.max(new_left),
                new_bottom.max(new_top),
            );

            shift_x += ancestor.viewport_rect.x - ancestor.scroll_offset_x;
            shift_y += ancestor.viewport_rect.y - ancestor.scroll_offset_y;
        }

        Ok((eff_rect, contributing_ids))
    }

    /// Resolves sticky positioning along a single axis per CSS Positioned Layout Level 3 §3.6.
    #[allow(clippy::too_many_arguments)]
    fn resolve_single_axis(
        normal_pos: f64,
        box_size: f64,
        margin_start: f64,
        margin_end: f64,
        cb_start: f64,
        cb_end: f64,
        port_start: f64,
        port_end: f64,
        inset_start: Option<f64>,
        inset_end: Option<f64>,
    ) -> (f64, StickyAxisDetail) {
        if inset_start.is_none() && inset_end.is_none() {
            return (normal_pos, StickyAxisDetail::default());
        }

        // The box's margin box must never escape `[cb_start, cb_end]`.
        let cb_min_border_pos = cb_start + margin_start;
        let cb_max_border_pos = (cb_end - margin_end - box_size).max(cb_min_border_pos);

        let mut pos = normal_pos;
        let mut stuck_start = false;
        let mut stuck_end = false;
        let mut clamped_cb_start = false;
        let mut clamped_cb_end = false;

        match (inset_start, inset_end) {
            (Some(s_inset), None) => {
                // Sticky start (`top` or `left`): push forward to `port_start + s_inset`,
                // but never past `cb_max_border_pos` and never behind `normal_pos`.
                let desired = port_start + s_inset;
                if desired > pos {
                    if desired > cb_max_border_pos {
                        pos = cb_max_border_pos.max(normal_pos);
                        clamped_cb_end = true;
                    } else {
                        pos = desired;
                    }
                    stuck_start = (pos - normal_pos).abs() > LAYOUT_EPSILON;
                }
            }
            (None, Some(e_inset)) => {
                // Sticky end (`bottom` or `right`): pull backward to `port_end - e_inset - box_size`,
                // but never before `cb_min_border_pos` and never past `normal_pos`.
                let desired = port_end - e_inset - box_size;
                if desired < pos {
                    if desired < cb_min_border_pos {
                        pos = cb_min_border_pos.min(normal_pos);
                        clamped_cb_start = true;
                    } else {
                        pos = desired;
                    }
                    stuck_end = (pos - normal_pos).abs() > LAYOUT_EPSILON;
                }
            }
            (Some(s_inset), Some(e_inset)) => {
                // Simultaneous opposing insets (`top` + `bottom` or `left` + `right`):
                // Compute scrollport constraint window `[min_port_pos, max_port_pos]`.
                let min_port_pos = port_start + s_inset;
                let max_port_pos = port_end - e_inset - box_size;

                if min_port_pos <= max_port_pos {
                    // Box fits inside the inset scrollport window: clamp `pos` into it,
                    // then clamp to the containing block.
                    if pos < min_port_pos {
                        pos = min_port_pos;
                        stuck_start = true;
                    } else if pos > max_port_pos {
                        pos = max_port_pos;
                        stuck_end = true;
                    }
                } else {
                    // Over-constrained (scrollport minus both insets is smaller than `box_size`):
                    // Per CSS Positioned Layout 3 §3.6, start inset takes precedence over end inset.
                    if pos < min_port_pos {
                        pos = min_port_pos;
                        stuck_start = true;
                    }
                }

                // Enforce containing block bounds strictly.
                if pos > cb_max_border_pos {
                    pos = cb_max_border_pos;
                    clamped_cb_end = true;
                }
                if pos < cb_min_border_pos {
                    pos = cb_min_border_pos;
                    clamped_cb_start = true;
                }
            }
            (None, None) => {}
        }

        let detail = StickyAxisDetail {
            offset: pos - normal_pos,
            stuck_start,
            stuck_end,
            clamped_cb_start,
            clamped_cb_end,
        };
        (pos, detail)
    }
}

// ============================================================================
// SUBSYSTEM 4: `display: contents` Box Splicer
// ============================================================================

/// CSS `display` mode relevant to box tree generation and `display: contents` splicing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayMode {
    #[default]
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    TableRowGroup,
    TableRow,
    TableCell,
    ListItem,
    Contents,
    None,
    Ruby,
    RubyBase,
    RubyText,
}

impl DisplayMode {
    /// Returns the formatting context established by this display mode for its direct children.
    pub const fn establishes_formatting_context(self) -> FormattingContextKind {
        match self {
            Self::Flex | Self::InlineFlex => FormattingContextKind::Flex,
            Self::Grid | Self::InlineGrid => FormattingContextKind::Grid,
            Self::Table | Self::TableRowGroup | Self::TableRow => FormattingContextKind::Table,
            Self::Ruby => FormattingContextKind::Ruby,
            Self::Inline | Self::RubyBase | Self::RubyText => FormattingContextKind::Inline,
            Self::Block
            | Self::InlineBlock
            | Self::TableCell
            | Self::ListItem
            | Self::Contents
            | Self::None => FormattingContextKind::Block,
        }
    }

    /// Blockifies an inline-level display mode when spliced into a Flex or Grid parent
    /// (CSS Display Level 3 §2.7).
    pub const fn blockify(self) -> Self {
        match self {
            Self::Inline => Self::Block,
            Self::InlineBlock => Self::Block,
            Self::InlineFlex => Self::Flex,
            Self::InlineGrid => Self::Grid,
            Self::Ruby | Self::RubyBase | Self::RubyText => Self::Block,
            other => other,
        }
    }
}

/// Parent formatting context receiving spliced children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormattingContextKind {
    #[default]
    Block,
    Inline,
    Flex,
    Grid,
    Table,
    Ruby,
}

/// Inherited CSS style properties preserved across `display: contents` boundaries.
#[derive(Debug, Clone, PartialEq)]
pub struct InheritedStyleSnapshot {
    /// Inherited `color` (RGBA8 packed).
    pub color_rgba: Option<u32>,
    /// Inherited `font-size` in CSS pixels.
    pub font_size_px: Option<f64>,
    /// Inherited `font-weight` (`100..=900`).
    pub font_weight: Option<u16>,
    /// Inherited `line-height` multiplier.
    pub line_height: Option<f64>,
    /// Inherited `direction: rtl`.
    pub direction_rtl: Option<bool>,
    /// Inherited `visibility: hidden`.
    pub visibility_hidden: Option<bool>,
    /// Inherited CSS custom properties (`--foo: bar`).
    pub custom_properties: BTreeMap<String, String>,
}

impl Default for InheritedStyleSnapshot {
    fn default() -> Self {
        Self {
            color_rgba: None,
            font_size_px: None,
            font_weight: None,
            line_height: None,
            direction_rtl: None,
            visibility_hidden: None,
            custom_properties: BTreeMap::new(),
        }
    }
}

impl InheritedStyleSnapshot {
    /// Merges `child` overrides on top of `self` (the parent's resolved inherited style).
    pub fn cascade_with(&self, child: &Self) -> Self {
        let mut custom_properties = self.custom_properties.clone();
        for (k, v) in &child.custom_properties {
            custom_properties.insert(k.clone(), v.clone());
        }
        Self {
            color_rgba: child.color_rgba.or(self.color_rgba),
            font_size_px: child.font_size_px.or(self.font_size_px),
            font_weight: child.font_weight.or(self.font_weight),
            line_height: child.line_height.or(self.line_height),
            direction_rtl: child.direction_rtl.or(self.direction_rtl),
            visibility_hidden: child.visibility_hidden.or(self.visibility_hidden),
            custom_properties,
        }
    }
}

/// CSS counter directive evaluated in DOM tree order (including on `display: contents` nodes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CounterDirective {
    /// `counter-reset: <name> <initial_value>` — creates a new counter scope on the element.
    Reset(String, i64),
    /// `counter-increment: <name> <delta>`.
    Increment(String, i64),
    /// `counter-set: <name> <value>`.
    Set(String, i64),
}

/// Input logical DOM/style tree node for [`DisplayContentsSplicer`].
#[derive(Debug, Clone, PartialEq)]
pub struct LogicalBoxNode {
    /// Unique DOM node identifier.
    pub node_id: u64,
    /// Tag name (used to detect replaced elements like `img`, `input`, `canvas`, `video`, `iframe`).
    pub tag_name: String,
    /// Computed `display` value.
    pub display: DisplayMode,
    /// CSS `order` property (used in Flex/Grid parents).
    pub order: i32,
    /// Optional `grid-area` or placement hint preserved through splicing.
    pub grid_area: Option<String>,
    /// Optional `flex-grow` hint preserved through splicing.
    pub flex_grow: Option<f64>,
    /// Inherited style overrides declared on this node.
    pub style: InheritedStyleSnapshot,
    /// CSS counter directives declared on this node.
    pub counters: Vec<CounterDirective>,
    /// Optional `::before` pseudo-element node (generated even for `display: contents`!).
    pub pseudo_before: Option<Box<LogicalBoxNode>>,
    /// Optional `::after` pseudo-element node (generated even for `display: contents`!).
    pub pseudo_after: Option<Box<LogicalBoxNode>>,
    /// Explicitly marks this node as a replaced element (overrides tag-based detection).
    pub is_replaced: bool,
    /// Optional text payload for text-only nodes.
    pub text_content: Option<String>,
    /// Direct child nodes in DOM order.
    pub children: Vec<LogicalBoxNode>,
}

impl LogicalBoxNode {
    /// Creates an element node with `node_id`, `tag_name`, and `display`.
    pub fn element(node_id: u64, tag_name: impl Into<String>, display: DisplayMode) -> Self {
        let tag = tag_name.into();
        let is_replaced = Self::is_replaced_tag(&tag);
        Self {
            node_id,
            tag_name: tag,
            display,
            order: 0,
            grid_area: None,
            flex_grow: None,
            style: InheritedStyleSnapshot::default(),
            counters: Vec::new(),
            pseudo_before: None,
            pseudo_after: None,
            is_replaced,
            text_content: None,
            children: Vec::new(),
        }
    }

    /// Creates a text node.
    pub fn text(node_id: u64, text: impl Into<String>) -> Self {
        Self {
            node_id,
            tag_name: "#text".to_string(),
            display: DisplayMode::Inline,
            order: 0,
            grid_area: None,
            flex_grow: None,
            style: InheritedStyleSnapshot::default(),
            counters: Vec::new(),
            pseudo_before: None,
            pseudo_after: None,
            is_replaced: false,
            text_content: Some(text.into()),
            children: Vec::new(),
        }
    }

    /// Returns true if `tag` is a CSS Display 3 Appendix B replaced/unusual element where
    /// `display: contents` must compute to `display: none`.
    pub fn is_replaced_tag(tag: &str) -> bool {
        matches!(
            tag.to_ascii_lowercase().as_str(),
            "img"
                | "input"
                | "textarea"
                | "select"
                | "canvas"
                | "video"
                | "audio"
                | "iframe"
                | "embed"
                | "object"
                | "br"
                | "wbr"
                | "hr"
        )
    }

    /// Appends a child node and returns `self` for builder chaining.
    pub fn with_child(mut self, child: LogicalBoxNode) -> Self {
        self.children.push(child);
        self
    }

    /// Appends multiple child nodes.
    pub fn with_children(mut self, children: Vec<LogicalBoxNode>) -> Self {
        self.children.extend(children);
        self
    }
}

/// A child box produced after splicing through zero or more `display: contents` wrappers.
#[derive(Debug, Clone, PartialEq)]
pub struct SplicedChild {
    /// DOM node ID of this materialized box.
    pub node_id: u64,
    /// Tag name of this box.
    pub tag_name: String,
    /// Immediate DOM parent ID (may be a `display: contents` element).
    pub dom_parent_id: u64,
    /// Actual formatting-context parent ID that owns this box.
    pub formatting_parent_id: u64,
    /// Ordered list of eliminated `display: contents` ancestor IDs spliced through (outer -> inner).
    pub spliced_through: Vec<u64>,
    /// Effective display mode after blockification (if inside Flex/Grid).
    pub effective_display: DisplayMode,
    /// Formatting context of the receiving parent.
    pub parent_context: FormattingContextKind,
    /// Fully cascaded inherited style snapshot (including properties from `display: contents` ancestors).
    pub inherited_style: InheritedStyleSnapshot,
    /// Snapshot of all active CSS counter values at the moment this box is generated.
    pub counter_snapshot: BTreeMap<String, i64>,
    /// CSS `order` preserved for Flex/Grid sorting.
    pub order: i32,
    /// Optional `grid-area` preserved.
    pub grid_area: Option<String>,
    /// Optional `flex-grow` preserved.
    pub flex_grow: Option<f64>,
    /// Optional text content (for text runs or anonymous flex/grid text items).
    pub text_content: Option<String>,
    /// True if this text node was auto-wrapped as an anonymous block item inside Flex/Grid.
    pub is_anonymous_item: bool,
    /// Recursively spliced descendants of this box (if it establishes its own container).
    pub children: Vec<SplicedChild>,
}

/// Complete report returned by [`DisplayContentsSplicer::splice`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpliceReport {
    /// Root container node ID.
    pub root_id: u64,
    /// Formatting context established by the root container.
    pub root_context: FormattingContextKind,
    /// Direct materialized children of the root container (including spliced grandchildren).
    pub children: Vec<SplicedChild>,
    /// All `display: contents` element IDs whose boxes were eliminated and children spliced.
    pub eliminated_contents_ids: Vec<u64>,
    /// All `display: none` element IDs skipped completely.
    pub skipped_none_ids: Vec<u64>,
    /// Replaced elements with `display: contents` that fell back to `display: none` per spec.
    pub replaced_contents_fallback_ids: Vec<u64>,
    /// Deepest consecutive chain of `display: contents` wrappers spliced through.
    pub max_contents_chain_depth: usize,
    /// Final counter values at the end of root traversal.
    pub final_counters: BTreeMap<String, i64>,
}

/// Scoped CSS counter stack supporting `counter-reset`, `counter-increment`, and `counter-set`.
#[derive(Debug, Clone, Default)]
struct CounterScopeStack {
    /// Maps counter name -> stack of active scoped values.
    stacks: BTreeMap<String, Vec<i64>>,
}

impl CounterScopeStack {
    fn apply_directives(&mut self, directives: &[CounterDirective]) -> Vec<String> {
        let mut created_scopes = Vec::new();
        for dir in directives {
            match dir {
                CounterDirective::Reset(name, init) => {
                    self.stacks.entry(name.clone()).or_default().push(*init);
                    created_scopes.push(name.clone());
                }
                CounterDirective::Increment(name, delta) => {
                    let stack = self.stacks.entry(name.clone()).or_default();
                    if let Some(top) = stack.last_mut() {
                        *top = top.saturating_add(*delta);
                    } else {
                        stack.push(*delta);
                    }
                }
                CounterDirective::Set(name, value) => {
                    let stack = self.stacks.entry(name.clone()).or_default();
                    if let Some(top) = stack.last_mut() {
                        *top = *value;
                    } else {
                        stack.push(*value);
                    }
                }
            }
        }
        created_scopes
    }

    fn pop_scopes(&mut self, created_scopes: &[String]) {
        for name in created_scopes.iter().rev() {
            if let Some(stack) = self.stacks.get_mut(name) {
                stack.pop();
                if stack.is_empty() {
                    self.stacks.remove(name);
                }
            }
        }
    }

    fn snapshot(&self) -> BTreeMap<String, i64> {
        let mut out = BTreeMap::new();
        for (name, stack) in &self.stacks {
            if let Some(&val) = stack.last() {
                out.insert(name.clone(), val);
            }
        }
        out
    }
}

/// Splices `display: contents` subtrees directly into parent Flex, Grid, Block, Inline,
/// Table, or Ruby formatting contexts while preserving CSS inheritance, pseudo-elements,
/// and counter evaluation order per CSS Display Level 3 §2.8 & Appendix B.
#[derive(Debug, Clone)]
pub struct DisplayContentsSplicer {
    /// Maximum recursion depth guard.
    pub max_depth: usize,
    /// Whether to skip whitespace-only text nodes when splicing into Flex/Grid parents.
    pub collapse_flex_grid_whitespace: bool,
}

impl Default for DisplayContentsSplicer {
    fn default() -> Self {
        Self {
            max_depth: 128,
            collapse_flex_grid_whitespace: true,
        }
    }
}

impl DisplayContentsSplicer {
    /// Creates a new splicer with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Splices the descendants of `root` into `root`'s formatting context.
    pub fn splice(&self, root: &LogicalBoxNode) -> Result<SpliceReport, ModernLayoutError> {
        let root_context = root.display.establishes_formatting_context();
        let mut counters = CounterScopeStack::default();
        let root_scopes = counters.apply_directives(&root.counters);

        let mut eliminated_contents_ids = Vec::new();
        let mut skipped_none_ids = Vec::new();
        let mut replaced_contents_fallback_ids = Vec::new();
        let mut max_contents_chain_depth = 0usize;

        let mut out_children = Vec::new();
        let mut chain = Vec::new();

        for child in &root.children {
            self.splice_node(
                child,
                root.node_id,
                root.node_id,
                root_context,
                &root.style,
                &mut counters,
                &mut chain,
                0,
                &mut out_children,
                &mut eliminated_contents_ids,
                &mut skipped_none_ids,
                &mut replaced_contents_fallback_ids,
                &mut max_contents_chain_depth,
            )?;
        }

        let final_counters = counters.snapshot();
        counters.pop_scopes(&root_scopes);

        Ok(SpliceReport {
            root_id: root.node_id,
            root_context,
            children: out_children,
            eliminated_contents_ids,
            skipped_none_ids,
            replaced_contents_fallback_ids,
            max_contents_chain_depth,
            final_counters,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn splice_node(
        &self,
        node: &LogicalBoxNode,
        dom_parent_id: u64,
        formatting_parent_id: u64,
        parent_context: FormattingContextKind,
        parent_style: &InheritedStyleSnapshot,
        counters: &mut CounterScopeStack,
        contents_chain: &mut Vec<u64>,
        depth: usize,
        out: &mut Vec<SplicedChild>,
        eliminated_contents_ids: &mut Vec<u64>,
        skipped_none_ids: &mut Vec<u64>,
        replaced_fallback_ids: &mut Vec<u64>,
        max_chain_depth: &mut usize,
    ) -> Result<(), ModernLayoutError> {
        if depth > self.max_depth {
            return Err(ModernLayoutError::MaxNestingDepthExceeded {
                max_depth: self.max_depth,
            });
        }

        // `display: none` suppresses the entire subtree including counters and pseudo-elements.
        if node.display == DisplayMode::None {
            skipped_none_ids.push(node.node_id);
            return Ok(());
        }

        // Replaced elements with `display: contents` compute to `display: none`
        // per CSS Display Level 3 Appendix B.
        if node.display == DisplayMode::Contents && node.is_replaced {
            replaced_fallback_ids.push(node.node_id);
            return Ok(());
        }

        // Cascade inherited properties through this node (even if `display: contents`).
        let cascaded_style = parent_style.cascade_with(&node.style);

        // Apply CSS counters on this node (per spec, `display: contents` elements STILL
        // evaluate `counter-reset`, `counter-increment`, and `counter-set`).
        let created_scopes = counters.apply_directives(&node.counters);

        if node.display == DisplayMode::Contents {
            eliminated_contents_ids.push(node.node_id);
            contents_chain.push(node.node_id);
            if contents_chain.len() > *max_chain_depth {
                *max_chain_depth = contents_chain.len();
            }

            // `::before` pseudo-element is generated in-order before normal children.
            if let Some(before) = &node.pseudo_before {
                self.splice_node(
                    before,
                    node.node_id,
                    formatting_parent_id,
                    parent_context,
                    &cascaded_style,
                    counters,
                    contents_chain,
                    depth + 1,
                    out,
                    eliminated_contents_ids,
                    skipped_none_ids,
                    replaced_fallback_ids,
                    max_chain_depth,
                )?;
            }

            // Splice all direct children into the SAME `formatting_parent_id` and `parent_context`.
            for child in &node.children {
                self.splice_node(
                    child,
                    node.node_id,
                    formatting_parent_id,
                    parent_context,
                    &cascaded_style,
                    counters,
                    contents_chain,
                    depth + 1,
                    out,
                    eliminated_contents_ids,
                    skipped_none_ids,
                    replaced_fallback_ids,
                    max_chain_depth,
                )?;
            }

            // `::after` pseudo-element is generated in-order after normal children.
            if let Some(after) = &node.pseudo_after {
                self.splice_node(
                    after,
                    node.node_id,
                    formatting_parent_id,
                    parent_context,
                    &cascaded_style,
                    counters,
                    contents_chain,
                    depth + 1,
                    out,
                    eliminated_contents_ids,
                    skipped_none_ids,
                    replaced_fallback_ids,
                    max_chain_depth,
                )?;
            }

            contents_chain.pop();
            counters.pop_scopes(&created_scopes);
            return Ok(());
        }

        // Collapse whitespace-only text nodes spliced directly into Flex or Grid containers
        // (CSS Flexbox §4 / CSS Grid §4: whitespace-only text runs do not generate flex/grid items).
        let is_flex_or_grid = matches!(
            parent_context,
            FormattingContextKind::Flex | FormattingContextKind::Grid
        );
        if is_flex_or_grid
            && self.collapse_flex_grid_whitespace
            && let Some(text) = &node.text_content
            && text.trim().is_empty()
        {
            counters.pop_scopes(&created_scopes);
            return Ok(());
        }

        let is_anonymous_item = is_flex_or_grid && node.text_content.is_some();
        let effective_display = if is_flex_or_grid {
            node.display.blockify()
        } else {
            node.display
        };

        let counter_snapshot = counters.snapshot();

        // Materialize this box's own descendants under its own formatting context.
        let own_context = effective_display.establishes_formatting_context();
        let mut child_out = Vec::new();
        let mut child_chain = Vec::new();

        if let Some(before) = &node.pseudo_before {
            self.splice_node(
                before,
                node.node_id,
                node.node_id,
                own_context,
                &cascaded_style,
                counters,
                &mut child_chain,
                depth + 1,
                &mut child_out,
                eliminated_contents_ids,
                skipped_none_ids,
                replaced_fallback_ids,
                max_chain_depth,
            )?;
        }

        for child in &node.children {
            self.splice_node(
                child,
                node.node_id,
                node.node_id,
                own_context,
                &cascaded_style,
                counters,
                &mut child_chain,
                depth + 1,
                &mut child_out,
                eliminated_contents_ids,
                skipped_none_ids,
                replaced_fallback_ids,
                max_chain_depth,
            )?;
        }

        if let Some(after) = &node.pseudo_after {
            self.splice_node(
                after,
                node.node_id,
                node.node_id,
                own_context,
                &cascaded_style,
                counters,
                &mut child_chain,
                depth + 1,
                &mut child_out,
                eliminated_contents_ids,
                skipped_none_ids,
                replaced_fallback_ids,
                max_chain_depth,
            )?;
        }

        out.push(SplicedChild {
            node_id: node.node_id,
            tag_name: node.tag_name.clone(),
            dom_parent_id,
            formatting_parent_id,
            spliced_through: contents_chain.clone(),
            effective_display,
            parent_context,
            inherited_style: cascaded_style,
            counter_snapshot,
            order: node.order,
            grid_area: node.grid_area.clone(),
            flex_grow: node.flex_grow,
            text_content: node.text_content.clone(),
            is_anonymous_item,
            children: child_out,
        });

        counters.pop_scopes(&created_scopes);
        Ok(())
    }
}

// ============================================================================
// SUBSYSTEM 5: CSS `text-wrap: balance` & `text-wrap: pretty`
// ============================================================================

/// CSS `text-wrap` line-breaking mode (CSS Text Module Level 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineBreakMode {
    /// Standard greedy first-fit line breaking (`text-wrap: wrap`).
    #[default]
    Wrap,
    /// Minimizes sum-of-squared line slack across up to `balance_max_lines` (default 6).
    Balance,
    /// Knuth-Plass-style DP optimizing paragraph raggedness and avoiding short last-line orphans.
    Pretty,
}

/// A single measurable word/inline token fed into [`BalancedLineBreaker`].
#[derive(Debug, Clone, PartialEq)]
pub struct WordToken {
    /// Text content of the token.
    pub text: String,
    /// Measured advance width of the token in CSS pixels.
    pub width: f64,
    /// Width of trailing inter-word space when another token follows on the same line.
    pub space_after_width: f64,
    /// Additional width if a hyphen is inserted at a break after this token.
    pub hyphen_width: f64,
    /// True if a mandatory newline (`\n` / `<br>`) occurs immediately after this token.
    pub mandatory_break_after: bool,
    /// True if this token ends with a soft hyphen / breakable hyphen opportunity.
    pub ends_with_hyphen_opportunity: bool,
    /// True if trailing punctuation on this token may hang past the line end.
    pub hanging_end_width: f64,
}

impl WordToken {
    /// Creates a standard word token with given text, width, and trailing space width.
    pub fn new(text: impl Into<String>, width: f64, space_after_width: f64) -> Self {
        Self {
            text: text.into(),
            width: width.max(0.0),
            space_after_width: space_after_width.max(0.0),
            hyphen_width: 0.0,
            mandatory_break_after: false,
            ends_with_hyphen_opportunity: false,
            hanging_end_width: 0.0,
        }
    }

    /// Creates a token sequence from whitespace-separated text using a fixed monospace glyph width.
    pub fn from_monospace_text(text: &str, char_width: f64) -> Vec<Self> {
        let cw = char_width.max(0.1);
        let mut tokens = Vec::new();
        let paragraphs: Vec<&str> = text.split('\n').collect();
        for (p_idx, para) in paragraphs.iter().enumerate() {
            let words: Vec<&str> = para.split_whitespace().collect();
            for (w_idx, word) in words.iter().enumerate() {
                let mut tok = Self::new(*word, (word.chars().count() as f64) * cw, cw);
                if w_idx + 1 == words.len() && p_idx + 1 < paragraphs.len() {
                    tok.mandatory_break_after = true;
                }
                tokens.push(tok);
            }
        }
        tokens
    }
}

/// Configuration parameters for [`BalancedLineBreaker`].
#[derive(Debug, Clone, PartialEq)]
pub struct LineBreakConfig {
    /// Available line measure in CSS pixels.
    pub max_width: f64,
    /// Requested CSS `text-wrap` mode.
    pub mode: LineBreakMode,
    /// Maximum line count allowed for `text-wrap: balance` before falling back to greedy
    /// (CSS Text 4 allows UAs to clamp at 6–10 lines; default is 6).
    pub balance_max_lines: usize,
    /// Penalty added when the final line of a multi-line paragraph is a short orphan
    /// (e.g. single short word or fill ratio below `orphan_min_fill_ratio`).
    pub orphan_penalty: f64,
    /// Minimum fill ratio (`used_width / max_width`) below which a last line is considered
    /// a short orphan in `text-wrap: pretty`.
    pub orphan_min_fill_ratio: f64,
    /// Penalty for breaking at a hyphenation opportunity.
    pub hyphen_penalty: f64,
    /// Extra penalty for two consecutive hyphenated lines.
    pub consecutive_hyphen_penalty: f64,
    /// Penalty for adjacent lines belonging to distant fitness classes (tight next to very loose).
    pub fitness_mismatch_penalty: f64,
}

impl Default for LineBreakConfig {
    fn default() -> Self {
        Self {
            max_width: 400.0,
            mode: LineBreakMode::Balance,
            balance_max_lines: 6,
            orphan_penalty: 50_000.0,
            orphan_min_fill_ratio: 0.35,
            hyphen_penalty: 250.0,
            consecutive_hyphen_penalty: 1_500.0,
            fitness_mismatch_penalty: 500.0,
        }
    }
}

/// A single laid-out line produced by [`BalancedLineBreaker`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutLine {
    /// 0-based line index.
    pub line_index: usize,
    /// Half-open token range `[start, end)` included on this line.
    pub token_range: (usize, usize),
    /// Joined text preview of tokens on this line.
    pub text: String,
    /// Total advance width of tokens + interior spaces on this line.
    pub used_width: f64,
    /// Remaining slack `(max_width - used_width)` (may be negative if a single word overflows).
    pub slack: f64,
    /// Ratio `used_width / max_width`.
    pub fill_ratio: f64,
    /// True if this line ends with a hyphen break.
    pub ends_with_hyphen: bool,
    /// True if this line ended due to a mandatory break.
    pub ends_with_mandatory_break: bool,
    /// Badness contribution of this line to the DP objective.
    pub badness: f64,
}

/// Complete line-breaking result returned by [`BalancedLineBreaker::break_lines`].
#[derive(Debug, Clone, PartialEq)]
pub struct BalancedLines {
    /// Mode requested by the caller.
    pub mode_requested: LineBreakMode,
    /// Effective mode used (e.g. `Wrap` if `Balance` exceeded `balance_max_lines`).
    pub mode_used: LineBreakMode,
    /// Laid-out lines in visual order.
    pub lines: Vec<LaidOutLine>,
    /// Total DP badness score (sum of squared slack + penalties).
    pub total_badness: f64,
    /// Widest line width.
    pub max_line_width: f64,
    /// Narrowest line width.
    pub min_line_width: f64,
    /// Variance of line widths across all lines (lower = more balanced).
    pub width_variance: f64,
    /// True if the last line is a short orphan (single word or below `orphan_min_fill_ratio`).
    pub has_short_last_line: bool,
    /// True if `Balance` fell back to greedy because greedy line count exceeded `balance_max_lines`.
    pub fell_back_to_greedy: bool,
    /// Number of DP states evaluated.
    pub dp_states_evaluated: usize,
}

/// Knuth-Plass-style dynamic-programming line breaker implementing CSS Text Level 4
/// `text-wrap: balance` (exact squared-slack minimization up to 6 lines) and
/// `text-wrap: pretty` (orphan avoidance and raggedness optimization).
#[derive(Debug, Clone, Default)]
pub struct BalancedLineBreaker;

impl BalancedLineBreaker {
    /// Creates a new `BalancedLineBreaker`.
    pub fn new() -> Self {
        Self
    }

    /// Breaks `tokens` according to `config`.
    pub fn break_lines(&self, tokens: &[WordToken], config: &LineBreakConfig) -> BalancedLines {
        if tokens.is_empty() {
            return BalancedLines {
                mode_requested: config.mode,
                mode_used: config.mode,
                lines: Vec::new(),
                total_badness: 0.0,
                max_line_width: 0.0,
                min_line_width: 0.0,
                width_variance: 0.0,
                has_short_last_line: false,
                fell_back_to_greedy: false,
                dp_states_evaluated: 0,
            };
        }

        let max_width = config.max_width.max(1.0);

        // Split into independent segments at mandatory breaks (`\n`).
        let mut segments: Vec<(usize, usize)> = Vec::new();
        let mut seg_start = 0usize;
        for (i, tok) in tokens.iter().enumerate() {
            if tok.mandatory_break_after {
                segments.push((seg_start, i + 1));
                seg_start = i + 1;
            }
        }
        if seg_start < tokens.len() {
            segments.push((seg_start, tokens.len()));
        }

        let mut all_ranges: Vec<(usize, usize)> = Vec::new();
        let mut total_dp_states = 0usize;
        let mut fell_back = false;
        let mut effective_mode = config.mode;

        for (s_start, s_end) in segments {
            let seg = &tokens[s_start..s_end];
            match config.mode {
                LineBreakMode::Wrap => {
                    let greedy = self.break_greedy(seg, max_width);
                    for (a, b) in greedy {
                        all_ranges.push((s_start + a, s_start + b));
                    }
                }
                LineBreakMode::Balance => {
                    let greedy = self.break_greedy(seg, max_width);
                    let target_lines = greedy.len();
                    if target_lines <= 1 {
                        for (a, b) in greedy {
                            all_ranges.push((s_start + a, s_start + b));
                        }
                    } else if target_lines > config.balance_max_lines {
                        fell_back = true;
                        effective_mode = LineBreakMode::Wrap;
                        for (a, b) in greedy {
                            all_ranges.push((s_start + a, s_start + b));
                        }
                    } else {
                        let (balanced, states) =
                            self.break_balance_dp(seg, max_width, target_lines, config);
                        total_dp_states += states;
                        for (a, b) in balanced {
                            all_ranges.push((s_start + a, s_start + b));
                        }
                    }
                }
                LineBreakMode::Pretty => {
                    let (pretty, states) = self.break_pretty_dp(seg, max_width, config);
                    total_dp_states += states;
                    for (a, b) in pretty {
                        all_ranges.push((s_start + a, s_start + b));
                    }
                }
            }
        }

        self.finalize_result(
            tokens,
            &all_ranges,
            max_width,
            config,
            effective_mode,
            fell_back,
            total_dp_states,
        )
    }

    /// Computes prefix sums so `line_width(i, j)` for half-open range `[i, j)` runs in O(1).
    fn build_prefix_tables(tokens: &[WordToken]) -> (Vec<f64>, Vec<f64>) {
        let n = tokens.len();
        let mut prefix_word_plus_space = vec![0.0_f64; n + 1];
        let mut spaces = vec![0.0_f64; n];
        for i in 0..n {
            spaces[i] = tokens[i].space_after_width;
            prefix_word_plus_space[i + 1] =
                prefix_word_plus_space[i] + tokens[i].width + tokens[i].space_after_width;
        }
        (prefix_word_plus_space, spaces)
    }

    /// Returns exact visual width of tokens `[i, j)` (excluding trailing space after `j - 1`,
    /// adding hyphen width if `j - 1` breaks at a hyphen, subtracting hanging punctuation).
    #[inline]
    fn range_width(
        tokens: &[WordToken],
        prefix: &[f64],
        spaces: &[f64],
        i: usize,
        j: usize,
        is_last_line_of_segment: bool,
    ) -> f64 {
        debug_assert!(i < j && j <= tokens.len());
        let raw = prefix[j] - prefix[i] - spaces[j - 1];
        let last = &tokens[j - 1];
        let hyphen = if !is_last_line_of_segment && last.ends_with_hyphen_opportunity {
            last.hyphen_width
        } else {
            0.0
        };
        (raw + hyphen - last.hanging_end_width).max(0.0)
    }

    /// Standard greedy first-fit line breaking (returns local `[start, end)` ranges).
    fn break_greedy(&self, tokens: &[WordToken], max_width: f64) -> Vec<(usize, usize)> {
        let n = tokens.len();
        if n == 0 {
            return Vec::new();
        }
        let (prefix, spaces) = Self::build_prefix_tables(tokens);
        let mut ranges = Vec::new();
        let mut i = 0usize;
        while i < n {
            let mut j = i + 1;
            while j < n {
                let candidate_w = Self::range_width(tokens, &prefix, &spaces, i, j + 1, j + 1 == n);
                if candidate_w <= max_width + LAYOUT_EPSILON {
                    j += 1;
                } else {
                    break;
                }
            }
            ranges.push((i, j));
            i = j;
        }
        ranges
    }

    /// Exact DP for `text-wrap: balance`: partitions `tokens` into exactly `target_lines`
    /// lines minimizing sum of squared slack `(max_width - line_width)^2` plus balance
    /// variance around the ideal average line width.
    fn break_balance_dp(
        &self,
        tokens: &[WordToken],
        max_width: f64,
        target_lines: usize,
        config: &LineBreakConfig,
    ) -> (Vec<(usize, usize)>, usize) {
        let n = tokens.len();
        let (prefix, spaces) = Self::build_prefix_tables(tokens);

        // Compute ideal balanced target width (average total width / target_lines, capped by max_width).
        let total_single_line = Self::range_width(tokens, &prefix, &spaces, 0, n, true);
        let ideal_width = (total_single_line / (target_lines as f64)).min(max_width);

        // dp[k][j] = minimum cost to place tokens[0..j] onto exactly k lines.
        let mut dp = vec![vec![f64::INFINITY; n + 1]; target_lines + 1];
        let mut prev = vec![vec![0usize; n + 1]; target_lines + 1];
        dp[0][0] = 0.0;
        let mut states = 0usize;

        for k in 1..=target_lines {
            let is_final_line = k == target_lines;
            for j in k..=n {
                // On the final line we only need j == n.
                if is_final_line && j != n {
                    continue;
                }
                for i in (k - 1)..j {
                    if !dp[k - 1][i].is_finite() {
                        continue;
                    }
                    let w = Self::range_width(tokens, &prefix, &spaces, i, j, is_final_line);
                    // Allow single overlong word on a line without failing, otherwise enforce max_width.
                    if w > max_width + LAYOUT_EPSILON && j > i + 1 {
                        continue;
                    }
                    states += 1;

                    // Combine squared slack against max_width AND squared deviation from ideal_width
                    // so lines converge to equal visual lengths rather than packing early lines.
                    let slack = (max_width - w).max(0.0);
                    let dev_ideal = w - ideal_width;
                    let mut line_cost = slack * slack + 2.0 * dev_ideal * dev_ideal;

                    if w > max_width {
                        let overflow = w - max_width;
                        line_cost += 1.0e6 + overflow * overflow * 100.0;
                    }
                    if !is_final_line && tokens[j - 1].ends_with_hyphen_opportunity {
                        line_cost += config.hyphen_penalty;
                    }

                    let candidate = dp[k - 1][i] + line_cost;
                    if candidate < dp[k][j] {
                        dp[k][j] = candidate;
                        prev[k][j] = i;
                    }
                }
            }
        }

        if !dp[target_lines][n].is_finite() {
            return (self.break_greedy(tokens, max_width), states);
        }

        // Backtrack optimal line boundaries.
        let mut ranges = Vec::with_capacity(target_lines);
        let mut cur = n;
        for k in (1..=target_lines).rev() {
            let start = prev[k][cur];
            ranges.push((start, cur));
            cur = start;
        }
        ranges.reverse();
        (ranges, states)
    }

    /// Knuth-Plass-style DP for `text-wrap: pretty`: minimizes cumulative squared slack
    /// across the paragraph while strongly penalizing short last-line orphans, consecutive
    /// hyphens, and jarring tight/loose fitness-class transitions.
    fn break_pretty_dp(
        &self,
        tokens: &[WordToken],
        max_width: f64,
        config: &LineBreakConfig,
    ) -> (Vec<(usize, usize)>, usize) {
        let n = tokens.len();
        if n <= 1 {
            return (vec![(0, n)], 1);
        }
        let (prefix, spaces) = Self::build_prefix_tables(tokens);

        // State: best cost to end a line at token boundary `j`, tracking previous fitness class
        // (0 = very loose, 1 = loose, 2 = normal, 3 = tight) and hyphen flag.
        let mut dp = vec![f64::INFINITY; n + 1];
        let mut prev = vec![0usize; n + 1];
        let mut fitness = vec![2u8; n + 1];
        let mut ended_hyphen = vec![false; n + 1];
        dp[0] = 0.0;
        let mut states = 0usize;

        for j in 1..=n {
            let is_last_line = j == n;
            for i in (0..j).rev() {
                if !dp[i].is_finite() {
                    continue;
                }
                let w = Self::range_width(tokens, &prefix, &spaces, i, j, is_last_line);
                if w > max_width + LAYOUT_EPSILON {
                    if j > i + 1 {
                        // Extending `i` further left will only increase `w`, so break early.
                        break;
                    }
                }
                states += 1;

                let fill = (w / max_width).clamp(0.0, 2.0);
                let slack = (max_width - w).max(0.0);
                let fit_class: u8 = if fill < 0.55 {
                    0
                } else if fill < 0.75 {
                    1
                } else if fill < 0.92 {
                    2
                } else {
                    3
                };

                let mut cost = if is_last_line {
                    // On the last line of a multi-line paragraph, normal slack is fine
                    // UNLESS it is a short orphan (single word or fill < orphan_min_fill_ratio).
                    let is_multi_line = i > 0;
                    let word_count = j - i;
                    let mut last_cost = slack * slack * 0.15;
                    if is_multi_line
                        && (word_count == 1 || fill < config.orphan_min_fill_ratio)
                    {
                        let deficit = (config.orphan_min_fill_ratio - fill).max(0.05);
                        last_cost += config.orphan_penalty * (1.0 + deficit * 4.0);
                        if word_count == 1 {
                            last_cost += config.orphan_penalty * 0.5;
                        }
                    }
                    last_cost
                } else {
                    slack * slack
                };

                if w > max_width {
                    let overflow = w - max_width;
                    cost += 1.0e6 + overflow * overflow * 100.0;
                }

                // Fitness-class adjacency penalty (Knuth-Plass §3).
                if i > 0 && !is_last_line {
                    let diff = (fit_class as i16 - fitness[i] as i16).unsigned_abs();
                    if diff > 1 {
                        cost += config.fitness_mismatch_penalty;
                    }
                }

                // Hyphenation penalties.
                let is_hyph = !is_last_line && tokens[j - 1].ends_with_hyphen_opportunity;
                if is_hyph {
                    cost += config.hyphen_penalty;
                    if ended_hyphen[i] {
                        cost += config.consecutive_hyphen_penalty;
                    }
                }

                let total = dp[i] + cost;
                if total < dp[j] {
                    dp[j] = total;
                    prev[j] = i;
                    fitness[j] = fit_class;
                    ended_hyphen[j] = is_hyph;
                }
            }
        }

        if !dp[n].is_finite() {
            return (self.break_greedy(tokens, max_width), states);
        }

        let mut ranges = Vec::new();
        let mut cur = n;
        while cur > 0 {
            let start = prev[cur];
            ranges.push((start, cur));
            cur = start;
        }
        ranges.reverse();
        (ranges, states)
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_result(
        &self,
        tokens: &[WordToken],
        ranges: &[(usize, usize)],
        max_width: f64,
        config: &LineBreakConfig,
        mode_used: LineBreakMode,
        fell_back_to_greedy: bool,
        dp_states_evaluated: usize,
    ) -> BalancedLines {
        let (prefix, spaces) = Self::build_prefix_tables(tokens);
        let mut lines = Vec::with_capacity(ranges.len());
        let mut total_badness = 0.0;
        let mut max_w = 0.0_f64;
        let mut min_w = f64::INFINITY;

        for (idx, &(start, end)) in ranges.iter().enumerate() {
            let is_last = idx + 1 == ranges.len();
            let used_w = Self::range_width(tokens, &prefix, &spaces, start, end, is_last);
            let slack = max_width - used_w;
            let fill_ratio = used_w / max_width;
            let ends_hyph = !is_last && tokens[end - 1].ends_with_hyphen_opportunity;
            let ends_mandatory = tokens[end - 1].mandatory_break_after;
            let badness = slack.max(0.0).powi(2);

            let mut text = String::new();
            for (k, tok) in tokens[start..end].iter().enumerate() {
                if k > 0 {
                    text.push(' ');
                }
                text.push_str(&tok.text);
            }
            if ends_hyph {
                text.push('-');
            }

            max_w = max_w.max(used_w);
            min_w = min_w.min(used_w);
            total_badness += badness;

            lines.push(LaidOutLine {
                line_index: idx,
                token_range: (start, end),
                text,
                used_width: used_w,
                slack,
                fill_ratio,
                ends_with_hyphen: ends_hyph,
                ends_with_mandatory_break: ends_mandatory,
                badness,
            });
        }

        if lines.is_empty() {
            min_w = 0.0;
        }

        let mean_w = if lines.is_empty() {
            0.0
        } else {
            lines.iter().map(|l| l.used_width).sum::<f64>() / (lines.len() as f64)
        };
        let width_variance = if lines.is_empty() {
            0.0
        } else {
            lines
                .iter()
                .map(|l| (l.used_width - mean_w).powi(2))
                .sum::<f64>()
                / (lines.len() as f64)
        };

        let has_short_last_line = if lines.len() >= 2 {
            let last = &lines[lines.len() - 1];
            let word_count = last.token_range.1 - last.token_range.0;
            word_count == 1 || last.fill_ratio < config.orphan_min_fill_ratio
        } else {
            false
        };

        BalancedLines {
            mode_requested: config.mode,
            mode_used,
            lines,
            total_badness,
            max_line_width: max_w,
            min_line_width: min_w,
            width_variance,
            has_short_last_line,
            fell_back_to_greedy,
            dp_states_evaluated,
        }
    }
}

// ============================================================================
// SUBSYSTEM 6: CSS `<ruby>` Layout
// ============================================================================

/// CSS `ruby-position` placement modes (CSS Ruby Annotation Layout Module Level 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RubyPosition {
    /// Annotation placed above the base text (in horizontal writing mode).
    #[default]
    Over,
    /// Annotation placed below the base text.
    Under,
    /// Alternates `over` and `under` across consecutive ruby pairs (starting with `over`).
    AlternateOver,
    /// Alternates `under` and `over` across consecutive ruby pairs (starting with `under`).
    AlternateUnder,
    /// Bopomofo / Taiwanese inter-character placement to the inline-end of the base.
    InterCharacter,
}

/// CSS `ruby-align` horizontal distribution modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RubyAlign {
    /// Align narrower run to the start edge of the wider run.
    Start,
    /// Center narrower run relative to the wider run.
    Center,
    /// Distribute extra space between glyph clusters (flush to both edges).
    SpaceBetween,
    /// Distribute extra space around glyph clusters (1/2 unit at outer edges, 1 unit between).
    #[default]
    SpaceAround,
}

/// CSS `ruby-overhang` mode controlling whether a wider annotation may overhang adjacent text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RubyOverhangMode {
    /// Permit clamped overhang into adjacent non-ruby text or narrower neighboring ruby bases.
    #[default]
    Auto,
    /// Disallow overhang completely (`ruby-overhang: none`).
    None,
}

/// Measured inline text run for either a ruby base (`<rb>`) or annotation (`<rt>`).
#[derive(Debug, Clone, PartialEq)]
pub struct RubyTextRun {
    /// Raw text string.
    pub text: String,
    /// Total natural advance width of the run in CSS pixels.
    pub advance_width: f64,
    /// Font ascent above baseline in CSS pixels.
    pub ascent: f64,
    /// Font descent below baseline in CSS pixels.
    pub descent: f64,
    /// Font size in CSS pixels (used for CSS Ruby 1 §4.2 overhang clamping).
    pub font_size: f64,
    /// Per-character / per-cluster advance widths (used for `space-between` / `space-around`).
    pub cluster_advances: Vec<f64>,
}

impl RubyTextRun {
    /// Creates a ruby text run with uniform character advances derived from `char_width`.
    pub fn from_uniform(text: impl Into<String>, char_width: f64, font_size: f64) -> Self {
        let s = text.into();
        let count = s.chars().count();
        let cw = char_width.max(0.0);
        let fs = font_size.max(1.0);
        Self {
            text: s,
            advance_width: (count as f64) * cw,
            ascent: fs * 0.85,
            descent: fs * 0.15,
            font_size: fs,
            cluster_advances: vec![cw; count],
        }
    }

    /// Total line height (`ascent + descent`) of this run.
    #[inline]
    pub fn line_height(&self) -> f64 {
        (self.ascent + self.descent).max(0.0)
    }

    /// Number of distributable glyph clusters.
    #[inline]
    pub fn cluster_count(&self) -> usize {
        if self.cluster_advances.is_empty() {
            self.text.chars().count().max(1)
        } else {
            self.cluster_advances.len()
        }
    }
}

/// A paired ruby base (`<rb>`) and its primary (plus optional secondary) annotation (`<rt>`).
#[derive(Debug, Clone, PartialEq)]
pub struct RubyPair {
    /// Unique identifier for this ruby pair.
    pub id: u64,
    /// Ruby base run (`<rb>`).
    pub base: RubyTextRun,
    /// Primary ruby annotation run (`<rt>`).
    pub annotation: Option<RubyTextRun>,
    /// Optional second-side annotation run (double-sided ruby: e.g. `over` + `under`).
    pub secondary_annotation: Option<RubyTextRun>,
    /// Per-pair `ruby-position` override.
    pub position_override: Option<RubyPosition>,
    /// Per-pair `ruby-align` override.
    pub align_override: Option<RubyAlign>,
    /// Whether this pair is allowed to overhang adjacent text when overhang is enabled.
    pub allow_overhang: bool,
}

impl RubyPair {
    /// Creates a standard single-annotation ruby pair.
    pub fn new(id: u64, base: RubyTextRun, annotation: RubyTextRun) -> Self {
        Self {
            id,
            base,
            annotation: Some(annotation),
            secondary_annotation: None,
            position_override: None,
            align_override: None,
            allow_overhang: true,
        }
    }

    /// Creates a base-only segment (e.g. unannotated text inside a `<ruby>` container).
    pub fn base_only(id: u64, base: RubyTextRun) -> Self {
        Self {
            id,
            base,
            annotation: None,
            secondary_annotation: None,
            position_override: None,
            align_override: None,
            allow_overhang: false,
        }
    }
}

/// Container-level configuration for [`RubyLayoutEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct RubyContainerConfig {
    /// Default `ruby-position`.
    pub position: RubyPosition,
    /// Default `ruby-align`.
    pub align: RubyAlign,
    /// Overhang policy.
    pub overhang: RubyOverhangMode,
    /// Vertical gap between base edge and annotation edge in CSS pixels.
    pub annotation_gap: f64,
    /// Maximum overhang allowed as a multiple of the annotation font size (CSS Ruby 1 §4.2:
    /// typically `0.5` = half an annotation em per side).
    pub max_overhang_em_ratio: f64,
    /// Available adjacent non-ruby text width immediately before the `<ruby>` container.
    pub leading_adjacent_width: f64,
    /// Available adjacent non-ruby text width immediately after the `<ruby>` container.
    pub trailing_adjacent_width: f64,
    /// Optional line-width limit for computing valid inter-pair line break points.
    pub max_line_width: Option<f64>,
}

impl Default for RubyContainerConfig {
    fn default() -> Self {
        Self {
            position: RubyPosition::Over,
            align: RubyAlign::SpaceAround,
            overhang: RubyOverhangMode::Auto,
            annotation_gap: 1.0,
            max_overhang_em_ratio: 0.5,
            leading_adjacent_width: 0.0,
            trailing_adjacent_width: 0.0,
            max_line_width: None,
        }
    }
}

/// Positioned glyph cluster produced by `ruby-align` space distribution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedRubyCluster {
    /// 0-based cluster index within the run.
    pub cluster_index: usize,
    /// Inline offset relative to the ruby container origin.
    pub x: f64,
    /// Natural advance width of this cluster.
    pub width: f64,
}

/// Resolved placement of a single [`RubyPair`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutRubyPair {
    /// Pair identifier.
    pub id: u64,
    /// Effective resolved `ruby-position` (`Over`, `Under`, or `InterCharacter`).
    pub effective_position: RubyPosition,
    /// Effective resolved `ruby-align`.
    pub effective_align: RubyAlign,
    /// Bounding rectangle of the base run (relative to ruby container top-left).
    pub base_rect: LayoutRect,
    /// Positioned clusters for the base run (reflecting `ruby-align` expansion when base < annotation).
    pub base_clusters: Vec<PositionedRubyCluster>,
    /// Bounding rectangle of the primary annotation (if present).
    pub annotation_rect: Option<LayoutRect>,
    /// Positioned clusters for the primary annotation.
    pub annotation_clusters: Vec<PositionedRubyCluster>,
    /// Bounding rectangle of the secondary opposite-side annotation (if present).
    pub secondary_annotation_rect: Option<LayoutRect>,
    /// Clamped overhang encroaching into the leading neighbor (CSS pixels, >= 0).
    pub left_overhang: f64,
    /// Clamped overhang encroaching into the trailing neighbor (CSS pixels, >= 0).
    pub right_overhang: f64,
    /// Net inline advance consumed by this pair after overhang deductions.
    pub pair_advance: f64,
}

/// Complete laid-out `<ruby>` container output from [`RubyLayoutEngine::layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutRuby {
    /// Laid-out ruby pairs in inline order.
    pub pairs: Vec<LaidOutRubyPair>,
    /// Total inline advance of the ruby container after overhang adjustments.
    pub total_advance: f64,
    /// Y coordinate of the shared base baseline relative to the top of the ruby box.
    pub base_baseline_y: f64,
    /// Total vertical extent above the base baseline (base ascent + over annotations).
    pub over_extent: f64,
    /// Total vertical extent below the base baseline (base descent + under annotations).
    pub under_extent: f64,
    /// Total block height (`over_extent + under_extent`).
    pub total_height: f64,
    /// Overhang extending into the leading adjacent non-ruby text before pair 0.
    pub leading_overhang: f64,
    /// Overhang extending into the trailing adjacent non-ruby text after the last pair.
    pub trailing_overhang: f64,
    /// Recommended line-break pair indices (each index starts a new wrapped line when
    /// `max_line_width` is set; base+annotation pairs are never split internally).
    pub line_break_pair_indices: Vec<usize>,
}

/// Layout engine for CSS Ruby Annotation Layout Module Level 1 (`<ruby>`, `<rb>`, `<rt>`).
#[derive(Debug, Clone, Default)]
pub struct RubyLayoutEngine;

impl RubyLayoutEngine {
    /// Creates a new `RubyLayoutEngine`.
    pub fn new() -> Self {
        Self
    }

    /// Lays out a sequence of `pairs` according to `config`.
    pub fn layout(&self, pairs: &[RubyPair], config: &RubyContainerConfig) -> LaidOutRuby {
        if pairs.is_empty() {
            return LaidOutRuby {
                pairs: Vec::new(),
                total_advance: 0.0,
                base_baseline_y: 0.0,
                over_extent: 0.0,
                under_extent: 0.0,
                total_height: 0.0,
                leading_overhang: 0.0,
                trailing_overhang: 0.0,
                line_break_pair_indices: Vec::new(),
            };
        }

        let n = pairs.len();
        let gap = config.annotation_gap.max(0.0);

        // Pass 1: Resolve effective positions, alignments, and vertical extents above/below
        // the shared base baseline.
        let mut eff_positions = Vec::with_capacity(n);
        let mut eff_aligns = Vec::with_capacity(n);
        let mut max_base_ascent = 0.0_f64;
        let mut max_base_descent = 0.0_f64;
        let mut max_over_ann_h = 0.0_f64;
        let mut max_under_ann_h = 0.0_f64;

        for (i, pair) in pairs.iter().enumerate() {
            let raw_pos = pair.position_override.unwrap_or(config.position);
            let resolved_pos = match raw_pos {
                RubyPosition::AlternateOver => {
                    if i % 2 == 0 {
                        RubyPosition::Over
                    } else {
                        RubyPosition::Under
                    }
                }
                RubyPosition::AlternateUnder => {
                    if i % 2 == 0 {
                        RubyPosition::Under
                    } else {
                        RubyPosition::Over
                    }
                }
                other => other,
            };
            let resolved_align = pair.align_override.unwrap_or(config.align);
            eff_positions.push(resolved_pos);
            eff_aligns.push(resolved_align);

            max_base_ascent = max_base_ascent.max(pair.base.ascent.max(0.0));
            max_base_descent = max_base_descent.max(pair.base.descent.max(0.0));

            if let Some(ann) = &pair.annotation {
                let ann_h = ann.line_height();
                match resolved_pos {
                    RubyPosition::Over => max_over_ann_h = max_over_ann_h.max(ann_h + gap),
                    RubyPosition::Under => max_under_ann_h = max_under_ann_h.max(ann_h + gap),
                    RubyPosition::InterCharacter => {}
                    RubyPosition::AlternateOver | RubyPosition::AlternateUnder => {}
                }
            }
            if let Some(sec) = &pair.secondary_annotation {
                let sec_h = sec.line_height();
                match resolved_pos {
                    RubyPosition::Over => max_under_ann_h = max_under_ann_h.max(sec_h + gap),
                    RubyPosition::Under => max_over_ann_h = max_over_ann_h.max(sec_h + gap),
                    _ => {}
                }
            }
        }

        let over_extent = max_over_ann_h + max_base_ascent;
        let under_extent = max_base_descent + max_under_ann_h;
        let base_baseline_y = over_extent;
        let total_height = over_extent + under_extent;

        // Pass 2: Compute raw excess annotation width and overhang clamping per pair.
        // An annotation wider than its base by `excess = ann_w - base_w` desires `excess / 2`
        // overhang on each side, clamped by:
        //   (a) `max_overhang_em_ratio * ann.font_size` (typically 0.5em per CSS Ruby 1 §4.2),
        //   (b) available slack on the neighboring base (unannotated neighbor base width or
        //       neighbor's base surplus `(neighbor_base_w - neighbor_ann_w) / 2`), or
        //       `leading_adjacent_width` / `trailing_adjacent_width` at container ends.
        let mut left_overhangs = vec![0.0_f64; n];
        let mut right_overhangs = vec![0.0_f64; n];

        if config.overhang == RubyOverhangMode::Auto {
            for i in 0..n {
                let pair = &pairs[i];
                if !pair.allow_overhang || eff_positions[i] == RubyPosition::InterCharacter {
                    continue;
                }
                let ann_w = pair
                    .annotation
                    .as_ref()
                    .map_or(0.0, |a| a.advance_width.max(0.0))
                    .max(
                        pair.secondary_annotation
                            .as_ref()
                            .map_or(0.0, |a| a.advance_width.max(0.0)),
                    );
                let base_w = pair.base.advance_width.max(0.0);
                if ann_w <= base_w + LAYOUT_EPSILON {
                    continue;
                }
                let ann_font_size = pair
                    .annotation
                    .as_ref()
                    .map_or(pair.base.font_size * 0.5, |a| a.font_size);
                let max_by_em = (ann_font_size * config.max_overhang_em_ratio.max(0.0)).max(0.0);
                let desired_each_side = (ann_w - base_w) * 0.5;

                // Left neighbor capacity.
                let left_cap = if i == 0 {
                    config.leading_adjacent_width.max(0.0)
                } else {
                    Self::neighbor_overhang_capacity(&pairs[i - 1], eff_positions[i - 1])
                };
                // Right neighbor capacity.
                let right_cap = if i + 1 == n {
                    config.trailing_adjacent_width.max(0.0)
                } else {
                    Self::neighbor_overhang_capacity(&pairs[i + 1], eff_positions[i + 1])
                };

                left_overhangs[i] = desired_each_side.min(max_by_em).min(left_cap).max(0.0);
                right_overhangs[i] = desired_each_side.min(max_by_em).min(right_cap).max(0.0);
            }
        }

        // Pass 3: Position each pair horizontally & vertically, distributing clusters per `ruby-align`.
        let mut cursor_x = 0.0_f64;
        let mut laid_out_pairs = Vec::with_capacity(n);
        let mut line_break_pair_indices = Vec::new();
        let mut current_line_width = 0.0_f64;

        for i in 0..n {
            let pair = &pairs[i];
            let pos = eff_positions[i];
            let align = eff_aligns[i];
            let base_w = pair.base.advance_width.max(0.0);
            let base_h = pair.base.line_height();
            let base_y = base_baseline_y - pair.base.ascent.max(0.0);

            if pos == RubyPosition::InterCharacter {
                let ann_w = pair
                    .annotation
                    .as_ref()
                    .map_or(0.0, |a| a.advance_width.max(0.0));
                let pair_advance = base_w + ann_w;
                if let Some(max_w) = config.max_line_width
                    && i > 0
                    && current_line_width + pair_advance > max_w + LAYOUT_EPSILON
                {
                    line_break_pair_indices.push(i);
                    current_line_width = pair_advance;
                } else {
                    current_line_width += pair_advance;
                }

                let base_rect = LayoutRect::new(cursor_x, base_y, base_w, base_h);
                let base_clusters =
                    Self::distribute_clusters(&pair.base, cursor_x, base_w, RubyAlign::Start);

                let (annotation_rect, annotation_clusters) = if let Some(ann) = &pair.annotation {
                    let ann_h = ann.line_height();
                    let ann_y = base_y + (base_h - ann_h) * 0.5;
                    let rect = LayoutRect::new(cursor_x + base_w, ann_y, ann_w, ann_h);
                    let clusters =
                        Self::distribute_clusters(ann, cursor_x + base_w, ann_w, RubyAlign::Start);
                    (Some(rect), clusters)
                } else {
                    (None, Vec::new())
                };

                laid_out_pairs.push(LaidOutRubyPair {
                    id: pair.id,
                    effective_position: pos,
                    effective_align: align,
                    base_rect,
                    base_clusters,
                    annotation_rect,
                    annotation_clusters,
                    secondary_annotation_rect: None,
                    left_overhang: 0.0,
                    right_overhang: 0.0,
                    pair_advance,
                });
                cursor_x += pair_advance;
                continue;
            }

            let ann_w = pair
                .annotation
                .as_ref()
                .map_or(0.0, |a| a.advance_width.max(0.0));
            let sec_w = pair
                .secondary_annotation
                .as_ref()
                .map_or(0.0, |a| a.advance_width.max(0.0));
            let widest_w = base_w.max(ann_w).max(sec_w);

            let lo = left_overhangs[i];
            let ro = right_overhangs[i];
            let pair_advance = (widest_w - lo - ro).max(base_w);

            if let Some(max_w) = config.max_line_width
                && i > 0
                && current_line_width + pair_advance > max_w + LAYOUT_EPSILON
            {
                line_break_pair_indices.push(i);
                current_line_width = pair_advance;
            } else {
                current_line_width += pair_advance;
            }

            // Box span for the widest run (extends left by `lo` and right by `ro`).
            let widest_origin_x = cursor_x - lo;

            // Distribute base inside `widest_w` (if base is narrower than annotation) or at `cursor_x`.
            let (base_x, base_slot_w) = if base_w < widest_w - LAYOUT_EPSILON {
                // Base sits inside the non-overhanging slot `[cursor_x, cursor_x + pair_advance]`.
                (cursor_x, pair_advance)
            } else {
                (cursor_x, base_w)
            };
            let base_clusters =
                Self::distribute_clusters(&pair.base, base_x, base_slot_w, align);
            let base_rect = LayoutRect::new(base_x, base_y, base_slot_w, base_h);

            // Primary annotation placement.
            let (annotation_rect, annotation_clusters) = if let Some(ann) = &pair.annotation {
                let ann_h = ann.line_height();
                let ann_y = match pos {
                    RubyPosition::Over => (base_y - gap - ann_h).max(0.0),
                    RubyPosition::Under => base_y + base_h + gap,
                    _ => 0.0,
                };
                let (ann_origin_x, ann_slot_w) = if ann_w < widest_w - LAYOUT_EPSILON {
                    (widest_origin_x, widest_w)
                } else {
                    (widest_origin_x, ann_w)
                };
                let clusters = Self::distribute_clusters(ann, ann_origin_x, ann_slot_w, align);
                let rect = LayoutRect::new(ann_origin_x, ann_y, ann_slot_w, ann_h);
                (Some(rect), clusters)
            } else {
                (None, Vec::new())
            };

            // Secondary opposite-side annotation placement (double-sided ruby).
            let secondary_annotation_rect = pair.secondary_annotation.as_ref().map(|sec| {
                let sec_h = sec.line_height();
                let sec_y = match pos {
                    RubyPosition::Over => base_y + base_h + gap,
                    RubyPosition::Under => (base_y - gap - sec_h).max(0.0),
                    _ => 0.0,
                };
                LayoutRect::new(widest_origin_x, sec_y, widest_w, sec_h)
            });

            laid_out_pairs.push(LaidOutRubyPair {
                id: pair.id,
                effective_position: pos,
                effective_align: align,
                base_rect,
                base_clusters,
                annotation_rect,
                annotation_clusters,
                secondary_annotation_rect,
                left_overhang: lo,
                right_overhang: ro,
                pair_advance,
            });
            cursor_x += pair_advance;
        }

        let leading_overhang = left_overhangs.first().copied().unwrap_or(0.0);
        let trailing_overhang = right_overhangs.last().copied().unwrap_or(0.0);

        LaidOutRuby {
            pairs: laid_out_pairs,
            total_advance: cursor_x,
            base_baseline_y,
            over_extent,
            under_extent,
            total_height,
            leading_overhang,
            trailing_overhang,
            line_break_pair_indices,
        }
    }

    /// Computes how much overhang a neighboring ruby pair can safely absorb without
    /// causing annotations to collide.
    fn neighbor_overhang_capacity(neighbor: &RubyPair, neighbor_pos: RubyPosition) -> f64 {
        if neighbor_pos == RubyPosition::InterCharacter {
            return 0.0;
        }
        let base_w = neighbor.base.advance_width.max(0.0);
        match &neighbor.annotation {
            None => base_w * 0.5,
            Some(ann) => {
                let surplus = (base_w - ann.advance_width.max(0.0)).max(0.0);
                surplus * 0.5
            }
        }
    }

    /// Distributes glyph clusters of `run` across `[origin_x, origin_x + slot_width]`
    /// according to `align` (`start`, `center`, `space-between`, `space-around`).
    fn distribute_clusters(
        run: &RubyTextRun,
        origin_x: f64,
        slot_width: f64,
        align: RubyAlign,
    ) -> Vec<PositionedRubyCluster> {
        let count = run.cluster_count();
        let advances: Vec<f64> = if run.cluster_advances.len() == count {
            run.cluster_advances.clone()
        } else {
            let each = if count > 0 {
                run.advance_width.max(0.0) / (count as f64)
            } else {
                0.0
            };
            vec![each; count]
        };

        let natural_w: f64 = advances.iter().sum();
        let extra = (slot_width - natural_w).max(0.0);

        let (start_pad, between_pad) = match align {
            RubyAlign::Start => (0.0, 0.0),
            RubyAlign::Center => (extra * 0.5, 0.0),
            RubyAlign::SpaceBetween => {
                if count > 1 {
                    (0.0, extra / ((count - 1) as f64))
                } else {
                    (extra * 0.5, 0.0)
                }
            }
            RubyAlign::SpaceAround => {
                if count > 0 {
                    let unit = extra / (count as f64);
                    (unit * 0.5, unit)
                } else {
                    (0.0, 0.0)
                }
            }
        };

        let mut clusters = Vec::with_capacity(count);
        let mut x = origin_x + start_pad;
        for (idx, &w) in advances.iter().enumerate() {
            clusters.push(PositionedRubyCluster {
                cluster_index: idx,
                x,
                width: w,
            });
            x += w;
            if idx + 1 < count {
                x += between_pad;
            }
        }
        clusters
    }
}

// ============================================================================
// SUBSYSTEM 7: `f64` Overflow-Safe Layout Audit (`LayoutF64Auditor`)
// ============================================================================

/// Severity of a numeric or geometric anomaly detected by [`LayoutF64Auditor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuditSeverity {
    /// Benign flush or soft clamping (e.g. subnormal flushed to 0.0).
    Info,
    /// Recoverable overflow or precision risk (e.g. exceeds safe layout coordinate range).
    Warning,
    /// Hard numeric fault (`NaN`, `±Inf`, `f32` saturation overflow, negative dimension, or depth overflow).
    Critical,
}

/// Specific category of layout numeric anomaly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditIssueKind {
    /// Value is `f64::NAN`.
    NaNValue,
    /// Value is `+f64::INFINITY`.
    PositiveInfinity,
    /// Value is `-f64::INFINITY`.
    NegativeInfinity,
    /// Finite `f64` whose magnitude exceeds `f32::MAX` (`|v| > 3.4e38`) and would saturate to
    /// `±inf` when exported to `f32` GPU/compositor pipelines.
    F32SaturationOverflow,
    /// Finite `f64` exceeding the configured safe layout coordinate bound (risks `f32` precision loss).
    ExcessiveCoordinateMagnitude,
    /// Negative width or height on a layout box.
    NegativeDimension,
    /// Subnormal float flushed to zero.
    SubnormalFlush,
    /// Extreme transform scale (`|scale| > max_transform_scale`).
    ExtremeTransformScale,
    /// Layout tree depth exceeded `max_nesting_depth`.
    MaxDepthExceeded,
}

/// A single diagnostic finding produced by [`LayoutF64Auditor`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuditIssue {
    /// Layout node ID where the anomaly was found.
    pub node_id: u64,
    /// Field name (e.g. `"x"`, `"width"`, `"scroll_y"`).
    pub field: &'static str,
    /// Severity classification.
    pub severity: AuditSeverity,
    /// Anomaly kind.
    pub kind: AuditIssueKind,
    /// Original raw `f64` value before sanitization.
    pub original_value: f64,
    /// Sanitized safe `f64` value after clamping.
    pub sanitized_value: f64,
}

/// Configurable safety thresholds for [`LayoutF64Auditor`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuditThresholds {
    /// Maximum safe absolute coordinate in CSS pixels (default `1.0e7`, preserving subpixel
    /// precision in `f32` GPU pipelines).
    pub max_safe_coord: f64,
    /// Maximum safe box width/height (default `1.0e7`).
    pub max_safe_size: f64,
    /// Hard `f32` saturation limit (default `3.4e38`).
    pub f32_saturation_limit: f64,
    /// Maximum safe absolute transform scale factor (default `1.0e4`).
    pub max_transform_scale: f64,
    /// Threshold below which non-zero subnormal magnitudes are flushed to `0.0`.
    pub subnormal_flush_threshold: f64,
    /// Maximum allowed recursion depth when auditing a layout tree.
    pub max_nesting_depth: usize,
}

impl Default for AuditThresholds {
    fn default() -> Self {
        Self {
            max_safe_coord: DEFAULT_SAFE_COORD_LIMIT,
            max_safe_size: DEFAULT_SAFE_COORD_LIMIT,
            f32_saturation_limit: F32_SATURATION_LIMIT,
            max_transform_scale: 1.0e4,
            subnormal_flush_threshold: 1.0e-300,
            max_nesting_depth: 512,
        }
    }
}

/// Tree node representation audited and optionally sanitized in place by [`LayoutF64Auditor`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuditableLayoutNode {
    /// Unique node identifier.
    pub node_id: u64,
    /// Optional human-readable label (e.g. tag name or box role).
    pub label: String,
    /// Border-box X coordinate.
    pub x: f64,
    /// Border-box Y coordinate.
    pub y: f64,
    /// Border-box width.
    pub width: f64,
    /// Border-box height.
    pub height: f64,
    /// Horizontal scroll offset.
    pub scroll_x: f64,
    /// Vertical scroll offset.
    pub scroll_y: f64,
    /// Optional baseline offset.
    pub baseline: f64,
    /// Effective 2D transform scale X/Y.
    pub transform_scale_x: f64,
    pub transform_scale_y: f64,
    /// Child layout nodes.
    pub children: Vec<AuditableLayoutNode>,
}

impl AuditableLayoutNode {
    /// Creates a clean layout node from a [`LayoutRect`].
    pub fn from_rect(node_id: u64, label: impl Into<String>, rect: LayoutRect) -> Self {
        Self {
            node_id,
            label: label.into(),
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            scroll_x: 0.0,
            scroll_y: 0.0,
            baseline: 0.0,
            transform_scale_x: 1.0,
            transform_scale_y: 1.0,
            children: Vec::new(),
        }
    }

    /// Returns this node's `(x, y, width, height)` as a [`LayoutRect`].
    #[inline]
    pub fn rect(&self) -> LayoutRect {
        LayoutRect::new(self.x, self.y, self.width, self.height)
    }
}

/// Summary report returned by [`LayoutF64Auditor`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutAuditReport {
    /// Total number of nodes inspected.
    pub nodes_audited: usize,
    /// Detailed list of every anomaly found.
    pub issues: Vec<AuditIssue>,
    /// Count of `NaN` values encountered.
    pub nan_count: usize,
    /// Count of `±Inf` values encountered.
    pub inf_count: usize,
    /// Count of finite values exceeding `f32::MAX` saturation limit.
    pub f32_saturation_count: usize,
    /// Count of finite values clamped to `max_safe_coord` / `max_safe_size`.
    pub magnitude_clamped_count: usize,
    /// Count of negative dimensions clamped to `0.0`.
    pub negative_dimension_count: usize,
    /// Maximum finite absolute coordinate observed *before* sanitization.
    pub max_abs_before: f64,
    /// Maximum finite absolute coordinate observed *after* sanitization.
    pub max_abs_after: f64,
    /// Deepest tree depth visited.
    pub max_depth_seen: usize,
    /// True if zero issues were recorded.
    pub is_clean: bool,
    /// True if all post-sanitization values can be safely cast to finite `f32`.
    pub is_f32_export_safe: bool,
}

/// Validates and sanitizes `f64` layout trees and solver outputs against `NaN`, `±Inf`,
/// `f32` saturation overflow, negative dimensions, and runaway coordinate magnitudes.
#[derive(Debug, Clone, Default)]
pub struct LayoutF64Auditor {
    pub thresholds: AuditThresholds,
}

impl LayoutF64Auditor {
    /// Creates an auditor with default safety thresholds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an auditor with custom thresholds.
    pub fn with_thresholds(thresholds: AuditThresholds) -> Self {
        Self { thresholds }
    }

    /// Audits a layout tree without modifying it.
    pub fn audit_tree(&self, root: &AuditableLayoutNode) -> LayoutAuditReport {
        let mut cloned = root.clone();
        self.audit_and_sanitize_tree(&mut cloned)
    }

    /// Audits a layout tree and sanitizes all anomalous values in place.
    pub fn audit_and_sanitize_tree(&self, root: &mut AuditableLayoutNode) -> LayoutAuditReport {
        let mut state = AuditAccumulator::default();
        self.visit_node(root, 0, &mut state);
        state.into_report(&self.thresholds)
    }

    /// Converts a `f64` coordinate into a guaranteed-finite `f32` clamped to `max_safe_coord`.
    #[inline]
    pub fn to_safe_f32(&self, value: f64) -> f32 {
        sanitize_f64(value, self.thresholds.max_safe_coord) as f32
    }

    /// Overflow-safe addition clamped to `[-max_safe_coord, max_safe_coord]`.
    #[inline]
    pub fn safe_add(&self, a: f64, b: f64) -> f64 {
        sanitize_f64(a + b, self.thresholds.max_safe_coord)
    }

    /// Overflow-safe multiplication clamped to `[-max_safe_coord, max_safe_coord]`.
    #[inline]
    pub fn safe_mul(&self, a: f64, b: f64) -> f64 {
        sanitize_f64(a * b, self.thresholds.max_safe_coord)
    }

    /// Overflow-safe division returning `fallback` when `divisor` is zero or non-finite.
    #[inline]
    pub fn safe_div(&self, numerator: f64, divisor: f64, fallback: f64) -> f64 {
        if !divisor.is_finite() || divisor.abs() <= LAYOUT_EPSILON {
            return sanitize_f64(fallback, self.thresholds.max_safe_coord);
        }
        sanitize_f64(numerator / divisor, self.thresholds.max_safe_coord)
    }

    /// Audits a [`ResolvedSubgrid`] tree for numeric safety.
    pub fn audit_subgrid(&self, resolved: &ResolvedSubgrid) -> LayoutAuditReport {
        fn build_node(sg: &ResolvedSubgrid) -> AuditableLayoutNode {
            let mut node =
                AuditableLayoutNode::from_rect(sg.id, "subgrid", sg.border_box_in_parent);
            for item in &sg.placed_items {
                node.children.push(AuditableLayoutNode::from_rect(
                    item.item_id,
                    "subgrid-item",
                    item.parent_space_rect,
                ));
            }
            for nested in &sg.nested_subgrids {
                node.children.push(build_node(nested));
            }
            node
        }
        let mut tree = build_node(resolved);
        self.audit_and_sanitize_tree(&mut tree)
    }

    /// Audits a [`ResolvedFlexLayout`] for numeric safety.
    pub fn audit_flex_layout(&self, layout: &ResolvedFlexLayout) -> LayoutAuditReport {
        let mut root = AuditableLayoutNode::from_rect(
            0,
            "flex-container",
            LayoutRect::new(
                0.0,
                0.0,
                layout.container_inner_main,
                layout.container_inner_cross,
            ),
        );
        for line in &layout.lines {
            for item in &line.items {
                root.children.push(AuditableLayoutNode::from_rect(
                    item.id,
                    "flex-item",
                    item.border_box_rect,
                ));
            }
        }
        self.audit_and_sanitize_tree(&mut root)
    }

    /// Audits a batch of [`ResolvedStickyBox`] results for numeric safety.
    pub fn audit_sticky_boxes(&self, boxes: &[ResolvedStickyBox]) -> LayoutAuditReport {
        let mut root = AuditableLayoutNode::from_rect(0, "sticky-root", LayoutRect::zero());
        for b in boxes {
            root.children.push(AuditableLayoutNode::from_rect(
                b.id,
                "sticky-box",
                b.resolved_rect,
            ));
        }
        self.audit_and_sanitize_tree(&mut root)
    }

    /// Audits a [`LaidOutRuby`] result for numeric safety.
    pub fn audit_ruby_layout(&self, ruby: &LaidOutRuby) -> LayoutAuditReport {
        let mut root = AuditableLayoutNode::from_rect(
            0,
            "ruby",
            LayoutRect::new(0.0, 0.0, ruby.total_advance, ruby.total_height),
        );
        root.baseline = ruby.base_baseline_y;
        for pair in &ruby.pairs {
            let mut p_node = AuditableLayoutNode::from_rect(pair.id, "ruby-base", pair.base_rect);
            if let Some(ann) = pair.annotation_rect {
                p_node
                    .children
                    .push(AuditableLayoutNode::from_rect(pair.id, "ruby-text", ann));
            }
            if let Some(sec) = pair.secondary_annotation_rect {
                p_node
                    .children
                    .push(AuditableLayoutNode::from_rect(pair.id, "ruby-text-sec", sec));
            }
            root.children.push(p_node);
        }
        self.audit_and_sanitize_tree(&mut root)
    }

    fn visit_node(
        &self,
        node: &mut AuditableLayoutNode,
        depth: usize,
        acc: &mut AuditAccumulator,
    ) {
        acc.nodes_audited += 1;
        if depth > acc.max_depth_seen {
            acc.max_depth_seen = depth;
        }
        if depth > self.thresholds.max_nesting_depth {
            acc.issues.push(AuditIssue {
                node_id: node.node_id,
                field: "children",
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::MaxDepthExceeded,
                original_value: depth as f64,
                sanitized_value: self.thresholds.max_nesting_depth as f64,
            });
            return;
        }

        let id = node.node_id;
        node.x = self.check_coord(id, "x", node.x, self.thresholds.max_safe_coord, false, acc);
        node.y = self.check_coord(id, "y", node.y, self.thresholds.max_safe_coord, false, acc);
        node.width = self.check_coord(id, "width", node.width, self.thresholds.max_safe_size, true, acc);
        node.height = self.check_coord(id, "height", node.height, self.thresholds.max_safe_size, true, acc);
        node.scroll_x = self.check_coord(id, "scroll_x", node.scroll_x, self.thresholds.max_safe_coord, false, acc);
        node.scroll_y = self.check_coord(id, "scroll_y", node.scroll_y, self.thresholds.max_safe_coord, false, acc);
        node.baseline = self.check_coord(id, "baseline", node.baseline, self.thresholds.max_safe_coord, false, acc);
        node.transform_scale_x = self.check_scale(id, "transform_scale_x", node.transform_scale_x, acc);
        node.transform_scale_y = self.check_scale(id, "transform_scale_y", node.transform_scale_y, acc);

        for child in &mut node.children {
            self.visit_node(child, depth + 1, acc);
        }
    }

    fn check_coord(
        &self,
        node_id: u64,
        field: &'static str,
        value: f64,
        safe_limit: f64,
        must_be_non_negative: bool,
        acc: &mut AuditAccumulator,
    ) -> f64 {
        if value.is_nan() {
            acc.nan_count += 1;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::NaNValue,
                original_value: value,
                sanitized_value: 0.0,
            });
            return 0.0;
        }
        if value == f64::INFINITY {
            acc.inf_count += 1;
            let sanitized = safe_limit;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::PositiveInfinity,
                original_value: value,
                sanitized_value: sanitized,
            });
            acc.max_abs_after = acc.max_abs_after.max(sanitized.abs());
            return sanitized;
        }
        if value == f64::NEG_INFINITY {
            acc.inf_count += 1;
            let sanitized = if must_be_non_negative { 0.0 } else { -safe_limit };
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::NegativeInfinity,
                original_value: value,
                sanitized_value: sanitized,
            });
            acc.max_abs_after = acc.max_abs_after.max(sanitized.abs());
            return sanitized;
        }

        let abs_v = value.abs();
        acc.max_abs_before = acc.max_abs_before.max(abs_v);

        if must_be_non_negative && value < 0.0 {
            acc.negative_dimension_count += 1;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::NegativeDimension,
                original_value: value,
                sanitized_value: 0.0,
            });
            return 0.0;
        }

        if abs_v > self.thresholds.f32_saturation_limit {
            acc.f32_saturation_count += 1;
            acc.magnitude_clamped_count += 1;
            let sanitized = value.signum() * safe_limit;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::F32SaturationOverflow,
                original_value: value,
                sanitized_value: sanitized,
            });
            acc.max_abs_after = acc.max_abs_after.max(sanitized.abs());
            return sanitized;
        }

        if abs_v > safe_limit {
            acc.magnitude_clamped_count += 1;
            let sanitized = value.signum() * safe_limit;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Warning,
                kind: AuditIssueKind::ExcessiveCoordinateMagnitude,
                original_value: value,
                sanitized_value: sanitized,
            });
            acc.max_abs_after = acc.max_abs_after.max(sanitized.abs());
            return sanitized;
        }

        if abs_v > 0.0 && abs_v < self.thresholds.subnormal_flush_threshold {
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Info,
                kind: AuditIssueKind::SubnormalFlush,
                original_value: value,
                sanitized_value: 0.0,
            });
            return 0.0;
        }

        acc.max_abs_after = acc.max_abs_after.max(abs_v);
        value
    }

    fn check_scale(
        &self,
        node_id: u64,
        field: &'static str,
        value: f64,
        acc: &mut AuditAccumulator,
    ) -> f64 {
        if value.is_nan() {
            acc.nan_count += 1;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind: AuditIssueKind::NaNValue,
                original_value: value,
                sanitized_value: 1.0,
            });
            return 1.0;
        }
        if !value.is_finite() {
            acc.inf_count += 1;
            let kind = if value.is_sign_positive() {
                AuditIssueKind::PositiveInfinity
            } else {
                AuditIssueKind::NegativeInfinity
            };
            let sanitized = value.signum() * self.thresholds.max_transform_scale;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Critical,
                kind,
                original_value: value,
                sanitized_value: sanitized,
            });
            return sanitized;
        }
        if value.abs() > self.thresholds.max_transform_scale {
            acc.magnitude_clamped_count += 1;
            let sanitized = value.signum() * self.thresholds.max_transform_scale;
            acc.issues.push(AuditIssue {
                node_id,
                field,
                severity: AuditSeverity::Warning,
                kind: AuditIssueKind::ExtremeTransformScale,
                original_value: value,
                sanitized_value: sanitized,
            });
            return sanitized;
        }
        value
    }
}

#[derive(Default)]
struct AuditAccumulator {
    nodes_audited: usize,
    issues: Vec<AuditIssue>,
    nan_count: usize,
    inf_count: usize,
    f32_saturation_count: usize,
    magnitude_clamped_count: usize,
    negative_dimension_count: usize,
    max_abs_before: f64,
    max_abs_after: f64,
    max_depth_seen: usize,
}

impl AuditAccumulator {
    fn into_report(self, thresholds: &AuditThresholds) -> LayoutAuditReport {
        let is_clean = self.issues.is_empty();
        let is_f32_export_safe =
            self.max_abs_after.is_finite() && self.max_abs_after <= thresholds.f32_saturation_limit;
        LayoutAuditReport {
            nodes_audited: self.nodes_audited,
            issues: self.issues,
            nan_count: self.nan_count,
            inf_count: self.inf_count,
            f32_saturation_count: self.f32_saturation_count,
            magnitude_clamped_count: self.magnitude_clamped_count,
            negative_dimension_count: self.negative_dimension_count,
            max_abs_before: self.max_abs_before,
            max_abs_after: self.max_abs_after,
            max_depth_seen: self.max_depth_seen,
            is_clean,
            is_f32_export_safe,
        }
    }
}

// ============================================================================
// Unified Modern CSS Layout Engine Facade
// ============================================================================

/// Cohesive facade exposing all seven Phase 7 modern CSS layout subsystems with integrated
/// `f64` overflow auditing.
#[derive(Debug, Clone, Default)]
pub struct ModernCssLayoutEngine {
    pub subgrid: SubgridSolver,
    pub flex_content: FlexBasisContentSolver,
    pub sticky: MultiAxisStickyResolver,
    pub contents_splicer: DisplayContentsSplicer,
    pub line_breaker: BalancedLineBreaker,
    pub ruby: RubyLayoutEngine,
    pub auditor: LayoutF64Auditor,
}

impl ModernCssLayoutEngine {
    /// Creates a new engine with default settings across all seven subsystems.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs subgrid resolution and validates the resulting geometry with `self.auditor`.
    pub fn solve_and_audit_subgrid(
        &self,
        parent: &ParentGridTracks,
        def: &SubgridDefinition,
    ) -> Result<(ResolvedSubgrid, LayoutAuditReport), ModernLayoutError> {
        let resolved = self.subgrid.solve(parent, def)?;
        let report = self.auditor.audit_subgrid(&resolved);
        Ok((resolved, report))
    }

    /// Runs `flex-basis: content` + `aspect-ratio` flex layout and audits the output.
    pub fn solve_and_audit_flex(
        &self,
        container: &FlexContainerSpec,
        items: &[FlexItemSpec],
    ) -> (ResolvedFlexLayout, LayoutAuditReport) {
        let resolved = self.flex_content.solve(container, items);
        let report = self.auditor.audit_flex_layout(&resolved);
        (resolved, report)
    }

    /// Runs `<ruby>` layout and audits the resulting boxes.
    pub fn layout_and_audit_ruby(
        &self,
        pairs: &[RubyPair],
        config: &RubyContainerConfig,
    ) -> (LaidOutRuby, LayoutAuditReport) {
        let laid_out = self.ruby.layout(pairs, config);
        let report = self.auditor.audit_ruby_layout(&laid_out);
        (laid_out, report)
    }
}
