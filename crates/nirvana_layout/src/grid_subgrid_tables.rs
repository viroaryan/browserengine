//! Phase 7/10 Part B — Production CSS Tables Level 3, `border-collapse` Conflict Resolution,
//! CSS Multi-Column Layout Level 1 & Bidirectional Baseline Synthesis.
//!
//! Implements four cohesive, `f64`-precision, overflow-safe CSS layout engines for the
//! Nirvana Browser Engine:
//!
//! 1. **CSS Tables Level 3 Auto/Fixed Solver & Span Distribution** (`TableLayoutEngine`,
//!    `TableMode`, `TableCellSpec`, `TableColumnTrack`, `TableRowTrack`, `ResolvedTableGrid`,
//!    `TableBoxRepairer`, `OccupancyGrid`) — anonymous table box repair (`table-cell` ->
//!    `table-row` -> `table-row-group` -> `table`), overlap-free occupancy grid placement for
//!    arbitrary `rowspan`/`colspan` (including HTML5 `rowspan="0"`), multi-pass CSS Tables 3
//!    auto column width distribution, `table-layout: fixed` first-row/col fast path, row height
//!    distribution with `rowspan`, `visibility: collapse`, and `caption-side: top | bottom`.
//! 2. **CSS 2.2 `border-collapse` Conflict Resolution Matrix** (`BorderCollapseResolver`,
//!    `BorderEdge`, `BorderStyleRank`, `BorderOrigin`, `CollapsedBorderGrid`,
//!    `CornerMiterGeometry`, `TableEdgeBleed`) — exact CSS 2.2 §17.6.2.1 conflict resolution
//!    (`hidden` > widest > `double > solid > dashed > dotted > ridge > outset > groove > inset` >
//!    `cell > row > rowgroup > col > colgroup > table` > top-left source order), corner-join
//!    miter geometry, and half-border table edge bleed calculation.
//! 3. **CSS Multi-Column Layout Level 1** (`MultiColumnSolver`, `MultiColumnSpec`,
//!    `ColumnFragment`, `ColumnRuleSpec`, `ColumnSpanner`, `BalancedColumnsResult`) — CSS
//!    Multi-Col 1 §3.4 pseudo-algorithm for `column-count` + `column-width` + `column-gap`,
//!    `column-span: all` row splitting, binary-search balanced column height
//!    (`column-fill: balance` vs `auto`) respecting `break-inside: avoid` and
//!    `orphans`/`widows`, and `column-rule` geometry.
//! 4. **Bidirectional Baseline Synthesis & Intrinsic Sizing** (`BaselineSynthesizer`,
//!    `BaselineKind`, `IntrinsicSizingSolver`, `FitContentConstraint`) — `first` and `last`
//!    baseline synthesis for Block, Flex, Grid, Table, Inline-Block, Multi-Column, Replaced,
//!    and `overflow != visible` boxes (CSS Box Alignment 3 §9), plus `fit-content(<len|pct>)`
//!    and `aspect-ratio` intrinsic transfer (CSS Sizing 3/4).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fmt;

// ============================================================================
// Section 1: Shared Primitives, Numeric Safety, Units & Errors
// ============================================================================

/// Numeric tolerance for floating-point layout comparisons and convergence checks.
pub const GRID_TABLES_EPSILON: f64 = 1.0e-6;

/// Upper bound for finite layout extents kept safely within GPU/compositor precision.
pub const MAX_SAFE_TABLE_EXTENT: f64 = 1.0e7;

/// Hard safety cap on column count to guard against hostile markup DoS.
pub const DEFAULT_MAX_TABLE_COLS: usize = 16_384;

/// Hard safety cap on row count to guard against hostile markup DoS.
pub const DEFAULT_MAX_TABLE_ROWS: usize = 131_072;

/// Maximum binary search iterations when balancing multi-column heights.
pub const DEFAULT_MULTICOL_MAX_ITERS: u32 = 48;

/// Errors returned by table, border-collapse, multi-column, or intrinsic sizing solvers.
#[derive(Debug, Clone, PartialEq)]
pub enum TableLayoutError {
    /// Available width or height was invalid (e.g., negative or non-finite).
    InvalidConstraint {
        field: &'static str,
        value: f64,
    },
    /// Table dimensions exceeded configured safety caps.
    GridLimitExceeded {
        rows: usize,
        cols: usize,
        max_rows: usize,
        max_cols: usize,
    },
    /// A cell referenced an out-of-range row group or track index.
    InvalidIndex {
        kind: &'static str,
        index: usize,
        limit: usize,
    },
    /// An aspect ratio had non-positive or non-finite components.
    InvalidAspectRatio {
        width: f64,
        height: f64,
    },
}

impl fmt::Display for TableLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConstraint { field, value } => {
                write!(f, "invalid layout constraint `{field}`: {value}")
            }
            Self::GridLimitExceeded {
                rows,
                cols,
                max_rows,
                max_cols,
            } => write!(
                f,
                "table grid {rows}x{cols} exceeds configured limit {max_rows}x{max_cols}"
            ),
            Self::InvalidIndex { kind, index, limit } => {
                write!(f, "invalid {kind} index {index} (limit {limit})")
            }
            Self::InvalidAspectRatio { width, height } => {
                write!(f, "invalid aspect ratio {width}/{height}")
            }
        }
    }
}

impl std::error::Error for TableLayoutError {}

/// Sanitizes an arbitrary `f64` to a finite value within `[-MAX_SAFE_TABLE_EXTENT, MAX_SAFE_TABLE_EXTENT]`.
#[inline]
pub fn sanitize_finite(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        v.clamp(-MAX_SAFE_TABLE_EXTENT, MAX_SAFE_TABLE_EXTENT)
    }
}

/// Sanitizes an arbitrary `f64` to a non-negative finite value within `[0.0, MAX_SAFE_TABLE_EXTENT]`.
#[inline]
pub fn sanitize_non_negative(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else if v > MAX_SAFE_TABLE_EXTENT {
        MAX_SAFE_TABLE_EXTENT
    } else {
        v
    }
}

/// Returns `true` if `a` and `b` are within `GRID_TABLES_EPSILON`.
#[inline]
pub fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= GRID_TABLES_EPSILON
}

/// 2D point in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GeoPoint {
    pub x: f64,
    pub y: f64,
}

impl GeoPoint {
    /// Creates a new 2D point.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Translates the point by `(dx, dy)`.
    #[inline]
    pub fn offset(self, dx: f64, dy: f64) -> Self {
        Self {
            x: sanitize_finite(self.x + dx),
            y: sanitize_finite(self.y + dy),
        }
    }
}

/// 2D size in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GeoSize {
    pub width: f64,
    pub height: f64,
}

impl GeoSize {
    /// Creates a sanitized non-negative 2D size.
    #[inline]
    pub fn new(width: f64, height: f64) -> Self {
        Self {
            width: sanitize_non_negative(width),
            height: sanitize_non_negative(height),
        }
    }

    /// Returns the area `width * height`.
    #[inline]
    pub fn area(self) -> f64 {
        self.width * self.height
    }
}

/// Axis-aligned rectangle in `f64` CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GeoRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl GeoRect {
    /// Creates a rectangle with sanitized finite origin and non-negative size.
    #[inline]
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x: sanitize_finite(x),
            y: sanitize_finite(y),
            width: sanitize_non_negative(width),
            height: sanitize_non_negative(height),
        }
    }

    /// Right edge `x + width`.
    #[inline]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    /// Bottom edge `y + height`.
    #[inline]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    /// Returns `true` if `self` and `other` have strictly positive overlapping area.
    #[inline]
    pub fn overlaps(self, other: Self) -> bool {
        let ox = self.right().min(other.right()) - self.x.max(other.x);
        let oy = self.bottom().min(other.bottom()) - self.y.max(other.y);
        ox > GRID_TABLES_EPSILON && oy > GRID_TABLES_EPSILON
    }

    /// Insets this rectangle by `edges`, clamping width/height at `0.0`.
    #[inline]
    pub fn inset(self, edges: EdgeInsets) -> Self {
        let w = (self.width - edges.horizontal()).max(0.0);
        let h = (self.height - edges.vertical()).max(0.0);
        Self::new(self.x + edges.left, self.y + edges.top, w, h)
    }

    /// Outsets this rectangle by `edges`.
    #[inline]
    pub fn outset(self, edges: EdgeInsets) -> Self {
        Self::new(
            self.x - edges.left,
            self.y - edges.top,
            self.width + edges.horizontal(),
            self.height + edges.vertical(),
        )
    }

    /// Returns the union bounding box of `self` and `other`.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self.right().max(other.right());
        let max_y = self.bottom().max(other.bottom());
        Self::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }
}

/// Physical edge insets (top, right, bottom, left) in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeInsets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl EdgeInsets {
    /// Creates uniform edge insets on all four sides.
    #[inline]
    pub fn uniform(v: f64) -> Self {
        let v = sanitize_finite(v);
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Creates symmetric vertical and horizontal edge insets.
    #[inline]
    pub fn symmetric(vertical: f64, horizontal: f64) -> Self {
        let v = sanitize_finite(vertical);
        let h = sanitize_finite(horizontal);
        Self {
            top: v,
            right: h,
            bottom: v,
            left: h,
        }
    }

    /// Creates explicit edge insets `(top, right, bottom, left)`.
    #[inline]
    pub fn new(top: f64, right: f64, bottom: f64, left: f64) -> Self {
        Self {
            top: sanitize_finite(top),
            right: sanitize_finite(right),
            bottom: sanitize_finite(bottom),
            left: sanitize_finite(left),
        }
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

    /// Element-wise sum of two `EdgeInsets`.
    #[inline]
    pub fn combine(self, other: Self) -> Self {
        Self::new(
            self.top + other.top,
            self.right + other.right,
            self.bottom + other.bottom,
            self.left + other.left,
        )
    }

    /// Clamps negative edges to `0.0` (useful for padding/border).
    #[inline]
    pub fn non_negative(self) -> Self {
        Self {
            top: sanitize_non_negative(self.top),
            right: sanitize_non_negative(self.right),
            bottom: sanitize_non_negative(self.bottom),
            left: sanitize_non_negative(self.left),
        }
    }
}

/// CSS `<length-percentage>` value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LengthPercentage {
    /// Definite CSS pixel length.
    Px(f64),
    /// Percentage in `[0.0, 100.0]` (or arbitrary percentage value).
    Percent(f64),
    /// Linear `calc(px + percent%)`.
    Calc { px: f64, percent: f64 },
}

impl Default for LengthPercentage {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

impl LengthPercentage {
    /// Resolves against an optional containing-block basis.
    pub fn resolve(self, basis: Option<f64>) -> Option<f64> {
        match self {
            Self::Px(px) => Some(sanitize_non_negative(px)),
            Self::Percent(pct) => basis.map(|b| sanitize_non_negative(b * (pct / 100.0))),
            Self::Calc { px, percent } => {
                if approx_eq(percent, 0.0) {
                    Some(sanitize_non_negative(px))
                } else {
                    basis.map(|b| sanitize_non_negative(px + b * (percent / 100.0)))
                }
            }
        }
    }

    /// Resolves against a definite basis.
    #[inline]
    pub fn resolve_definite(self, basis: f64) -> f64 {
        self.resolve(Some(sanitize_non_negative(basis)))
            .unwrap_or(0.0)
    }

    /// Extracts percentage component if present and positive.
    #[inline]
    pub fn percentage_component(self) -> Option<f64> {
        match self {
            Self::Px(_) => None,
            Self::Percent(p) => Some(sanitize_non_negative(p)),
            Self::Calc { percent, .. } if percent > 0.0 => Some(sanitize_non_negative(percent)),
            Self::Calc { .. } => None,
        }
    }
}

/// CSS `<length-percentage> | auto` value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum LengthPercentageAuto {
    #[default]
    Auto,
    Px(f64),
    Percent(f64),
    Calc { px: f64, percent: f64 },
}

impl LengthPercentageAuto {
    /// Returns `true` if this value is `Auto`.
    #[inline]
    pub const fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Returns `true` if this value is a fixed pixel length (non-percentage, non-auto).
    #[inline]
    pub fn is_definite_px(self) -> bool {
        match self {
            Self::Px(_) => true,
            Self::Calc { percent, .. } => approx_eq(percent, 0.0),
            Self::Auto | Self::Percent(_) => false,
        }
    }

    /// Returns `true` if this value has a percentage component.
    #[inline]
    pub fn is_percentage(self) -> bool {
        match self {
            Self::Percent(p) => p.is_finite() && p >= 0.0,
            Self::Calc { percent, .. } => percent.is_finite() && percent > 0.0,
            Self::Auto | Self::Px(_) => false,
        }
    }

    /// Returns the percentage value in `[0.0, 100.0]` if percentage-based.
    #[inline]
    pub fn percent_value(self) -> Option<f64> {
        match self {
            Self::Percent(p) if p.is_finite() => Some(p.clamp(0.0, 100.0)),
            Self::Calc { percent, .. } if percent.is_finite() && percent > 0.0 => {
                Some(percent.clamp(0.0, 100.0))
            }
            _ => None,
        }
    }

    /// Resolves to pixels against an optional containing-block basis.
    pub fn resolve(self, basis: Option<f64>) -> Option<f64> {
        match self {
            Self::Auto => None,
            Self::Px(px) => Some(sanitize_non_negative(px)),
            Self::Percent(pct) => basis.map(|b| sanitize_non_negative(b * (pct / 100.0))),
            Self::Calc { px, percent } => {
                if approx_eq(percent, 0.0) {
                    Some(sanitize_non_negative(px))
                } else {
                    basis.map(|b| sanitize_non_negative(px + b * (percent / 100.0)))
                }
            }
        }
    }
}

/// Inline reading direction (`direction: ltr | rtl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WritingDirection {
    #[default]
    Ltr,
    Rtl,
}

/// CSS `overflow-x` / `overflow-y` values relevant to baseline synthesis and sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverflowMode {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

impl OverflowMode {
    /// Returns `true` if this overflow mode establishes a scroll container (`hidden | scroll | auto`).
    #[inline]
    pub const fn establishes_scroll_container(self) -> bool {
        matches!(self, Self::Hidden | Self::Scroll | Self::Auto)
    }

    /// Returns `true` if this overflow mode is not `visible` (triggers inline-block baseline rule).
    #[inline]
    pub const fn is_non_visible(self) -> bool {
        !matches!(self, Self::Visible)
    }
}

/// CSS `vertical-align` values for table cells.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TableVerticalAlign {
    #[default]
    Baseline,
    Top,
    Middle,
    Bottom,
    Sub,
    Super,
    TextTop,
    TextBottom,
}

/// CSS `table-layout` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableMode {
    #[default]
    Auto,
    Fixed,
}

/// CSS `border-collapse` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderModel {
    #[default]
    Separate,
    Collapse,
}

/// CSS `border-spacing` horizontal and vertical gaps (used when `BorderModel::Separate`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderSpacing {
    pub horizontal: f64,
    pub vertical: f64,
}

impl BorderSpacing {
    /// Creates sanitized non-negative border spacing.
    #[inline]
    pub fn new(horizontal: f64, vertical: f64) -> Self {
        Self {
            horizontal: sanitize_non_negative(horizontal),
            vertical: sanitize_non_negative(vertical),
        }
    }
}

/// CSS `caption-side` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionSide {
    #[default]
    Top,
    Bottom,
}

/// CSS `empty-cells` value (separate border model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmptyCellsMode {
    #[default]
    Show,
    Hide,
}

/// CSS `box-sizing` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxSizingMode {
    #[default]
    ContentBox,
    BorderBox,
}

/// RGBA color representation for borders and column rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BorderColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl BorderColor {
    /// Creates an opaque RGB color (`a = 255`).
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Creates an RGBA color.
    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Solid black (`#000000ff`).
    pub const BLACK: Self = Self::rgb(0, 0, 0);

    /// Transparent (`#00000000`).
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
}

// ============================================================================
// Section 2: CSS Tables Level 3 — Anonymous Box Repair, Occupancy Grid & Solver
// ============================================================================

/// Semantic row-group role in a CSS table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableRowGroupKind {
    Header,
    #[default]
    Body,
    Footer,
}

/// Raw CSS `display` classification for anonymous table box repair (CSS 2.2 §17.2.1 / Tables 3 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawTableDisplay {
    Table,
    InlineTable,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableColumnGroup,
    TableColumn,
    TableCell,
    TableCaption,
    NonTableBlock,
    NonTableInline,
    WhitespaceOnly,
}

impl RawTableDisplay {
    /// Returns `true` if this display value is a table-internal box.
    #[inline]
    pub const fn is_table_internal(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup
                | Self::TableHeaderGroup
                | Self::TableFooterGroup
                | Self::TableRow
                | Self::TableColumnGroup
                | Self::TableColumn
                | Self::TableCell
        )
    }

    /// Returns `true` if this display value is any row-group type.
    #[inline]
    pub const fn is_row_group(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup | Self::TableHeaderGroup | Self::TableFooterGroup
        )
    }
}

/// Input node for anonymous table box repair.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTableNode {
    pub id: u64,
    pub display: RawTableDisplay,
    pub colspan: usize,
    pub rowspan: usize,
    pub col_span_attr: usize,
    pub caption_side: CaptionSide,
    pub width: LengthPercentageAuto,
    pub height: LengthPercentageAuto,
    pub min_content_width: f64,
    pub max_content_width: f64,
    pub min_content_height: f64,
    pub padding: EdgeInsets,
    pub border: EdgeInsets,
    pub vertical_align: TableVerticalAlign,
    pub collapsed: bool,
    pub children: Vec<RawTableNode>,
}

impl RawTableNode {
    /// Creates a minimal raw table node with sensible defaults.
    pub fn new(id: u64, display: RawTableDisplay) -> Self {
        Self {
            id,
            display,
            colspan: 1,
            rowspan: 1,
            col_span_attr: 1,
            caption_side: CaptionSide::Top,
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
            min_content_width: 0.0,
            max_content_width: 0.0,
            min_content_height: 0.0,
            padding: EdgeInsets::default(),
            border: EdgeInsets::default(),
            vertical_align: TableVerticalAlign::Baseline,
            collapsed: false,
            children: Vec::new(),
        }
    }

    /// Builder helper to attach children.
    pub fn with_children(mut self, children: Vec<RawTableNode>) -> Self {
        self.children = children;
        self
    }

    /// Builder helper to set intrinsic widths and height.
    pub fn with_intrinsic(mut self, min_w: f64, max_w: f64, min_h: f64) -> Self {
        self.min_content_width = sanitize_non_negative(min_w);
        self.max_content_width = sanitize_non_negative(max_w).max(self.min_content_width);
        self.min_content_height = sanitize_non_negative(min_h);
        self
    }

    /// Builder helper to set `colspan` and `rowspan`.
    pub fn with_spans(mut self, colspan: usize, rowspan: usize) -> Self {
        self.colspan = colspan.max(1);
        self.rowspan = rowspan;
        self
    }
}

/// Statistics describing anonymous boxes synthesized during table box repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TableRepairStats {
    pub anonymous_tables_created: usize,
    pub anonymous_row_groups_created: usize,
    pub anonymous_rows_created: usize,
    pub anonymous_cells_created: usize,
    pub discarded_whitespace_nodes: usize,
    pub demoted_extra_headers: usize,
    pub demoted_extra_footers: usize,
}

/// Repaired column group and its columns.
#[derive(Debug, Clone, PartialEq)]
pub struct TableColGroupSpec {
    pub id: u64,
    pub span: usize,
    pub width: LengthPercentageAuto,
    pub collapsed: bool,
    pub columns: Vec<TableColumnSpec>,
}

/// Repaired `<col>` specification.
#[derive(Debug, Clone, PartialEq)]
pub struct TableColumnSpec {
    pub id: u64,
    pub span: usize,
    pub width: LengthPercentageAuto,
    pub min_width: LengthPercentageAuto,
    pub max_width: LengthPercentageAuto,
    pub collapsed: bool,
}

impl TableColumnSpec {
    /// Creates a basic column specification.
    pub fn new(id: u64, width: LengthPercentageAuto) -> Self {
        Self {
            id,
            span: 1,
            width,
            min_width: LengthPercentageAuto::Auto,
            max_width: LengthPercentageAuto::Auto,
            collapsed: false,
        }
    }
}

/// Repaired row-group (`thead`, `tbody`, `tfoot`) containing ordered rows.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRowGroupSpec {
    pub id: u64,
    pub kind: TableRowGroupKind,
    pub is_anonymous: bool,
    pub collapsed: bool,
    pub rows: Vec<TableRowSpec>,
}

/// Repaired `<tr>` specification.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRowSpec {
    pub id: u64,
    pub is_anonymous: bool,
    pub height: LengthPercentageAuto,
    pub min_height: LengthPercentageAuto,
    pub max_height: LengthPercentageAuto,
    pub collapsed: bool,
    pub cells: Vec<TableCellSpec>,
}

/// Specification of a single table cell (`<td>`/`<th>` or anonymous cell).
#[derive(Debug, Clone, PartialEq)]
pub struct TableCellSpec {
    pub id: u64,
    pub colspan: usize,
    /// `0` means "span to the end of the current row group" per HTML5 / CSS Tables 3.
    pub rowspan: usize,
    pub width: LengthPercentageAuto,
    pub height: LengthPercentageAuto,
    pub min_width: LengthPercentageAuto,
    pub max_width: LengthPercentageAuto,
    pub min_height: LengthPercentageAuto,
    pub max_height: LengthPercentageAuto,
    pub min_content_width: f64,
    pub max_content_width: f64,
    pub min_content_height: f64,
    /// Optional content height when laid out at `min_content_width` (enables width-dependent
    /// reflow height estimation between `min_content_width` and `max_content_width`).
    pub height_at_min_width: Option<f64>,
    pub padding: EdgeInsets,
    pub border: EdgeInsets,
    pub box_sizing: BoxSizingMode,
    pub vertical_align: TableVerticalAlign,
    /// Optional first-line baseline offset from the cell's content-box top.
    pub first_baseline: Option<f64>,
    /// Optional last-line baseline offset from the cell's content-box top.
    pub last_baseline: Option<f64>,
    pub is_empty: bool,
    pub is_anonymous: bool,
    pub source_order: u64,
}

impl TableCellSpec {
    /// Creates a table cell with intrinsic sizes and default 1x1 span.
    pub fn new(id: u64, min_content_width: f64, max_content_width: f64, min_content_height: f64) -> Self {
        let min_w = sanitize_non_negative(min_content_width);
        let max_w = sanitize_non_negative(max_content_width).max(min_w);
        Self {
            id,
            colspan: 1,
            rowspan: 1,
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
            min_width: LengthPercentageAuto::Auto,
            max_width: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            min_content_width: min_w,
            max_content_width: max_w,
            min_content_height: sanitize_non_negative(min_content_height),
            height_at_min_width: None,
            padding: EdgeInsets::default(),
            border: EdgeInsets::default(),
            box_sizing: BoxSizingMode::ContentBox,
            vertical_align: TableVerticalAlign::Baseline,
            first_baseline: None,
            last_baseline: None,
            is_empty: false,
            is_anonymous: false,
            source_order: id,
        }
    }

    /// Builder: sets `colspan` (>= 1) and `rowspan` (0 = span to end of row group).
    pub fn with_spans(mut self, colspan: usize, rowspan: usize) -> Self {
        self.colspan = colspan.max(1);
        self.rowspan = rowspan;
        self
    }

    /// Builder: sets explicit CSS `width`.
    pub fn with_width(mut self, width: LengthPercentageAuto) -> Self {
        self.width = width;
        self
    }

    /// Builder: sets explicit CSS `height`.
    pub fn with_height(mut self, height: LengthPercentageAuto) -> Self {
        self.height = height;
        self
    }

    /// Builder: sets `padding` and `border`.
    pub fn with_edges(mut self, padding: EdgeInsets, border: EdgeInsets) -> Self {
        self.padding = padding.non_negative();
        self.border = border.non_negative();
        self
    }

    /// Builder: sets `vertical-align` and optional baseline.
    pub fn with_vertical_align(
        mut self,
        align: TableVerticalAlign,
        first_baseline: Option<f64>,
    ) -> Self {
        self.vertical_align = align;
        self.first_baseline = first_baseline.map(sanitize_non_negative);
        self
    }

    /// Outer horizontal chrome (padding + border, halved for border-collapse when requested).
    #[inline]
    pub fn horizontal_chrome(&self, border_model: BorderModel) -> f64 {
        let border_h = match border_model {
            BorderModel::Separate => self.border.horizontal(),
            BorderModel::Collapse => self.border.horizontal() * 0.5,
        };
        self.padding.horizontal() + border_h
    }

    /// Outer vertical chrome (padding + border, halved for border-collapse when requested).
    #[inline]
    pub fn vertical_chrome(&self, border_model: BorderModel) -> f64 {
        let border_v = match border_model {
            BorderModel::Separate => self.border.vertical(),
            BorderModel::Collapse => self.border.vertical() * 0.5,
        };
        self.padding.vertical() + border_v
    }

    /// Estimates outer min-content width including cell chrome and explicit `min-width`/`width`.
    pub fn outer_min_content_width(&self, border_model: BorderModel) -> f64 {
        let chrome = self.horizontal_chrome(border_model);
        let mut content_min = self.min_content_width;
        if let LengthPercentageAuto::Px(min_w) = self.min_width {
            let min_c = match self.box_sizing {
                BoxSizingMode::ContentBox => sanitize_non_negative(min_w),
                BoxSizingMode::BorderBox => (sanitize_non_negative(min_w) - chrome).max(0.0),
            };
            content_min = content_min.max(min_c);
        }
        content_min + chrome
    }

    /// Estimates outer max-content width including cell chrome and explicit `width`/`max-width`.
    pub fn outer_max_content_width(&self, border_model: BorderModel) -> f64 {
        let chrome = self.horizontal_chrome(border_model);
        let min_outer = self.outer_min_content_width(border_model);
        let mut preferred = self.max_content_width + chrome;
        if let LengthPercentageAuto::Px(w) = self.width {
            let w_outer = match self.box_sizing {
                BoxSizingMode::ContentBox => sanitize_non_negative(w) + chrome,
                BoxSizingMode::BorderBox => sanitize_non_negative(w),
            };
            preferred = w_outer.max(min_outer);
        }
        if let LengthPercentageAuto::Px(max_w) = self.max_width {
            let max_outer = match self.box_sizing {
                BoxSizingMode::ContentBox => sanitize_non_negative(max_w) + chrome,
                BoxSizingMode::BorderBox => sanitize_non_negative(max_w),
            };
            preferred = preferred.min(max_outer).max(min_outer);
        }
        preferred.max(min_outer)
    }

    /// Estimates cell outer height when laid out into a resolved outer `used_width`.
    pub fn estimate_outer_height(&self, used_outer_width: f64, border_model: BorderModel) -> f64 {
        let h_chrome = self.horizontal_chrome(border_model);
        let v_chrome = self.vertical_chrome(border_model);
        let avail_content_w = (used_outer_width - h_chrome).max(0.0);

        let mut content_h = self.min_content_height;
        if let Some(h_at_min) = self.height_at_min_width {
            let h_at_min = sanitize_non_negative(h_at_min);
            if h_at_min > content_h {
                if avail_content_w <= self.min_content_width + GRID_TABLES_EPSILON {
                    content_h = h_at_min;
                } else if avail_content_w < self.max_content_width - GRID_TABLES_EPSILON {
                    let span = (self.max_content_width - self.min_content_width).max(GRID_TABLES_EPSILON);
                    let t = ((avail_content_w - self.min_content_width) / span).clamp(0.0, 1.0);
                    // Linear interpolation between wrapped height at min_w and single-line height at max_w.
                    content_h = h_at_min + (content_h - h_at_min) * t;
                }
            }
        }

        let mut outer_h = content_h + v_chrome;
        if let LengthPercentageAuto::Px(h) = self.height {
            let h_outer = match self.box_sizing {
                BoxSizingMode::ContentBox => sanitize_non_negative(h) + v_chrome,
                BoxSizingMode::BorderBox => sanitize_non_negative(h),
            };
            outer_h = outer_h.max(h_outer);
        }
        if let LengthPercentageAuto::Px(min_h) = self.min_height {
            let min_outer = match self.box_sizing {
                BoxSizingMode::ContentBox => sanitize_non_negative(min_h) + v_chrome,
                BoxSizingMode::BorderBox => sanitize_non_negative(min_h),
            };
            outer_h = outer_h.max(min_outer);
        }
        outer_h
    }
}

/// Specification of a `<caption>` element belonging to a table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableCaptionSpec {
    pub id: u64,
    pub side: CaptionSide,
    pub min_content_width: f64,
    pub max_content_width: f64,
    pub height: f64,
    pub margin: EdgeInsets,
    pub padding: EdgeInsets,
    pub border: EdgeInsets,
}

impl TableCaptionSpec {
    /// Creates a new caption spec.
    pub fn new(id: u64, side: CaptionSide, min_w: f64, max_w: f64, height: f64) -> Self {
        let min_w = sanitize_non_negative(min_w);
        Self {
            id,
            side,
            min_content_width: min_w,
            max_content_width: sanitize_non_negative(max_w).max(min_w),
            height: sanitize_non_negative(height),
            margin: EdgeInsets::default(),
            padding: EdgeInsets::default(),
            border: EdgeInsets::default(),
        }
    }

    /// Outer min-content width including margin/border/padding.
    #[inline]
    pub fn outer_min_width(&self) -> f64 {
        self.min_content_width
            + self.padding.horizontal()
            + self.border.horizontal()
            + self.margin.horizontal()
    }

    /// Outer height including padding and border (margins handled separately).
    #[inline]
    pub fn border_box_height(&self) -> f64 {
        self.height + self.padding.vertical() + self.border.vertical()
    }
}

/// Complete specification of a CSS table ready for layout.
#[derive(Debug, Clone, PartialEq)]
pub struct TableSpec {
    pub id: u64,
    pub mode: TableMode,
    pub border_model: BorderModel,
    pub border_spacing: BorderSpacing,
    pub empty_cells: EmptyCellsMode,
    pub writing_direction: WritingDirection,
    pub width: LengthPercentageAuto,
    pub height: LengthPercentageAuto,
    pub min_width: LengthPercentageAuto,
    pub max_width: LengthPercentageAuto,
    pub min_height: LengthPercentageAuto,
    pub padding: EdgeInsets,
    pub border: EdgeInsets,
    pub box_sizing: BoxSizingMode,
    pub col_groups: Vec<TableColGroupSpec>,
    pub row_groups: Vec<TableRowGroupSpec>,
    pub captions: Vec<TableCaptionSpec>,
}

impl Default for TableSpec {
    fn default() -> Self {
        Self {
            id: 0,
            mode: TableMode::Auto,
            border_model: BorderModel::Separate,
            border_spacing: BorderSpacing::default(),
            empty_cells: EmptyCellsMode::Show,
            writing_direction: WritingDirection::Ltr,
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
            min_width: LengthPercentageAuto::Auto,
            max_width: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            padding: EdgeInsets::default(),
            border: EdgeInsets::default(),
            box_sizing: BoxSizingMode::BorderBox,
            col_groups: Vec::new(),
            row_groups: Vec::new(),
            captions: Vec::new(),
        }
    }
}

/// Result of repairing a raw table DOM/box tree into a canonical `TableSpec`.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairedTableResult {
    pub spec: TableSpec,
    pub stats: TableRepairStats,
}

/// CSS 2.2 §17.2.1 / CSS Tables Level 3 §2.1 anonymous table box repair engine.
///
/// Transforms arbitrarily nested or misparented `table-cell`, `table-row`,
/// `table-row-group`, `table-column`, `table-caption`, and non-table boxes into a
/// canonical `TableSpec` with visually ordered row groups (`thead`, `tbody*`, `tfoot`).
#[derive(Debug, Default)]
pub struct TableBoxRepairer {
    next_anon_id: u64,
}

impl TableBoxRepairer {
    /// Creates a new repairer whose anonymous box IDs start at `start_anon_id`.
    pub const fn new(start_anon_id: u64) -> Self {
        Self {
            next_anon_id: start_anon_id,
        }
    }

    fn alloc_anon_id(&mut self) -> u64 {
        let id = self.next_anon_id;
        self.next_anon_id = self.next_anon_id.wrapping_add(1);
        id
    }

    /// Repairs a list of sibling raw nodes that may contain bare `table-cell` or `table-row`
    /// boxes (wrapping them in an anonymous `table` if the root is not already a table).
    pub fn repair_root(&mut self, root: &RawTableNode) -> RepairedTableResult {
        let mut stats = TableRepairStats::default();
        let is_explicit_table = matches!(
            root.display,
            RawTableDisplay::Table | RawTableDisplay::InlineTable
        );

        let children_to_process: Vec<RawTableNode> = if is_explicit_table {
            root.children.clone()
        } else {
            stats.anonymous_tables_created += 1;
            vec![root.clone()]
        };

        let mut captions = Vec::new();
        let mut col_groups = Vec::new();
        let mut header_groups = Vec::new();
        let mut body_groups = Vec::new();
        let mut footer_groups = Vec::new();

        let mut pending_rows: Vec<TableRowSpec> = Vec::new();
        let mut pending_loose_cells: Vec<TableCellSpec> = Vec::new();
        let mut pending_non_table: Vec<RawTableNode> = Vec::new();
        let mut source_counter: u64 = 1;

        for child in &children_to_process {
            if child.display == RawTableDisplay::WhitespaceOnly {
                stats.discarded_whitespace_nodes += 1;
                continue;
            }

            match child.display {
                RawTableDisplay::TableCaption => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_loose_cells,
                        &mut source_counter,
                        &mut stats,
                    );
                    Self::flush_cells_to_row(
                        self,
                        &mut pending_loose_cells,
                        &mut pending_rows,
                        &mut stats,
                    );
                    Self::flush_rows_to_body_group(
                        self,
                        &mut pending_rows,
                        &mut body_groups,
                        &mut stats,
                    );
                    captions.push(TableCaptionSpec {
                        id: child.id,
                        side: child.caption_side,
                        min_content_width: child.min_content_width,
                        max_content_width: child.max_content_width,
                        height: child.min_content_height,
                        margin: EdgeInsets::default(),
                        padding: child.padding.non_negative(),
                        border: child.border.non_negative(),
                    });
                }
                RawTableDisplay::TableColumnGroup => {
                    let mut cols = Vec::new();
                    for gc in &child.children {
                        if gc.display == RawTableDisplay::TableColumn {
                            cols.push(TableColumnSpec {
                                id: gc.id,
                                span: gc.col_span_attr.max(1),
                                width: gc.width,
                                min_width: LengthPercentageAuto::Auto,
                                max_width: LengthPercentageAuto::Auto,
                                collapsed: gc.collapsed || child.collapsed,
                            });
                        }
                    }
                    col_groups.push(TableColGroupSpec {
                        id: child.id,
                        span: if cols.is_empty() {
                            child.col_span_attr.max(1)
                        } else {
                            cols.iter().map(|c| c.span).sum()
                        },
                        width: child.width,
                        collapsed: child.collapsed,
                        columns: cols,
                    });
                }
                RawTableDisplay::TableColumn => {
                    col_groups.push(TableColGroupSpec {
                        id: self.alloc_anon_id(),
                        span: child.col_span_attr.max(1),
                        width: LengthPercentageAuto::Auto,
                        collapsed: child.collapsed,
                        columns: vec![TableColumnSpec {
                            id: child.id,
                            span: child.col_span_attr.max(1),
                            width: child.width,
                            min_width: LengthPercentageAuto::Auto,
                            max_width: LengthPercentageAuto::Auto,
                            collapsed: child.collapsed,
                        }],
                    });
                }
                RawTableDisplay::TableHeaderGroup
                | RawTableDisplay::TableRowGroup
                | RawTableDisplay::TableFooterGroup => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_loose_cells,
                        &mut source_counter,
                        &mut stats,
                    );
                    Self::flush_cells_to_row(
                        self,
                        &mut pending_loose_cells,
                        &mut pending_rows,
                        &mut stats,
                    );
                    Self::flush_rows_to_body_group(
                        self,
                        &mut pending_rows,
                        &mut body_groups,
                        &mut stats,
                    );

                    let rows = self.repair_row_group_children(
                        &child.children,
                        &mut source_counter,
                        &mut stats,
                    );

                    match child.display {
                        RawTableDisplay::TableHeaderGroup => {
                            if header_groups.is_empty() {
                                header_groups.push(TableRowGroupSpec {
                                    id: child.id,
                                    kind: TableRowGroupKind::Header,
                                    is_anonymous: false,
                                    collapsed: child.collapsed,
                                    rows,
                                });
                            } else {
                                // CSS Tables 3 §2.1: only the first thead is treated as header;
                                // subsequent theads behave as regular body groups.
                                stats.demoted_extra_headers += 1;
                                body_groups.push(TableRowGroupSpec {
                                    id: child.id,
                                    kind: TableRowGroupKind::Body,
                                    is_anonymous: false,
                                    collapsed: child.collapsed,
                                    rows,
                                });
                            }
                        }
                        RawTableDisplay::TableFooterGroup => {
                            if footer_groups.is_empty() {
                                footer_groups.push(TableRowGroupSpec {
                                    id: child.id,
                                    kind: TableRowGroupKind::Footer,
                                    is_anonymous: false,
                                    collapsed: child.collapsed,
                                    rows,
                                });
                            } else {
                                stats.demoted_extra_footers += 1;
                                body_groups.push(TableRowGroupSpec {
                                    id: child.id,
                                    kind: TableRowGroupKind::Body,
                                    is_anonymous: false,
                                    collapsed: child.collapsed,
                                    rows,
                                });
                            }
                        }
                        _ => {
                            body_groups.push(TableRowGroupSpec {
                                id: child.id,
                                kind: TableRowGroupKind::Body,
                                is_anonymous: false,
                                collapsed: child.collapsed,
                                rows,
                            });
                        }
                    }
                }
                RawTableDisplay::TableRow => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_loose_cells,
                        &mut source_counter,
                        &mut stats,
                    );
                    Self::flush_cells_to_row(
                        self,
                        &mut pending_loose_cells,
                        &mut pending_rows,
                        &mut stats,
                    );
                    let row = self.repair_row(child, &mut source_counter, &mut stats);
                    pending_rows.push(row);
                }
                RawTableDisplay::TableCell => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_loose_cells,
                        &mut source_counter,
                        &mut stats,
                    );
                    pending_loose_cells.push(Self::node_to_cell(child, false, &mut source_counter));
                }
                RawTableDisplay::NonTableBlock
                | RawTableDisplay::NonTableInline
                | RawTableDisplay::Table
                | RawTableDisplay::InlineTable => {
                    pending_non_table.push(child.clone());
                }
                RawTableDisplay::WhitespaceOnly => {}
            }
        }

        Self::flush_non_table_to_cells(
            self,
            &mut pending_non_table,
            &mut pending_loose_cells,
            &mut source_counter,
            &mut stats,
        );
        Self::flush_cells_to_row(
            self,
            &mut pending_loose_cells,
            &mut pending_rows,
            &mut stats,
        );
        Self::flush_rows_to_body_group(self, &mut pending_rows, &mut body_groups, &mut stats);

        // Visual row-group ordering: Header -> Body* -> Footer.
        let mut row_groups = Vec::with_capacity(
            header_groups.len() + body_groups.len() + footer_groups.len(),
        );
        row_groups.extend(header_groups);
        row_groups.extend(body_groups);
        row_groups.extend(footer_groups);

        let spec = TableSpec {
            id: if is_explicit_table {
                root.id
            } else {
                self.alloc_anon_id()
            },
            width: if is_explicit_table {
                root.width
            } else {
                LengthPercentageAuto::Auto
            },
            height: if is_explicit_table {
                root.height
            } else {
                LengthPercentageAuto::Auto
            },
            padding: if is_explicit_table {
                root.padding.non_negative()
            } else {
                EdgeInsets::default()
            },
            border: if is_explicit_table {
                root.border.non_negative()
            } else {
                EdgeInsets::default()
            },
            col_groups,
            row_groups,
            captions,
            ..TableSpec::default()
        };

        RepairedTableResult { spec, stats }
    }

    fn repair_row_group_children(
        &mut self,
        children: &[RawTableNode],
        source_counter: &mut u64,
        stats: &mut TableRepairStats,
    ) -> Vec<TableRowSpec> {
        let mut rows = Vec::new();
        let mut pending_cells = Vec::new();
        let mut pending_non_table = Vec::new();

        for child in children {
            if child.display == RawTableDisplay::WhitespaceOnly {
                stats.discarded_whitespace_nodes += 1;
                continue;
            }
            match child.display {
                RawTableDisplay::TableRow => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_cells,
                        source_counter,
                        stats,
                    );
                    Self::flush_cells_to_row(self, &mut pending_cells, &mut rows, stats);
                    rows.push(self.repair_row(child, source_counter, stats));
                }
                RawTableDisplay::TableCell => {
                    Self::flush_non_table_to_cells(
                        self,
                        &mut pending_non_table,
                        &mut pending_cells,
                        source_counter,
                        stats,
                    );
                    pending_cells.push(Self::node_to_cell(child, false, source_counter));
                }
                _ => {
                    pending_non_table.push(child.clone());
                }
            }
        }

        Self::flush_non_table_to_cells(
            self,
            &mut pending_non_table,
            &mut pending_cells,
            source_counter,
            stats,
        );
        Self::flush_cells_to_row(self, &mut pending_cells, &mut rows, stats);
        rows
    }

    fn repair_row(
        &mut self,
        row_node: &RawTableNode,
        source_counter: &mut u64,
        stats: &mut TableRepairStats,
    ) -> TableRowSpec {
        let mut cells = Vec::new();
        let mut pending_non_table = Vec::new();

        for child in &row_node.children {
            if child.display == RawTableDisplay::WhitespaceOnly {
                stats.discarded_whitespace_nodes += 1;
                continue;
            }
            if child.display == RawTableDisplay::TableCell {
                Self::flush_non_table_to_cells(
                    self,
                    &mut pending_non_table,
                    &mut cells,
                    source_counter,
                    stats,
                );
                cells.push(Self::node_to_cell(child, false, source_counter));
            } else {
                pending_non_table.push(child.clone());
            }
        }

        Self::flush_non_table_to_cells(
            self,
            &mut pending_non_table,
            &mut cells,
            source_counter,
            stats,
        );

        TableRowSpec {
            id: row_node.id,
            is_anonymous: false,
            height: row_node.height,
            min_height: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            collapsed: row_node.collapsed,
            cells,
        }
    }

    fn flush_non_table_to_cells(
        &mut self,
        pending_non_table: &mut Vec<RawTableNode>,
        cells: &mut Vec<TableCellSpec>,
        source_counter: &mut u64,
        stats: &mut TableRepairStats,
    ) {
        if pending_non_table.is_empty() {
            return;
        }
        // Consecutive non-table siblings are wrapped into a single anonymous table-cell
        // (CSS 2.2 §17.2.1 rule 2.1).
        let mut min_w: f64 = 0.0;
        let mut max_w: f64 = 0.0;
        let mut total_h: f64 = 0.0;
        for n in pending_non_table.drain(..) {
            min_w = min_w.max(sanitize_non_negative(n.min_content_width));
            max_w = max_w.max(sanitize_non_negative(n.max_content_width));
            total_h += sanitize_non_negative(n.min_content_height);
        }
        let id = self.alloc_anon_id();
        let order = *source_counter;
        *source_counter += 1;
        stats.anonymous_cells_created += 1;

        let mut cell = TableCellSpec::new(id, min_w, max_w, total_h);
        cell.is_anonymous = true;
        cell.source_order = order;
        cells.push(cell);
    }

    fn flush_cells_to_row(
        &mut self,
        pending_cells: &mut Vec<TableCellSpec>,
        rows: &mut Vec<TableRowSpec>,
        stats: &mut TableRepairStats,
    ) {
        if pending_cells.is_empty() {
            return;
        }
        let id = self.alloc_anon_id();
        stats.anonymous_rows_created += 1;
        rows.push(TableRowSpec {
            id,
            is_anonymous: true,
            height: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            collapsed: false,
            cells: std::mem::take(pending_cells),
        });
    }

    fn flush_rows_to_body_group(
        &mut self,
        pending_rows: &mut Vec<TableRowSpec>,
        body_groups: &mut Vec<TableRowGroupSpec>,
        stats: &mut TableRepairStats,
    ) {
        if pending_rows.is_empty() {
            return;
        }
        let id = self.alloc_anon_id();
        stats.anonymous_row_groups_created += 1;
        body_groups.push(TableRowGroupSpec {
            id,
            kind: TableRowGroupKind::Body,
            is_anonymous: true,
            collapsed: false,
            rows: std::mem::take(pending_rows),
        });
    }

    fn node_to_cell(
        node: &RawTableNode,
        is_anonymous: bool,
        source_counter: &mut u64,
    ) -> TableCellSpec {
        let order = *source_counter;
        *source_counter += 1;
        let mut cell = TableCellSpec::new(
            node.id,
            node.min_content_width,
            node.max_content_width,
            node.min_content_height,
        );
        cell.colspan = node.colspan.max(1);
        cell.rowspan = node.rowspan;
        cell.width = node.width;
        cell.height = node.height;
        cell.padding = node.padding.non_negative();
        cell.border = node.border.non_negative();
        cell.vertical_align = node.vertical_align;
        cell.is_anonymous = is_anonymous;
        cell.source_order = order;
        cell
    }
}

/// Slot entry inside the 2D table occupancy matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OccupancySlot {
    /// Index into `OccupancyGrid::placed_cells`.
    pub placed_index: usize,
    /// Origin row of the cell occupying this slot.
    pub origin_row: usize,
    /// Origin column of the cell occupying this slot.
    pub origin_col: usize,
}

/// A cell placed at concrete `(row, col)` coordinates with resolved spans.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedTableCell {
    pub placed_index: usize,
    pub row_group_index: usize,
    pub row_in_group: usize,
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub spec: TableCellSpec,
}

/// Metadata for a flattened row in the occupancy grid.
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedRowInfo {
    pub row_index: usize,
    pub row_group_index: usize,
    pub row_group_kind: TableRowGroupKind,
    pub row_id: u64,
    pub height: LengthPercentageAuto,
    pub min_height: LengthPercentageAuto,
    pub max_height: LengthPercentageAuto,
    pub collapsed: bool,
}

/// Flattened `<col>` metadata mapped onto column indices.
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedColInfo {
    pub col_index: usize,
    pub col_group_index: Option<usize>,
    pub col_id: Option<u64>,
    pub width: LengthPercentageAuto,
    pub min_width: LengthPercentageAuto,
    pub max_width: LengthPercentageAuto,
    pub collapsed: bool,
}

/// Overlap-free 2D table occupancy grid implementing HTML5 / CSS Tables 3 cell placement.
///
/// Guarantees that:
/// - No two cells ever occupy the same `(row, col)` slot.
/// - `rowspan == 0` spans strictly to the end of its own row-group.
/// - `rowspan > remaining_rows_in_group` is clamped to the end of its row-group (never
///   bleeding across `thead`/`tbody`/`tfoot` boundaries).
#[derive(Debug, Clone, PartialEq)]
pub struct OccupancyGrid {
    pub row_count: usize,
    pub col_count: usize,
    pub rows: Vec<FlattenedRowInfo>,
    pub cols: Vec<FlattenedColInfo>,
    pub placed_cells: Vec<PlacedTableCell>,
    /// Row-major grid of `row_count * col_count` optional occupancy slots.
    slots: Vec<Option<OccupancySlot>>,
}

impl OccupancyGrid {
    /// Builds an overlap-free `OccupancyGrid` from a `TableSpec`.
    pub fn build(
        spec: &TableSpec,
        max_rows: usize,
        max_cols: usize,
    ) -> Result<Self, TableLayoutError> {
        let mut col_infos: Vec<FlattenedColInfo> = Vec::new();
        for (cg_idx, cg) in spec.col_groups.iter().enumerate() {
            if cg.columns.is_empty() {
                for _ in 0..cg.span.max(1) {
                    if col_infos.len() >= max_cols {
                        return Err(TableLayoutError::GridLimitExceeded {
                            rows: 0,
                            cols: col_infos.len() + 1,
                            max_rows,
                            max_cols,
                        });
                    }
                    col_infos.push(FlattenedColInfo {
                        col_index: col_infos.len(),
                        col_group_index: Some(cg_idx),
                        col_id: Some(cg.id),
                        width: cg.width,
                        min_width: LengthPercentageAuto::Auto,
                        max_width: LengthPercentageAuto::Auto,
                        collapsed: cg.collapsed,
                    });
                }
            } else {
                for col in &cg.columns {
                    for _ in 0..col.span.max(1) {
                        if col_infos.len() >= max_cols {
                            return Err(TableLayoutError::GridLimitExceeded {
                                rows: 0,
                                cols: col_infos.len() + 1,
                                max_rows,
                                max_cols,
                            });
                        }
                        col_infos.push(FlattenedColInfo {
                            col_index: col_infos.len(),
                            col_group_index: Some(cg_idx),
                            col_id: Some(col.id),
                            width: if col.width.is_auto() {
                                cg.width
                            } else {
                                col.width
                            },
                            min_width: col.min_width,
                            max_width: col.max_width,
                            collapsed: col.collapsed || cg.collapsed,
                        });
                    }
                }
            }
        }

        let mut rows: Vec<FlattenedRowInfo> = Vec::new();
        let mut placed_cells: Vec<PlacedTableCell> = Vec::new();
        // Per-row sparse occupancy sets while scanning rows sequentially.
        let mut row_occupied: Vec<Vec<bool>> = Vec::new();
        let mut col_count = col_infos.len();

        for (rg_idx, rg) in spec.row_groups.iter().enumerate() {
            let group_start_row = rows.len();
            let group_row_count = rg.rows.len();
            if group_start_row + group_row_count > max_rows {
                return Err(TableLayoutError::GridLimitExceeded {
                    rows: group_start_row + group_row_count,
                    cols: col_count,
                    max_rows,
                    max_cols,
                });
            }

            // Pre-register all rows in this row group so rowspan clamping knows exact group bounds.
            for (r_in_g, row_spec) in rg.rows.iter().enumerate() {
                rows.push(FlattenedRowInfo {
                    row_index: group_start_row + r_in_g,
                    row_group_index: rg_idx,
                    row_group_kind: rg.kind,
                    row_id: row_spec.id,
                    height: row_spec.height,
                    min_height: row_spec.min_height,
                    max_height: row_spec.max_height,
                    collapsed: row_spec.collapsed || rg.collapsed,
                });
                row_occupied.push(Vec::new());
            }

            for (r_in_g, row_spec) in rg.rows.iter().enumerate() {
                let abs_row = group_start_row + r_in_g;
                let remaining_in_group = group_row_count - r_in_g;
                let mut cursor_col: usize = 0;

                for cell in &row_spec.cells {
                    // Advance cursor past any already-occupied slots in this row.
                    while cursor_col < row_occupied[abs_row].len()
                        && row_occupied[abs_row][cursor_col]
                    {
                        cursor_col += 1;
                    }

                    let colspan = cell.colspan.max(1);
                    let raw_rowspan = if cell.rowspan == 0 {
                        remaining_in_group
                    } else {
                        cell.rowspan
                    };
                    let effective_rowspan = raw_rowspan.min(remaining_in_group).max(1);

                    // Ensure we never overlap an already-occupied slot in subsequent rows
                    // if a previous cell with a smaller col was somehow ahead (HTML5 algorithm
                    // guarantees cursor_col advances monotonically within a row, so checking
                    // across the full span ensures strict non-overlap).
                    'find_slot: loop {
                        let end_col = cursor_col + colspan;
                        if end_col > max_cols {
                            return Err(TableLayoutError::GridLimitExceeded {
                                rows: rows.len(),
                                cols: end_col,
                                max_rows,
                                max_cols,
                            });
                        }
                        let mut conflict = false;
                        for occ_row in row_occupied.iter().skip(abs_row).take(effective_rowspan) {
                            for c in cursor_col..end_col {
                                if c < occ_row.len() && occ_row[c] {
                                    conflict = true;
                                    break;
                                }
                            }
                            if conflict {
                                break;
                            }
                        }
                        if !conflict {
                            break 'find_slot;
                        }
                        cursor_col += 1;
                    }

                    let end_col = cursor_col + colspan;
                    if end_col > col_count {
                        col_count = end_col;
                    }

                    for occ_row in row_occupied.iter_mut().skip(abs_row).take(effective_rowspan) {
                        if occ_row.len() < end_col {
                            occ_row.resize(end_col, false);
                        }
                        occ_row[cursor_col..end_col].fill(true);
                    }

                    let placed_index = placed_cells.len();
                    placed_cells.push(PlacedTableCell {
                        placed_index,
                        row_group_index: rg_idx,
                        row_in_group: r_in_g,
                        row: abs_row,
                        col: cursor_col,
                        rowspan: effective_rowspan,
                        colspan,
                        spec: cell.clone(),
                    });

                    cursor_col = end_col;
                }
            }
        }

        // Extend col_infos to cover any implicitly created columns from cells.
        while col_infos.len() < col_count {
            col_infos.push(FlattenedColInfo {
                col_index: col_infos.len(),
                col_group_index: None,
                col_id: None,
                width: LengthPercentageAuto::Auto,
                min_width: LengthPercentageAuto::Auto,
                max_width: LengthPercentageAuto::Auto,
                collapsed: false,
            });
        }

        let row_count = rows.len();
        let mut slots = vec![None; row_count * col_count];
        for cell in &placed_cells {
            let slot = OccupancySlot {
                placed_index: cell.placed_index,
                origin_row: cell.row,
                origin_col: cell.col,
            };
            for r in cell.row..(cell.row + cell.rowspan) {
                let row_base = r * col_count;
                for c in cell.col..(cell.col + cell.colspan) {
                    slots[row_base + c] = Some(slot);
                }
            }
        }

        Ok(Self {
            row_count,
            col_count,
            rows,
            cols: col_infos,
            placed_cells,
            slots,
        })
    }

    /// Looks up the slot occupying `(row, col)`, if any.
    #[inline]
    pub fn slot_at(&self, row: usize, col: usize) -> Option<OccupancySlot> {
        if row >= self.row_count || col >= self.col_count {
            return None;
        }
        self.slots[row * self.col_count + col]
    }

    /// Looks up the placed cell occupying `(row, col)`, if any.
    #[inline]
    pub fn cell_at(&self, row: usize, col: usize) -> Option<&PlacedTableCell> {
        self.slot_at(row, col).map(|s| &self.placed_cells[s.placed_index])
    }

    /// Returns `true` if no two placed cells overlap anywhere in the grid.
    pub fn verify_no_overlap(&self) -> bool {
        let mut seen = vec![false; self.row_count * self.col_count];
        for cell in &self.placed_cells {
            if cell.row + cell.rowspan > self.row_count || cell.col + cell.colspan > self.col_count
            {
                return false;
            }
            for r in cell.row..(cell.row + cell.rowspan) {
                for c in cell.col..(cell.col + cell.colspan) {
                    let idx = r * self.col_count + c;
                    if seen[idx] {
                        return false;
                    }
                    seen[idx] = true;
                }
            }
        }
        true
    }
}

/// Resolved column track metrics produced by `TableLayoutEngine`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableColumnTrack {
    pub index: usize,
    pub col_group_index: Option<usize>,
    pub specified_width: LengthPercentageAuto,
    pub min_content_width: f64,
    pub max_content_width: f64,
    /// Normalized percentage width in `[0.0, 100.0]`, if percentage-constrained.
    pub percent_width: Option<f64>,
    /// True if column has an explicit non-auto pixel width (from `<col>` or non-spanning cell).
    pub is_constrained: bool,
    /// Final resolved width before `visibility: collapse` zeroing.
    pub pre_collapse_width: f64,
    /// Final visual used width (`0.0` if collapsed).
    pub used_width: f64,
    /// X offset of this column relative to the table grid content box origin.
    pub x_offset: f64,
    pub collapsed: bool,
}

/// Resolved row track metrics produced by `TableLayoutEngine`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRowTrack {
    pub index: usize,
    pub row_group_index: usize,
    pub row_group_kind: TableRowGroupKind,
    pub specified_height: LengthPercentageAuto,
    pub min_height: f64,
    pub pre_collapse_height: f64,
    pub used_height: f64,
    /// Y offset of this row relative to the table grid content box origin.
    pub y_offset: f64,
    /// Synthesized row baseline relative to the top of this row (`0.0` if no baseline cells).
    pub row_baseline: f64,
    pub collapsed: bool,
}

/// Final resolved geometry for a single table cell.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTableCell {
    pub cell_id: u64,
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub row_group_index: usize,
    /// Cell border-box rectangle in table-wrapper coordinates.
    pub border_rect: GeoRect,
    /// Cell content-box rectangle in table-wrapper coordinates.
    pub content_rect: GeoRect,
    /// Vertical offset applied inside `content_rect` for `vertical-align` (`top|middle|bottom|baseline`).
    pub content_y_align_offset: f64,
    /// Resolved first-line baseline offset from `border_rect.y`.
    pub baseline_offset: f64,
    pub vertical_align: TableVerticalAlign,
    pub is_hidden_empty: bool,
    pub is_collapsed: bool,
    pub is_anonymous: bool,
}

/// Final resolved geometry for a table `<caption>`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCaption {
    pub caption_id: u64,
    pub side: CaptionSide,
    pub border_rect: GeoRect,
    pub content_rect: GeoRect,
}

/// Complete output of `TableLayoutEngine::layout`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTableGrid {
    pub table_id: u64,
    pub mode: TableMode,
    pub border_model: BorderModel,
    pub writing_direction: WritingDirection,
    pub row_count: usize,
    pub col_count: usize,
    /// Overall wrapper bounding box (includes top/bottom captions and table border box).
    pub wrapper_rect: GeoRect,
    /// Table grid border-box rectangle inside the wrapper.
    pub table_border_rect: GeoRect,
    /// Table grid inner area where rows/columns live (inside table border/padding).
    pub grid_content_rect: GeoRect,
    pub columns: Vec<TableColumnTrack>,
    pub rows: Vec<TableRowTrack>,
    pub cells: Vec<ResolvedTableCell>,
    pub captions: Vec<ResolvedCaption>,
    /// Computed intrinsic min-content width of the table (excluding captions).
    pub table_min_content_width: f64,
    /// Computed intrinsic max-content width of the table (excluding captions).
    pub table_max_content_width: f64,
    /// Table first baseline offset from `wrapper_rect.y`.
    pub first_baseline: f64,
    /// Table last baseline offset from `wrapper_rect.y`.
    pub last_baseline: f64,
}

impl ResolvedTableGrid {
    /// Looks up a resolved cell by its `cell_id`.
    pub fn cell_by_id(&self, id: u64) -> Option<&ResolvedTableCell> {
        self.cells.iter().find(|c| c.cell_id == id)
    }

    /// Returns `true` if no two visible (non-collapsed) resolved cells overlap.
    pub fn has_no_overlapping_cells(&self) -> bool {
        for i in 0..self.cells.len() {
            if self.cells[i].is_collapsed {
                continue;
            }
            for j in (i + 1)..self.cells.len() {
                if self.cells[j].is_collapsed {
                    continue;
                }
                if self.cells[i].border_rect.overlaps(self.cells[j].border_rect) {
                    return false;
                }
            }
        }
        true
    }
}

/// Configuration for `TableLayoutEngine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableLayoutConfig {
    pub max_rows: usize,
    pub max_cols: usize,
}

impl Default for TableLayoutConfig {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_TABLE_ROWS,
            max_cols: DEFAULT_MAX_TABLE_COLS,
        }
    }
}

/// CSS Tables Level 3 Auto & Fixed Layout Engine.
#[derive(Debug, Clone, Default)]
pub struct TableLayoutEngine {
    config: TableLayoutConfig,
}

impl TableLayoutEngine {
    /// Creates a new `TableLayoutEngine` with default safety limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new `TableLayoutEngine` with custom grid safety caps.
    pub const fn with_config(config: TableLayoutConfig) -> Self {
        Self { config }
    }

    /// Layouts a `TableSpec` inside `available_width` and optional `available_height`.
    pub fn layout(
        &self,
        spec: &TableSpec,
        available_width: f64,
        available_height: Option<f64>,
    ) -> Result<ResolvedTableGrid, TableLayoutError> {
        if !available_width.is_finite() || available_width < 0.0 {
            return Err(TableLayoutError::InvalidConstraint {
                field: "available_width",
                value: available_width,
            });
        }
        if let Some(ah) = available_height
            && (!ah.is_finite() || ah < 0.0)
        {
            return Err(TableLayoutError::InvalidConstraint {
                field: "available_height",
                value: ah,
            });
        }

        let grid = OccupancyGrid::build(spec, self.config.max_rows, self.config.max_cols)?;
        let col_count = grid.col_count;
        let row_count = grid.row_count;

        let h_spacing = match spec.border_model {
            BorderModel::Separate => sanitize_non_negative(spec.border_spacing.horizontal),
            BorderModel::Collapse => 0.0,
        };
        let v_spacing = match spec.border_model {
            BorderModel::Separate => sanitize_non_negative(spec.border_spacing.vertical),
            BorderModel::Collapse => 0.0,
        };

        let table_border = spec.border.non_negative();
        let table_padding = match spec.border_model {
            BorderModel::Separate => spec.padding.non_negative(),
            // CSS Tables 3 §3.1: table padding is ignored in border-collapse: collapse.
            BorderModel::Collapse => EdgeInsets::default(),
        };
        let table_h_chrome = table_border.horizontal() + table_padding.horizontal();
        let table_v_chrome = table_border.vertical() + table_padding.vertical();

        let total_h_spacing = if col_count > 0 {
            h_spacing * (col_count as f64 + 1.0)
        } else {
            h_spacing * 2.0
        };
        let total_v_spacing = if row_count > 0 {
            v_spacing * (row_count as f64 + 1.0)
        } else {
            v_spacing * 2.0
        };

        // Caption min-width floor (CSS Tables 3 §4.2: table width cannot shrink below caption min-width).
        let max_caption_min_w = spec
            .captions
            .iter()
            .map(TableCaptionSpec::outer_min_width)
            .fold(0.0_f64, f64::max);

        // Determine whether we can use the fixed table layout algorithm:
        // CSS Tables 3 §4.7: `table-layout: fixed` only activates if table `width` is not `auto`.
        let use_fixed_algorithm = spec.mode == TableMode::Fixed && !spec.width.is_auto();

        let mut columns = self.init_column_tracks(&grid);
        let (table_min_content_w, table_max_content_w, resolved_table_border_w) =
            if col_count == 0 {
                let specified_w = self.resolve_table_specified_width(
                    spec,
                    available_width,
                    table_h_chrome,
                );
                let base_w = specified_w
                    .unwrap_or(table_h_chrome + total_h_spacing)
                    .max(table_h_chrome + total_h_spacing)
                    .max(max_caption_min_w);
                (table_h_chrome + total_h_spacing, base_w, base_w)
            } else if use_fixed_algorithm {
                self.solve_columns_fixed(
                    spec,
                    &grid,
                    &mut columns,
                    available_width,
                    table_h_chrome,
                    h_spacing,
                    total_h_spacing,
                    max_caption_min_w,
                )
            } else {
                self.solve_columns_auto(
                    spec,
                    &grid,
                    &mut columns,
                    available_width,
                    table_h_chrome,
                    h_spacing,
                    total_h_spacing,
                    max_caption_min_w,
                )
            };

        // Apply `visibility: collapse` to columns after width resolution (CSS Tables 3 §3.5:
        // collapsed columns keep their pre-collapse sizing impact on other columns, then collapse to 0).
        let mut collapsed_col_reduction = 0.0;
        for col in &mut columns {
            col.pre_collapse_width = col.used_width;
            if col.collapsed {
                collapsed_col_reduction += col.used_width;
                if spec.border_model == BorderModel::Separate {
                    collapsed_col_reduction += h_spacing;
                }
                col.used_width = 0.0;
            }
        }

        let final_table_border_w = (resolved_table_border_w - collapsed_col_reduction)
            .max(table_h_chrome)
            .max(max_caption_min_w);

        // Assign column X offsets (in LTR or RTL order).
        self.assign_column_offsets(&mut columns, h_spacing, spec.writing_direction);

        // Pass 5 & 6: Compute cell reflow heights, row baselines, and distribute row heights.
        let mut rows = self.init_row_tracks(&grid);
        let cell_heights_and_baselines =
            self.compute_cell_reflow_metrics(spec, &grid, &columns, h_spacing);

        self.solve_row_heights(
            spec,
            &grid,
            &mut rows,
            &cell_heights_and_baselines,
            available_height,
            table_v_chrome,
            v_spacing,
            total_v_spacing,
        );

        // Apply `visibility: collapse` to rows after height calculation.
        for row in &mut rows {
            row.pre_collapse_height = row.used_height;
            if row.collapsed {
                row.used_height = 0.0;
            }
        }

        // Assign row Y offsets.
        let mut cursor_y = v_spacing;
        for row in &mut rows {
            row.y_offset = cursor_y;
            if !row.collapsed {
                cursor_y += row.used_height + v_spacing;
            }
        }
        let grid_inner_height = if row_count == 0 {
            total_v_spacing
        } else {
            cursor_y
        };
        let table_border_height = grid_inner_height + table_v_chrome;

        // Place top captions, table grid, and bottom captions.
        let wrapper_width = final_table_border_w;
        let mut wrapper_y = 0.0;
        let mut resolved_captions = Vec::with_capacity(spec.captions.len());

        for cap in spec.captions.iter().filter(|c| c.side == CaptionSide::Top) {
            let cap_w = (wrapper_width - cap.margin.horizontal()).max(cap.min_content_width);
            let cap_h = cap.border_box_height();
            let border_rect = GeoRect::new(cap.margin.left, wrapper_y + cap.margin.top, cap_w, cap_h);
            let content_rect = border_rect.inset(cap.border.combine(cap.padding));
            wrapper_y += cap.margin.top + cap_h + cap.margin.bottom;
            resolved_captions.push(ResolvedCaption {
                caption_id: cap.id,
                side: CaptionSide::Top,
                border_rect,
                content_rect,
            });
        }

        let table_border_rect = GeoRect::new(0.0, wrapper_y, final_table_border_w, table_border_height);
        let grid_content_rect = GeoRect::new(
            table_border_rect.x + table_border.left + table_padding.left,
            table_border_rect.y + table_border.top + table_padding.top,
            (final_table_border_w - table_h_chrome).max(0.0),
            grid_inner_height,
        );
        wrapper_y += table_border_height;

        for cap in spec.captions.iter().filter(|c| c.side == CaptionSide::Bottom) {
            let cap_w = (wrapper_width - cap.margin.horizontal()).max(cap.min_content_width);
            let cap_h = cap.border_box_height();
            let border_rect = GeoRect::new(cap.margin.left, wrapper_y + cap.margin.top, cap_w, cap_h);
            let content_rect = border_rect.inset(cap.border.combine(cap.padding));
            wrapper_y += cap.margin.top + cap_h + cap.margin.bottom;
            resolved_captions.push(ResolvedCaption {
                caption_id: cap.id,
                side: CaptionSide::Bottom,
                border_rect,
                content_rect,
            });
        }

        let wrapper_rect = GeoRect::new(0.0, 0.0, wrapper_width, wrapper_y);

        // Finalize cell geometry and vertical alignment offsets.
        let mut resolved_cells = Vec::with_capacity(grid.placed_cells.len());
        for (idx, placed) in grid.placed_cells.iter().enumerate() {
            let (cell_est_h, cell_base) = cell_heights_and_baselines[idx];

            let all_cols_collapsed = (placed.col..(placed.col + placed.colspan))
                .all(|c| columns[c].collapsed);
            let all_rows_collapsed = (placed.row..(placed.row + placed.rowspan))
                .all(|r| rows[r].collapsed);
            let is_collapsed = all_cols_collapsed || all_rows_collapsed;

            let (cell_x_local, cell_w) = if is_collapsed {
                (columns[placed.col].x_offset, 0.0)
            } else {
                let mut min_x = f64::INFINITY;
                let mut max_r = f64::NEG_INFINITY;
                for col in columns.iter().skip(placed.col).take(placed.colspan) {
                    if !col.collapsed {
                        min_x = min_x.min(col.x_offset);
                        max_r = max_r.max(col.x_offset + col.used_width);
                    }
                }
                if min_x.is_finite() && max_r.is_finite() {
                    (min_x, (max_r - min_x).max(0.0))
                } else {
                    (columns[placed.col].x_offset, 0.0)
                }
            };

            let (cell_y_local, cell_h) = if is_collapsed {
                (rows[placed.row].y_offset, 0.0)
            } else {
                let mut min_y = f64::INFINITY;
                let mut max_b = f64::NEG_INFINITY;
                for row in rows.iter().skip(placed.row).take(placed.rowspan) {
                    if !row.collapsed {
                        min_y = min_y.min(row.y_offset);
                        max_b = max_b.max(row.y_offset + row.used_height);
                    }
                }
                if min_y.is_finite() && max_b.is_finite() {
                    (min_y, (max_b - min_y).max(0.0))
                } else {
                    (rows[placed.row].y_offset, 0.0)
                }
            };

            let border_rect = GeoRect::new(
                grid_content_rect.x + cell_x_local,
                grid_content_rect.y + cell_y_local,
                cell_w,
                cell_h,
            );

            let effective_border = match spec.border_model {
                BorderModel::Separate => placed.spec.border,
                BorderModel::Collapse => EdgeInsets::new(
                    placed.spec.border.top * 0.5,
                    placed.spec.border.right * 0.5,
                    placed.spec.border.bottom * 0.5,
                    placed.spec.border.left * 0.5,
                ),
            };
            let cell_chrome = effective_border.combine(placed.spec.padding);
            let content_rect = border_rect.inset(cell_chrome);

            let content_natural_h = (cell_est_h - cell_chrome.vertical()).max(0.0);
            let extra_h = (content_rect.height - content_natural_h).max(0.0);
            let row_baseline = rows[placed.row].row_baseline;
            let content_y_align_offset = match placed.spec.vertical_align {
                TableVerticalAlign::Top => 0.0,
                TableVerticalAlign::Middle => extra_h * 0.5,
                TableVerticalAlign::Bottom => extra_h,
                TableVerticalAlign::Baseline
                | TableVerticalAlign::Sub
                | TableVerticalAlign::Super
                | TableVerticalAlign::TextTop
                | TableVerticalAlign::TextBottom => {
                    (row_baseline - cell_base).clamp(0.0, extra_h)
                }
            };

            let is_hidden_empty = spec.border_model == BorderModel::Separate
                && spec.empty_cells == EmptyCellsMode::Hide
                && placed.spec.is_empty;

            resolved_cells.push(ResolvedTableCell {
                cell_id: placed.spec.id,
                row: placed.row,
                col: placed.col,
                rowspan: placed.rowspan,
                colspan: placed.colspan,
                row_group_index: placed.row_group_index,
                border_rect,
                content_rect,
                content_y_align_offset,
                baseline_offset: cell_base + content_y_align_offset,
                vertical_align: placed.spec.vertical_align,
                is_hidden_empty,
                is_collapsed,
                is_anonymous: placed.spec.is_anonymous,
            });
        }

        // Compute table first and last baselines relative to wrapper_rect.y.
        let first_baseline = rows
            .iter()
            .find(|r| !r.collapsed)
            .map(|r| grid_content_rect.y + r.y_offset + r.row_baseline)
            .unwrap_or(table_border_rect.bottom());
        let last_baseline = rows
            .iter()
            .rev()
            .find(|r| !r.collapsed)
            .map(|r| grid_content_rect.y + r.y_offset + r.row_baseline)
            .unwrap_or(table_border_rect.bottom());

        Ok(ResolvedTableGrid {
            table_id: spec.id,
            mode: spec.mode,
            border_model: spec.border_model,
            writing_direction: spec.writing_direction,
            row_count,
            col_count,
            wrapper_rect,
            table_border_rect,
            grid_content_rect,
            columns,
            rows,
            cells: resolved_cells,
            captions: resolved_captions,
            table_min_content_width: table_min_content_w,
            table_max_content_width: table_max_content_w,
            first_baseline,
            last_baseline,
        })
    }

    fn init_column_tracks(&self, grid: &OccupancyGrid) -> Vec<TableColumnTrack> {
        grid.cols
            .iter()
            .map(|col| TableColumnTrack {
                index: col.col_index,
                col_group_index: col.col_group_index,
                specified_width: col.width,
                min_content_width: 0.0,
                max_content_width: 0.0,
                percent_width: col.width.percent_value(),
                is_constrained: col.width.is_definite_px(),
                pre_collapse_width: 0.0,
                used_width: 0.0,
                x_offset: 0.0,
                collapsed: col.collapsed,
            })
            .collect()
    }

    fn init_row_tracks(&self, grid: &OccupancyGrid) -> Vec<TableRowTrack> {
        grid.rows
            .iter()
            .map(|row| TableRowTrack {
                index: row.row_index,
                row_group_index: row.row_group_index,
                row_group_kind: row.row_group_kind,
                specified_height: row.height,
                min_height: 0.0,
                pre_collapse_height: 0.0,
                used_height: 0.0,
                y_offset: 0.0,
                row_baseline: 0.0,
                collapsed: row.collapsed,
            })
            .collect()
    }

    fn resolve_table_specified_width(
        &self,
        spec: &TableSpec,
        available_width: f64,
        table_h_chrome: f64,
    ) -> Option<f64> {
        let raw = spec.width.resolve(Some(available_width))?;
        let border_w = match spec.box_sizing {
            BoxSizingMode::BorderBox => raw,
            BoxSizingMode::ContentBox => raw + table_h_chrome,
        };
        let mut clamped = border_w;
        if let Some(min_w) = spec.min_width.resolve(Some(available_width)) {
            let min_b = match spec.box_sizing {
                BoxSizingMode::BorderBox => min_w,
                BoxSizingMode::ContentBox => min_w + table_h_chrome,
            };
            clamped = clamped.max(min_b);
        }
        if let Some(max_w) = spec.max_width.resolve(Some(available_width)) {
            let max_b = match spec.box_sizing {
                BoxSizingMode::BorderBox => max_w,
                BoxSizingMode::ContentBox => max_w + table_h_chrome,
            };
            clamped = clamped.min(max_b);
        }
        Some(sanitize_non_negative(clamped))
    }

    /// CSS Tables Level 3 §4.7 `table-layout: fixed` column sizing fast path.
    #[allow(clippy::too_many_arguments)]
    fn solve_columns_fixed(
        &self,
        spec: &TableSpec,
        grid: &OccupancyGrid,
        columns: &mut [TableColumnTrack],
        available_width: f64,
        table_h_chrome: f64,
        h_spacing: f64,
        total_h_spacing: f64,
        max_caption_min_w: f64,
    ) -> (f64, f64, f64) {
        let col_count = columns.len();
        let specified_table_border_w = self
            .resolve_table_specified_width(spec, available_width, table_h_chrome)
            .unwrap_or(available_width)
            .max(table_h_chrome + total_h_spacing)
            .max(max_caption_min_w);

        let assignable_width = (specified_table_border_w - table_h_chrome - total_h_spacing).max(0.0);
        let mut col_definite: Vec<Option<f64>> = vec![None; col_count];

        // 1. `<col>` / `<colgroup>` explicit widths take priority.
        for (c, col) in columns.iter().enumerate() {
            if let Some(px) = col.specified_width.resolve(Some(assignable_width)) {
                col_definite[c] = Some(px);
            }
        }

        // 2. First row cells fill any columns not already sized by `<col>`.
        if grid.row_count > 0 {
            for cell in grid.placed_cells.iter().filter(|cell| cell.row == 0) {
                if let Some(cell_w) = cell.spec.width.resolve(Some(assignable_width)) {
                    let outer_w = match cell.spec.box_sizing {
                        BoxSizingMode::BorderBox => cell_w,
                        BoxSizingMode::ContentBox => {
                            cell_w + cell.spec.horizontal_chrome(spec.border_model)
                        }
                    };
                    let internal_gaps = h_spacing * (cell.colspan.saturating_sub(1) as f64);
                    let per_col = ((outer_w - internal_gaps).max(0.0)) / (cell.colspan as f64);
                    for slot in col_definite.iter_mut().skip(cell.col).take(cell.colspan) {
                        if slot.is_none() {
                            *slot = Some(per_col);
                        }
                    }
                }
            }
        }

        // 3. Distribute remaining width equally among auto columns.
        let definite_sum: f64 = col_definite.iter().flatten().sum();
        let auto_count = col_definite.iter().filter(|w| w.is_none()).count();

        if auto_count > 0 {
            let remaining = (assignable_width - definite_sum).max(0.0);
            let each_auto = remaining / (auto_count as f64);
            for (c, slot) in col_definite.iter().enumerate() {
                let w = slot.unwrap_or(each_auto);
                columns[c].used_width = w;
                columns[c].min_content_width = w;
                columns[c].max_content_width = w;
            }
        } else {
            // All columns had definite widths. If their sum < assignable_width, scale them up
            // proportionally to fill the table's specified width (CSS Tables 3 §4.7).
            if definite_sum < assignable_width - GRID_TABLES_EPSILON && definite_sum > GRID_TABLES_EPSILON {
                let scale = assignable_width / definite_sum;
                for (c, slot) in col_definite.iter().enumerate() {
                    let w = slot.unwrap_or(0.0) * scale;
                    columns[c].used_width = w;
                    columns[c].min_content_width = w;
                    columns[c].max_content_width = w;
                }
            } else if definite_sum <= GRID_TABLES_EPSILON && assignable_width > 0.0 {
                let each = assignable_width / (col_count as f64);
                for col in columns.iter_mut() {
                    col.used_width = each;
                    col.min_content_width = each;
                    col.max_content_width = each;
                }
            } else {
                for (c, slot) in col_definite.iter().enumerate() {
                    let w = slot.unwrap_or(0.0);
                    columns[c].used_width = w;
                    columns[c].min_content_width = w;
                    columns[c].max_content_width = w;
                }
            }
        }

        let used_sum: f64 = columns.iter().map(|c| c.used_width).sum();
        let final_border_w = (used_sum + total_h_spacing + table_h_chrome).max(specified_table_border_w);
        (final_border_w, final_border_w, final_border_w)
    }

    /// CSS Tables Level 3 §4.4–4.6 `table-layout: auto` multi-pass column sizing & span distribution.
    #[allow(clippy::too_many_arguments)]
    fn solve_columns_auto(
        &self,
        spec: &TableSpec,
        grid: &OccupancyGrid,
        columns: &mut [TableColumnTrack],
        available_width: f64,
        table_h_chrome: f64,
        h_spacing: f64,
        total_h_spacing: f64,
        max_caption_min_w: f64,
    ) -> (f64, f64, f64) {
        let col_count = columns.len();

        // Pass 1a: Seed columns from `<col>` / `<colgroup>` definite lengths.
        for (c, col_info) in grid.cols.iter().enumerate() {
            if let LengthPercentageAuto::Px(w) = col_info.width {
                let w = sanitize_non_negative(w);
                columns[c].max_content_width = columns[c].max_content_width.max(w);
                columns[c].is_constrained = true;
            }
            if let LengthPercentageAuto::Px(min_w) = col_info.min_width {
                let min_w = sanitize_non_negative(min_w);
                columns[c].min_content_width = columns[c].min_content_width.max(min_w);
                columns[c].max_content_width = columns[c].max_content_width.max(min_w);
            }
            if let Some(pct) = col_info.width.percent_value() {
                columns[c].percent_width = Some(
                    columns[c].percent_width.map_or(pct, |prev| prev.max(pct)),
                );
            }
        }

        // Pass 1b: Non-spanning cells (`colspan == 1`) establish base min/max/percent constraints.
        for cell in grid.placed_cells.iter().filter(|cell| cell.colspan == 1) {
            let c = cell.col;
            let outer_min = cell.spec.outer_min_content_width(spec.border_model);
            let outer_max = cell.spec.outer_max_content_width(spec.border_model);

            columns[c].min_content_width = columns[c].min_content_width.max(outer_min);
            columns[c].max_content_width = columns[c]
                .max_content_width
                .max(outer_max)
                .max(columns[c].min_content_width);

            if cell.spec.width.is_definite_px() {
                columns[c].is_constrained = true;
            }
            if let Some(pct) = cell.spec.width.percent_value() {
                columns[c].percent_width = Some(
                    columns[c].percent_width.map_or(pct, |prev| prev.max(pct)),
                );
            }
        }

        // Pass 2: Spanning cells (`colspan > 1`) sorted by `(colspan ASC, origin_col ASC)`.
        let mut spanning_indices: Vec<usize> = grid
            .placed_cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.colspan > 1)
            .map(|(idx, _)| idx)
            .collect();
        spanning_indices.sort_by_key(|&idx| {
            let cell = &grid.placed_cells[idx];
            (cell.colspan, cell.col, cell.row)
        });

        for idx in spanning_indices {
            let cell = &grid.placed_cells[idx];
            let range = cell.col..(cell.col + cell.colspan);
            let internal_gaps = h_spacing * ((cell.colspan - 1) as f64);

            let cell_min = (cell.spec.outer_min_content_width(spec.border_model) - internal_gaps)
                .max(0.0);
            let cell_max = (cell.spec.outer_max_content_width(spec.border_model) - internal_gaps)
                .max(cell_min);

            // 2a. Distribute excess min-content width across spanned columns.
            let current_min_sum: f64 = columns[range.clone()]
                .iter()
                .map(|c| c.min_content_width)
                .sum();
            if cell_min > current_min_sum + GRID_TABLES_EPSILON {
                let excess = cell_min - current_min_sum;
                Self::distribute_span_excess_min(&mut columns[range.clone()], excess);
            }

            // 2b. Distribute excess max-content width across spanned columns.
            let current_max_sum: f64 = columns[range.clone()]
                .iter()
                .map(|c| c.max_content_width)
                .sum();
            if cell_max > current_max_sum + GRID_TABLES_EPSILON {
                let excess = cell_max - current_max_sum;
                Self::distribute_span_excess_max(&mut columns[range.clone()], excess);
            }

            // 2c. Distribute spanning percentage width to non-percentage columns in the span.
            if let Some(cell_pct) = cell.spec.width.percent_value() {
                let existing_pct_sum: f64 = columns[range.clone()]
                    .iter()
                    .filter_map(|c| c.percent_width)
                    .sum();
                if cell_pct > existing_pct_sum + GRID_TABLES_EPSILON {
                    let remaining_pct = cell_pct - existing_pct_sum;
                    let non_pct_cols: Vec<usize> = (0..cell.colspan)
                        .filter(|&offset| columns[cell.col + offset].percent_width.is_none())
                        .collect();
                    if !non_pct_cols.is_empty() {
                        let weight_sum: f64 = non_pct_cols
                            .iter()
                            .map(|&off| columns[cell.col + off].max_content_width)
                            .sum();
                        for &off in &non_pct_cols {
                            let share = if weight_sum > GRID_TABLES_EPSILON {
                                remaining_pct
                                    * (columns[cell.col + off].max_content_width / weight_sum)
                            } else {
                                remaining_pct / (non_pct_cols.len() as f64)
                            };
                            columns[cell.col + off].percent_width = Some(share);
                        }
                    }
                }
            }
        }

        // Normalize total percentage widths across all columns so sum <= 100% (CSS Tables 3 §4.5).
        let mut pct_accum = 0.0_f64;
        for col in columns.iter_mut() {
            if let Some(p) = col.percent_width {
                let allowed = (100.0 - pct_accum).max(0.0);
                let capped = p.min(allowed);
                col.percent_width = if capped > GRID_TABLES_EPSILON {
                    Some(capped)
                } else {
                    None
                };
                pct_accum += capped;
            }
        }

        // Compute table intrinsic min-content and max-content widths.
        let sum_min: f64 = columns.iter().map(|c| c.min_content_width).sum();
        let sum_max: f64 = columns.iter().map(|c| c.max_content_width).sum();

        // CSS Tables 3 §4.5: Percentage columns can inflate intrinsic max-content width
        // when `col_min / (pct / 100)` implies a larger table width.
        let mut pct_implied_max = sum_max;
        let mut non_pct_max = 0.0;
        let mut total_pct = 0.0;
        for col in columns.iter() {
            if let Some(p) = col.percent_width {
                total_pct += p;
                if p > GRID_TABLES_EPSILON {
                    pct_implied_max = pct_implied_max.max(col.min_content_width / (p / 100.0));
                }
            } else {
                non_pct_max += col.max_content_width;
            }
        }
        if total_pct > GRID_TABLES_EPSILON && total_pct < 100.0 - GRID_TABLES_EPSILON {
            let rem_frac = (100.0 - total_pct) / 100.0;
            pct_implied_max = pct_implied_max.max(non_pct_max / rem_frac);
        }

        let table_min_border_w = (sum_min + total_h_spacing + table_h_chrome).max(max_caption_min_w);
        let table_max_border_w =
            (pct_implied_max + total_h_spacing + table_h_chrome).max(table_min_border_w);

        // Pass 3: Resolve target table border-box width.
        let specified_w = self.resolve_table_specified_width(spec, available_width, table_h_chrome);
        let target_table_border_w = match specified_w {
            Some(w) => w.max(table_min_border_w),
            None => {
                // Shrink-to-fit: clamp max_content between min_content and available_width.
                table_max_border_w
                    .min(available_width.max(table_min_border_w))
                    .max(table_min_border_w)
            }
        };

        let assignable_w = (target_table_border_w - table_h_chrome - total_h_spacing).max(0.0);

        // Pass 4: Distribute `assignable_w` across columns according to CSS Tables 3 §4.6.
        Self::distribute_table_width_to_columns(columns, assignable_w, col_count);

        let actual_col_sum: f64 = columns.iter().map(|c| c.used_width).sum();
        let final_border_w = (actual_col_sum + total_h_spacing + table_h_chrome)
            .max(target_table_border_w);

        (table_min_border_w, table_max_border_w, final_border_w)
    }

    /// Distributes spanning cell min-content excess across spanned columns.
    ///
    /// Priority: first grow columns up to their `max_content_width`, then distribute remaining
    /// excess preferentially to unconstrained auto columns, then constrained columns, then all.
    fn distribute_span_excess_min(slice: &mut [TableColumnTrack], mut excess: f64) {
        if slice.is_empty() || excess <= GRID_TABLES_EPSILON {
            return;
        }
        // Step 1: Absorb into (max_content - min_content) slack where available.
        let total_slack: f64 = slice
            .iter()
            .map(|c| (c.max_content_width - c.min_content_width).max(0.0))
            .sum();
        if total_slack > GRID_TABLES_EPSILON {
            let absorb = excess.min(total_slack);
            for col in slice.iter_mut() {
                let slack = (col.max_content_width - col.min_content_width).max(0.0);
                col.min_content_width += absorb * (slack / total_slack);
            }
            excess -= absorb;
        }
        if excess <= GRID_TABLES_EPSILON {
            return;
        }

        // Step 2: Distribute remaining excess to unconstrained non-percentage columns if any,
        // else all non-percentage columns, else all columns.
        let targets: Vec<usize> = {
            let unconstrained: Vec<usize> = slice
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.is_constrained && c.percent_width.is_none())
                .map(|(i, _)| i)
                .collect();
            if !unconstrained.is_empty() {
                unconstrained
            } else {
                let non_pct: Vec<usize> = slice
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.percent_width.is_none())
                    .map(|(i, _)| i)
                    .collect();
                if !non_pct.is_empty() {
                    non_pct
                } else {
                    (0..slice.len()).collect()
                }
            }
        };

        let weight_sum: f64 = targets.iter().map(|&i| slice[i].min_content_width).sum();
        for &i in &targets {
            let delta = if weight_sum > GRID_TABLES_EPSILON {
                excess * (slice[i].min_content_width / weight_sum)
            } else {
                excess / (targets.len() as f64)
            };
            slice[i].min_content_width += delta;
            slice[i].max_content_width = slice[i].max_content_width.max(slice[i].min_content_width);
        }
    }

    /// Distributes spanning cell max-content excess across spanned columns.
    fn distribute_span_excess_max(slice: &mut [TableColumnTrack], excess: f64) {
        if slice.is_empty() || excess <= GRID_TABLES_EPSILON {
            return;
        }
        let targets: Vec<usize> = {
            let unconstrained: Vec<usize> = slice
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.is_constrained && c.percent_width.is_none())
                .map(|(i, _)| i)
                .collect();
            if !unconstrained.is_empty() {
                unconstrained
            } else {
                (0..slice.len()).collect()
            }
        };
        let weight_sum: f64 = targets.iter().map(|&i| slice[i].max_content_width).sum();
        for &i in &targets {
            let delta = if weight_sum > GRID_TABLES_EPSILON {
                excess * (slice[i].max_content_width / weight_sum)
            } else {
                excess / (targets.len() as f64)
            };
            slice[i].max_content_width += delta;
        }
    }

    /// CSS Tables Level 3 §4.6 column width distribution from `min_content` to `assignable_w`.
    fn distribute_table_width_to_columns(
        columns: &mut [TableColumnTrack],
        assignable_w: f64,
        col_count: usize,
    ) {
        if col_count == 0 {
            return;
        }
        // Start every column at its min-content width.
        for col in columns.iter_mut() {
            col.used_width = col.min_content_width;
        }
        let sum_min: f64 = columns.iter().map(|c| c.used_width).sum();
        let mut remaining = (assignable_w - sum_min).max(0.0);
        if remaining <= GRID_TABLES_EPSILON {
            return;
        }

        // Phase A: Satisfy percentage columns toward `assignable_w * pct / 100`.
        let pct_desired_extra: Vec<f64> = columns
            .iter()
            .map(|c| {
                c.percent_width.map_or(0.0, |p| {
                    let target = assignable_w * (p / 100.0);
                    (target - c.used_width).max(0.0)
                })
            })
            .collect();
        let total_pct_extra: f64 = pct_desired_extra.iter().sum();
        if total_pct_extra > GRID_TABLES_EPSILON && remaining > GRID_TABLES_EPSILON {
            let grant = remaining.min(total_pct_extra);
            for (c, &want) in pct_desired_extra.iter().enumerate() {
                if want > 0.0 {
                    columns[c].used_width += grant * (want / total_pct_extra);
                }
            }
            remaining -= grant;
        }
        if remaining <= GRID_TABLES_EPSILON {
            return;
        }

        // Phase B: Grow non-percentage constrained columns up to their `max_content_width`.
        Self::grow_column_subset_to_max(
            columns,
            &mut remaining,
            |c| c.percent_width.is_none() && c.is_constrained,
        );
        if remaining <= GRID_TABLES_EPSILON {
            return;
        }

        // Phase C: Grow unconstrained non-percentage columns up to their `max_content_width`.
        Self::grow_column_subset_to_max(
            columns,
            &mut remaining,
            |c| c.percent_width.is_none() && !c.is_constrained,
        );
        if remaining <= GRID_TABLES_EPSILON {
            return;
        }

        // Phase D: Extra width beyond all `max_content_width`!
        // Priority: unconstrained non-percentage -> constrained non-percentage -> percentage -> all.
        let extra_targets: Vec<usize> = {
            let tier1: Vec<usize> = columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.percent_width.is_none() && !c.is_constrained)
                .map(|(i, _)| i)
                .collect();
            if !tier1.is_empty() {
                tier1
            } else {
                let tier2: Vec<usize> = columns
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.percent_width.is_none())
                    .map(|(i, _)| i)
                    .collect();
                if !tier2.is_empty() {
                    tier2
                } else {
                    (0..col_count).collect()
                }
            }
        };

        let weight_sum: f64 = extra_targets
            .iter()
            .map(|&i| columns[i].max_content_width.max(columns[i].used_width))
            .sum();
        for &i in &extra_targets {
            let w = columns[i].max_content_width.max(columns[i].used_width);
            let add = if weight_sum > GRID_TABLES_EPSILON {
                remaining * (w / weight_sum)
            } else {
                remaining / (extra_targets.len() as f64)
            };
            columns[i].used_width += add;
        }
    }

    fn grow_column_subset_to_max<F>(
        columns: &mut [TableColumnTrack],
        remaining: &mut f64,
        predicate: F,
    ) where
        F: Fn(&TableColumnTrack) -> bool,
    {
        if *remaining <= GRID_TABLES_EPSILON {
            return;
        }
        let needs: Vec<f64> = columns
            .iter()
            .map(|c| {
                if predicate(c) {
                    (c.max_content_width - c.used_width).max(0.0)
                } else {
                    0.0
                }
            })
            .collect();
        let total_need: f64 = needs.iter().sum();
        if total_need > GRID_TABLES_EPSILON {
            let grant = (*remaining).min(total_need);
            for (c, &need) in needs.iter().enumerate() {
                if need > 0.0 {
                    columns[c].used_width += grant * (need / total_need);
                }
            }
            *remaining -= grant;
        }
    }

    fn assign_column_offsets(
        &self,
        columns: &mut [TableColumnTrack],
        h_spacing: f64,
        direction: WritingDirection,
    ) {
        let mut cursor_x = h_spacing;
        match direction {
            WritingDirection::Ltr => {
                for col in columns.iter_mut() {
                    col.x_offset = cursor_x;
                    if !col.collapsed {
                        cursor_x += col.used_width + h_spacing;
                    }
                }
            }
            WritingDirection::Rtl => {
                for col in columns.iter_mut().rev() {
                    col.x_offset = cursor_x;
                    if !col.collapsed {
                        cursor_x += col.used_width + h_spacing;
                    }
                }
            }
        }
    }

    /// Computes `(estimated_outer_height, baseline_from_border_top)` for every placed cell.
    fn compute_cell_reflow_metrics(
        &self,
        spec: &TableSpec,
        grid: &OccupancyGrid,
        columns: &[TableColumnTrack],
        h_spacing: f64,
    ) -> Vec<(f64, f64)> {
        let mut result = Vec::with_capacity(grid.placed_cells.len());
        for placed in &grid.placed_cells {
            let spanned_w: f64 = (placed.col..(placed.col + placed.colspan))
                .map(|c| columns[c].pre_collapse_width)
                .sum::<f64>()
                + h_spacing * (placed.colspan.saturating_sub(1) as f64);

            let est_h = placed.spec.estimate_outer_height(spanned_w, spec.border_model);
            let border_top = match spec.border_model {
                BorderModel::Separate => placed.spec.border.top,
                BorderModel::Collapse => placed.spec.border.top * 0.5,
            };
            let baseline = match placed.spec.first_baseline {
                Some(b) => border_top + placed.spec.padding.top + b,
                None => {
                    // CSS Tables 3 §4.10: if cell has no line boxes, baseline is bottom of content box.
                    let border_bot = match spec.border_model {
                        BorderModel::Separate => placed.spec.border.bottom,
                        BorderModel::Collapse => placed.spec.border.bottom * 0.5,
                    };
                    (est_h - border_bot - placed.spec.padding.bottom).max(border_top + placed.spec.padding.top)
                }
            };
            result.push((est_h, baseline));
        }
        result
    }

    /// Distributes row heights (non-spanning -> baseline alignment -> rowspan -> table height excess).
    #[allow(clippy::too_many_arguments)]
    fn solve_row_heights(
        &self,
        spec: &TableSpec,
        grid: &OccupancyGrid,
        rows: &mut [TableRowTrack],
        cell_metrics: &[(f64, f64)],
        available_height: Option<f64>,
        table_v_chrome: f64,
        v_spacing: f64,
        total_v_spacing: f64,
    ) {
        if rows.is_empty() {
            return;
        }

        // Seed from explicit `<tr height>` / `min-height`.
        for (r, row_info) in grid.rows.iter().enumerate() {
            if let LengthPercentageAuto::Px(h) = row_info.height {
                rows[r].min_height = rows[r].min_height.max(sanitize_non_negative(h));
            }
            if let LengthPercentageAuto::Px(mh) = row_info.min_height {
                rows[r].min_height = rows[r].min_height.max(sanitize_non_negative(mh));
            }
        }

        // Compute row baselines across `vertical-align: baseline` cells starting in each row.
        let mut max_ascent = vec![0.0_f64; rows.len()];
        let mut max_descent = vec![0.0_f64; rows.len()];

        for (idx, placed) in grid.placed_cells.iter().enumerate() {
            let (cell_h, cell_base) = cell_metrics[idx];
            if placed.spec.vertical_align == TableVerticalAlign::Baseline {
                let r = placed.row;
                max_ascent[r] = max_ascent[r].max(cell_base);
                if placed.rowspan == 1 {
                    let descent = (cell_h - cell_base).max(0.0);
                    max_descent[r] = max_descent[r].max(descent);
                }
            }
            if placed.rowspan == 1 {
                rows[placed.row].min_height = rows[placed.row].min_height.max(cell_h);
            }
        }

        for r in 0..rows.len() {
            rows[r].row_baseline = max_ascent[r];
            let baseline_total = max_ascent[r] + max_descent[r];
            rows[r].min_height = rows[r].min_height.max(baseline_total);
            rows[r].used_height = rows[r].min_height;
        }

        // Distribute `rowspan > 1` cells sorted by `(rowspan ASC, origin_row ASC)`.
        let mut rowspan_indices: Vec<usize> = grid
            .placed_cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.rowspan > 1)
            .map(|(i, _)| i)
            .collect();
        rowspan_indices.sort_by_key(|&i| (grid.placed_cells[i].rowspan, grid.placed_cells[i].row));

        for idx in rowspan_indices {
            let placed = &grid.placed_cells[idx];
            let (cell_h, _) = cell_metrics[idx];
            let internal_gaps = v_spacing * ((placed.rowspan - 1) as f64);
            let needed = (cell_h - internal_gaps).max(0.0);
            let range = placed.row..(placed.row + placed.rowspan);
            let current_sum: f64 = rows[range.clone()].iter().map(|r| r.used_height).sum();
            if needed > current_sum + GRID_TABLES_EPSILON {
                let excess = needed - current_sum;
                let auto_rows: Vec<usize> = range
                    .clone()
                    .filter(|&r| rows[r].specified_height.is_auto())
                    .collect();
                let targets: Vec<usize> = if !auto_rows.is_empty() {
                    auto_rows
                } else {
                    range.collect()
                };
                let weight_sum: f64 = targets.iter().map(|&r| rows[r].used_height).sum();
                for &r in &targets {
                    let add = if weight_sum > GRID_TABLES_EPSILON {
                        excess * (rows[r].used_height / weight_sum)
                    } else {
                        excess / (targets.len() as f64)
                    };
                    rows[r].used_height += add;
                }
            }
        }

        // Distribute extra table `height` / `min-height` if larger than summed rows.
        let resolved_table_h = spec
            .height
            .resolve(available_height)
            .or_else(|| spec.min_height.resolve(available_height));
        if let Some(raw_h) = resolved_table_h {
            let target_border_h = match spec.box_sizing {
                BoxSizingMode::BorderBox => raw_h,
                BoxSizingMode::ContentBox => raw_h + table_v_chrome,
            };
            let assignable_h = (target_border_h - table_v_chrome - total_v_spacing).max(0.0);
            let current_sum: f64 = rows.iter().map(|r| r.used_height).sum();
            if assignable_h > current_sum + GRID_TABLES_EPSILON {
                let excess = assignable_h - current_sum;
                let targets: Vec<usize> = {
                    let auto_rows: Vec<usize> = (0..rows.len())
                        .filter(|&r| rows[r].specified_height.is_auto())
                        .collect();
                    if !auto_rows.is_empty() {
                        auto_rows
                    } else {
                        (0..rows.len()).collect()
                    }
                };
                let weight_sum: f64 = targets.iter().map(|&r| rows[r].used_height).sum();
                for &r in &targets {
                    let add = if weight_sum > GRID_TABLES_EPSILON {
                        excess * (rows[r].used_height / weight_sum)
                    } else {
                        excess / (targets.len() as f64)
                    };
                    rows[r].used_height += add;
                }
            }
        }
    }
}

// ============================================================================
// Section 3: CSS 2.2 `border-collapse` Conflict Resolution Matrix & Miter Geometry
// ============================================================================

/// CSS 2.2 §17.6.2.1 border style rank for collapsed border conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderStyleRank {
    /// Suppresses all conflicting borders on the same edge (`border-style: hidden`).
    Hidden,
    Double,
    Solid,
    Dashed,
    Dotted,
    Ridge,
    Outset,
    Groove,
    Inset,
    #[default]
    None,
}

impl BorderStyleRank {
    /// Returns the numeric style priority per CSS 2.2 §17.6.2.1:
    /// `double (8) > solid (7) > dashed (6) > dotted (5) > ridge (4) > outset (3) > groove (2) > inset (1) > none (0)`.
    ///
    /// Note: `Hidden` is handled as a hard suppressor before width/style comparison.
    #[inline]
    pub const fn precedence_rank(self) -> u8 {
        match self {
            Self::Hidden => 255,
            Self::Double => 8,
            Self::Solid => 7,
            Self::Dashed => 6,
            Self::Dotted => 5,
            Self::Ridge => 4,
            Self::Outset => 3,
            Self::Groove => 2,
            Self::Inset => 1,
            Self::None => 0,
        }
    }

    /// Returns `true` if this style produces a visible border when width > 0.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::None | Self::Hidden)
    }
}

/// CSS 2.2 §17.6.2.1 table element origin precedence for collapsed borders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderOrigin {
    #[default]
    Cell,
    Row,
    RowGroup,
    Column,
    ColumnGroup,
    Table,
}

impl BorderOrigin {
    /// Numeric origin priority per CSS 2.2 §17.6.2.1:
    /// `cell (6) > row (5) > rowgroup (4) > col (3) > colgroup (2) > table (1)`.
    #[inline]
    pub const fn precedence_rank(self) -> u8 {
        match self {
            Self::Cell => 6,
            Self::Row => 5,
            Self::RowGroup => 4,
            Self::Column => 3,
            Self::ColumnGroup => 2,
            Self::Table => 1,
        }
    }
}

/// A single candidate border edge participating in CSS 2.2 `border-collapse` conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderEdge {
    pub width: f64,
    pub style: BorderStyleRank,
    pub color: BorderColor,
    pub origin: BorderOrigin,
    pub source_row: usize,
    pub source_col: usize,
    pub source_order: u64,
}

impl Default for BorderEdge {
    fn default() -> Self {
        Self {
            width: 0.0,
            style: BorderStyleRank::None,
            color: BorderColor::TRANSPARENT,
            origin: BorderOrigin::Table,
            source_row: 0,
            source_col: 0,
            source_order: 0,
        }
    }
}

impl BorderEdge {
    /// Creates a visible candidate border edge.
    pub fn new(
        width: f64,
        style: BorderStyleRank,
        color: BorderColor,
        origin: BorderOrigin,
    ) -> Self {
        let effective_w = if style.is_visible() {
            sanitize_non_negative(width)
        } else {
            0.0
        };
        Self {
            width: effective_w,
            style,
            color,
            origin,
            source_row: 0,
            source_col: 0,
            source_order: 0,
        }
    }

    /// Attaches source grid coordinates and document order for tie-breaking.
    #[inline]
    pub const fn with_source(mut self, row: usize, col: usize, order: u64) -> Self {
        self.source_row = row;
        self.source_col = col;
        self.source_order = order;
        self
    }

    /// Effective width used in conflict comparisons (`0.0` for `None` or `Hidden`).
    #[inline]
    pub fn effective_width(&self) -> f64 {
        if self.style.is_visible() {
            sanitize_non_negative(self.width)
        } else {
            0.0
        }
    }
}

/// Four-sided border box specification for a table element (table, colgroup, col, rowgroup, row, or cell).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FourSideBorders {
    pub top: BorderEdge,
    pub right: BorderEdge,
    pub bottom: BorderEdge,
    pub left: BorderEdge,
}

impl FourSideBorders {
    /// Creates identical borders on all four sides.
    pub fn uniform(edge: BorderEdge) -> Self {
        Self {
            top: edge,
            right: edge,
            bottom: edge,
            left: edge,
        }
    }

    /// Creates explicit borders `(top, right, bottom, left)`.
    pub const fn new(top: BorderEdge, right: BorderEdge, bottom: BorderEdge, left: BorderEdge) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }
}

/// Reason explaining why a particular `BorderEdge` won conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderConflictReason {
    /// No candidates were present on this edge.
    NoCandidates,
    /// Only one candidate competed.
    SingleCandidate,
    /// `border-style: hidden` suppressed all borders on this edge.
    HiddenSuppressesAll,
    /// Wider border beat narrower border.
    WiderWins,
    /// Equal width: higher style rank (`double > solid > ... > inset`) won.
    StyleRankWins,
    /// Equal width and style: higher element origin (`cell > row > ... > table`) won.
    OriginRankWins,
    /// Equal width, style, and origin: top-left (LTR) / top-right (RTL) source order won.
    TopLeftSourceOrderWins,
}

/// A resolved border segment on the collapsed table grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedBorderSegment {
    pub winning_edge: BorderEdge,
    pub reason: BorderConflictReason,
    /// True if this segment lies strictly inside a `rowspan`/`colspan` cell and is suppressed.
    pub suppressed_by_span: bool,
    pub candidate_count: usize,
}

impl ResolvedBorderSegment {
    /// Returns the visual stroke width (`0.0` if hidden, none, or suppressed by span).
    #[inline]
    pub fn painted_width(&self) -> f64 {
        if self.suppressed_by_span {
            0.0
        } else {
            self.winning_edge.effective_width()
        }
    }
}

/// Visual corner join style computed at each grid vertex `(r, c)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerJoinStyle {
    /// No active borders meet at this vertex.
    None,
    /// Straight colinear continuation (e.g. only north+south or only east+west).
    Butt,
    /// Clean miter join where perpendicular borders meet with matching or smooth ratio.
    Miter,
    /// Asymmetric bevel join when perpendicular borders have sharply differing widths/styles.
    Bevel,
}

/// Corner miter geometry at a collapsed table grid vertex `(vertex_row, vertex_col)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerMiterGeometry {
    pub vertex_row: usize,
    pub vertex_col: usize,
    pub north_width: f64,
    pub south_width: f64,
    pub west_width: f64,
    pub east_width: f64,
    /// Half-width extensions from the vertex centerline in each cardinal direction.
    pub extent_up: f64,
    pub extent_down: f64,
    pub extent_left: f64,
    pub extent_right: f64,
    /// Miter bevel ratio `max(h, v) / min(h, v)` when perpendicular borders meet (`1.0` for symmetric).
    pub miter_ratio: f64,
    pub join_style: CornerJoinStyle,
    /// Four corner points of the vertex join quad relative to the vertex `(0, 0)` centerline:
    /// `[top_left, top_right, bottom_right, bottom_left]`.
    pub join_quad_offsets: [GeoPoint; 4],
}

/// Exact CSS 2.2 §17.6.2 half-border bleed extending outside the table's grid box on all 4 sides.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TableEdgeBleed {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
    /// Maximum outer border width on each side before halving.
    pub max_top_width: f64,
    pub max_right_width: f64,
    pub max_bottom_width: f64,
    pub max_left_width: f64,
}

impl TableEdgeBleed {
    /// Converts the outer bleed into `EdgeInsets`.
    #[inline]
    pub fn as_insets(self) -> EdgeInsets {
        EdgeInsets::new(self.top, self.right, self.bottom, self.left)
    }

    /// Computes exact inner/outer integer-friendly half split `(inner_half, outer_half)`
    /// for a border of width `w`: `inner_half + outer_half == w`.
    #[inline]
    pub fn split_half_border(width: f64) -> (f64, f64) {
        let w = sanitize_non_negative(width);
        let half = w * 0.5;
        // For odd integer widths, CSS 2.2 §17.6.2 puts the extra 0.5px pixel on the
        // outer/left/top side when snapping; in f64 layout we preserve exact `w / 2.0`.
        (half, w - half)
    }
}

/// Complete border inputs across all 6 CSS 2.2 element layers for a table.
#[derive(Debug, Clone, Default)]
pub struct TableBorderInputs {
    pub table_borders: FourSideBorders,
    pub col_group_borders: HashMap<usize, FourSideBorders>,
    pub col_borders: HashMap<usize, FourSideBorders>,
    pub row_group_borders: HashMap<usize, FourSideBorders>,
    pub row_borders: HashMap<usize, FourSideBorders>,
    /// Map from `placed_index` (in `OccupancyGrid::placed_cells`) to its 4-sided borders.
    pub cell_borders: HashMap<usize, FourSideBorders>,
}

/// A painted border segment ready for the rendering/display-list pipeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderPaintSegment {
    pub is_horizontal: bool,
    pub row: usize,
    pub col: usize,
    pub rect: GeoRect,
    pub style: BorderStyleRank,
    pub color: BorderColor,
}

/// Complete resolved collapsed border grid for a `row_count x col_count` table.
#[derive(Debug, Clone, PartialEq)]
pub struct CollapsedBorderGrid {
    pub row_count: usize,
    pub col_count: usize,
    pub writing_direction: WritingDirection,
    /// `(row_count + 1) * col_count` horizontal segments, indexed as `r * col_count + c`.
    pub horizontal_edges: Vec<ResolvedBorderSegment>,
    /// `row_count * (col_count + 1)` vertical segments, indexed as `r * (col_count + 1) + c`.
    pub vertical_edges: Vec<ResolvedBorderSegment>,
    /// `(row_count + 1) * (col_count + 1)` corner miter geometries.
    pub corners: Vec<CornerMiterGeometry>,
    pub edge_bleed: TableEdgeBleed,
}

impl CollapsedBorderGrid {
    /// Returns the resolved horizontal border segment at boundary row `r` (`0..=row_count`), column `c`.
    #[inline]
    pub fn horizontal_edge(&self, r: usize, c: usize) -> Option<&ResolvedBorderSegment> {
        if r <= self.row_count && c < self.col_count {
            Some(&self.horizontal_edges[r * self.col_count + c])
        } else {
            None
        }
    }

    /// Returns the resolved vertical border segment at row `r`, boundary column `c` (`0..=col_count`).
    #[inline]
    pub fn vertical_edge(&self, r: usize, c: usize) -> Option<&ResolvedBorderSegment> {
        if r < self.row_count && c <= self.col_count {
            Some(&self.vertical_edges[r * (self.col_count + 1) + c])
        } else {
            None
        }
    }

    /// Returns the corner miter geometry at vertex `(vr, vc)` (`0..=row_count`, `0..=col_count`).
    #[inline]
    pub fn corner(&self, vr: usize, vc: usize) -> Option<&CornerMiterGeometry> {
        if vr <= self.row_count && vc <= self.col_count {
            Some(&self.corners[vr * (self.col_count + 1) + vc])
        } else {
            None
        }
    }

    /// Computes the half-border insets occupied inside a cell spanning `(row..row+rowspan, col..col+colspan)`.
    pub fn cell_insets(
        &self,
        row: usize,
        col: usize,
        rowspan: usize,
        colspan: usize,
    ) -> EdgeInsets {
        let mut max_top: f64 = 0.0;
        let mut max_bottom: f64 = 0.0;
        let mut max_left: f64 = 0.0;
        let mut max_right: f64 = 0.0;

        for c in col..(col + colspan).min(self.col_count) {
            if let Some(seg) = self.horizontal_edge(row, c) {
                max_top = max_top.max(seg.painted_width() * 0.5);
            }
            if let Some(seg) = self.horizontal_edge(row + rowspan, c) {
                max_bottom = max_bottom.max(seg.painted_width() * 0.5);
            }
        }
        for r in row..(row + rowspan).min(self.row_count) {
            if let Some(seg) = self.vertical_edge(r, col) {
                max_left = max_left.max(seg.painted_width() * 0.5);
            }
            if let Some(seg) = self.vertical_edge(r, col + colspan) {
                max_right = max_right.max(seg.painted_width() * 0.5);
            }
        }

        EdgeInsets::new(max_top, max_right, max_bottom, max_left)
    }

    /// Generates paint-ready border rectangles aligned to resolved column and row tracks.
    pub fn build_paint_segments(&self, resolved: &ResolvedTableGrid) -> Vec<BorderPaintSegment> {
        let mut segments = Vec::new();
        if self.row_count == 0 || self.col_count == 0 {
            return segments;
        }
        let ox = resolved.grid_content_rect.x;
        let oy = resolved.grid_content_rect.y;

        // Horizontal boundaries `0..=row_count`.
        for r in 0..=self.row_count {
            let y_center = if r < resolved.rows.len() {
                oy + resolved.rows[r].y_offset
            } else {
                let last = &resolved.rows[resolved.rows.len() - 1];
                oy + last.y_offset + last.used_height
            };
            for c in 0..self.col_count {
                let seg = &self.horizontal_edges[r * self.col_count + c];
                let w = seg.painted_width();
                if w <= GRID_TABLES_EPSILON || c >= resolved.columns.len() {
                    continue;
                }
                let col_track = &resolved.columns[c];
                if col_track.collapsed {
                    continue;
                }
                let left_corner = self.corner(r, c);
                let right_corner = self.corner(r, c + 1);
                let ext_l = left_corner.map_or(0.0, |cn| cn.extent_left);
                let ext_r = right_corner.map_or(0.0, |cn| cn.extent_right);
                let x0 = ox + col_track.x_offset - ext_l;
                let span_w = col_track.used_width + ext_l + ext_r;
                segments.push(BorderPaintSegment {
                    is_horizontal: true,
                    row: r,
                    col: c,
                    rect: GeoRect::new(x0, y_center - w * 0.5, span_w, w),
                    style: seg.winning_edge.style,
                    color: seg.winning_edge.color,
                });
            }
        }

        // Vertical boundaries `0..=col_count`.
        for r in 0..self.row_count {
            if r >= resolved.rows.len() || resolved.rows[r].collapsed {
                continue;
            }
            let row_track = &resolved.rows[r];
            for c in 0..=self.col_count {
                let seg = &self.vertical_edges[r * (self.col_count + 1) + c];
                let w = seg.painted_width();
                if w <= GRID_TABLES_EPSILON {
                    continue;
                }
                let x_center = if c < resolved.columns.len() {
                    ox + resolved.columns[c].x_offset
                } else {
                    let last = &resolved.columns[resolved.columns.len() - 1];
                    ox + last.x_offset + last.used_width
                };
                let top_corner = self.corner(r, c);
                let bot_corner = self.corner(r + 1, c);
                let ext_t = top_corner.map_or(0.0, |cn| cn.extent_up);
                let ext_b = bot_corner.map_or(0.0, |cn| cn.extent_down);
                let y0 = oy + row_track.y_offset - ext_t;
                let span_h = row_track.used_height + ext_t + ext_b;
                segments.push(BorderPaintSegment {
                    is_horizontal: false,
                    row: r,
                    col: c,
                    rect: GeoRect::new(x_center - w * 0.5, y0, w, span_h),
                    style: seg.winning_edge.style,
                    color: seg.winning_edge.color,
                });
            }
        }

        segments
    }
}

/// CSS 2.2 §17.6.2.1 `border-collapse` conflict resolution engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct BorderCollapseResolver;

impl BorderCollapseResolver {
    /// Creates a new `BorderCollapseResolver`.
    pub const fn new() -> Self {
        Self
    }

    /// Resolves a pairwise conflict between two `BorderEdge`s per CSS 2.2 §17.6.2.1.
    ///
    /// Precedence order:
    /// 1. `BorderStyleRank::Hidden` beats all and suppresses the border.
    /// 2. Widest effective border wins (`None` has effective width 0).
    /// 3. Style rank: `double > solid > dashed > dotted > ridge > outset > groove > inset > none`.
    /// 4. Element origin: `cell > row > rowgroup > col > colgroup > table`.
    /// 5. Source position: top-most row, then left-most column (`Ltr`) or right-most column (`Rtl`),
    ///    then lowest `source_order`.
    pub fn resolve_pair(
        &self,
        a: BorderEdge,
        b: BorderEdge,
        direction: WritingDirection,
    ) -> (BorderEdge, BorderConflictReason) {
        // Rule 1: `hidden` suppresses everything.
        if a.style == BorderStyleRank::Hidden {
            return (
                BorderEdge {
                    width: 0.0,
                    style: BorderStyleRank::Hidden,
                    color: BorderColor::TRANSPARENT,
                    ..a
                },
                BorderConflictReason::HiddenSuppressesAll,
            );
        }
        if b.style == BorderStyleRank::Hidden {
            return (
                BorderEdge {
                    width: 0.0,
                    style: BorderStyleRank::Hidden,
                    color: BorderColor::TRANSPARENT,
                    ..b
                },
                BorderConflictReason::HiddenSuppressesAll,
            );
        }

        // Rule 2: Widest effective width wins (`none` is treated as width 0).
        let wa = a.effective_width();
        let wb = b.effective_width();
        if (wa - wb).abs() > GRID_TABLES_EPSILON {
            return if wa > wb {
                (a, BorderConflictReason::WiderWins)
            } else {
                (b, BorderConflictReason::WiderWins)
            };
        }

        // Rule 3: Style precedence.
        let sa = a.style.precedence_rank();
        let sb = b.style.precedence_rank();
        if sa != sb {
            return if sa > sb {
                (a, BorderConflictReason::StyleRankWins)
            } else {
                (b, BorderConflictReason::StyleRankWins)
            };
        }

        // Rule 4: Element origin precedence.
        let oa = a.origin.precedence_rank();
        let ob = b.origin.precedence_rank();
        if oa != ob {
            return if oa > ob {
                (a, BorderConflictReason::OriginRankWins)
            } else {
                (b, BorderConflictReason::OriginRankWins)
            };
        }

        // Rule 5: Top-left (LTR) or top-right (RTL) source position wins.
        if a.source_row != b.source_row {
            return if a.source_row < b.source_row {
                (a, BorderConflictReason::TopLeftSourceOrderWins)
            } else {
                (b, BorderConflictReason::TopLeftSourceOrderWins)
            };
        }
        if a.source_col != b.source_col {
            let a_wins = match direction {
                WritingDirection::Ltr => a.source_col < b.source_col,
                WritingDirection::Rtl => a.source_col > b.source_col,
            };
            return if a_wins {
                (a, BorderConflictReason::TopLeftSourceOrderWins)
            } else {
                (b, BorderConflictReason::TopLeftSourceOrderWins)
            };
        }
        if a.source_order <= b.source_order {
            (a, BorderConflictReason::TopLeftSourceOrderWins)
        } else {
            (b, BorderConflictReason::TopLeftSourceOrderWins)
        }
    }

    /// Resolves an arbitrary slice of candidate `BorderEdge`s on a single shared boundary.
    pub fn resolve_candidates(
        &self,
        candidates: &[BorderEdge],
        direction: WritingDirection,
    ) -> ResolvedBorderSegment {
        if candidates.is_empty() {
            return ResolvedBorderSegment {
                winning_edge: BorderEdge::default(),
                reason: BorderConflictReason::NoCandidates,
                suppressed_by_span: false,
                candidate_count: 0,
            };
        }
        if candidates.len() == 1 {
            let mut only = candidates[0];
            let reason = if only.style == BorderStyleRank::Hidden {
                only.width = 0.0;
                only.color = BorderColor::TRANSPARENT;
                BorderConflictReason::HiddenSuppressesAll
            } else {
                BorderConflictReason::SingleCandidate
            };
            return ResolvedBorderSegment {
                winning_edge: only,
                reason,
                suppressed_by_span: false,
                candidate_count: 1,
            };
        }

        let mut best = candidates[0];
        let mut last_reason = BorderConflictReason::SingleCandidate;
        for &cand in &candidates[1..] {
            let (winner, reason) = self.resolve_pair(best, cand, direction);
            best = winner;
            last_reason = reason;
            if best.style == BorderStyleRank::Hidden {
                break;
            }
        }

        ResolvedBorderSegment {
            winning_edge: best,
            reason: last_reason,
            suppressed_by_span: false,
            candidate_count: candidates.len(),
        }
    }

    /// Resolves the complete collapsed border matrix, corner miters, and table edge bleed
    /// for an `OccupancyGrid` and its 6-layer `TableBorderInputs`.
    pub fn resolve_grid(
        &self,
        grid: &OccupancyGrid,
        inputs: &TableBorderInputs,
        direction: WritingDirection,
    ) -> CollapsedBorderGrid {
        let rows = grid.row_count;
        let cols = grid.col_count;

        // Precompute row-group row spans `(start_row, end_row_exclusive)` and col-group spans.
        let mut rg_bounds: HashMap<usize, (usize, usize)> = HashMap::new();
        for r_info in &grid.rows {
            let entry = rg_bounds
                .entry(r_info.row_group_index)
                .or_insert((r_info.row_index, r_info.row_index + 1));
            entry.0 = entry.0.min(r_info.row_index);
            entry.1 = entry.1.max(r_info.row_index + 1);
        }

        let mut cg_bounds: HashMap<usize, (usize, usize)> = HashMap::new();
        for c_info in &grid.cols {
            if let Some(cg_idx) = c_info.col_group_index {
                let entry = cg_bounds
                    .entry(cg_idx)
                    .or_insert((c_info.col_index, c_info.col_index + 1));
                entry.0 = entry.0.min(c_info.col_index);
                entry.1 = entry.1.max(c_info.col_index + 1);
            }
        }

        // 1. Resolve horizontal edges `(rows + 1) x cols`.
        let mut horizontal_edges = Vec::with_capacity((rows + 1) * cols);
        let mut cands = Vec::with_capacity(8);
        for r in 0..=rows {
            for c in 0..cols {
                // Check if this horizontal segment is strictly internal to a rowspan cell.
                if r > 0
                    && r < rows
                    && let (Some(above), Some(below)) = (grid.slot_at(r - 1, c), grid.slot_at(r, c))
                    && above.placed_index == below.placed_index
                {
                    horizontal_edges.push(ResolvedBorderSegment {
                        winning_edge: BorderEdge::default(),
                        reason: BorderConflictReason::NoCandidates,
                        suppressed_by_span: true,
                        candidate_count: 0,
                    });
                    continue;
                }

                cands.clear();

                // Cell above (its bottom border) and cell below (its top border).
                if r > 0
                    && let Some(slot) = grid.slot_at(r - 1, c)
                    && let Some(cb) = inputs.cell_borders.get(&slot.placed_index)
                {
                    cands.push(
                        cb.bottom
                            .with_source(slot.origin_row, slot.origin_col, slot.placed_index as u64),
                    );
                }
                if r < rows
                    && let Some(slot) = grid.slot_at(r, c)
                    && let Some(cb) = inputs.cell_borders.get(&slot.placed_index)
                {
                    cands.push(
                        cb.top
                            .with_source(slot.origin_row, slot.origin_col, slot.placed_index as u64),
                    );
                }

                // Row above (bottom) and row below (top).
                if r > 0
                    && let Some(rb) = inputs.row_borders.get(&(r - 1))
                {
                    cands.push(rb.bottom.with_source(r - 1, c, (r - 1) as u64));
                }
                if r < rows
                    && let Some(rb) = inputs.row_borders.get(&r)
                {
                    cands.push(rb.top.with_source(r, c, r as u64));
                }

                // RowGroup boundaries.
                if r > 0 {
                    let rg_idx = grid.rows[r - 1].row_group_index;
                    if let Some(&(_, end_r)) = rg_bounds.get(&rg_idx)
                        && end_r == r
                        && let Some(rgb) = inputs.row_group_borders.get(&rg_idx)
                    {
                        cands.push(rgb.bottom.with_source(r - 1, c, rg_idx as u64));
                    }
                }
                if r < rows {
                    let rg_idx = grid.rows[r].row_group_index;
                    if let Some(&(start_r, _)) = rg_bounds.get(&rg_idx)
                        && start_r == r
                        && let Some(rgb) = inputs.row_group_borders.get(&rg_idx)
                    {
                        cands.push(rgb.top.with_source(r, c, rg_idx as u64));
                    }
                }

                // Column top/bottom borders (only at table outer top/bottom edges).
                if r == 0 {
                    if let Some(col_b) = inputs.col_borders.get(&c) {
                        cands.push(col_b.top.with_source(0, c, c as u64));
                    }
                    if let Some(cg_idx) = grid.cols[c].col_group_index
                        && let Some(cgb) = inputs.col_group_borders.get(&cg_idx)
                    {
                        cands.push(cgb.top.with_source(0, c, cg_idx as u64));
                    }
                    cands.push(inputs.table_borders.top.with_source(0, c, 0));
                }
                if r == rows {
                    if let Some(col_b) = inputs.col_borders.get(&c) {
                        cands.push(col_b.bottom.with_source(rows.saturating_sub(1), c, c as u64));
                    }
                    if let Some(cg_idx) = grid.cols[c].col_group_index
                        && let Some(cgb) = inputs.col_group_borders.get(&cg_idx)
                    {
                        cands.push(
                            cgb.bottom
                                .with_source(rows.saturating_sub(1), c, cg_idx as u64),
                        );
                    }
                    cands.push(
                        inputs
                            .table_borders
                            .bottom
                            .with_source(rows.saturating_sub(1), c, 0),
                    );
                }

                horizontal_edges.push(self.resolve_candidates(&cands, direction));
            }
        }

        // 2. Resolve vertical edges `rows x (cols + 1)`.
        let mut vertical_edges = Vec::with_capacity(rows * (cols + 1));
        for r in 0..rows {
            for c in 0..=cols {
                // Check if strictly internal to a colspan cell.
                if c > 0
                    && c < cols
                    && let (Some(left), Some(right)) = (grid.slot_at(r, c - 1), grid.slot_at(r, c))
                    && left.placed_index == right.placed_index
                {
                    vertical_edges.push(ResolvedBorderSegment {
                        winning_edge: BorderEdge::default(),
                        reason: BorderConflictReason::NoCandidates,
                        suppressed_by_span: true,
                        candidate_count: 0,
                    });
                    continue;
                }

                cands.clear();

                // Cell left (right border) and cell right (left border).
                if c > 0
                    && let Some(slot) = grid.slot_at(r, c - 1)
                    && let Some(cb) = inputs.cell_borders.get(&slot.placed_index)
                {
                    cands.push(
                        cb.right
                            .with_source(slot.origin_row, slot.origin_col, slot.placed_index as u64),
                    );
                }
                if c < cols
                    && let Some(slot) = grid.slot_at(r, c)
                    && let Some(cb) = inputs.cell_borders.get(&slot.placed_index)
                {
                    cands.push(
                        cb.left
                            .with_source(slot.origin_row, slot.origin_col, slot.placed_index as u64),
                    );
                }

                // Row left/right borders (at outer table left/right edges).
                if c == 0 {
                    if let Some(rb) = inputs.row_borders.get(&r) {
                        cands.push(rb.left.with_source(r, 0, r as u64));
                    }
                    let rg_idx = grid.rows[r].row_group_index;
                    if let Some(rgb) = inputs.row_group_borders.get(&rg_idx) {
                        cands.push(rgb.left.with_source(r, 0, rg_idx as u64));
                    }
                }
                if c == cols {
                    if let Some(rb) = inputs.row_borders.get(&r) {
                        cands.push(rb.right.with_source(r, cols.saturating_sub(1), r as u64));
                    }
                    let rg_idx = grid.rows[r].row_group_index;
                    if let Some(rgb) = inputs.row_group_borders.get(&rg_idx) {
                        cands.push(rgb.right.with_source(r, cols.saturating_sub(1), rg_idx as u64));
                    }
                }

                // Column left/right borders.
                if c > 0
                    && let Some(col_b) = inputs.col_borders.get(&(c - 1))
                {
                    cands.push(col_b.right.with_source(r, c - 1, (c - 1) as u64));
                }
                if c < cols
                    && let Some(col_b) = inputs.col_borders.get(&c)
                {
                    cands.push(col_b.left.with_source(r, c, c as u64));
                }

                // ColumnGroup boundaries.
                if c > 0
                    && let Some(cg_idx) = grid.cols[c - 1].col_group_index
                    && let Some(&(_, end_c)) = cg_bounds.get(&cg_idx)
                    && end_c == c
                    && let Some(cgb) = inputs.col_group_borders.get(&cg_idx)
                {
                    cands.push(cgb.right.with_source(r, c - 1, cg_idx as u64));
                }
                if c < cols
                    && let Some(cg_idx) = grid.cols[c].col_group_index
                    && let Some(&(start_c, _)) = cg_bounds.get(&cg_idx)
                    && start_c == c
                    && let Some(cgb) = inputs.col_group_borders.get(&cg_idx)
                {
                    cands.push(cgb.left.with_source(r, c, cg_idx as u64));
                }

                // Table outer left/right borders.
                if c == 0 {
                    cands.push(inputs.table_borders.left.with_source(r, 0, 0));
                }
                if c == cols {
                    cands.push(
                        inputs
                            .table_borders
                            .right
                            .with_source(r, cols.saturating_sub(1), 0),
                    );
                }

                vertical_edges.push(self.resolve_candidates(&cands, direction));
            }
        }

        // 3. Compute corner miter geometry at every `(vr, vc)` vertex.
        let mut corners = Vec::with_capacity((rows + 1) * (cols + 1));
        for vr in 0..=rows {
            for vc in 0..=cols {
                let north_w = if vr > 0 {
                    vertical_edges[(vr - 1) * (cols + 1) + vc].painted_width()
                } else {
                    0.0
                };
                let south_w = if vr < rows {
                    vertical_edges[vr * (cols + 1) + vc].painted_width()
                } else {
                    0.0
                };
                let west_w = if vc > 0 {
                    horizontal_edges[vr * cols + (vc - 1)].painted_width()
                } else {
                    0.0
                };
                let east_w = if vc < cols {
                    horizontal_edges[vr * cols + vc].painted_width()
                } else {
                    0.0
                };

                let max_h = west_w.max(east_w);
                let max_v = north_w.max(south_w);

                let extent_up = max_h * 0.5;
                let extent_down = max_h * 0.5;
                let extent_left = max_v * 0.5;
                let extent_right = max_v * 0.5;

                let (join_style, miter_ratio) =
                    if max_h <= GRID_TABLES_EPSILON && max_v <= GRID_TABLES_EPSILON {
                        (CornerJoinStyle::None, 1.0)
                    } else if max_h <= GRID_TABLES_EPSILON || max_v <= GRID_TABLES_EPSILON {
                        (CornerJoinStyle::Butt, 1.0)
                    } else {
                        let hi = max_h.max(max_v);
                        let lo = max_h.min(max_v);
                        let ratio = hi / lo;
                        if ratio > 4.0 {
                            (CornerJoinStyle::Bevel, ratio)
                        } else {
                            (CornerJoinStyle::Miter, ratio)
                        }
                    };

                let join_quad_offsets = [
                    GeoPoint::new(-extent_left, -extent_up),
                    GeoPoint::new(extent_right, -extent_up),
                    GeoPoint::new(extent_right, extent_down),
                    GeoPoint::new(-extent_left, extent_down),
                ];

                corners.push(CornerMiterGeometry {
                    vertex_row: vr,
                    vertex_col: vc,
                    north_width: north_w,
                    south_width: south_w,
                    west_width: west_w,
                    east_width: east_w,
                    extent_up,
                    extent_down,
                    extent_left,
                    extent_right,
                    miter_ratio,
                    join_style,
                    join_quad_offsets,
                });
            }
        }

        // 4. Compute CSS 2.2 §17.6.2 half-border table outer edge bleed.
        let max_top_width = (0..cols)
            .map(|c| horizontal_edges[c].painted_width())
            .fold(0.0_f64, f64::max);
        let max_bottom_width = (0..cols)
            .map(|c| horizontal_edges[rows * cols + c].painted_width())
            .fold(0.0_f64, f64::max);
        let max_left_width = (0..rows)
            .map(|r| vertical_edges[r * (cols + 1)].painted_width())
            .fold(0.0_f64, f64::max);
        let max_right_width = (0..rows)
            .map(|r| vertical_edges[r * (cols + 1) + cols].painted_width())
            .fold(0.0_f64, f64::max);

        let (_, top_bleed) = TableEdgeBleed::split_half_border(max_top_width);
        let (_, bottom_bleed) = TableEdgeBleed::split_half_border(max_bottom_width);
        let (_, left_bleed) = TableEdgeBleed::split_half_border(max_left_width);
        let (_, right_bleed) = TableEdgeBleed::split_half_border(max_right_width);

        let edge_bleed = TableEdgeBleed {
            top: top_bleed,
            right: right_bleed,
            bottom: bottom_bleed,
            left: left_bleed,
            max_top_width,
            max_right_width,
            max_bottom_width,
            max_left_width,
        };

        CollapsedBorderGrid {
            row_count: rows,
            col_count: cols,
            writing_direction: direction,
            horizontal_edges,
            vertical_edges,
            corners,
            edge_bleed,
        }
    }
}

// ============================================================================
// Section 4: CSS Multi-Column Layout Level 1 Solver
// ============================================================================

/// CSS `column-fill` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnFillMode {
    /// Balance content equally across columns (`column-fill: balance`).
    #[default]
    Balance,
    /// Balance all columns including before/after spanners even under constrained height.
    BalanceAll,
    /// Fill each column sequentially up to `available_height` before advancing.
    Auto,
}

/// CSS Fragmentation `break-before` / `break-after` / `break-inside` behavior for columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnBreakBehavior {
    #[default]
    Auto,
    /// Avoid breaking inside or across this boundary (`break-inside: avoid` / `avoid-column`).
    Avoid,
    /// Force a column break (`break-before: column` / `break-after: column`).
    ForceColumn,
}

/// CSS `column-span` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnSpanMode {
    #[default]
    None,
    /// Spans across all columns, splitting the multi-column container into rows above and below.
    All,
}

/// CSS `column-rule-style` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnRuleStyle {
    #[default]
    None,
    Hidden,
    Dotted,
    Dashed,
    Solid,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl ColumnRuleStyle {
    /// Returns `true` if the rule draws visible ink.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::None | Self::Hidden)
    }
}

/// CSS `column-rule` visual specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnRuleSpec {
    pub width: f64,
    pub style: ColumnRuleStyle,
    pub color: BorderColor,
    /// Optional top inset inside the column row.
    pub inset_block_start: f64,
    /// Optional bottom inset inside the column row.
    pub inset_block_end: f64,
}

impl Default for ColumnRuleSpec {
    fn default() -> Self {
        Self {
            width: 0.0,
            style: ColumnRuleStyle::None,
            color: BorderColor::BLACK,
            inset_block_start: 0.0,
            inset_block_end: 0.0,
        }
    }
}

impl ColumnRuleSpec {
    /// Creates a visible `column-rule` specification.
    pub fn new(width: f64, style: ColumnRuleStyle, color: BorderColor) -> Self {
        Self {
            width: sanitize_non_negative(width),
            style,
            color,
            inset_block_start: 0.0,
            inset_block_end: 0.0,
        }
    }
}

/// Configuration for a CSS Multi-Column Level 1 container.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiColumnSpec {
    pub available_width: f64,
    pub available_height: Option<f64>,
    pub column_count: Option<u32>,
    pub column_width: Option<f64>,
    pub column_gap: f64,
    pub column_fill: ColumnFillMode,
    pub column_rule: ColumnRuleSpec,
    /// Minimum lines left at the bottom of a column before a break (`orphans`, default 2).
    pub orphans: usize,
    /// Minimum lines carried to the top of the next column after a break (`widows`, default 2).
    pub widows: usize,
    pub writing_direction: WritingDirection,
    pub padding: EdgeInsets,
    pub max_balance_iterations: u32,
}

impl Default for MultiColumnSpec {
    fn default() -> Self {
        Self {
            available_width: 0.0,
            available_height: None,
            column_count: None,
            column_width: None,
            column_gap: 16.0,
            column_fill: ColumnFillMode::Balance,
            column_rule: ColumnRuleSpec::default(),
            orphans: 2,
            widows: 2,
            writing_direction: WritingDirection::Ltr,
            padding: EdgeInsets::default(),
            max_balance_iterations: DEFAULT_MULTICOL_MAX_ITERS,
        }
    }
}

/// A flow item laid out inside a multi-column container.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiColumnFlowItem {
    pub id: u64,
    /// Individual line heights for breakable block/paragraph items.
    /// If empty, the item is treated as an atomic block of `atomic_height`.
    pub line_heights: Vec<f64>,
    /// Height used when `line_heights` is empty (or for spanners / monolithic boxes).
    pub atomic_height: f64,
    pub margin_top: f64,
    pub margin_bottom: f64,
    pub padding_top: f64,
    pub padding_bottom: f64,
    pub break_before: ColumnBreakBehavior,
    pub break_after: ColumnBreakBehavior,
    pub break_inside: ColumnBreakBehavior,
    pub column_span: ColumnSpanMode,
    /// Optional per-item override for `orphans` (falls back to container's `orphans`).
    pub orphans_override: Option<usize>,
    /// Optional per-item override for `widows` (falls back to container's `widows`).
    pub widows_override: Option<usize>,
    /// Optional first-line baseline offset from item content top.
    pub first_baseline: Option<f64>,
    /// Optional last-line baseline offset from item content top.
    pub last_baseline: Option<f64>,
}

impl MultiColumnFlowItem {
    /// Creates a breakable multi-line paragraph with `line_count` uniform lines of `line_height`.
    pub fn paragraph(id: u64, line_count: usize, line_height: f64) -> Self {
        let lh = sanitize_non_negative(line_height);
        Self {
            id,
            line_heights: vec![lh; line_count],
            atomic_height: lh * (line_count as f64),
            margin_top: 0.0,
            margin_bottom: 0.0,
            padding_top: 0.0,
            padding_bottom: 0.0,
            break_before: ColumnBreakBehavior::Auto,
            break_after: ColumnBreakBehavior::Auto,
            break_inside: ColumnBreakBehavior::Auto,
            column_span: ColumnSpanMode::None,
            orphans_override: None,
            widows_override: None,
            first_baseline: if line_count > 0 { Some(lh * 0.8) } else { None },
            last_baseline: if line_count > 0 {
                Some(lh * ((line_count - 1) as f64) + lh * 0.8)
            } else {
                None
            },
        }
    }

    /// Creates an atomic (monolithic) block with `break-inside: avoid`.
    pub fn atomic_block(id: u64, height: f64) -> Self {
        let h = sanitize_non_negative(height);
        Self {
            id,
            line_heights: Vec::new(),
            atomic_height: h,
            margin_top: 0.0,
            margin_bottom: 0.0,
            padding_top: 0.0,
            padding_bottom: 0.0,
            break_before: ColumnBreakBehavior::Auto,
            break_after: ColumnBreakBehavior::Auto,
            break_inside: ColumnBreakBehavior::Avoid,
            column_span: ColumnSpanMode::None,
            orphans_override: None,
            widows_override: None,
            first_baseline: Some(h),
            last_baseline: Some(h),
        }
    }

    /// Creates a `column-span: all` spanner box.
    pub fn spanner(id: u64, height: f64, margin_top: f64, margin_bottom: f64) -> Self {
        let h = sanitize_non_negative(height);
        Self {
            id,
            line_heights: Vec::new(),
            atomic_height: h,
            margin_top: sanitize_non_negative(margin_top),
            margin_bottom: sanitize_non_negative(margin_bottom),
            padding_top: 0.0,
            padding_bottom: 0.0,
            break_before: ColumnBreakBehavior::Auto,
            break_after: ColumnBreakBehavior::Auto,
            break_inside: ColumnBreakBehavior::Avoid,
            column_span: ColumnSpanMode::All,
            orphans_override: None,
            widows_override: None,
            first_baseline: Some(h * 0.8),
            last_baseline: Some(h * 0.8),
        }
    }

    /// Returns the total unsplit border-box height of this item (excluding margins).
    pub fn total_box_height(&self) -> f64 {
        let content_h = if self.line_heights.is_empty() {
            sanitize_non_negative(self.atomic_height)
        } else {
            self.line_heights
                .iter()
                .map(|&lh| sanitize_non_negative(lh))
                .sum()
        };
        content_h + sanitize_non_negative(self.padding_top) + sanitize_non_negative(self.padding_bottom)
    }

    /// Returns `true` if this item can be split across column boundaries.
    #[inline]
    pub fn is_breakable(&self) -> bool {
        self.column_span != ColumnSpanMode::All
            && self.break_inside != ColumnBreakBehavior::Avoid
            && self.line_heights.len() > 1
    }
}

/// A placed slice of a `MultiColumnFlowItem` inside a single `ColumnFragment`.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnFragmentItem {
    pub item_id: u64,
    /// Range of lines `[start_line..end_line)` for breakable paragraphs (`0..0` for atomic blocks).
    pub start_line: usize,
    pub end_line: usize,
    pub rect: GeoRect,
    pub is_continuation: bool,
    pub has_more_fragments: bool,
}

/// A single column box inside a `MultiColumnRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnFragment {
    pub column_index: usize,
    pub rect: GeoRect,
    pub used_height: f64,
    pub items: Vec<ColumnFragmentItem>,
    /// True if this column exceeded `used_column_count` (overflow column in inline direction).
    pub is_overflow_column: bool,
}

/// Resolved geometry for a `column-rule` drawn between two adjacent populated columns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnRuleGeometry {
    pub between_columns: (usize, usize),
    pub rect: GeoRect,
    pub style: ColumnRuleStyle,
    pub color: BorderColor,
}

/// Resolved full-width `column-span: all` box between multi-column rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnSpanner {
    pub item_id: u64,
    pub rect: GeoRect,
    pub margin_top: f64,
    pub margin_bottom: f64,
}

/// A contiguous multi-column band between `column-span: all` spanners.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiColumnRow {
    pub row_index: usize,
    pub y_offset: f64,
    pub height: f64,
    pub columns: Vec<ColumnFragment>,
    pub rules: Vec<ColumnRuleGeometry>,
    pub overflow_column_count: usize,
    pub balance_iterations: u32,
}

/// Complete output of `MultiColumnSolver::layout`.
#[derive(Debug, Clone, PartialEq)]
pub struct BalancedColumnsResult {
    pub used_column_count: usize,
    pub used_column_width: f64,
    pub column_gap: f64,
    pub content_width: f64,
    pub total_width: f64,
    pub total_height: f64,
    pub rows: Vec<MultiColumnRow>,
    pub spanners: Vec<ColumnSpanner>,
    pub has_overflow_columns: bool,
    pub total_balance_iterations: u32,
}

/// CSS Multi-Column Layout Level 1 solver.
#[derive(Debug, Clone, Copy, Default)]
pub struct MultiColumnSolver;

impl MultiColumnSolver {
    /// Creates a new `MultiColumnSolver`.
    pub const fn new() -> Self {
        Self
    }

    /// Exact CSS Multi-Column Layout Level 1 §3.4 pseudo-algorithm resolving `(N, W)`:
    /// returns `(used_column_count, used_column_width)`.
    pub fn resolve_column_count_and_width(
        &self,
        available_content_width: f64,
        column_count: Option<u32>,
        column_width: Option<f64>,
        column_gap: f64,
    ) -> (usize, f64) {
        let avail = sanitize_non_negative(available_content_width);
        let gap = sanitize_non_negative(column_gap);
        let count_opt = column_count.map(|c| c.max(1) as usize);
        let width_opt = column_width.map(sanitize_non_negative);

        match (width_opt, count_opt) {
            // Case 1: both `column-width` and `column-count` are `auto`.
            (None, None) => (1, avail),
            // Case 2: `column-width: auto`, `column-count: N`.
            (None, Some(n)) => {
                let total_gaps = gap * ((n - 1) as f64);
                let w = ((avail - total_gaps) / (n as f64)).max(0.0);
                (n, w)
            }
            // Case 3: `column-width: W`, `column-count: auto`.
            (Some(cw), None) => {
                let n = if cw + gap <= GRID_TABLES_EPSILON {
                    1
                } else {
                    (((avail + gap) / (cw + gap)).floor() as usize).max(1)
                };
                let w = (((avail + gap) / (n as f64)) - gap).max(0.0);
                (n, w)
            }
            // Case 4: both `column-width: W` and `column-count: N` are specified.
            (Some(cw), Some(max_n)) => {
                let fit_n = if cw + gap <= GRID_TABLES_EPSILON {
                    max_n
                } else {
                    (((avail + gap) / (cw + gap)).floor() as usize).max(1)
                };
                let n = max_n.min(fit_n).max(1);
                let w = (((avail + gap) / (n as f64)) - gap).max(0.0);
                (n, w)
            }
        }
    }

    /// Layouts `items` into a multi-column container described by `spec`.
    pub fn layout(
        &self,
        spec: &MultiColumnSpec,
        items: &[MultiColumnFlowItem],
    ) -> Result<BalancedColumnsResult, TableLayoutError> {
        if !spec.available_width.is_finite() || spec.available_width < 0.0 {
            return Err(TableLayoutError::InvalidConstraint {
                field: "available_width",
                value: spec.available_width,
            });
        }
        if let Some(ah) = spec.available_height
            && (!ah.is_finite() || ah < 0.0)
        {
            return Err(TableLayoutError::InvalidConstraint {
                field: "available_height",
                value: ah,
            });
        }

        let padding = spec.padding.non_negative();
        let content_width = (spec.available_width - padding.horizontal()).max(0.0);
        let gap = sanitize_non_negative(spec.column_gap);
        let (used_n, used_w) = self.resolve_column_count_and_width(
            content_width,
            spec.column_count,
            spec.column_width,
            gap,
        );

        // Split items into alternating slices of normal flow items and `column-span: all` spanners.
        enum Segment<'a> {
            Columns(&'a [MultiColumnFlowItem]),
            Spanner(&'a MultiColumnFlowItem),
        }

        let mut segments: Vec<Segment<'_>> = Vec::new();
        let mut run_start = 0usize;
        for (i, item) in items.iter().enumerate() {
            if item.column_span == ColumnSpanMode::All {
                if run_start < i {
                    segments.push(Segment::Columns(&items[run_start..i]));
                }
                segments.push(Segment::Spanner(item));
                run_start = i + 1;
            }
        }
        if run_start < items.len() {
            segments.push(Segment::Columns(&items[run_start..]));
        }

        let inner_avail_height = spec
            .available_height
            .map(|h| (h - padding.vertical()).max(0.0));

        let mut rows: Vec<MultiColumnRow> = Vec::new();
        let mut spanners: Vec<ColumnSpanner> = Vec::new();
        let mut cursor_y = padding.top;
        let mut prev_spanner_margin_bottom = 0.0_f64;
        let mut has_overflow_columns = false;
        let mut total_balance_iterations = 0u32;
        let mut max_inline_extent = padding.left + content_width + padding.right;

        let total_segments = segments.len();
        for (seg_idx, seg) in segments.into_iter().enumerate() {
            match seg {
                Segment::Spanner(sp) => {
                    let mt = sanitize_non_negative(sp.margin_top);
                    let mb = sanitize_non_negative(sp.margin_bottom);
                    // Collapse adjacent spanner vertical margins.
                    let collapsed_top = mt.max(prev_spanner_margin_bottom);
                    cursor_y += collapsed_top;
                    let h = sp.total_box_height();
                    spanners.push(ColumnSpanner {
                        item_id: sp.id,
                        rect: GeoRect::new(padding.left, cursor_y, content_width, h),
                        margin_top: mt,
                        margin_bottom: mb,
                    });
                    cursor_y += h;
                    prev_spanner_margin_bottom = mb;
                }
                Segment::Columns(slice) => {
                    if slice.is_empty() {
                        continue;
                    }
                    cursor_y += prev_spanner_margin_bottom;
                    prev_spanner_margin_bottom = 0.0;

                    let is_last_segment = seg_idx + 1 == total_segments;
                    let remaining_h = inner_avail_height
                        .map(|total_h| (total_h - (cursor_y - padding.top)).max(0.0));

                    // Per CSS Multi-Col 1 §7.1: rows before a `column-span: all` are always balanced
                    // unless `column-fill: auto` with no preceding spanner override; `BalanceAll`
                    // always balances; `Balance` balances when height is auto or before a spanner.
                    let should_balance = match spec.column_fill {
                        ColumnFillMode::BalanceAll => true,
                        ColumnFillMode::Balance => true,
                        ColumnFillMode::Auto => remaining_h.is_none() && !is_last_segment,
                    };

                    let (row_height, mut columns, iters) = if should_balance {
                        let (bal_h, cols, iters) = self.balance_row_height(
                            slice,
                            used_n,
                            used_w,
                            gap,
                            padding.left,
                            cursor_y,
                            spec,
                            remaining_h,
                        );
                        (bal_h, cols, iters)
                    } else {
                        let target_h = remaining_h.unwrap_or(MAX_SAFE_TABLE_EXTENT);
                        let (cols, max_used_h) = self.pack_columns_at_height(
                            slice,
                            target_h,
                            used_n,
                            used_w,
                            gap,
                            padding.left,
                            cursor_y,
                            spec,
                        );
                        let resolved_h = remaining_h.unwrap_or(max_used_h);
                        (resolved_h, cols, 0)
                    };

                    total_balance_iterations += iters;

                    // Mirror column X coordinates for RTL writing direction (within the N primary columns,
                    // overflow columns extend further in the inline-end direction = negative X or shifted).
                    if spec.writing_direction == WritingDirection::Rtl {
                        Self::mirror_columns_rtl(&mut columns, padding.left, content_width, used_w, gap);
                    }

                    // Normalize each column fragment's bounding height to `row_height`.
                    let mut overflow_count = 0usize;
                    for col in &mut columns {
                        col.rect.height = row_height.max(col.used_height);
                        if col.is_overflow_column {
                            overflow_count += 1;
                            has_overflow_columns = true;
                        }
                        max_inline_extent = max_inline_extent.max(col.rect.right() + padding.right);
                    }

                    let rules = Self::build_column_rules(
                        &columns,
                        cursor_y,
                        row_height,
                        gap,
                        spec.column_rule,
                        spec.writing_direction,
                    );

                    rows.push(MultiColumnRow {
                        row_index: rows.len(),
                        y_offset: cursor_y,
                        height: row_height,
                        columns,
                        rules,
                        overflow_column_count: overflow_count,
                        balance_iterations: iters,
                    });

                    cursor_y += row_height;
                }
            }
        }

        cursor_y += prev_spanner_margin_bottom + padding.bottom;
        let total_height = match spec.available_height {
            Some(ah) => ah.max(cursor_y),
            None => cursor_y,
        };

        Ok(BalancedColumnsResult {
            used_column_count: used_n,
            used_column_width: used_w,
            column_gap: gap,
            content_width,
            total_width: max_inline_extent,
            total_height,
            rows,
            spanners,
            has_overflow_columns,
            total_balance_iterations,
        })
    }

    /// Binary-searches the minimum column height that fits `items` into `<= used_n` columns
    /// while respecting `break-inside: avoid`, `orphans`, `widows`, and forced column breaks.
    #[allow(clippy::too_many_arguments)]
    fn balance_row_height(
        &self,
        items: &[MultiColumnFlowItem],
        used_n: usize,
        used_w: f64,
        gap: f64,
        origin_x: f64,
        origin_y: f64,
        spec: &MultiColumnSpec,
        constrained_max_height: Option<f64>,
    ) -> (f64, Vec<ColumnFragment>, u32) {
        // Compute tight lower bound and upper bound for the binary search.
        let mut total_uncollapsed_h = 0.0_f64;
        let mut min_unbreakable_h = 0.0_f64;

        for item in items {
            let box_h = item.total_box_height();
            total_uncollapsed_h += box_h + sanitize_non_negative(item.margin_top) + sanitize_non_negative(item.margin_bottom);

            if !item.is_breakable() {
                min_unbreakable_h = min_unbreakable_h.max(box_h);
            } else {
                let orphans = item.orphans_override.unwrap_or(spec.orphans).max(1);
                let widows = item.widows_override.unwrap_or(spec.widows).max(1);
                if item.line_heights.len() < orphans + widows {
                    // Cannot legally split without violating orphans/widows -> atomic!
                    min_unbreakable_h = min_unbreakable_h.max(box_h);
                } else {
                    let first_chunk: f64 = item.line_heights[..orphans]
                        .iter()
                        .map(|&v| sanitize_non_negative(v))
                        .sum::<f64>()
                        + sanitize_non_negative(item.padding_top);
                    let last_chunk: f64 = item.line_heights[(item.line_heights.len() - widows)..]
                        .iter()
                        .map(|&v| sanitize_non_negative(v))
                        .sum::<f64>()
                        + sanitize_non_negative(item.padding_bottom);
                    let tallest_line = item
                        .line_heights
                        .iter()
                        .map(|&v| sanitize_non_negative(v))
                        .fold(0.0_f64, f64::max);
                    min_unbreakable_h = min_unbreakable_h
                        .max(first_chunk)
                        .max(last_chunk)
                        .max(tallest_line);
                }
            }
        }

        // If forced column breaks already require more than `used_n` columns, we still balance
        // within the number of forced-break segments.
        let forced_breaks = items
            .iter()
            .enumerate()
            .filter(|&(idx, it)| {
                (idx > 0 && it.break_before == ColumnBreakBehavior::ForceColumn)
                    || (idx + 1 < items.len() && it.break_after == ColumnBreakBehavior::ForceColumn)
            })
            .count();
        let target_cols = used_n.max(forced_breaks + 1);

        let mut lo = (total_uncollapsed_h / (target_cols as f64)).max(min_unbreakable_h);
        let mut hi = total_uncollapsed_h.max(lo);

        // Verify upper bound fits in `target_cols`.
        let (hi_cols, hi_max_used) = self.pack_columns_at_height(
            items, hi, used_n, used_w, gap, origin_x, origin_y, spec,
        );
        if hi_cols.len() > target_cols {
            hi = hi_max_used.max(hi);
        }

        // Binary search for minimal height `h` where `pack(h).len() <= target_cols`.
        let mut iters = 0u32;
        let max_iters = spec.max_balance_iterations.max(1);
        while iters < max_iters && (hi - lo) > 0.25 {
            let mid = lo + (hi - lo) * 0.5;
            let (cols, _) = self.pack_columns_at_height(
                items, mid, used_n, used_w, gap, origin_x, origin_y, spec,
            );
            iters += 1;
            if cols.len() <= target_cols {
                hi = mid;
            } else {
                lo = mid;
            }
        }

        // If `constrained_max_height` is smaller than balanced `hi`, clamp and pack (creating
        // overflow columns per CSS Multi-Col 1 §8.2).
        let final_limit = match constrained_max_height {
            Some(limit) if limit < hi - GRID_TABLES_EPSILON => limit,
            _ => hi,
        };

        let (final_cols, actual_max_used) = self.pack_columns_at_height(
            items,
            final_limit,
            used_n,
            used_w,
            gap,
            origin_x,
            origin_y,
            spec,
        );

        let resolved_row_h = match constrained_max_height {
            Some(limit) if limit < hi - GRID_TABLES_EPSILON => limit.max(0.0),
            _ => actual_max_used,
        };

        (resolved_row_h, final_cols, iters)
    }

    /// Greedily packs `items` into columns of height `col_height_limit`, enforcing
    /// `break-before/after: column`, `break-inside: avoid`, `orphans`, `widows`, and
    /// margin collapsing/truncation at column breaks.
    #[allow(clippy::too_many_arguments)]
    fn pack_columns_at_height(
        &self,
        items: &[MultiColumnFlowItem],
        col_height_limit: f64,
        used_n: usize,
        used_w: f64,
        gap: f64,
        origin_x: f64,
        origin_y: f64,
        spec: &MultiColumnSpec,
    ) -> (Vec<ColumnFragment>, f64) {
        let limit = sanitize_non_negative(col_height_limit);
        let mut columns: Vec<ColumnFragment> = Vec::new();

        let make_col = |col_idx: usize| -> ColumnFragment {
            let col_x = origin_x + (col_idx as f64) * (used_w + gap);
            ColumnFragment {
                column_index: col_idx,
                rect: GeoRect::new(col_x, origin_y, used_w, 0.0),
                used_height: 0.0,
                items: Vec::new(),
                is_overflow_column: col_idx >= used_n,
            }
        };

        columns.push(make_col(0));
        let mut cur_col = 0usize;
        let mut cur_y = 0.0_f64;
        let mut pending_margin_bottom = 0.0_f64;

        let advance_column = |columns: &mut Vec<ColumnFragment>,
                              cur_col: &mut usize,
                              cur_y: &mut f64,
                              pending_mb: &mut f64| {
            columns[*cur_col].used_height = *cur_y;
            *cur_col += 1;
            columns.push(make_col(*cur_col));
            *cur_y = 0.0;
            // CSS Fragmentation 3 §3.2: unforced break truncates adjoining margins.
            *pending_mb = 0.0;
        };

        for item in items {
            // Handle `break-before: column` when current column already has content.
            if item.break_before == ColumnBreakBehavior::ForceColumn && !columns[cur_col].items.is_empty() {
                advance_column(&mut columns, &mut cur_col, &mut cur_y, &mut pending_margin_bottom);
            }

            let mt = sanitize_non_negative(item.margin_top);
            let mb = sanitize_non_negative(item.margin_bottom);
            let pt = sanitize_non_negative(item.padding_top);
            let pb = sanitize_non_negative(item.padding_bottom);

            let top_gap = if columns[cur_col].items.is_empty() {
                // At the very start of a column (after an unforced break), collapse/truncate top margin
                // if this is a continuation column, keep for first column.
                if cur_col == 0 { mt } else { 0.0 }
            } else {
                mt.max(pending_margin_bottom)
            };

            let box_h = item.total_box_height();

            if !item.is_breakable() {
                // Monolithic / `break-inside: avoid` block.
                if !columns[cur_col].items.is_empty()
                    && cur_y + top_gap + box_h > limit + GRID_TABLES_EPSILON
                {
                    advance_column(&mut columns, &mut cur_col, &mut cur_y, &mut pending_margin_bottom);
                }
                let effective_gap = if columns[cur_col].items.is_empty() {
                    if cur_col == 0 { mt } else { 0.0 }
                } else {
                    mt.max(pending_margin_bottom)
                };
                cur_y += effective_gap;
                let col_x = columns[cur_col].rect.x;
                columns[cur_col].items.push(ColumnFragmentItem {
                    item_id: item.id,
                    start_line: 0,
                    end_line: item.line_heights.len(),
                    rect: GeoRect::new(col_x, origin_y + cur_y, used_w, box_h),
                    is_continuation: false,
                    has_more_fragments: false,
                });
                cur_y += box_h;
                pending_margin_bottom = mb;
            } else {
                // Breakable multi-line item with `orphans` and `widows` enforcement.
                let total_lines = item.line_heights.len();
                let orphans = item.orphans_override.unwrap_or(spec.orphans).max(1);
                let widows = item.widows_override.unwrap_or(spec.widows).max(1);

                // If total_lines < orphans + widows, cannot legally split at all.
                if total_lines < orphans + widows {
                    if !columns[cur_col].items.is_empty()
                        && cur_y + top_gap + box_h > limit + GRID_TABLES_EPSILON
                    {
                        advance_column(
                            &mut columns,
                            &mut cur_col,
                            &mut cur_y,
                            &mut pending_margin_bottom,
                        );
                    }
                    let effective_gap = if columns[cur_col].items.is_empty() {
                        if cur_col == 0 { mt } else { 0.0 }
                    } else {
                        mt.max(pending_margin_bottom)
                    };
                    cur_y += effective_gap;
                    let col_x = columns[cur_col].rect.x;
                    columns[cur_col].items.push(ColumnFragmentItem {
                        item_id: item.id,
                        start_line: 0,
                        end_line: total_lines,
                        rect: GeoRect::new(col_x, origin_y + cur_y, used_w, box_h),
                        is_continuation: false,
                        has_more_fragments: false,
                    });
                    cur_y += box_h;
                    pending_margin_bottom = mb;
                } else {
                    let mut line_cursor = 0usize;
                    while line_cursor < total_lines {
                        let is_first_frag = line_cursor == 0;
                        let frag_pt = if is_first_frag { pt } else { 0.0 };
                        let effective_gap = if is_first_frag {
                            if columns[cur_col].items.is_empty() {
                                if cur_col == 0 { mt } else { 0.0 }
                            } else {
                                mt.max(pending_margin_bottom)
                            }
                        } else {
                            0.0
                        };

                        let avail_in_col = (limit - (cur_y + effective_gap)).max(0.0);
                        let remaining_lines = total_lines - line_cursor;

                        // Check if all remaining lines fit in current column.
                        let rem_height: f64 = frag_pt
                            + item.line_heights[line_cursor..]
                                .iter()
                                .map(|&v| sanitize_non_negative(v))
                                .sum::<f64>()
                            + pb;

                        if rem_height <= avail_in_col + GRID_TABLES_EPSILON {
                            cur_y += effective_gap;
                            let col_x = columns[cur_col].rect.x;
                            columns[cur_col].items.push(ColumnFragmentItem {
                                item_id: item.id,
                                start_line: line_cursor,
                                end_line: total_lines,
                                rect: GeoRect::new(col_x, origin_y + cur_y, used_w, rem_height),
                                is_continuation: !is_first_frag,
                                has_more_fragments: false,
                            });
                            cur_y += rem_height;
                            pending_margin_bottom = mb;
                            break;
                        }

                        // Determine how many lines fit before exceeding `avail_in_col`.
                        let mut acc = frag_pt;
                        let mut fit_count = 0usize;
                        for &lh in &item.line_heights[line_cursor..] {
                            let lh = sanitize_non_negative(lh);
                            if acc + lh <= avail_in_col + GRID_TABLES_EPSILON {
                                acc += lh;
                                fit_count += 1;
                            } else {
                                break;
                            }
                        }

                        // Enforce `orphans` on first fragment and `widows` on trailing lines.
                        let min_here = if is_first_frag { orphans } else { 1 };
                        let max_here_for_widows = remaining_lines.saturating_sub(widows);
                        let chosen = fit_count.min(max_here_for_widows);

                        if chosen < min_here {
                            if !columns[cur_col].items.is_empty() {
                                // Current column already has content -> move to next column and retry.
                                advance_column(
                                    &mut columns,
                                    &mut cur_col,
                                    &mut cur_y,
                                    &mut pending_margin_bottom,
                                );
                                continue;
                            }
                            // Column is empty and even the minimal legal chunk overflows `limit`:
                            // force progress by placing `min_here` (or all remaining if cannot split).
                            let force_take = if max_here_for_widows >= min_here {
                                min_here
                            } else {
                                remaining_lines
                            };
                            let end_line = line_cursor + force_take;
                            let has_more = end_line < total_lines;
                            let frag_h: f64 = frag_pt
                                + item.line_heights[line_cursor..end_line]
                                    .iter()
                                    .map(|&v| sanitize_non_negative(v))
                                    .sum::<f64>()
                                + if has_more { 0.0 } else { pb };
                            cur_y += effective_gap;
                            let col_x = columns[cur_col].rect.x;
                            columns[cur_col].items.push(ColumnFragmentItem {
                                item_id: item.id,
                                start_line: line_cursor,
                                end_line,
                                rect: GeoRect::new(col_x, origin_y + cur_y, used_w, frag_h),
                                is_continuation: !is_first_frag,
                                has_more_fragments: has_more,
                            });
                            cur_y += frag_h;
                            line_cursor = end_line;
                            if has_more {
                                advance_column(
                                    &mut columns,
                                    &mut cur_col,
                                    &mut cur_y,
                                    &mut pending_margin_bottom,
                                );
                            } else {
                                pending_margin_bottom = mb;
                            }
                        } else {
                            let end_line = line_cursor + chosen;
                            let frag_h: f64 = frag_pt
                                + item.line_heights[line_cursor..end_line]
                                    .iter()
                                    .map(|&v| sanitize_non_negative(v))
                                    .sum::<f64>();
                            cur_y += effective_gap;
                            let col_x = columns[cur_col].rect.x;
                            columns[cur_col].items.push(ColumnFragmentItem {
                                item_id: item.id,
                                start_line: line_cursor,
                                end_line,
                                rect: GeoRect::new(col_x, origin_y + cur_y, used_w, frag_h),
                                is_continuation: !is_first_frag,
                                has_more_fragments: true,
                            });
                            cur_y += frag_h;
                            line_cursor = end_line;
                            advance_column(
                                &mut columns,
                                &mut cur_col,
                                &mut cur_y,
                                &mut pending_margin_bottom,
                            );
                        }
                    }
                }
            }

            // Handle `break-after: column`.
            if item.break_after == ColumnBreakBehavior::ForceColumn {
                advance_column(&mut columns, &mut cur_col, &mut cur_y, &mut pending_margin_bottom);
            }
        }

        columns[cur_col].used_height = cur_y;

        // Trim any trailing completely empty column caused by a trailing `break-after: column`.
        while columns.len() > 1 && columns.last().is_some_and(|c| c.items.is_empty()) {
            columns.pop();
        }

        let max_used = columns
            .iter()
            .map(|c| c.used_height)
            .fold(0.0_f64, f64::max);

        (columns, max_used)
    }

    fn mirror_columns_rtl(
        columns: &mut [ColumnFragment],
        origin_x: f64,
        content_width: f64,
        used_w: f64,
        gap: f64,
    ) {
        for col in columns.iter_mut() {
            let rtl_x = origin_x + content_width - used_w - (col.column_index as f64) * (used_w + gap);
            let dx = rtl_x - col.rect.x;
            col.rect.x = rtl_x;
            for item in &mut col.items {
                item.rect.x += dx;
            }
        }
    }

    /// Generates `column-rule` geometry strictly between adjacent populated columns.
    fn build_column_rules(
        columns: &[ColumnFragment],
        row_y: f64,
        row_height: f64,
        gap: f64,
        rule: ColumnRuleSpec,
        direction: WritingDirection,
    ) -> Vec<ColumnRuleGeometry> {
        let mut rules = Vec::new();
        if !rule.style.is_visible() || rule.width <= GRID_TABLES_EPSILON || columns.len() < 2 {
            return rules;
        }

        let inset_top = sanitize_non_negative(rule.inset_block_start);
        let inset_bot = sanitize_non_negative(rule.inset_block_end);
        let rule_h = (row_height - inset_top - inset_bot).max(0.0);
        if rule_h <= GRID_TABLES_EPSILON {
            return rules;
        }

        for i in 0..(columns.len() - 1) {
            let left_col = &columns[i];
            let right_col = &columns[i + 1];
            // CSS Multi-Col 1 §4.5: rules are drawn ONLY between two columns that both have content.
            if left_col.items.is_empty() || right_col.items.is_empty() {
                continue;
            }
            let gap_center_x = match direction {
                WritingDirection::Ltr => left_col.rect.right() + gap * 0.5,
                WritingDirection::Rtl => right_col.rect.right() + gap * 0.5,
            };
            rules.push(ColumnRuleGeometry {
                between_columns: (left_col.column_index, right_col.column_index),
                rect: GeoRect::new(
                    gap_center_x - rule.width * 0.5,
                    row_y + inset_top,
                    rule.width,
                    rule_h,
                ),
                style: rule.style,
                color: rule.color,
            });
        }

        rules
    }
}

// ============================================================================
// Section 5: Bidirectional Baseline Synthesis & Intrinsic Sizing Solver
// ============================================================================

/// Which baseline set is requested per CSS Box Alignment Level 3 §9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BaselineKind {
    /// First-line baseline set (`align-items: first baseline`).
    #[default]
    First,
    /// Last-line baseline set (`align-items: last baseline`).
    Last,
}

/// Formatting context classification for CSS Box Alignment 3 §9 baseline synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxFormattingKind {
    #[default]
    Block,
    InlineBlock,
    FlexRow,
    FlexColumn,
    Grid,
    Table,
    TableRow,
    TableCell,
    MultiColumn,
    Replaced,
}

/// How a synthesized baseline was derived (diagnostic/audit trail).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineSource {
    Explicit,
    InFlowLineBox,
    InFlowChild,
    FlexBaselineAlignedItem,
    FlexEdgeItem,
    GridTrackBaseline,
    TableRowBaseline,
    MultiColumnEdge,
    SynthesizedMarginEdge,
    SynthesizedBorderEdge,
    SynthesizedContentEdge,
}

/// A single in-flow line box with its position and baseline relative to the parent's content box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineBoxBaseline {
    /// Top of the line box relative to the container's content-box top.
    pub y_offset: f64,
    /// Distance from the line box top to the alphabetic baseline.
    pub ascent: f64,
    /// Distance from the alphabetic baseline to the line box bottom.
    pub descent: f64,
}

impl LineBoxBaseline {
    /// Creates a new line box baseline descriptor.
    pub fn new(y_offset: f64, ascent: f64, descent: f64) -> Self {
        Self {
            y_offset: sanitize_non_negative(y_offset),
            ascent: sanitize_non_negative(ascent),
            descent: sanitize_non_negative(descent),
        }
    }

    /// Distance from the parent's content-box top to this line's baseline.
    #[inline]
    pub fn baseline_from_content_top(self) -> f64 {
        self.y_offset + self.ascent
    }
}

/// Tree node describing a laid-out box for `BaselineSynthesizer`.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineBoxNode {
    pub id: u64,
    pub kind: BoxFormattingKind,
    /// Border-box rectangle relative to the parent's content-box origin.
    pub rect: GeoRect,
    pub margin: EdgeInsets,
    pub border: EdgeInsets,
    pub padding: EdgeInsets,
    pub overflow_x: OverflowMode,
    pub overflow_y: OverflowMode,
    pub is_empty: bool,
    pub line_boxes: Vec<LineBoxBaseline>,
    pub children: Vec<BaselineBoxNode>,
    /// Indices into `children` that participate in baseline alignment (for Flex/Grid).
    pub baseline_aligned_child_indices: Vec<usize>,
    /// Optional row track index for each child in `children` (used when `kind == Grid`).
    pub grid_child_rows: Vec<usize>,
    /// Optional precomputed table row baselines relative to the table content-box top.
    pub table_row_baselines: Vec<f64>,
    /// Optional explicit baseline offset from the box's border-box top.
    pub explicit_baseline: Option<f64>,
}

impl BaselineBoxNode {
    /// Creates a basic `BaselineBoxNode` with default edges and `overflow: visible`.
    pub fn new(id: u64, kind: BoxFormattingKind, rect: GeoRect) -> Self {
        Self {
            id,
            kind,
            rect,
            margin: EdgeInsets::default(),
            border: EdgeInsets::default(),
            padding: EdgeInsets::default(),
            overflow_x: OverflowMode::Visible,
            overflow_y: OverflowMode::Visible,
            is_empty: false,
            line_boxes: Vec::new(),
            children: Vec::new(),
            baseline_aligned_child_indices: Vec::new(),
            grid_child_rows: Vec::new(),
            table_row_baselines: Vec::new(),
            explicit_baseline: None,
        }
    }

    /// Content-box top offset relative to this node's border-box top.
    #[inline]
    pub fn content_top_inset(&self) -> f64 {
        sanitize_non_negative(self.border.top) + sanitize_non_negative(self.padding.top)
    }

    /// Content-box bottom offset relative to this node's border-box top.
    #[inline]
    pub fn content_bottom_from_border_top(&self) -> f64 {
        let bot_inset =
            sanitize_non_negative(self.border.bottom) + sanitize_non_negative(self.padding.bottom);
        (self.rect.height - bot_inset).max(self.content_top_inset())
    }

    /// Returns `true` if either axis has `overflow != visible`.
    #[inline]
    pub const fn has_non_visible_overflow(&self) -> bool {
        self.overflow_x.is_non_visible() || self.overflow_y.is_non_visible()
    }
}

/// Synthesized baseline result relative to both the box's border-box top and margin-box top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SynthesizedBaseline {
    /// Distance from this box's border-box top to the synthesized baseline.
    pub offset_from_border_box_top: f64,
    /// Distance from this box's margin-box top to the synthesized baseline.
    pub offset_from_margin_box_top: f64,
    pub source: BaselineSource,
    pub contributing_node_id: u64,
}

/// Per-sibling alignment shift produced by `BaselineSynthesizer::align_siblings`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignedBaselineItem {
    pub node_id: u64,
    pub baseline_from_margin_top: f64,
    pub margin_box_height: f64,
    pub y_shift: f64,
    pub source: BaselineSource,
}

/// Group baseline alignment result across sibling items on a line or track.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineAlignmentResult {
    pub kind: BaselineKind,
    pub shared_ascent: f64,
    pub shared_descent: f64,
    pub line_height: f64,
    pub items: Vec<AlignedBaselineItem>,
}

/// CSS Box Alignment Level 3 §9 bidirectional (`first` / `last`) baseline synthesizer.
#[derive(Debug, Clone, Copy, Default)]
pub struct BaselineSynthesizer;

impl BaselineSynthesizer {
    /// Creates a new `BaselineSynthesizer`.
    pub const fn new() -> Self {
        Self
    }

    /// Synthesizes either the `First` or `Last` baseline of `node`, always returning a
    /// well-defined `SynthesizedBaseline` (falling back to margin/border/content edge synthesis
    /// when no natural in-flow baseline exists).
    pub fn synthesize(&self, node: &BaselineBoxNode, kind: BaselineKind) -> SynthesizedBaseline {
        if let Some(natural) = self.try_natural_baseline(node, kind) {
            return natural;
        }
        self.synthesize_fallback_edge(node)
    }

    /// Attempts to find a natural (non-fallback) baseline for `node` per CSS Box Alignment 3 §9.
    ///
    /// Returns `None` if the box has no in-flow baseline and must use fallback edge synthesis
    /// (for example, an empty block or an `inline-block` with `overflow != visible`).
    pub fn try_natural_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        if let Some(explicit) = node.explicit_baseline {
            let b = sanitize_finite(explicit);
            return Some(SynthesizedBaseline {
                offset_from_border_box_top: b,
                offset_from_margin_box_top: b + sanitize_finite(node.margin.top),
                source: BaselineSource::Explicit,
                contributing_node_id: node.id,
            });
        }

        match node.kind {
            BoxFormattingKind::Replaced => None,
            BoxFormattingKind::InlineBlock => {
                // CSS 2.2 §10.8.1 & CSS Box Alignment 3 §9.3:
                // An inline-block whose `overflow` is not `visible` has its baseline synthesized
                // from its bottom margin edge regardless of internal line boxes.
                if node.has_non_visible_overflow() || node.is_empty {
                    return None;
                }
                self.find_block_content_baseline(node, kind)
            }
            BoxFormattingKind::Block | BoxFormattingKind::TableCell => {
                // Scroll containers (`overflow: hidden | scroll | auto`) clamp/suppress internal
                // baselines when participating in external baseline alignment (Box Alignment 3 §9.3).
                if node.overflow_y.establishes_scroll_container() || node.is_empty {
                    return None;
                }
                self.find_block_content_baseline(node, kind)
            }
            BoxFormattingKind::FlexRow | BoxFormattingKind::FlexColumn => {
                if node.overflow_y.establishes_scroll_container() || node.children.is_empty() {
                    return None;
                }
                self.find_flex_baseline(node, kind)
            }
            BoxFormattingKind::Grid => {
                if node.overflow_y.establishes_scroll_container() || node.children.is_empty() {
                    return None;
                }
                self.find_grid_baseline(node, kind)
            }
            BoxFormattingKind::Table => {
                if node.overflow_y.establishes_scroll_container() {
                    return None;
                }
                self.find_table_baseline(node, kind)
            }
            BoxFormattingKind::TableRow => self.find_table_row_baseline(node, kind),
            BoxFormattingKind::MultiColumn => {
                if node.overflow_y.establishes_scroll_container() || node.children.is_empty() {
                    return None;
                }
                self.find_multicol_baseline(node, kind)
            }
        }
    }

    fn find_block_content_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);

        // If this block directly contains line boxes, pick first or last line box.
        if !node.line_boxes.is_empty() {
            let lb = match kind {
                BaselineKind::First => node.line_boxes.first()?,
                BaselineKind::Last => node.line_boxes.last()?,
            };
            let from_border = content_top + lb.baseline_from_content_top();
            return Some(SynthesizedBaseline {
                offset_from_border_box_top: from_border,
                offset_from_margin_box_top: from_border + mt,
                source: BaselineSource::InFlowLineBox,
                contributing_node_id: node.id,
            });
        }

        // Otherwise recurse into in-flow children in forward (`First`) or reverse (`Last`) order.
        let iter: Box<dyn Iterator<Item = &BaselineBoxNode>> = match kind {
            BaselineKind::First => Box::new(node.children.iter()),
            BaselineKind::Last => Box::new(node.children.iter().rev()),
        };

        for child in iter {
            if let Some(child_base) = self.try_natural_baseline(child, kind) {
                let from_border =
                    content_top + child.rect.y + child_base.offset_from_border_box_top;
                return Some(SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::InFlowChild,
                    contributing_node_id: child_base.contributing_node_id,
                });
            }
        }

        None
    }

    fn find_flex_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);

        // CSS Flexbox 1 §8.5 / Box Alignment 3 §9.1:
        // 1. If any items on the first/last flex line participate in baseline alignment,
        //    the container's baseline is their shared alignment baseline.
        if !node.baseline_aligned_child_indices.is_empty() {
            let chosen_idx = match kind {
                BaselineKind::First => *node.baseline_aligned_child_indices.first()?,
                BaselineKind::Last => *node.baseline_aligned_child_indices.last()?,
            };
            if let Some(child) = node.children.get(chosen_idx) {
                let child_base = self.synthesize(child, kind);
                let from_border =
                    content_top + child.rect.y + child_base.offset_from_border_box_top;
                return Some(SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::FlexBaselineAlignedItem,
                    contributing_node_id: child_base.contributing_node_id,
                });
            }
        }

        // 2. Otherwise use the first (`First`) or last (`Last`) flex item in flex order.
        let child = match kind {
            BaselineKind::First => node.children.first()?,
            BaselineKind::Last => node.children.last()?,
        };
        let child_base = self.synthesize(child, kind);
        let from_border = content_top + child.rect.y + child_base.offset_from_border_box_top;
        Some(SynthesizedBaseline {
            offset_from_border_box_top: from_border,
            offset_from_margin_box_top: from_border + mt,
            source: BaselineSource::FlexEdgeItem,
            contributing_node_id: child_base.contributing_node_id,
        })
    }

    fn find_grid_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);

        // Identify target row track (minimum row for `First`, maximum row for `Last`).
        let target_row = if node.grid_child_rows.len() == node.children.len()
            && !node.grid_child_rows.is_empty()
        {
            match kind {
                BaselineKind::First => node.grid_child_rows.iter().copied().min(),
                BaselineKind::Last => node.grid_child_rows.iter().copied().max(),
            }
        } else {
            None
        };

        // 1. Prefer baseline-aligned items in the target row track.
        for &idx in &node.baseline_aligned_child_indices {
            if let Some(child) = node.children.get(idx) {
                let row_matches = target_row.is_none_or(|tr| {
                    node.grid_child_rows.get(idx).copied() == Some(tr)
                });
                if row_matches {
                    let cb = self.synthesize(child, kind);
                    let from_border = content_top + child.rect.y + cb.offset_from_border_box_top;
                    return Some(SynthesizedBaseline {
                        offset_from_border_box_top: from_border,
                        offset_from_margin_box_top: from_border + mt,
                        source: BaselineSource::GridTrackBaseline,
                        contributing_node_id: cb.contributing_node_id,
                    });
                }
            }
        }

        // 2. Otherwise pick the first (or last) item in the target row track.
        let matching_indices: Vec<usize> = (0..node.children.len())
            .filter(|&i| {
                target_row.is_none_or(|tr| node.grid_child_rows.get(i).copied() == Some(tr))
            })
            .collect();
        let chosen_idx = match kind {
            BaselineKind::First => matching_indices.first().copied(),
            BaselineKind::Last => matching_indices.last().copied(),
        }?;
        let child = &node.children[chosen_idx];
        let cb = self.synthesize(child, kind);
        let from_border = content_top + child.rect.y + cb.offset_from_border_box_top;
        Some(SynthesizedBaseline {
            offset_from_border_box_top: from_border,
            offset_from_margin_box_top: from_border + mt,
            source: BaselineSource::GridTrackBaseline,
            contributing_node_id: cb.contributing_node_id,
        })
    }

    fn find_table_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);

        if !node.table_row_baselines.is_empty() {
            let row_b = match kind {
                BaselineKind::First => *node.table_row_baselines.first()?,
                BaselineKind::Last => *node.table_row_baselines.last()?,
            };
            let from_border = content_top + sanitize_finite(row_b);
            return Some(SynthesizedBaseline {
                offset_from_border_box_top: from_border,
                offset_from_margin_box_top: from_border + mt,
                source: BaselineSource::TableRowBaseline,
                contributing_node_id: node.id,
            });
        }

        let iter: Box<dyn Iterator<Item = &BaselineBoxNode>> = match kind {
            BaselineKind::First => Box::new(node.children.iter()),
            BaselineKind::Last => Box::new(node.children.iter().rev()),
        };
        for row_child in iter {
            if let Some(rb) = self.try_natural_baseline(row_child, kind) {
                let from_border = content_top + row_child.rect.y + rb.offset_from_border_box_top;
                return Some(SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::TableRowBaseline,
                    contributing_node_id: rb.contributing_node_id,
                });
            }
        }
        None
    }

    fn find_table_row_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        if node.children.is_empty() {
            return None;
        }
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);
        // A table row's baseline is the maximum baseline offset across its baseline-aligned cells.
        let mut best_offset: Option<(f64, u64)> = None;
        for cell in &node.children {
            let cb = self.synthesize(cell, kind);
            let offset = content_top + cell.rect.y + cb.offset_from_border_box_top;
            match best_offset {
                None => best_offset = Some((offset, cb.contributing_node_id)),
                Some((prev, _)) if offset > prev => {
                    best_offset = Some((offset, cb.contributing_node_id))
                }
                _ => {}
            }
        }
        let (from_border, cid) = best_offset?;
        Some(SynthesizedBaseline {
            offset_from_border_box_top: from_border,
            offset_from_margin_box_top: from_border + mt,
            source: BaselineSource::TableRowBaseline,
            contributing_node_id: cid,
        })
    }

    fn find_multicol_baseline(
        &self,
        node: &BaselineBoxNode,
        kind: BaselineKind,
    ) -> Option<SynthesizedBaseline> {
        let content_top = node.content_top_inset();
        let mt = sanitize_finite(node.margin.top);
        let iter: Box<dyn Iterator<Item = &BaselineBoxNode>> = match kind {
            BaselineKind::First => Box::new(node.children.iter()),
            BaselineKind::Last => Box::new(node.children.iter().rev()),
        };
        for col in iter {
            if let Some(cb) = self.try_natural_baseline(col, kind) {
                let from_border = content_top + col.rect.y + cb.offset_from_border_box_top;
                return Some(SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::MultiColumnEdge,
                    contributing_node_id: cb.contributing_node_id,
                });
            }
        }
        None
    }

    /// Synthesizes a fallback edge baseline when a box has no natural in-flow baseline.
    fn synthesize_fallback_edge(&self, node: &BaselineBoxNode) -> SynthesizedBaseline {
        let mt = sanitize_finite(node.margin.top);
        let mb = sanitize_finite(node.margin.bottom);
        match node.kind {
            // CSS 2.2 §10.8.1 & Box Alignment 3 §9.3: inline-block and replaced elements
            // synthesize from their bottom margin edge!
            BoxFormattingKind::InlineBlock | BoxFormattingKind::Replaced => {
                let from_border = node.rect.height + mb;
                SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::SynthesizedMarginEdge,
                    contributing_node_id: node.id,
                }
            }
            // Empty tables and scroll containers synthesize from their bottom border edge.
            BoxFormattingKind::Table | BoxFormattingKind::TableRow => {
                let from_border = node.rect.height;
                SynthesizedBaseline {
                    offset_from_border_box_top: from_border,
                    offset_from_margin_box_top: from_border + mt,
                    source: BaselineSource::SynthesizedBorderEdge,
                    contributing_node_id: node.id,
                }
            }
            // Block / Flex / Grid / TableCell / MultiColumn fallback to bottom content edge
            // (or margin edge if overflow != visible).
            _ => {
                if node.has_non_visible_overflow() {
                    let from_border = node.rect.height + mb;
                    SynthesizedBaseline {
                        offset_from_border_box_top: from_border,
                        offset_from_margin_box_top: from_border + mt,
                        source: BaselineSource::SynthesizedMarginEdge,
                        contributing_node_id: node.id,
                    }
                } else {
                    let from_border = node.content_bottom_from_border_top();
                    SynthesizedBaseline {
                        offset_from_border_box_top: from_border,
                        offset_from_margin_box_top: from_border + mt,
                        source: BaselineSource::SynthesizedContentEdge,
                        contributing_node_id: node.id,
                    }
                }
            }
        }
    }

    /// Aligns a slice of sibling boxes along their shared `First` or `Last` baseline,
    /// computing the shared ascent, shared descent, total line height, and each sibling's Y shift.
    pub fn align_siblings(
        &self,
        siblings: &[BaselineBoxNode],
        kind: BaselineKind,
    ) -> BaselineAlignmentResult {
        if siblings.is_empty() {
            return BaselineAlignmentResult {
                kind,
                shared_ascent: 0.0,
                shared_descent: 0.0,
                line_height: 0.0,
                items: Vec::new(),
            };
        }

        let mut synthesized: Vec<(SynthesizedBaseline, f64)> = Vec::with_capacity(siblings.len());
        let mut max_ascent = 0.0_f64;
        let mut max_descent = 0.0_f64;

        for node in siblings {
            let base = self.synthesize(node, kind);
            let margin_h = (node.rect.height + node.margin.vertical()).max(0.0);
            let ascent = base.offset_from_margin_box_top.max(0.0);
            let descent = (margin_h - ascent).max(0.0);
            max_ascent = max_ascent.max(ascent);
            max_descent = max_descent.max(descent);
            synthesized.push((base, margin_h));
        }

        let items = siblings
            .iter()
            .zip(synthesized)
            .map(|(node, (base, margin_h))| {
                let ascent = base.offset_from_margin_box_top.max(0.0);
                AlignedBaselineItem {
                    node_id: node.id,
                    baseline_from_margin_top: ascent,
                    margin_box_height: margin_h,
                    y_shift: (max_ascent - ascent).max(0.0),
                    source: base.source,
                }
            })
            .collect();

        BaselineAlignmentResult {
            kind,
            shared_ascent: max_ascent,
            shared_descent: max_descent,
            line_height: max_ascent + max_descent,
            items,
        }
    }
}

// ----------------------------------------------------------------------------
// Intrinsic Sizing, `fit-content(<len|pct>)` & `aspect-ratio` Transfer
// ----------------------------------------------------------------------------

/// Argument to CSS `fit-content(<length-percentage>)` (CSS Sizing 3/4).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FitContentConstraint {
    /// Definite pixel limit `fit-content(300px)`.
    Length(f64),
    /// Percentage of containing block `fit-content(50%)`.
    Percent(f64),
    /// Linear `fit-content(calc(px + pct%))`.
    Calc { px: f64, percent: f64 },
    /// Bare `fit-content` keyword (uses available containing-block size).
    #[default]
    Available,
}

impl FitContentConstraint {
    /// Resolves the limit argument against an optional containing-block extent.
    pub fn resolve_limit(self, containing_block: Option<f64>) -> Option<f64> {
        match self {
            Self::Length(px) => Some(sanitize_non_negative(px)),
            Self::Percent(pct) => {
                containing_block.map(|cb| sanitize_non_negative(cb * (pct / 100.0)))
            }
            Self::Calc { px, percent } => {
                if approx_eq(percent, 0.0) {
                    Some(sanitize_non_negative(px))
                } else {
                    containing_block.map(|cb| sanitize_non_negative(px + cb * (percent / 100.0)))
                }
            }
            Self::Available => containing_block.map(sanitize_non_negative),
        }
    }
}

/// CSS Sizing 3/4 size keyword or definite length-percentage.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SizingKeyword {
    #[default]
    Auto,
    MinContent,
    MaxContent,
    FitContent(FitContentConstraint),
    Stretch,
    Definite(LengthPercentage),
}

impl SizingKeyword {
    /// Returns `true` if this sizing specification is `Auto`.
    #[inline]
    pub const fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// CSS `aspect-ratio` specification (`<ratio>` or `auto <ratio>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectRatio {
    /// Numerator (inline / width component).
    pub width: f64,
    /// Denominator (block / height component).
    pub height: f64,
    /// True for `aspect-ratio: auto <ratio>` (prefers natural ratio on replaced elements).
    pub auto_and_ratio: bool,
}

impl AspectRatio {
    /// Creates a validated aspect ratio `width / height`.
    pub fn new(width: f64, height: f64) -> Result<Self, TableLayoutError> {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(TableLayoutError::InvalidAspectRatio { width, height });
        }
        Ok(Self {
            width,
            height,
            auto_and_ratio: false,
        })
    }

    /// Creates an `aspect-ratio: auto <width>/<height>` specification.
    pub fn auto_with_fallback(width: f64, height: f64) -> Result<Self, TableLayoutError> {
        let mut r = Self::new(width, height)?;
        r.auto_and_ratio = true;
        Ok(r)
    }

    /// Numeric ratio `width / height`.
    #[inline]
    pub fn ratio(self) -> f64 {
        self.width / self.height
    }

    /// Converts an inline size to a block size: `inline / (w / h)`.
    #[inline]
    pub fn inline_to_block(self, inline_size: f64) -> f64 {
        sanitize_non_negative(inline_size * (self.height / self.width))
    }

    /// Converts a block size to an inline size: `block * (w / h)`.
    #[inline]
    pub fn block_to_inline(self, block_size: f64) -> f64 {
        sanitize_non_negative(block_size * (self.width / self.height))
    }
}

/// Input parameters for `IntrinsicSizingSolver::solve`.
#[derive(Debug, Clone, PartialEq)]
pub struct IntrinsicSizeInput {
    pub min_content_width: f64,
    pub max_content_width: f64,
    pub min_content_height: f64,
    pub max_content_height: f64,
    pub width: SizingKeyword,
    pub height: SizingKeyword,
    pub min_width: SizingKeyword,
    pub max_width: Option<SizingKeyword>,
    pub min_height: SizingKeyword,
    pub max_height: Option<SizingKeyword>,
    pub aspect_ratio: Option<AspectRatio>,
    /// Natural aspect ratio for replaced elements (e.g. `<img>`, `<video>`).
    pub natural_aspect_ratio: Option<AspectRatio>,
    pub box_sizing: BoxSizingMode,
    pub overflow_x: OverflowMode,
    pub overflow_y: OverflowMode,
    pub padding: EdgeInsets,
    pub border: EdgeInsets,
    pub containing_block_width: Option<f64>,
    pub containing_block_height: Option<f64>,
    pub is_replaced: bool,
}

impl Default for IntrinsicSizeInput {
    fn default() -> Self {
        Self {
            min_content_width: 0.0,
            max_content_width: 0.0,
            min_content_height: 0.0,
            max_content_height: 0.0,
            width: SizingKeyword::Auto,
            height: SizingKeyword::Auto,
            min_width: SizingKeyword::Auto,
            max_width: None,
            min_height: SizingKeyword::Auto,
            max_height: None,
            aspect_ratio: None,
            natural_aspect_ratio: None,
            box_sizing: BoxSizingMode::ContentBox,
            overflow_x: OverflowMode::Visible,
            overflow_y: OverflowMode::Visible,
            padding: EdgeInsets::default(),
            border: EdgeInsets::default(),
            containing_block_width: None,
            containing_block_height: None,
            is_replaced: false,
        }
    }
}

/// Output of `IntrinsicSizingSolver::solve`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedIntrinsicSize {
    pub content_width: f64,
    pub content_height: f64,
    pub border_box_width: f64,
    pub border_box_height: f64,
    pub min_content_contribution: f64,
    pub max_content_contribution: f64,
    pub transferred_min_width: Option<f64>,
    pub transferred_max_width: Option<f64>,
    pub transferred_min_height: Option<f64>,
    pub transferred_max_height: Option<f64>,
    pub aspect_ratio_applied: bool,
    pub fit_content_clamped: bool,
}

/// CSS Sizing Level 3/4 solver for `fit-content(<len|pct>)` and `aspect-ratio` intrinsic transfer.
#[derive(Debug, Clone, Copy, Default)]
pub struct IntrinsicSizingSolver;

impl IntrinsicSizingSolver {
    /// Creates a new `IntrinsicSizingSolver`.
    pub const fn new() -> Self {
        Self
    }

    /// Evaluates CSS `fit-content(<arg>) = min(max_content, max(min_content, arg))`.
    ///
    /// Returns `(resolved_size, was_clamped_by_argument)`.
    pub fn evaluate_fit_content(
        &self,
        min_content: f64,
        max_content: f64,
        constraint: FitContentConstraint,
        containing_block: Option<f64>,
    ) -> (f64, bool) {
        let min_c = sanitize_non_negative(min_content);
        let max_c = sanitize_non_negative(max_content).max(min_c);
        match constraint.resolve_limit(containing_block) {
            Some(arg) => {
                let result = max_c.min(min_c.max(arg));
                let clamped = arg < max_c - GRID_TABLES_EPSILON;
                (result, clamped)
            }
            // If containing block is indefinite for a percentage/available fit-content, fall back to max-content.
            None => (max_c, false),
        }
    }

    /// Resolves content-box and border-box dimensions with `fit-content()` and CSS Sizing 4 §5
    /// `aspect-ratio` intrinsic transfer (including transferred min/max constraints and
    /// `box-sizing: border-box` vs `content-box` ratio box mapping).
    pub fn solve(
        &self,
        input: &IntrinsicSizeInput,
    ) -> Result<ResolvedIntrinsicSize, TableLayoutError> {
        // Validate any supplied aspect ratio.
        let effective_ratio = self.select_effective_ratio(input)?;

        let padding = input.padding.non_negative();
        let border = input.border.non_negative();
        let h_chrome = padding.horizontal() + border.horizontal();
        let v_chrome = padding.vertical() + border.vertical();

        let min_cw = sanitize_non_negative(input.min_content_width);
        let max_cw = sanitize_non_negative(input.max_content_width).max(min_cw);
        let min_ch = sanitize_non_negative(input.min_content_height);
        let max_ch = sanitize_non_negative(input.max_content_height).max(min_ch);

        // Helper to resolve a SizingKeyword into a content-box dimension.
        let resolve_kw = |kw: SizingKeyword,
                          min_c: f64,
                          max_c: f64,
                          cb: Option<f64>,
                          chrome: f64|
         -> (Option<f64>, bool) {
            match kw {
                SizingKeyword::Auto => (None, false),
                SizingKeyword::MinContent => (Some(min_c), false),
                SizingKeyword::MaxContent => (Some(max_c), false),
                SizingKeyword::FitContent(fc) => {
                    let cb_inner = cb.map(|v| (v - chrome).max(0.0));
                    let (val, clamped) = self.evaluate_fit_content(min_c, max_c, fc, cb_inner);
                    (Some(val), clamped)
                }
                SizingKeyword::Stretch => {
                    let val = cb.map(|v| (v - chrome).max(0.0));
                    (val, false)
                }
                SizingKeyword::Definite(lp) => {
                    let resolved = lp.resolve(cb).map(|raw| match input.box_sizing {
                        BoxSizingMode::ContentBox => raw,
                        BoxSizingMode::BorderBox => (raw - chrome).max(0.0),
                    });
                    (resolved, false)
                }
            }
        };

        let (mut pref_w, fit_w_clamped) = resolve_kw(
            input.width,
            min_cw,
            max_cw,
            input.containing_block_width,
            h_chrome,
        );
        let (mut pref_h, fit_h_clamped) = resolve_kw(
            input.height,
            min_ch,
            max_ch,
            input.containing_block_height,
            v_chrome,
        );
        let fit_content_clamped = fit_w_clamped || fit_h_clamped;

        let explicit_min_w = resolve_kw(
            input.min_width,
            min_cw,
            max_cw,
            input.containing_block_width,
            h_chrome,
        )
        .0;
        let explicit_max_w = input.max_width.and_then(|kw| {
            resolve_kw(kw, min_cw, max_cw, input.containing_block_width, h_chrome).0
        });
        let explicit_min_h = resolve_kw(
            input.min_height,
            min_ch,
            max_ch,
            input.containing_block_height,
            v_chrome,
        )
        .0;
        let explicit_max_h = input.max_height.and_then(|kw| {
            resolve_kw(kw, min_ch, max_ch, input.containing_block_height, v_chrome).0
        });

        // Compute transferred min/max constraints through `aspect-ratio` (CSS Sizing 4 §5.2).
        let mut transferred_min_w = None;
        let mut transferred_max_w = None;
        let mut transferred_min_h = None;
        let mut transferred_max_h = None;

        let transfer_w_to_h = |ratio: AspectRatio, content_w: f64| -> f64 {
            match input.box_sizing {
                BoxSizingMode::ContentBox => ratio.inline_to_block(content_w),
                BoxSizingMode::BorderBox => {
                    let border_w = content_w + h_chrome;
                    let border_h = ratio.inline_to_block(border_w);
                    (border_h - v_chrome).max(0.0)
                }
            }
        };
        let transfer_h_to_w = |ratio: AspectRatio, content_h: f64| -> f64 {
            match input.box_sizing {
                BoxSizingMode::ContentBox => ratio.block_to_inline(content_h),
                BoxSizingMode::BorderBox => {
                    let border_h = content_h + v_chrome;
                    let border_w = ratio.block_to_inline(border_h);
                    (border_w - h_chrome).max(0.0)
                }
            }
        };

        if let Some(ratio) = effective_ratio {
            if pref_w.is_none() {
                if let Some(mh) = explicit_min_h {
                    transferred_min_w = Some(transfer_h_to_w(ratio, mh));
                }
                if let Some(mxh) = explicit_max_h {
                    transferred_max_w = Some(transfer_h_to_w(ratio, mxh));
                }
            }
            if pref_h.is_none() {
                if let Some(mw) = explicit_min_w {
                    transferred_min_h = Some(transfer_w_to_h(ratio, mw));
                }
                if let Some(mxw) = explicit_max_w {
                    transferred_max_h = Some(transfer_w_to_h(ratio, mxw));
                }
            }
        }

        // Apply CSS Sizing 4 §5 aspect-ratio preferred size transfer when one axis is auto.
        let mut aspect_ratio_applied = false;
        if let Some(ratio) = effective_ratio {
            match (pref_w, pref_h) {
                (Some(w), None) => {
                    let clamped_w = Self::clamp_axis(w, explicit_min_w, explicit_max_w);
                    let mut h = transfer_w_to_h(ratio, clamped_w);
                    // Automatic minimum block size: if `overflow-y: visible` and `min-height: auto`,
                    // non-replaced boxes do not shrink below `min_content_height` (CSS Sizing 4 §5.2.1).
                    if !input.is_replaced
                        && input.min_height.is_auto()
                        && !input.overflow_y.is_non_visible()
                    {
                        h = h.max(min_ch);
                    }
                    pref_w = Some(clamped_w);
                    pref_h = Some(h);
                    aspect_ratio_applied = true;
                }
                (None, Some(h)) => {
                    let clamped_h = Self::clamp_axis(h, explicit_min_h, explicit_max_h);
                    let mut w = transfer_h_to_w(ratio, clamped_h);
                    if !input.is_replaced
                        && input.min_width.is_auto()
                        && !input.overflow_x.is_non_visible()
                    {
                        w = w.max(min_cw);
                    }
                    pref_w = Some(w);
                    pref_h = Some(clamped_h);
                    aspect_ratio_applied = true;
                }
                (None, None) => {
                    // Both auto: resolve inline size first (stretch/shrink-to-fit), then transfer to block.
                    let base_w = match input.containing_block_width {
                        Some(cb_w) => (cb_w - h_chrome).max(0.0).min(max_cw).max(min_cw),
                        None => max_cw,
                    };
                    let eff_min_w = Self::merge_min(explicit_min_w, transferred_min_w);
                    let eff_max_w = Self::merge_max(explicit_max_w, transferred_max_w);
                    let w = Self::clamp_axis(base_w, eff_min_w, eff_max_w);
                    let mut h = transfer_w_to_h(ratio, w);
                    if !input.is_replaced
                        && input.min_height.is_auto()
                        && !input.overflow_y.is_non_visible()
                    {
                        h = h.max(min_ch);
                    }
                    pref_w = Some(w);
                    pref_h = Some(h);
                    aspect_ratio_applied = true;
                }
                (Some(_), Some(_)) => {
                    // Both axes definite: aspect-ratio does not override explicit preferred sizes.
                }
            }
        }

        // Finalize content width and height with min/max clamping.
        let eff_min_w = Self::merge_min(explicit_min_w, transferred_min_w);
        let eff_max_w = Self::merge_max(explicit_max_w, transferred_max_w);
        let eff_min_h = Self::merge_min(explicit_min_h, transferred_min_h);
        let eff_max_h = Self::merge_max(explicit_max_h, transferred_max_h);

        let raw_w = pref_w.unwrap_or_else(|| match input.containing_block_width {
            Some(cb_w) => (cb_w - h_chrome).max(0.0).min(max_cw).max(min_cw),
            None => max_cw,
        });
        let raw_h = pref_h.unwrap_or(max_ch);

        let content_width = Self::clamp_axis(raw_w, eff_min_w, eff_max_w);
        let content_height = Self::clamp_axis(raw_h, eff_min_h, eff_max_h);

        let border_box_width = content_width + h_chrome;
        let border_box_height = content_height + v_chrome;

        // Compute outer min-content and max-content inline contributions (border-box).
        let (min_contrib, max_contrib) = match input.width {
            SizingKeyword::Definite(LengthPercentage::Px(px)) => {
                let b = match input.box_sizing {
                    BoxSizingMode::BorderBox => sanitize_non_negative(px),
                    BoxSizingMode::ContentBox => sanitize_non_negative(px) + h_chrome,
                };
                (b, b)
            }
            SizingKeyword::FitContent(fc) => {
                let (fc_w, _) = self.evaluate_fit_content(
                    min_cw,
                    max_cw,
                    fc,
                    input.containing_block_width.map(|v| (v - h_chrome).max(0.0)),
                );
                (min_cw + h_chrome, fc_w + h_chrome)
            }
            _ => {
                if aspect_ratio_applied && input.height != SizingKeyword::Auto {
                    (border_box_width, border_box_width)
                } else {
                    (min_cw + h_chrome, max_cw + h_chrome)
                }
            }
        };

        Ok(ResolvedIntrinsicSize {
            content_width,
            content_height,
            border_box_width,
            border_box_height,
            min_content_contribution: min_contrib,
            max_content_contribution: max_contrib.max(min_contrib),
            transferred_min_width: transferred_min_w,
            transferred_max_width: transferred_max_w,
            transferred_min_height: transferred_min_h,
            transferred_max_height: transferred_max_h,
            aspect_ratio_applied,
            fit_content_clamped,
        })
    }

    fn select_effective_ratio(
        &self,
        input: &IntrinsicSizeInput,
    ) -> Result<Option<AspectRatio>, TableLayoutError> {
        if let Some(ar) = input.aspect_ratio {
            if !ar.width.is_finite()
                || !ar.height.is_finite()
                || ar.width <= 0.0
                || ar.height <= 0.0
            {
                return Err(TableLayoutError::InvalidAspectRatio {
                    width: ar.width,
                    height: ar.height,
                });
            }
            if ar.auto_and_ratio
                && input.is_replaced
                && let Some(nat) = input.natural_aspect_ratio
            {
                return Ok(Some(nat));
            }
            return Ok(Some(ar));
        }
        if input.is_replaced {
            return Ok(input.natural_aspect_ratio);
        }
        Ok(None)
    }

    #[inline]
    fn merge_min(a: Option<f64>, b: Option<f64>) -> Option<f64> {
        match (a, b) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        }
    }

    #[inline]
    fn merge_max(a: Option<f64>, b: Option<f64>) -> Option<f64> {
        match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        }
    }

    #[inline]
    fn clamp_axis(val: f64, min_v: Option<f64>, max_v: Option<f64>) -> f64 {
        let mut out = sanitize_non_negative(val);
        if let Some(mx) = max_v {
            out = out.min(sanitize_non_negative(mx));
        }
        if let Some(mn) = min_v {
            out = out.max(sanitize_non_negative(mn));
        }
        out
    }
}

// ============================================================================
// Section 6: Unified Coordinator & Layout Integrity Verification
// ============================================================================

/// Integrity violation detected when auditing a resolved table or multi-column layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutIntegrityViolation {
    pub subsystem: &'static str,
    pub message: String,
}

/// Summary report from `GridSubgridTableCoordinator::audit_table`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableIntegrityReport {
    pub is_valid: bool,
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub violations: Vec<LayoutIntegrityViolation>,
}

/// Combined output when solving a collapsed-border CSS table with full border & paint geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct FullTableLayoutBundle {
    pub resolved_grid: ResolvedTableGrid,
    pub collapsed_borders: Option<CollapsedBorderGrid>,
    pub paint_segments: Vec<BorderPaintSegment>,
    pub integrity: TableIntegrityReport,
}

/// Ergonomic facade uniting CSS Tables 3, `border-collapse`, Multi-Column 1, Baseline Synthesis,
/// and Intrinsic Sizing with built-in integrity verification.
#[derive(Debug, Clone, Default)]
pub struct GridSubgridTableCoordinator {
    pub table_engine: TableLayoutEngine,
    pub border_resolver: BorderCollapseResolver,
    pub multicol_solver: MultiColumnSolver,
    pub baseline_synthesizer: BaselineSynthesizer,
    pub intrinsic_solver: IntrinsicSizingSolver,
}

impl GridSubgridTableCoordinator {
    /// Creates a new coordinator with default solver configurations.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs full table layout, optional `border-collapse` matrix & paint segment generation,
    /// and structural integrity verification in a single call.
    pub fn layout_table_bundle(
        &self,
        spec: &TableSpec,
        available_width: f64,
        available_height: Option<f64>,
        border_inputs: Option<&TableBorderInputs>,
    ) -> Result<FullTableLayoutBundle, TableLayoutError> {
        let resolved_grid = self
            .table_engine
            .layout(spec, available_width, available_height)?;

        let (collapsed_borders, paint_segments) =
            if spec.border_model == BorderModel::Collapse
                && let Some(inputs) = border_inputs
            {
                let occ = OccupancyGrid::build(spec, DEFAULT_MAX_TABLE_ROWS, DEFAULT_MAX_TABLE_COLS)?;
                let cb_grid =
                    self.border_resolver
                        .resolve_grid(&occ, inputs, spec.writing_direction);
                let segs = cb_grid.build_paint_segments(&resolved_grid);
                (Some(cb_grid), segs)
            } else {
                (None, Vec::new())
            };

        let integrity = self.audit_table(&resolved_grid);

        Ok(FullTableLayoutBundle {
            resolved_grid,
            collapsed_borders,
            paint_segments,
            integrity,
        })
    }

    /// Audits a `ResolvedTableGrid` for finite coordinates, monotonic tracks, and non-overlapping cells.
    pub fn audit_table(&self, resolved: &ResolvedTableGrid) -> TableIntegrityReport {
        let mut violations = Vec::new();

        if !resolved.wrapper_rect.width.is_finite() || !resolved.wrapper_rect.height.is_finite() {
            violations.push(LayoutIntegrityViolation {
                subsystem: "table",
                message: "non-finite wrapper dimensions".to_string(),
            });
        }

        for col in &resolved.columns {
            if !col.used_width.is_finite() || col.used_width < 0.0 || !col.x_offset.is_finite() {
                violations.push(LayoutIntegrityViolation {
                    subsystem: "table.columns",
                    message: format!("invalid track metrics on column {}", col.index),
                });
            }
        }

        let mut prev_y = -1.0_f64;
        for row in &resolved.rows {
            if !row.used_height.is_finite() || row.used_height < 0.0 || !row.y_offset.is_finite() {
                violations.push(LayoutIntegrityViolation {
                    subsystem: "table.rows",
                    message: format!("invalid track metrics on row {}", row.index),
                });
            }
            if !row.collapsed && row.y_offset + GRID_TABLES_EPSILON < prev_y {
                violations.push(LayoutIntegrityViolation {
                    subsystem: "table.rows",
                    message: format!("non-monotonic y_offset on row {}", row.index),
                });
            }
            if !row.collapsed {
                prev_y = row.y_offset + row.used_height;
            }
        }

        // Check cell finiteness and pair-wise non-overlap (skip O(N^2) check for huge stress tables).
        for cell in &resolved.cells {
            if !cell.border_rect.x.is_finite()
                || !cell.border_rect.y.is_finite()
                || !cell.border_rect.width.is_finite()
                || !cell.border_rect.height.is_finite()
            {
                violations.push(LayoutIntegrityViolation {
                    subsystem: "table.cells",
                    message: format!("non-finite rect on cell {}", cell.cell_id),
                });
            }
        }
        if resolved.cells.len() <= 2_048 && !resolved.has_no_overlapping_cells() {
            violations.push(LayoutIntegrityViolation {
                subsystem: "table.cells",
                message: "overlapping cell border rects detected".to_string(),
            });
        }

        // Verify track index uniqueness with BTreeMap summary.
        let mut by_row_group: BTreeMap<usize, usize> = BTreeMap::new();
        for row in &resolved.rows {
            *by_row_group.entry(row.row_group_index).or_insert(0) += 1;
        }
        let total_grouped_rows: usize = by_row_group.values().sum();
        if total_grouped_rows != resolved.row_count {
            violations.push(LayoutIntegrityViolation {
                subsystem: "table.row_groups",
                message: format!(
                    "row group sum {total_grouped_rows} != row_count {}",
                    resolved.row_count
                ),
            });
        }

        TableIntegrityReport {
            is_valid: violations.is_empty(),
            row_count: resolved.row_count,
            col_count: resolved.col_count,
            cell_count: resolved.cells.len(),
            violations,
        }
    }
}

// ============================================================================
// Section 7: Table Pagination (Repeating thead/tfoot), Hit-Testing & Bridges
// ============================================================================

/// Configuration for fragmenting a resolved table across page or column breaks
/// with repeating `thead` and `tfoot` row groups (CSS Tables 3 §5 / Fragmentation 3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TablePaginationConfig {
    /// Maximum available block height per page/fragment.
    pub page_height: f64,
    /// Repeat `TableRowGroupKind::Header` rows at the top of every page if they fit.
    pub repeat_header_group: bool,
    /// Repeat `TableRowGroupKind::Footer` rows at the bottom of every page if they fit.
    pub repeat_footer_group: bool,
    /// Avoid breaking inside a `rowspan > 1` cell cluster whenever it fits on a fresh page.
    pub avoid_splitting_rowspans: bool,
}

impl TablePaginationConfig {
    /// Creates a standard pagination config for a given `page_height`.
    pub fn new(page_height: f64) -> Self {
        Self {
            page_height: sanitize_non_negative(page_height),
            repeat_header_group: true,
            repeat_footer_group: true,
            avoid_splitting_rowspans: true,
        }
    }
}

/// A single paginated slice of a `ResolvedTableGrid`.
#[derive(Debug, Clone, PartialEq)]
pub struct TablePageSlice {
    pub page_index: usize,
    pub repeated_header_rows: Vec<usize>,
    pub body_rows: Vec<usize>,
    pub repeated_footer_rows: Vec<usize>,
    pub used_height: f64,
    /// True if a single body row or atomic rowspan cluster exceeded `page_height` and was forced.
    pub forced_overflow: bool,
}

/// Complete pagination result produced by `TablePaginator::paginate`.
#[derive(Debug, Clone, PartialEq)]
pub struct PaginatedTableResult {
    pub pages: Vec<TablePageSlice>,
    pub header_repeated: bool,
    pub footer_repeated: bool,
    pub total_body_rows: usize,
}

/// CSS Tables 3 / Fragmentation 3 table paginator with repeating `thead`/`tfoot` support.
#[derive(Debug, Clone, Copy, Default)]
pub struct TablePaginator;

impl TablePaginator {
    /// Creates a new `TablePaginator`.
    pub const fn new() -> Self {
        Self
    }

    /// Paginates `resolved` into `TablePageSlice`s fitting within `config.page_height`.
    pub fn paginate(
        &self,
        resolved: &ResolvedTableGrid,
        config: TablePaginationConfig,
    ) -> Result<PaginatedTableResult, TableLayoutError> {
        if !config.page_height.is_finite() || config.page_height <= 0.0 {
            return Err(TableLayoutError::InvalidConstraint {
                field: "page_height",
                value: config.page_height,
            });
        }

        let header_rows: Vec<usize> = resolved
            .rows
            .iter()
            .filter(|r| !r.collapsed && r.row_group_kind == TableRowGroupKind::Header)
            .map(|r| r.index)
            .collect();
        let body_rows: Vec<usize> = resolved
            .rows
            .iter()
            .filter(|r| !r.collapsed && r.row_group_kind == TableRowGroupKind::Body)
            .map(|r| r.index)
            .collect();
        let footer_rows: Vec<usize> = resolved
            .rows
            .iter()
            .filter(|r| !r.collapsed && r.row_group_kind == TableRowGroupKind::Footer)
            .map(|r| r.index)
            .collect();

        let header_h: f64 = header_rows.iter().map(|&r| resolved.rows[r].used_height).sum();
        let footer_h: f64 = footer_rows.iter().map(|&r| resolved.rows[r].used_height).sum();

        // CSS Tables 3 §5: only repeat header/footer if they leave positive room for body rows
        // (spec recommends <= 25%..50%; we require header + footer < page_height).
        let can_repeat_header = config.repeat_header_group
            && !header_rows.is_empty()
            && header_h < config.page_height - GRID_TABLES_EPSILON;
        let can_repeat_footer = config.repeat_footer_group
            && !footer_rows.is_empty()
            && (if can_repeat_header { header_h } else { 0.0 }) + footer_h
                < config.page_height - GRID_TABLES_EPSILON;

        let reserved_h = (if can_repeat_header { header_h } else { 0.0 })
            + (if can_repeat_footer { footer_h } else { 0.0 });
        let body_budget = (config.page_height - reserved_h).max(GRID_TABLES_EPSILON);

        // Compute atomic row clusters when `avoid_splitting_rowspans` is enabled.
        let mut row_end_extent: HashMap<usize, usize> = HashMap::new();
        if config.avoid_splitting_rowspans {
            for cell in &resolved.cells {
                if !cell.is_collapsed && cell.rowspan > 1 {
                    let end_r = cell.row + cell.rowspan - 1;
                    let entry = row_end_extent.entry(cell.row).or_insert(end_r);
                    *entry = (*entry).max(end_r);
                }
            }
        }

        let mut clusters: Vec<(Vec<usize>, f64)> = Vec::new();
        let mut i = 0usize;
        while i < body_rows.len() {
            let start_r = body_rows[i];
            let mut cluster_end_r = row_end_extent.get(&start_r).copied().unwrap_or(start_r);
            let mut cluster_rows = vec![start_r];
            let mut cluster_h = resolved.rows[start_r].used_height;
            i += 1;
            while i < body_rows.len() && body_rows[i] <= cluster_end_r {
                let next_r = body_rows[i];
                if let Some(&ext) = row_end_extent.get(&next_r) {
                    cluster_end_r = cluster_end_r.max(ext);
                }
                cluster_rows.push(next_r);
                cluster_h += resolved.rows[next_r].used_height;
                i += 1;
            }
            clusters.push((cluster_rows, cluster_h));
        }

        let mut pages: Vec<TablePageSlice> = Vec::new();
        if clusters.is_empty() {
            pages.push(TablePageSlice {
                page_index: 0,
                repeated_header_rows: header_rows,
                body_rows: Vec::new(),
                repeated_footer_rows: footer_rows,
                used_height: header_h + footer_h,
                forced_overflow: header_h + footer_h > config.page_height + GRID_TABLES_EPSILON,
            });
            return Ok(PaginatedTableResult {
                pages,
                header_repeated: false,
                footer_repeated: false,
                total_body_rows: 0,
            });
        }

        let mut cur_body: Vec<usize> = Vec::new();
        let mut cur_body_h = 0.0_f64;
        let mut cur_forced = false;

        let flush_page = |pages: &mut Vec<TablePageSlice>,
                          cur_body: &mut Vec<usize>,
                          cur_body_h: &mut f64,
                          cur_forced: &mut bool| {
            let page_idx = pages.len();
            let hdr = if can_repeat_header || page_idx == 0 {
                header_rows.clone()
            } else {
                Vec::new()
            };
            let ftr = if can_repeat_footer {
                footer_rows.clone()
            } else {
                Vec::new()
            };
            let hdr_used: f64 = hdr.iter().map(|&r| resolved.rows[r].used_height).sum();
            let ftr_used: f64 = ftr.iter().map(|&r| resolved.rows[r].used_height).sum();
            pages.push(TablePageSlice {
                page_index: page_idx,
                repeated_header_rows: hdr,
                body_rows: std::mem::take(cur_body),
                repeated_footer_rows: ftr,
                used_height: hdr_used + *cur_body_h + ftr_used,
                forced_overflow: *cur_forced,
            });
            *cur_body_h = 0.0;
            *cur_forced = false;
        };

        for (cluster_rows, cluster_h) in clusters {
            if !cur_body.is_empty() && cur_body_h + cluster_h > body_budget + GRID_TABLES_EPSILON {
                flush_page(&mut pages, &mut cur_body, &mut cur_body_h, &mut cur_forced);
            }
            if cur_body.is_empty() && cluster_h > body_budget + GRID_TABLES_EPSILON {
                cur_forced = true;
            }
            cur_body.extend(cluster_rows);
            cur_body_h += cluster_h;
        }
        if !cur_body.is_empty() {
            flush_page(&mut pages, &mut cur_body, &mut cur_body_h, &mut cur_forced);
        }

        // If footer was not repeated, attach it to the final page.
        if !can_repeat_footer
            && !footer_rows.is_empty()
            && let Some(last_page) = pages.last_mut()
        {
            last_page.repeated_footer_rows = footer_rows;
            last_page.used_height += footer_h;
            if last_page.used_height > config.page_height + GRID_TABLES_EPSILON {
                last_page.forced_overflow = true;
            }
        }

        let header_repeated = can_repeat_header && pages.len() > 1;
        let footer_repeated = can_repeat_footer && pages.len() > 1;

        Ok(PaginatedTableResult {
            pages,
            header_repeated,
            footer_repeated,
            total_body_rows: body_rows.len(),
        })
    }
}

/// Hit-test target inside a `ResolvedTableGrid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableHitTarget {
    Caption { caption_id: u64, side: CaptionSide },
    Cell { cell_id: u64, row: usize, col: usize },
    TableBackground { table_id: u64 },
}

/// Hit-test target inside a `BalancedColumnsResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiColumnHitTarget {
    Spanner { item_id: u64 },
    FragmentItem {
        row_index: usize,
        column_index: usize,
        item_id: u64,
        start_line: usize,
        end_line: usize,
    },
    ColumnBackground {
        row_index: usize,
        column_index: usize,
    },
}

impl ResolvedTableGrid {
    /// Performs a point hit-test in table-wrapper coordinates `(x, y)`.
    pub fn hit_test(&self, point: GeoPoint) -> Option<TableHitTarget> {
        let px = sanitize_finite(point.x);
        let py = sanitize_finite(point.y);
        if px < self.wrapper_rect.x
            || px > self.wrapper_rect.right()
            || py < self.wrapper_rect.y
            || py > self.wrapper_rect.bottom()
        {
            return None;
        }
        for cap in &self.captions {
            if px >= cap.border_rect.x
                && px <= cap.border_rect.right()
                && py >= cap.border_rect.y
                && py <= cap.border_rect.bottom()
            {
                return Some(TableHitTarget::Caption {
                    caption_id: cap.caption_id,
                    side: cap.side,
                });
            }
        }
        for cell in &self.cells {
            if cell.is_collapsed || cell.is_hidden_empty {
                continue;
            }
            if px >= cell.border_rect.x
                && px <= cell.border_rect.right()
                && py >= cell.border_rect.y
                && py <= cell.border_rect.bottom()
            {
                return Some(TableHitTarget::Cell {
                    cell_id: cell.cell_id,
                    row: cell.row,
                    col: cell.col,
                });
            }
        }
        if px >= self.table_border_rect.x
            && px <= self.table_border_rect.right()
            && py >= self.table_border_rect.y
            && py <= self.table_border_rect.bottom()
        {
            return Some(TableHitTarget::TableBackground {
                table_id: self.table_id,
            });
        }
        None
    }
}

impl BalancedColumnsResult {
    /// Performs a point hit-test in multi-column container coordinates `(x, y)`.
    pub fn hit_test(&self, point: GeoPoint) -> Option<MultiColumnHitTarget> {
        let px = sanitize_finite(point.x);
        let py = sanitize_finite(point.y);
        for sp in &self.spanners {
            if px >= sp.rect.x
                && px <= sp.rect.right()
                && py >= sp.rect.y
                && py <= sp.rect.bottom()
            {
                return Some(MultiColumnHitTarget::Spanner {
                    item_id: sp.item_id,
                });
            }
        }
        for row in &self.rows {
            if py < row.y_offset || py > row.y_offset + row.height {
                continue;
            }
            for col in &row.columns {
                if px >= col.rect.x
                    && px <= col.rect.right()
                    && py >= col.rect.y
                    && py <= col.rect.bottom()
                {
                    for item in &col.items {
                        if px >= item.rect.x
                            && px <= item.rect.right()
                            && py >= item.rect.y
                            && py <= item.rect.bottom()
                        {
                            return Some(MultiColumnHitTarget::FragmentItem {
                                row_index: row.row_index,
                                column_index: col.column_index,
                                item_id: item.item_id,
                                start_line: item.start_line,
                                end_line: item.end_line,
                            });
                        }
                    }
                    return Some(MultiColumnHitTarget::ColumnBackground {
                        row_index: row.row_index,
                        column_index: col.column_index,
                    });
                }
            }
        }
        None
    }
}

impl BaselineBoxNode {
    /// Constructs a `BaselineBoxNode` representing a laid-out `ResolvedTableGrid` so it can
    /// directly participate in `BaselineSynthesizer` alignment with sibling Flex/Grid/Inline boxes.
    pub fn from_resolved_table(resolved: &ResolvedTableGrid) -> Self {
        let mut node = Self::new(
            resolved.table_id,
            BoxFormattingKind::Table,
            resolved.wrapper_rect,
        );
        node.table_row_baselines = resolved
            .rows
            .iter()
            .filter(|r| !r.collapsed)
            .map(|r| resolved.grid_content_rect.y + r.y_offset + r.row_baseline)
            .collect();
        node
    }

    /// Constructs a `BaselineBoxNode` representing a laid-out `BalancedColumnsResult`.
    pub fn from_balanced_columns(id: u64, result: &BalancedColumnsResult) -> Self {
        let mut node = Self::new(
            id,
            BoxFormattingKind::MultiColumn,
            GeoRect::new(0.0, 0.0, result.total_width, result.total_height),
        );
        for row in &result.rows {
            for col in &row.columns {
                if col.items.is_empty() {
                    continue;
                }
                let mut col_node = Self::new(
                    id.wrapping_mul(1000)
                        .wrapping_add((row.row_index as u64) * 64 + (col.column_index as u64)),
                    BoxFormattingKind::Block,
                    col.rect,
                );
                for item in &col.items {
                    let local_y = (item.rect.y - col.rect.y).max(0.0);
                    let ascent = item.rect.height * 0.8;
                    let descent = item.rect.height - ascent;
                    col_node
                        .line_boxes
                        .push(LineBoxBaseline::new(local_y, ascent, descent));
                }
                node.children.push(col_node);
            }
        }
        node
    }
}
