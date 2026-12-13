//! W3C CSS Fragmentation Module Level 3 Engine (`#![forbid(unsafe_code)]`).
//!
//! Implements:
//! - `break-before`, `break-after`, `break-inside` (`auto`, `avoid`, `page`, `column`,
//!   `avoid-page`, `avoid-column`, `left`, `right`, `recto`, `verso`, `always`, `all`, `region`)
//! - Class A / Class B break resolution, forced-over-avoid precedence, first/last child
//!   break propagation, `break-after: avoid` heading-keep-with-next lookahead, and blank-page
//!   parity insertion for `left` / `right` / `recto` / `verso`
//! - `orphans` and `widows` line-level pagination enforcement across fragmentainers (pages & columns)
//! - `box-decoration-break: slice | clone` border, padding, margin, border-radius, and background
//!   coordinate slicing across fragment breaks (with cloned vertical chrome accounted for during layout!)
//! - Margin truncation at unforced breaks vs margin preservation at forced breaks (§3.3)
//! - Repeated `<thead>` / `<tfoot>` table header & footer placement across fragmented pages (§3.4),
//!   including automatic repetition suppression when header + footer would starve body rows.
#![forbid(unsafe_code)]

use crate::dimensions::EdgeSizes;
use nirvana_core::geometry::Rect;

// ============================================================================
// 1. CSS Fragmentation Level 3 Properties & Types
// ============================================================================

/// Kind of fragmentainer being laid out into (CSS Fragmentation Level 3 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FragmentainerKind {
    #[default]
    Page,
    Column,
    Region,
}

/// Page progression direction for `recto` / `verso` resolution (CSS Paged Media / Fragmentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PageProgression {
    /// Left-to-right pages: odd pages are right (recto), even pages are left (verso).
    #[default]
    Ltr,
    /// Right-to-left pages: odd pages are left (recto), even pages are right (verso).
    Rtl,
}

/// Physical side of a spread page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageSide {
    Left,
    Right,
}

impl PageSide {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// `break-before` and `break-after` values (CSS Fragmentation Level 3 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BreakBeforeAfter {
    #[default]
    Auto,
    Avoid,
    Always,
    All,
    AvoidPage,
    Page,
    Left,
    Right,
    Recto,
    Verso,
    AvoidColumn,
    Column,
    AvoidRegion,
    Region,
}

impl BreakBeforeAfter {
    /// Parses a CSS `break-before` / `break-after` keyword (including CSS2 legacy aliases
    /// `page-break-before: always` -> `Page`).
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "avoid" => Self::Avoid,
            "always" => Self::Always,
            "all" => Self::All,
            "avoid-page" => Self::AvoidPage,
            "page" => Self::Page,
            "left" => Self::Left,
            "right" => Self::Right,
            "recto" => Self::Recto,
            "verso" => Self::Verso,
            "avoid-column" => Self::AvoidColumn,
            "column" => Self::Column,
            "avoid-region" => Self::AvoidRegion,
            "region" => Self::Region,
            _ => Self::Auto,
        }
    }

    /// Returns true if this value forces a break in the given fragmentainer `kind`.
    #[inline]
    pub const fn is_forced_for(self, kind: FragmentainerKind) -> bool {
        match (self, kind) {
            (Self::Always | Self::All, _) => true,
            (
                Self::Page | Self::Left | Self::Right | Self::Recto | Self::Verso,
                FragmentainerKind::Page,
            ) => true,
            (Self::Column, FragmentainerKind::Column) => true,
            (Self::Region, FragmentainerKind::Region) => true,
            _ => false,
        }
    }

    /// Returns true if this value requests avoiding a break in the given fragmentainer `kind`.
    #[inline]
    pub const fn is_avoid_for(self, kind: FragmentainerKind) -> bool {
        match (self, kind) {
            (Self::Avoid, _) => true,
            (Self::AvoidPage, FragmentainerKind::Page) => true,
            (Self::AvoidColumn, FragmentainerKind::Column) => true,
            (Self::AvoidRegion, FragmentainerKind::Region) => true,
            _ => false,
        }
    }

    /// Returns the required target `PageSide` for parity-forcing page breaks
    /// (`left`, `right`, `recto`, `verso`), or `None` for non-parity breaks.
    #[inline]
    pub const fn required_page_side(self, progression: PageProgression) -> Option<PageSide> {
        match (self, progression) {
            (Self::Left, _) => Some(PageSide::Left),
            (Self::Right, _) => Some(PageSide::Right),
            (Self::Recto, PageProgression::Ltr) => Some(PageSide::Right),
            (Self::Recto, PageProgression::Rtl) => Some(PageSide::Left),
            (Self::Verso, PageProgression::Ltr) => Some(PageSide::Left),
            (Self::Verso, PageProgression::Rtl) => Some(PageSide::Right),
            _ => None,
        }
    }
}

/// `break-inside` values (CSS Fragmentation Level 3 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BreakInside {
    #[default]
    Auto,
    Avoid,
    AvoidPage,
    AvoidColumn,
    AvoidRegion,
}

impl BreakInside {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "avoid" => Self::Avoid,
            "avoid-page" => Self::AvoidPage,
            "avoid-column" => Self::AvoidColumn,
            "avoid-region" => Self::AvoidRegion,
            _ => Self::Auto,
        }
    }

    #[inline]
    pub const fn is_avoid_for(self, kind: FragmentainerKind) -> bool {
        match (self, kind) {
            (Self::Avoid, _) => true,
            (Self::AvoidPage, FragmentainerKind::Page) => true,
            (Self::AvoidColumn, FragmentainerKind::Column) => true,
            (Self::AvoidRegion, FragmentainerKind::Region) => true,
            _ => false,
        }
    }
}

/// `box-decoration-break` values (CSS Fragmentation Level 3 §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoxDecorationBreak {
    /// Borders, padding, border-radius, and backgrounds are sliced across the break.
    #[default]
    Slice,
    /// Each fragment independently wraps its content with full borders, padding, radii, and background.
    Clone,
}

impl BoxDecorationBreak {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "clone" => Self::Clone,
            _ => Self::Slice,
        }
    }
}

/// Complete fragmentation style properties for a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentationStyle {
    pub break_before: BreakBeforeAfter,
    pub break_after: BreakBeforeAfter,
    pub break_inside: BreakInside,
    /// Minimum number of lines left at the bottom of a fragmentainer (default `2`, clamped `>= 1`).
    pub orphans: u32,
    /// Minimum number of lines carried to the top of the next fragmentainer (default `2`, clamped `>= 1`).
    pub widows: u32,
    pub box_decoration_break: BoxDecorationBreak,
}

impl Default for FragmentationStyle {
    fn default() -> Self {
        Self {
            break_before: BreakBeforeAfter::Auto,
            break_after: BreakBeforeAfter::Auto,
            break_inside: BreakInside::Auto,
            orphans: 2,
            widows: 2,
            box_decoration_break: BoxDecorationBreak::Slice,
        }
    }
}

impl FragmentationStyle {
    #[inline]
    pub fn effective_orphans(self) -> usize {
        (self.orphans.max(1)) as usize
    }

    #[inline]
    pub fn effective_widows(self) -> usize {
        (self.widows.max(1)) as usize
    }
}

/// Combined Class A break decision between two adjacent flow siblings (`prev.break_after` + `curr.break_before`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombinedBreakDecision {
    Forced { required_side: Option<PageSide> },
    Avoid,
    Allow,
}

/// Combines `break-after` of the preceding box and `break-before` of the following box
/// per CSS Fragmentation Level 3 §3.1.1:
/// - Forced breaks override `avoid` breaks.
/// - If both specify a forced break with parity, the later (`curr.break_before`) takes precedence
///   for page side.
pub fn combine_sibling_breaks(
    prev_after: BreakBeforeAfter,
    curr_before: BreakBeforeAfter,
    kind: FragmentainerKind,
    progression: PageProgression,
) -> CombinedBreakDecision {
    let prev_forced = prev_after.is_forced_for(kind);
    let curr_forced = curr_before.is_forced_for(kind);
    if prev_forced || curr_forced {
        let side = curr_before
            .required_page_side(progression)
            .or_else(|| prev_after.required_page_side(progression));
        return CombinedBreakDecision::Forced {
            required_side: side,
        };
    }
    if prev_after.is_avoid_for(kind) || curr_before.is_avoid_for(kind) {
        return CombinedBreakDecision::Avoid;
    }
    CombinedBreakDecision::Allow
}

// ============================================================================
// 2. `box-decoration-break: slice | clone` Geometry Engine (§5.1)
// ============================================================================

/// Four corner radii of a box (`top_left`, `top_right`, `bottom_right`, `bottom_left`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl BorderRadii {
    pub const ZERO: Self = Self {
        top_left: 0.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };

    pub const fn uniform(r: f32) -> Self {
        Self {
            top_left: r,
            top_right: r,
            bottom_right: r,
            bottom_left: r,
        }
    }
}

/// Resolved decoration geometry for one fragment of a (possibly split) box.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SlicedDecoration {
    pub mode: BoxDecorationBreak,
    pub is_first_fragment: bool,
    pub is_last_fragment: bool,
    pub border: EdgeSizes,
    pub padding: EdgeSizes,
    pub margin: EdgeSizes,
    pub radii: BorderRadii,
    /// Vertical offset into the unbroken background painting area (`0.0` under `Clone` or first fragment).
    pub background_slice_offset_y: f32,
    /// Total height of the background painting area (`total_unbroken_height` under `Slice`,
    /// individual fragment border-box height under `Clone`).
    pub background_total_block_size: f32,
}

impl SlicedDecoration {
    /// Computes the decoration geometry for a fragment given the box's original edges,
    /// radii, `box-decoration-break` mode, fragment position flags, and break type.
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        mode: BoxDecorationBreak,
        orig_border: EdgeSizes,
        orig_padding: EdgeSizes,
        orig_margin: EdgeSizes,
        orig_radii: BorderRadii,
        is_first: bool,
        is_last: bool,
        preceded_by_forced_break: bool,
        background_slice_offset_y: f32,
        background_total_block_size: f32,
    ) -> Self {
        match mode {
            BoxDecorationBreak::Slice => {
                let top_border = if is_first { orig_border.top } else { 0.0 };
                let bottom_border = if is_last { orig_border.bottom } else { 0.0 };
                let top_padding = if is_first { orig_padding.top } else { 0.0 };
                let bottom_padding = if is_last { orig_padding.bottom } else { 0.0 };
                // Per CSS Fragmentation §3.3: top margin is truncated at an unforced break,
                // preserved on the first fragment (unless truncated at top of non-first page
                // after an unforced break).
                let top_margin = if is_first || preceded_by_forced_break {
                    orig_margin.top
                } else {
                    0.0
                };
                let bottom_margin = if is_last { orig_margin.bottom } else { 0.0 };

                let radii = BorderRadii {
                    top_left: if is_first { orig_radii.top_left } else { 0.0 },
                    top_right: if is_first { orig_radii.top_right } else { 0.0 },
                    bottom_right: if is_last { orig_radii.bottom_right } else { 0.0 },
                    bottom_left: if is_last { orig_radii.bottom_left } else { 0.0 },
                };

                Self {
                    mode,
                    is_first_fragment: is_first,
                    is_last_fragment: is_last,
                    border: EdgeSizes::new(
                        top_border,
                        orig_border.right,
                        bottom_border,
                        orig_border.left,
                    ),
                    padding: EdgeSizes::new(
                        top_padding,
                        orig_padding.right,
                        bottom_padding,
                        orig_padding.left,
                    ),
                    margin: EdgeSizes::new(
                        top_margin,
                        orig_margin.right,
                        bottom_margin,
                        orig_margin.left,
                    ),
                    radii,
                    background_slice_offset_y,
                    background_total_block_size,
                }
            }
            BoxDecorationBreak::Clone => {
                // Under `box-decoration-break: clone`, every fragment gets full borders,
                // padding, and all 4 corner radii; margins still apply only at start/end of the box.
                let top_margin = if is_first || preceded_by_forced_break {
                    orig_margin.top
                } else {
                    0.0
                };
                let bottom_margin = if is_last { orig_margin.bottom } else { 0.0 };

                Self {
                    mode,
                    is_first_fragment: is_first,
                    is_last_fragment: is_last,
                    border: orig_border,
                    padding: orig_padding,
                    margin: EdgeSizes::new(
                        top_margin,
                        orig_margin.right,
                        bottom_margin,
                        orig_margin.left,
                    ),
                    radii: orig_radii,
                    background_slice_offset_y: 0.0,
                    background_total_block_size,
                }
            }
        }
    }

    #[inline]
    pub fn top_chrome(&self) -> f32 {
        self.border.top + self.padding.top
    }

    #[inline]
    pub fn bottom_chrome(&self) -> f32 {
        self.border.bottom + self.padding.bottom
    }

    #[inline]
    pub fn vertical_chrome(&self) -> f32 {
        self.top_chrome() + self.bottom_chrome()
    }
}

/// Computes the vertical chrome (top + bottom border & padding) consumed by a fragment
/// before knowing if it's the final fragment.
#[inline]
fn fragment_chrome_budget(
    mode: BoxDecorationBreak,
    border: EdgeSizes,
    padding: EdgeSizes,
    is_first: bool,
    is_last: bool,
) -> (f32, f32) {
    match mode {
        BoxDecorationBreak::Clone => (border.top + padding.top, border.bottom + padding.bottom),
        BoxDecorationBreak::Slice => (
            if is_first {
                border.top + padding.top
            } else {
                0.0
            },
            if is_last {
                border.bottom + padding.bottom
            } else {
                0.0
            },
        ),
    }
}

// ============================================================================
// 3. Input Flow Tree (Blocks, Line Boxes, Monolithic Boxes, Tables)
// ============================================================================

/// One laid-out line box inside an inline formatting context (IFC) block.
#[derive(Debug, Clone, PartialEq)]
pub struct LineBoxInput {
    pub line_index: usize,
    pub height: f32,
    pub baseline: f32,
}

impl LineBoxInput {
    pub const fn new(line_index: usize, height: f32) -> Self {
        Self {
            line_index,
            height,
            baseline: height * 0.8,
        }
    }
}

/// A single table row inside `<thead>`, `<tbody>`, or `<tfoot>`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRowInput {
    pub row_id: usize,
    pub height: f32,
    pub break_before: BreakBeforeAfter,
    pub break_after: BreakBeforeAfter,
    pub break_inside: BreakInside,
}

impl TableRowInput {
    pub fn new(row_id: usize, height: f32) -> Self {
        Self {
            row_id,
            height,
            break_before: BreakBeforeAfter::Auto,
            break_after: BreakBeforeAfter::Auto,
            break_inside: BreakInside::Avoid, // Rows default to atomic unless forced to split
        }
    }
}

/// A table row-group (`<thead>`, `<tbody>`, or `<tfoot>`).
#[derive(Debug, Clone, PartialEq)]
pub struct TableSectionInput {
    pub section_id: usize,
    pub rows: Vec<TableRowInput>,
    /// Whether this header/footer group repeats on every fragmented page (default `true`).
    pub repeat_on_break: bool,
}

impl TableSectionInput {
    pub fn new(section_id: usize, rows: Vec<TableRowInput>) -> Self {
        Self {
            section_id,
            rows,
            repeat_on_break: true,
        }
    }

    pub fn total_height(&self, border_spacing: f32) -> f32 {
        if self.rows.is_empty() {
            return 0.0;
        }
        let rows_h: f32 = self.rows.iter().map(|r| r.height).sum();
        let gaps = border_spacing * (self.rows.len().saturating_sub(1) as f32);
        rows_h + gaps
    }
}

/// Table caption placement (`caption-side: top | bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionSide {
    #[default]
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableCaptionInput {
    pub node_id: usize,
    pub height: f32,
    pub side: CaptionSide,
}

/// A table flow item supporting repeated `<thead>` and `<tfoot>` across pages.
#[derive(Debug, Clone, PartialEq)]
pub struct TableFlowInput {
    pub node_id: usize,
    pub caption: Option<TableCaptionInput>,
    pub thead: Option<TableSectionInput>,
    pub tfoot: Option<TableSectionInput>,
    pub tbody_groups: Vec<TableSectionInput>,
    pub border_spacing: f32,
    pub border_collapse: bool,
    pub margin: EdgeSizes,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub radii: BorderRadii,
    pub style: FragmentationStyle,
}

impl TableFlowInput {
    pub fn effective_row_spacing(&self) -> f32 {
        if self.border_collapse {
            0.0
        } else {
            self.border_spacing
        }
    }
}

/// A block flow item containing either line boxes (IFC) or nested block children (BFC).
#[derive(Debug, Clone, PartialEq)]
pub struct BlockFlowInput {
    pub node_id: usize,
    pub lines: Vec<LineBoxInput>,
    pub children: Vec<FlowItem>,
    pub explicit_min_height: f32,
    pub margin: EdgeSizes,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub radii: BorderRadii,
    pub style: FragmentationStyle,
}

impl BlockFlowInput {
    /// Creates an IFC paragraph/block with `line_count` uniform lines of `line_height`.
    pub fn paragraph(node_id: usize, line_count: usize, line_height: f32) -> Self {
        let lines = (0..line_count)
            .map(|i| LineBoxInput::new(i, line_height))
            .collect();
        Self {
            node_id,
            lines,
            children: Vec::new(),
            explicit_min_height: 0.0,
            margin: EdgeSizes::default(),
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            radii: BorderRadii::ZERO,
            style: FragmentationStyle::default(),
        }
    }

    /// Creates a BFC container block with child flow items.
    pub fn container(node_id: usize, children: Vec<FlowItem>) -> Self {
        Self {
            node_id,
            lines: Vec::new(),
            children,
            explicit_min_height: 0.0,
            margin: EdgeSizes::default(),
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            radii: BorderRadii::ZERO,
            style: FragmentationStyle::default(),
        }
    }

    /// Total intrinsic unbroken height (border-box) of this block.
    pub fn unbroken_border_box_height(&self) -> f32 {
        let content_h = if !self.lines.is_empty() {
            self.lines.iter().map(|l| l.height).sum::<f32>()
        } else {
            self.children
                .iter()
                .map(FlowItem::unbroken_margin_box_height)
                .sum::<f32>()
        };
        content_h.max(self.explicit_min_height)
            + self.padding.top
            + self.padding.bottom
            + self.border.top
            + self.border.bottom
    }
}

/// An unbreakable monolithic box (image, canvas, inline-block, replaced element, etc.).
#[derive(Debug, Clone, PartialEq)]
pub struct MonolithicFlowInput {
    pub node_id: usize,
    pub content_height: f32,
    pub margin: EdgeSizes,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub radii: BorderRadii,
    pub style: FragmentationStyle,
}

impl MonolithicFlowInput {
    pub fn new(node_id: usize, content_height: f32) -> Self {
        Self {
            node_id,
            content_height,
            margin: EdgeSizes::default(),
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            radii: BorderRadii::ZERO,
            style: FragmentationStyle::default(),
        }
    }

    #[inline]
    pub fn border_box_height(&self) -> f32 {
        self.content_height
            + self.padding.top
            + self.padding.bottom
            + self.border.top
            + self.border.bottom
    }
}

/// Top-level flow item input to the CSS Fragmentation Level 3 engine.
#[derive(Debug, Clone, PartialEq)]
pub enum FlowItem {
    Block(BlockFlowInput),
    Monolithic(MonolithicFlowInput),
    Table(TableFlowInput),
}

impl FlowItem {
    pub fn node_id(&self) -> usize {
        match self {
            Self::Block(b) => b.node_id,
            Self::Monolithic(m) => m.node_id,
            Self::Table(t) => t.node_id,
        }
    }

    pub fn style(&self) -> FragmentationStyle {
        match self {
            Self::Block(b) => b.style,
            Self::Monolithic(m) => m.style,
            Self::Table(t) => t.style,
        }
    }

    pub fn margin_top(&self) -> f32 {
        match self {
            Self::Block(b) => b.margin.top,
            Self::Monolithic(m) => m.margin.top,
            Self::Table(t) => t.margin.top,
        }
    }

    pub fn margin_bottom(&self) -> f32 {
        match self {
            Self::Block(b) => b.margin.bottom,
            Self::Monolithic(m) => m.margin.bottom,
            Self::Table(t) => t.margin.bottom,
        }
    }

    /// Propagated `break-before` including first-child propagation per CSS Fragmentation §3.1.2.
    pub fn effective_break_before(&self, kind: FragmentainerKind) -> BreakBeforeAfter {
        let own = self.style().break_before;
        if own.is_forced_for(kind) {
            return own;
        }
        if let Self::Block(b) = self {
            if let Some(first) = b.children.first() {
                let child_bb = first.effective_break_before(kind);
                if child_bb.is_forced_for(kind) {
                    return child_bb;
                }
                if own == BreakBeforeAfter::Auto && child_bb.is_avoid_for(kind) {
                    return child_bb;
                }
            }
        }
        own
    }

    /// Propagated `break-after` including last-child propagation per CSS Fragmentation §3.1.2.
    pub fn effective_break_after(&self, kind: FragmentainerKind) -> BreakBeforeAfter {
        let own = self.style().break_after;
        if own.is_forced_for(kind) {
            return own;
        }
        if let Self::Block(b) = self {
            if let Some(last) = b.children.last() {
                let child_ba = last.effective_break_after(kind);
                if child_ba.is_forced_for(kind) {
                    return child_ba;
                }
                if own == BreakBeforeAfter::Auto && child_ba.is_avoid_for(kind) {
                    return child_ba;
                }
            }
        }
        own
    }

    /// Minimum unbroken height needed to start this item (e.g. orphan lines for a paragraph,
    /// full height for a monolithic box, or `thead + first row + tfoot` for a table).
    pub fn minimum_leading_fragment_height(&self) -> f32 {
        match self {
            Self::Monolithic(m) => m.border_box_height(),
            Self::Block(b) => {
                if !b.lines.is_empty() {
                    let orphans = b.style.effective_orphans().min(b.lines.len());
                    let lines_h: f32 = b.lines[..orphans].iter().map(|l| l.height).sum();
                    let (top_c, bot_c) = fragment_chrome_budget(
                        b.style.box_decoration_break,
                        b.border,
                        b.padding,
                        true,
                        orphans == b.lines.len(),
                    );
                    lines_h + top_c + bot_c
                } else if let Some(first) = b.children.first() {
                    first.minimum_leading_fragment_height()
                        + b.border.top
                        + b.padding.top
                } else {
                    b.unbroken_border_box_height()
                }
            }
            Self::Table(t) => {
                let sp = t.effective_row_spacing();
                let thead_h = t.thead.as_ref().map_or(0.0, |s| s.total_height(sp));
                let first_row_h = t
                    .tbody_groups
                    .iter()
                    .flat_map(|g| g.rows.iter())
                    .next()
                    .map_or(0.0, |r| r.height);
                thead_h + first_row_h + t.border.top + t.padding.top
            }
        }
    }

    pub fn unbroken_margin_box_height(&self) -> f32 {
        match self {
            Self::Monolithic(m) => m.border_box_height() + m.margin.top + m.margin.bottom,
            Self::Block(b) => b.unbroken_border_box_height() + b.margin.top + b.margin.bottom,
            Self::Table(t) => {
                let sp = t.effective_row_spacing();
                let cap_h = t.caption.as_ref().map_or(0.0, |c| c.height);
                let head_h = t.thead.as_ref().map_or(0.0, |s| s.total_height(sp));
                let foot_h = t.tfoot.as_ref().map_or(0.0, |s| s.total_height(sp));
                let body_h: f32 = t.tbody_groups.iter().map(|g| g.total_height(sp)).sum();
                cap_h
                    + head_h
                    + body_h
                    + foot_h
                    + t.padding.top
                    + t.padding.bottom
                    + t.border.top
                    + t.border.bottom
                    + t.margin.top
                    + t.margin.bottom
            }
        }
    }
}

// ============================================================================
// 4. Fragmentation Output Tree & Metrics
// ============================================================================

/// Kind of generated fragment inside a fragmentainer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentKind {
    Block,
    Monolithic,
    Table,
    TableCaption,
    TableHeader,
    TableBodyRow,
    TableFooter,
}

/// One placed fragment inside a fragmentainer (page, column, or region).
#[derive(Debug, Clone, PartialEq)]
pub struct BoxFragment {
    pub node_id: usize,
    pub kind: FragmentKind,
    /// 0-based index of this fragment among all fragments of the same `node_id`.
    pub fragment_index: usize,
    /// Total number of fragments produced for `node_id` (populated on finalization).
    pub total_fragments: usize,
    /// Border-box rectangle relative to the fragmentainer's content area.
    pub rect: Rect,
    /// Resolved `box-decoration-break` edges, radii, and background slice offsets.
    pub decoration: SlicedDecoration,
    /// For IFC block fragments: inclusive-start, exclusive-end line indices `(start, end)`.
    pub line_range: Option<(usize, usize)>,
    /// True for repeated `<thead>` on continuation pages or repeated `<tfoot>` on non-final pages.
    pub is_repeated: bool,
    /// Nested child fragments (e.g. table headers/rows/footers or nested BFC children).
    pub children: Vec<BoxFragment>,
}

/// One fragmentainer (page or column) produced by the fragmentation engine.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentainerOutput {
    pub index: usize,
    pub side: PageSide,
    pub is_blank: bool,
    pub inline_size: f32,
    pub block_size: f32,
    pub used_block_size: f32,
    pub fragments: Vec<BoxFragment>,
}

impl FragmentainerOutput {
    #[inline]
    pub fn remaining_block_size(&self) -> f32 {
        (self.block_size - self.used_block_size).max(0.0)
    }

    #[inline]
    pub fn is_at_start(&self) -> bool {
        self.fragments.is_empty() && self.used_block_size <= 0.001
    }
}

/// Telemetry & verification metrics emitted by `FragmentationEngine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FragmentationMetrics {
    pub total_fragmentainers: usize,
    pub blank_pages: usize,
    pub forced_breaks: usize,
    pub unforced_breaks: usize,
    pub avoid_violations: usize,
    pub orphan_widow_adjustments: usize,
    pub repeated_table_headers: usize,
    pub repeated_table_footers: usize,
    pub suppressed_table_repetitions: usize,
}

/// Complete output of fragmenting a flow across fragmentainers.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentationResult {
    pub kind: FragmentainerKind,
    pub fragmentainers: Vec<FragmentainerOutput>,
    pub metrics: FragmentationMetrics,
}

impl FragmentationResult {
    /// Returns all fragments matching `node_id` across all fragmentainers, along with
    /// their fragmentainer index `(page_idx, &BoxFragment)`.
    pub fn fragments_for_node(&self, node_id: usize) -> Vec<(usize, &BoxFragment)> {
        let mut out = Vec::new();
        for frag_out in &self.fragmentainers {
            collect_node_fragments(frag_out.index, &frag_out.fragments, node_id, &mut out);
        }
        out
    }
}

fn collect_node_fragments<'a>(
    page_idx: usize,
    list: &'a [BoxFragment],
    node_id: usize,
    out: &mut Vec<(usize, &'a BoxFragment)>,
) {
    for f in list {
        if f.node_id == node_id {
            out.push((page_idx, f));
        }
        collect_node_fragments(page_idx, &f.children, node_id, out);
    }
}

// ============================================================================
// 5. Orphans & Widows Line-Split Solver (CSS Fragmentation Level 3 §3.2)
// ============================================================================

/// Decision produced by the `orphans` / `widows` line-level pagination solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineSplitDecision {
    /// All remaining lines fit in the current fragmentainer.
    FitAll,
    /// Split cleanly after `count` lines (`count >= 1`), advancing the rest to the next fragmentainer.
    SplitAfter { count: usize, adjusted_for_widows: bool },
    /// Defer the entire remaining block to the next fragmentainer (cannot satisfy orphans/widows here).
    DeferToNextFragmentainer,
}

/// Computes the exact W3C CSS Fragmentation Level 3 §3.2 line split point for `remaining_lines`
/// given `available_content_height`, `orphans`, `widows`, and whether we are already at the
/// start of a fresh fragmentainer (`at_fragmentainer_start`).
pub fn solve_orphan_widow_split(
    remaining_lines: &[LineBoxInput],
    available_content_height: f32,
    orphans: usize,
    widows: usize,
    at_fragmentainer_start: bool,
) -> LineSplitDecision {
    let n = remaining_lines.len();
    if n == 0 {
        return LineSplitDecision::FitAll;
    }

    // Count how many lines physically fit in `available_content_height`.
    let mut fit_count = 0usize;
    let mut acc_h = 0.0f32;
    for line in remaining_lines {
        if acc_h + line.height <= available_content_height + 0.001 {
            acc_h += line.height;
            fit_count += 1;
        } else {
            break;
        }
    }

    // Case 1: All remaining lines fit!
    if fit_count == n {
        return LineSplitDecision::FitAll;
    }

    // Case 2: Zero lines fit.
    if fit_count == 0 {
        if !at_fragmentainer_start {
            return LineSplitDecision::DeferToNextFragmentainer;
        }
        // Forward progress guarantee (§4.2): at start of fragmentainer, force at least 1 line.
        return LineSplitDecision::SplitAfter {
            count: 1,
            adjusted_for_widows: false,
        };
    }

    let o = orphans.max(1);
    let w = widows.max(1);

    // Case 3: Total lines < orphans + widows -> impossible to split without violating one!
    if n < o + w {
        if !at_fragmentainer_start {
            return LineSplitDecision::DeferToNextFragmentainer;
        }
        // Already at top of fresh fragmentainer and doesn't fit whole -> take as many as fit (>= 1).
        return LineSplitDecision::SplitAfter {
            count: fit_count.max(1),
            adjusted_for_widows: false,
        };
    }

    // Case 4: Fewer than `orphans` lines fit here -> defer entire block if possible.
    if fit_count < o {
        if !at_fragmentainer_start {
            return LineSplitDecision::DeferToNextFragmentainer;
        }
        return LineSplitDecision::SplitAfter {
            count: fit_count.max(1),
            adjusted_for_widows: false,
        };
    }

    // Case 5: Remaining lines after split would be fewer than `widows` -> pull back split point!
    let leftover = n - fit_count;
    if leftover < w {
        let pulled_back = n.saturating_sub(w);
        if pulled_back >= o && pulled_back > 0 {
            return LineSplitDecision::SplitAfter {
                count: pulled_back,
                adjusted_for_widows: true,
            };
        }
        // Pulling back would violate `orphans` -> defer whole block if not at start!
        if !at_fragmentainer_start {
            return LineSplitDecision::DeferToNextFragmentainer;
        }
        return LineSplitDecision::SplitAfter {
            count: fit_count.max(1),
            adjusted_for_widows: false,
        };
    }

    // Case 6: Clean split satisfying both `fit_count >= orphans` and `n - fit_count >= widows`.
    LineSplitDecision::SplitAfter {
        count: fit_count,
        adjusted_for_widows: false,
    }
}

// ============================================================================
// 6. Fragmentation Engine Configuration & Core Layout Loop
// ============================================================================

/// Configuration for the W3C CSS Fragmentation Level 3 engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FragmentainerConfig {
    pub kind: FragmentainerKind,
    pub inline_size: f32,
    pub block_size: f32,
    pub page_progression: PageProgression,
    /// Side of the very first page (default `Right` for LTR books/paged media).
    pub first_page_side: PageSide,
    /// Safety cap on generated fragmentainers to prevent infinite loops on degenerate inputs.
    pub max_fragmentainers: usize,
    /// Maximum fraction of fragmentainer block-size that repeated `thead + tfoot` may occupy
    /// before repetition is suppressed per CSS Fragmentation §3.4 (default `0.75`).
    pub max_repeated_table_chrome_ratio: f32,
}

impl FragmentainerConfig {
    pub fn paged(inline_size: f32, block_size: f32) -> Self {
        Self {
            kind: FragmentainerKind::Page,
            inline_size,
            block_size,
            page_progression: PageProgression::Ltr,
            first_page_side: PageSide::Right,
            max_fragmentainers: 2048,
            max_repeated_table_chrome_ratio: 0.75,
        }
    }

    pub fn columns(column_inline_size: f32, column_block_size: f32) -> Self {
        Self {
            kind: FragmentainerKind::Column,
            inline_size: column_inline_size,
            block_size: column_block_size,
            page_progression: PageProgression::Ltr,
            first_page_side: PageSide::Right,
            max_fragmentainers: 2048,
            max_repeated_table_chrome_ratio: 0.75,
        }
    }
}

/// Stateful W3C CSS Fragmentation Level 3 layout engine.
pub struct FragmentationEngine {
    config: FragmentainerConfig,
    fragmentainers: Vec<FragmentainerOutput>,
    metrics: FragmentationMetrics,
    /// Tracks whether the current fragmentainer was entered via a forced break
    /// (controls margin preservation vs truncation per CSS Fragmentation §3.3).
    entered_via_forced_break: bool,
    /// Previous sibling's `margin_bottom` for vertical margin collapsing within a fragmentainer.
    prev_margin_bottom: f32,
}

impl FragmentationEngine {
    pub fn new(config: FragmentainerConfig) -> Self {
        let first = FragmentainerOutput {
            index: 0,
            side: config.first_page_side,
            is_blank: false,
            inline_size: config.inline_size,
            block_size: config.block_size.max(1.0),
            used_block_size: 0.0,
            fragments: Vec::new(),
        };
        Self {
            config,
            fragmentainers: vec![first],
            metrics: FragmentationMetrics::default(),
            entered_via_forced_break: true, // Page 0 top preserves initial top margins
            prev_margin_bottom: 0.0,
        }
    }

    #[inline]
    fn current(&self) -> &FragmentainerOutput {
        self.fragmentainers.last().expect("always >= 1 fragmentainer")
    }

    #[inline]
    fn current_mut(&mut self) -> &mut FragmentainerOutput {
        self.fragmentainers
            .last_mut()
            .expect("always >= 1 fragmentainer")
    }

    /// Advances to a new fragmentainer. If `required_side` is specified (for `left` / `right`
    /// / `recto` / `verso` page breaks) and the newly opened page is on the wrong side,
    /// marks it as a blank page and opens one more page!
    fn advance_fragmentainer(&mut self, forced: bool, required_side: Option<PageSide>) {
        if self.fragmentainers.len() >= self.config.max_fragmentainers {
            return;
        }
        if forced {
            self.metrics.forced_breaks += 1;
        } else {
            self.metrics.unforced_breaks += 1;
        }

        let prev_side = self.current().side;
        let next_idx = self.fragmentainers.len();
        let next_side = prev_side.opposite();

        self.fragmentainers.push(FragmentainerOutput {
            index: next_idx,
            side: next_side,
            is_blank: false,
            inline_size: self.config.inline_size,
            block_size: self.config.block_size.max(1.0),
            used_block_size: 0.0,
            fragments: Vec::new(),
        });
        self.entered_via_forced_break = forced;
        self.prev_margin_bottom = 0.0;

        // Parity page break (`left` / `right` / `recto` / `verso`): insert blank page if needed!
        if self.config.kind == FragmentainerKind::Page {
            if let Some(target_side) = required_side {
                if self.current().side != target_side
                    && self.fragmentainers.len() < self.config.max_fragmentainers
                {
                    self.current_mut().is_blank = true;
                    self.metrics.blank_pages += 1;
                    let idx2 = self.fragmentainers.len();
                    let side2 = self.current().side.opposite();
                    self.fragmentainers.push(FragmentainerOutput {
                        index: idx2,
                        side: side2,
                        is_blank: false,
                        inline_size: self.config.inline_size,
                        block_size: self.config.block_size.max(1.0),
                        used_block_size: 0.0,
                        fragments: Vec::new(),
                    });
                }
            }
        }
    }

    /// Computes effective top margin for a box starting at the current cursor position:
    /// - At the start of a fragmentainer reached by an UNFORCED break, margins truncate to `0` (§3.3).
    /// - At the start of a fragmentainer reached by a FORCED break (or page 0), top margin is preserved.
    /// - Between adjacent siblings in the same fragmentainer, vertical margins collapse (`max`).
    fn compute_effective_top_margin(&self, margin_top: f32) -> f32 {
        if self.current().is_at_start() {
            if self.entered_via_forced_break {
                margin_top
            } else {
                0.0
            }
        } else {
            // Margin collapsing between previous sibling's bottom margin (already reserved) and this top margin
            (margin_top - self.prev_margin_bottom).max(0.0)
        }
    }

    /// Runs fragmentation over a sequence of top-level `FlowItem`s and returns the finalized result.
    pub fn fragment_flow(mut self, items: &[FlowItem]) -> FragmentationResult {
        self.layout_sibling_list(items, 0.0, self.config.inline_size, false);
        self.finalize()
    }

    fn layout_sibling_list(
        &mut self,
        items: &[FlowItem],
        inline_x: f32,
        avail_inline: f32,
        inside_avoid_ancestor: bool,
    ) {
        let mut prev_break_after = BreakBeforeAfter::Auto;

        for (i, item) in items.iter().enumerate() {
            let curr_break_before = item.effective_break_before(self.config.kind);

            // 1. Class A break decision between previous sibling and current item
            if i > 0 || !self.current().is_at_start() {
                match combine_sibling_breaks(
                    prev_break_after,
                    curr_break_before,
                    self.config.kind,
                    self.config.page_progression,
                ) {
                    CombinedBreakDecision::Forced { required_side } => {
                        if !self.current().is_at_start() {
                            self.advance_fragmentainer(true, required_side);
                        } else if let Some(target_side) = required_side {
                            // Even at start of a page, parity break may require advancing to target side
                            if self.config.kind == FragmentainerKind::Page
                                && self.current().side != target_side
                            {
                                self.advance_fragmentainer(true, Some(target_side));
                            }
                        }
                    }
                    CombinedBreakDecision::Avoid | CombinedBreakDecision::Allow => {}
                }
            } else if let Some(target_side) =
                curr_break_before.required_page_side(self.config.page_progression)
            {
                if self.config.kind == FragmentainerKind::Page
                    && self.current().side != target_side
                {
                    self.advance_fragmentainer(true, Some(target_side));
                }
            }

            // 2. Lookahead for `break-after: avoid` (e.g. heading glued to following paragraph!):
            // If this item has `break-after: avoid` (or next item has `break-before: avoid`),
            // check if this item + minimum leading fragment of the next item fit together;
            // if not, and we're not at the start of a fresh fragmentainer, push BOTH to next page!
            let item_ba = item.effective_break_after(self.config.kind);
            if let Some(next_item) = items.get(i + 1) {
                let next_bb = next_item.effective_break_before(self.config.kind);
                let keep_with_next = matches!(
                    combine_sibling_breaks(
                        item_ba,
                        next_bb,
                        self.config.kind,
                        self.config.page_progression
                    ),
                    CombinedBreakDecision::Avoid
                );
                if keep_with_next && !self.current().is_at_start() {
                    let top_m = self.compute_effective_top_margin(item.margin_top());
                    let combined_min = top_m
                        + item.unbroken_margin_box_height()
                        - item.margin_top()
                        + next_item.minimum_leading_fragment_height();
                    if combined_min > self.current().remaining_block_size() + 0.001 {
                        self.advance_fragmentainer(false, None);
                    }
                }
            }

            // 3. Layout the item itself
            match item {
                FlowItem::Monolithic(m) => {
                    self.place_monolithic(m, inline_x, avail_inline);
                }
                FlowItem::Block(b) => {
                    self.place_block(b, inline_x, avail_inline, inside_avoid_ancestor);
                }
                FlowItem::Table(t) => {
                    self.place_table(t, inline_x, avail_inline);
                }
            }

            prev_break_after = item_ba;
        }

        // Trailing forced `break-after` on the last item if needed? Per CSS Fragmentation §3.1,
        // a forced `break-after` on the very last box does not generate an empty trailing page.
    }

    fn place_monolithic(&mut self, m: &MonolithicFlowInput, inline_x: f32, avail_inline: f32) {
        let mut top_m = self.compute_effective_top_margin(m.margin.top);
        let box_h = m.border_box_height();

        if top_m + box_h > self.current().remaining_block_size() + 0.001
            && !self.current().is_at_start()
        {
            self.advance_fragmentainer(false, None);
            top_m = self.compute_effective_top_margin(m.margin.top);
        }

        let y = self.current().used_block_size + top_m;
        let width = (avail_inline - m.margin.left - m.margin.right).max(0.0);
        let deco = SlicedDecoration::compute(
            m.style.box_decoration_break,
            m.border,
            m.padding,
            m.margin,
            m.radii,
            true,
            true,
            self.entered_via_forced_break,
            0.0,
            box_h,
        );

        let frag = BoxFragment {
            node_id: m.node_id,
            kind: FragmentKind::Monolithic,
            fragment_index: 0,
            total_fragments: 1,
            rect: Rect::new(inline_x + m.margin.left, y, width, box_h),
            decoration: deco,
            line_range: None,
            is_repeated: false,
            children: Vec::new(),
        };

        self.current_mut().fragments.push(frag);
        self.current_mut().used_block_size = y + box_h + m.margin.bottom;
        self.prev_margin_bottom = m.margin.bottom;
    }

    fn place_block(
        &mut self,
        block: &BlockFlowInput,
        inline_x: f32,
        avail_inline: f32,
        inside_avoid_ancestor: bool,
    ) {
        let avoid_inside =
            inside_avoid_ancestor || block.style.break_inside.is_avoid_for(self.config.kind);
        let total_unbroken = block.unbroken_border_box_height();

        // If `break-inside: avoid` and the whole block doesn't fit here, move to next fragmentainer!
        if avoid_inside && !self.current().is_at_start() {
            let top_m = self.compute_effective_top_margin(block.margin.top);
            if top_m + total_unbroken > self.current().remaining_block_size() + 0.001 {
                self.advance_fragmentainer(false, None);
            }
        }

        // IFC Block (line boxes -> exact `orphans` & `widows` pagination + `slice | clone` decoration)
        if !block.lines.is_empty() {
            self.place_ifc_block(block, inline_x, avail_inline, avoid_inside, total_unbroken);
            return;
        }

        // Empty block (just border/padding/min-height)
        if block.children.is_empty() {
            let mut top_m = self.compute_effective_top_margin(block.margin.top);
            if top_m + total_unbroken > self.current().remaining_block_size() + 0.001
                && !self.current().is_at_start()
            {
                self.advance_fragmentainer(false, None);
                top_m = self.compute_effective_top_margin(block.margin.top);
            }
            let y = self.current().used_block_size + top_m;
            let width = (avail_inline - block.margin.left - block.margin.right).max(0.0);
            let deco = SlicedDecoration::compute(
                block.style.box_decoration_break,
                block.border,
                block.padding,
                block.margin,
                block.radii,
                true,
                true,
                self.entered_via_forced_break,
                0.0,
                total_unbroken,
            );
            self.current_mut().fragments.push(BoxFragment {
                node_id: block.node_id,
                kind: FragmentKind::Block,
                fragment_index: 0,
                total_fragments: 1,
                rect: Rect::new(inline_x + block.margin.left, y, width, total_unbroken),
                decoration: deco,
                line_range: None,
                is_repeated: false,
                children: Vec::new(),
            });
            self.current_mut().used_block_size = y + total_unbroken + block.margin.bottom;
            self.prev_margin_bottom = block.margin.bottom;
            return;
        }

        // BFC Container Block with child FlowItems
        self.place_bfc_block(block, inline_x, avail_inline, avoid_inside, total_unbroken);
    }

    fn place_ifc_block(
        &mut self,
        block: &BlockFlowInput,
        inline_x: f32,
        avail_inline: f32,
        avoid_inside: bool,
        total_unbroken: f32,
    ) {
        let mode = block.style.box_decoration_break;
        let orphans = block.style.effective_orphans();
        let widows = block.style.effective_widows();
        let width = (avail_inline - block.margin.left - block.margin.right).max(0.0);

        let mut cursor = 0usize;
        let total_lines = block.lines.len();
        let mut frag_idx = 0usize;
        let mut slice_bg_offset_y = 0.0f32;
        let mut placed_refs: Vec<(usize, usize)> = Vec::new(); // (fragmentainer_idx, fragment_pos)

        while cursor < total_lines {
            let is_first = frag_idx == 0;
            let top_m = if is_first {
                self.compute_effective_top_margin(block.margin.top)
            } else {
                0.0
            };

            let at_start = self.current().is_at_start();
            let remaining_space = (self.current().remaining_block_size() - top_m).max(0.0);

            // First check if ALL remaining lines fit (accounting for final bottom chrome!)
            let (top_c_all, bot_c_all) =
                fragment_chrome_budget(mode, block.border, block.padding, is_first, true);
            let remaining_lines_h: f32 = block.lines[cursor..].iter().map(|l| l.height).sum();

            if remaining_lines_h + top_c_all + bot_c_all <= remaining_space + 0.001 {
                let frag_h = (remaining_lines_h + top_c_all + bot_c_all)
                    .max(if is_first { block.explicit_min_height } else { 0.0 });
                let y = self.current().used_block_size + top_m;
                let bg_total = match mode {
                    BoxDecorationBreak::Slice => total_unbroken,
                    BoxDecorationBreak::Clone => frag_h,
                };
                let deco = SlicedDecoration::compute(
                    mode,
                    block.border,
                    block.padding,
                    block.margin,
                    block.radii,
                    is_first,
                    true,
                    self.entered_via_forced_break,
                    slice_bg_offset_y,
                    bg_total,
                );
                let f_pos = self.current().fragments.len();
                let p_idx = self.current().index;
                self.current_mut().fragments.push(BoxFragment {
                    node_id: block.node_id,
                    kind: FragmentKind::Block,
                    fragment_index: frag_idx,
                    total_fragments: 0, // finalized below
                    rect: Rect::new(inline_x + block.margin.left, y, width, frag_h),
                    decoration: deco,
                    line_range: Some((cursor, total_lines)),
                    is_repeated: false,
                    children: Vec::new(),
                });
                placed_refs.push((p_idx, f_pos));
                self.current_mut().used_block_size = y + frag_h + block.margin.bottom;
                self.prev_margin_bottom = block.margin.bottom;
                break;
            }

            // Does not fit whole -> if `break-inside: avoid` and not at start, defer!
            if avoid_inside && !at_start {
                self.advance_fragmentainer(false, None);
                continue;
            }
            if avoid_inside && at_start {
                self.metrics.avoid_violations += 1;
            }

            // Compute available content height for a NON-final fragment (under `Clone`, bottom chrome
            // is STILL consumed on every intermediate fragment; under `Slice`, bottom chrome is 0!)
            let (top_c_split, bot_c_split) =
                fragment_chrome_budget(mode, block.border, block.padding, is_first, false);
            let avail_for_lines = (remaining_space - top_c_split - bot_c_split).max(0.0);

            let decision = solve_orphan_widow_split(
                &block.lines[cursor..],
                avail_for_lines,
                orphans,
                widows,
                at_start,
            );

            match decision {
                LineSplitDecision::DeferToNextFragmentainer => {
                    self.metrics.orphan_widow_adjustments += 1;
                    self.advance_fragmentainer(false, None);
                    continue;
                }
                LineSplitDecision::FitAll => {
                    // Lines fit for split chrome, but needed bottom chrome of final fragment:
                    // if we're under `Slice` and adding bottom border/padding overflows, defer if not at start,
                    // otherwise take `total_lines - cursor - 1` (respecting widows) or force fit.
                    let count = (total_lines - cursor).max(1);
                    let taken_h: f32 = block.lines[cursor..cursor + count]
                        .iter()
                        .map(|l| l.height)
                        .sum();
                    let frag_h = taken_h + top_c_all + bot_c_all;
                    let y = self.current().used_block_size + top_m;
                    let bg_total = match mode {
                        BoxDecorationBreak::Slice => total_unbroken,
                        BoxDecorationBreak::Clone => frag_h,
                    };
                    let deco = SlicedDecoration::compute(
                        mode,
                        block.border,
                        block.padding,
                        block.margin,
                        block.radii,
                        is_first,
                        true,
                        self.entered_via_forced_break,
                        slice_bg_offset_y,
                        bg_total,
                    );
                    let f_pos = self.current().fragments.len();
                    let p_idx = self.current().index;
                    self.current_mut().fragments.push(BoxFragment {
                        node_id: block.node_id,
                        kind: FragmentKind::Block,
                        fragment_index: frag_idx,
                        total_fragments: 0,
                        rect: Rect::new(inline_x + block.margin.left, y, width, frag_h),
                        decoration: deco,
                        line_range: Some((cursor, cursor + count)),
                        is_repeated: false,
                        children: Vec::new(),
                    });
                    placed_refs.push((p_idx, f_pos));
                    self.current_mut().used_block_size = y + frag_h + block.margin.bottom;
                    self.prev_margin_bottom = block.margin.bottom;
                    break;
                }
                LineSplitDecision::SplitAfter {
                    count,
                    adjusted_for_widows,
                } => {
                    if adjusted_for_widows {
                        self.metrics.orphan_widow_adjustments += 1;
                    }
                    let end = (cursor + count).min(total_lines);
                    let is_last = end == total_lines;
                    let taken_h: f32 = block.lines[cursor..end].iter().map(|l| l.height).sum();
                    let (tc, bc) =
                        fragment_chrome_budget(mode, block.border, block.padding, is_first, is_last);
                    let frag_h = taken_h + tc + bc;
                    let y = self.current().used_block_size + top_m;
                    let bg_total = match mode {
                        BoxDecorationBreak::Slice => total_unbroken,
                        BoxDecorationBreak::Clone => frag_h,
                    };
                    let deco = SlicedDecoration::compute(
                        mode,
                        block.border,
                        block.padding,
                        block.margin,
                        block.radii,
                        is_first,
                        is_last,
                        self.entered_via_forced_break,
                        slice_bg_offset_y,
                        bg_total,
                    );
                    let f_pos = self.current().fragments.len();
                    let p_idx = self.current().index;
                    self.current_mut().fragments.push(BoxFragment {
                        node_id: block.node_id,
                        kind: FragmentKind::Block,
                        fragment_index: frag_idx,
                        total_fragments: 0,
                        rect: Rect::new(inline_x + block.margin.left, y, width, frag_h),
                        decoration: deco,
                        line_range: Some((cursor, end)),
                        is_repeated: false,
                        children: Vec::new(),
                    });
                    placed_refs.push((p_idx, f_pos));
                    self.current_mut().used_block_size =
                        y + frag_h + if is_last { block.margin.bottom } else { 0.0 };
                    self.prev_margin_bottom = if is_last { block.margin.bottom } else { 0.0 };

                    slice_bg_offset_y += frag_h;
                    cursor = end;
                    frag_idx += 1;

                    if !is_last {
                        self.advance_fragmentainer(false, None);
                    }
                }
            }
        }

        // Back-fill `total_fragments` on all fragments produced for this block
        let total_frags = placed_refs.len();
        for (p_idx, f_pos) in placed_refs {
            if let Some(f) = self.fragmentainers[p_idx].fragments.get_mut(f_pos) {
                f.total_fragments = total_frags;
            }
        }
    }

    fn place_bfc_block(
        &mut self,
        block: &BlockFlowInput,
        inline_x: f32,
        avail_inline: f32,
        avoid_inside: bool,
        total_unbroken: f32,
    ) {
        let mode = block.style.box_decoration_break;
        let width = (avail_inline - block.margin.left - block.margin.right).max(0.0);
        let inner_x = inline_x + block.margin.left + block.border.left + block.padding.left;
        let inner_w = (width - block.border.left - block.border.right - block.padding.left - block.padding.right)
            .max(0.0);

        let top_m = self.compute_effective_top_margin(block.margin.top);
        let start_page = self.current().index;
        let start_y = self.current().used_block_size + top_m;

        // Reserve top chrome (border + padding)
        self.current_mut().used_block_size = start_y + block.border.top + block.padding.top;
        self.prev_margin_bottom = 0.0;

        // Snapshot fragment count per page before laying out children so we can wrap them
        // into parent container fragments on every page spanned!
        let start_frag_counts: Vec<usize> = self
            .fragmentainers
            .iter()
            .map(|f| f.fragments.len())
            .collect();

        // Layout children into the engine (they may span multiple pages!)
        self.layout_sibling_list(&block.children, inner_x, inner_w, avoid_inside);

        // Add bottom chrome on the final page
        let bottom_chrome = block.border.bottom + block.padding.bottom;
        if self.current().remaining_block_size() < bottom_chrome && !self.current().is_at_start() {
            self.advance_fragmentainer(false, None);
        }
        let final_page = self.current().index;
        let total_spanned = final_page - start_page + 1;
        let mut slice_bg_offset_y = 0.0f32;

        for p_idx in start_page..=final_page {
            let is_first = p_idx == start_page;
            let is_last = p_idx == final_page;
            let frag_idx = p_idx - start_page;

            let prev_len = start_frag_counts.get(p_idx).copied().unwrap_or(0);
            let child_frags: Vec<BoxFragment> = self.fragmentainers[p_idx]
                .fragments
                .drain(prev_len..)
                .collect();

            let (tc, bc) =
                fragment_chrome_budget(mode, block.border, block.padding, is_first, is_last);
            let frag_y = if is_first {
                start_y
            } else {
                child_frags
                    .first()
                    .map(|c| (c.rect.y() - tc).max(0.0))
                    .unwrap_or(0.0)
            };

            let content_bottom = child_frags
                .iter()
                .map(|c| c.rect.y() + c.rect.height())
                .fold(frag_y + tc, f32::max);
            let frag_h = (content_bottom - frag_y + bc).max(tc + bc);

            let bg_total = match mode {
                BoxDecorationBreak::Slice => total_unbroken,
                BoxDecorationBreak::Clone => frag_h,
            };
            let deco = SlicedDecoration::compute(
                mode,
                block.border,
                block.padding,
                block.margin,
                block.radii,
                is_first,
                is_last,
                is_first && self.entered_via_forced_break,
                slice_bg_offset_y,
                bg_total,
            );

            self.fragmentainers[p_idx].fragments.push(BoxFragment {
                node_id: block.node_id,
                kind: FragmentKind::Block,
                fragment_index: frag_idx,
                total_fragments: total_spanned,
                rect: Rect::new(inline_x + block.margin.left, frag_y, width, frag_h),
                decoration: deco,
                line_range: None,
                is_repeated: false,
                children: child_frags,
            });

            if is_last {
                self.fragmentainers[p_idx].used_block_size =
                    (frag_y + frag_h + block.margin.bottom).max(self.fragmentainers[p_idx].used_block_size);
                self.prev_margin_bottom = block.margin.bottom;
            }
            slice_bg_offset_y += frag_h;
        }
    }

    // ========================================================================
    // 7. Repeated `<thead>` / `<tfoot>` Table Fragmentation Engine (§3.4)
    // ========================================================================

    fn place_table(&mut self, table: &TableFlowInput, inline_x: f32, avail_inline: f32) {
        let mode = table.style.box_decoration_break;
        let sp = table.effective_row_spacing();
        let width = (avail_inline - table.margin.left - table.margin.right).max(0.0);
        let inner_x = inline_x + table.margin.left + table.border.left + table.padding.left;
        let inner_w = (width - table.border.left - table.border.right - table.padding.left - table.padding.right)
            .max(0.0);

        let avoid_inside = table.style.break_inside.is_avoid_for(self.config.kind);
        let unbroken_h = FlowItem::Table(table.clone()).unbroken_margin_box_height()
            - table.margin.top
            - table.margin.bottom;

        // If `break-inside: avoid` and full table doesn't fit here, move to next page first!
        if avoid_inside && !self.current().is_at_start() {
            let top_m = self.compute_effective_top_margin(table.margin.top);
            if top_m + unbroken_h > self.current().remaining_block_size() + 0.001 {
                self.advance_fragmentainer(false, None);
            }
        }

        // Flatten all tbody rows in order
        let all_body_rows: Vec<&TableRowInput> = table
            .tbody_groups
            .iter()
            .flat_map(|g| g.rows.iter())
            .collect();

        let thead_h = table.thead.as_ref().map_or(0.0, |s| s.total_height(sp));
        let tfoot_h = table.tfoot.as_ref().map_or(0.0, |s| s.total_height(sp));

        // CSS Fragmentation §3.4 safety check: repeat `thead` / `tfoot` ONLY if their combined
        // height leaves sufficient room for body rows (<= max_repeated_table_chrome_ratio of page).
        let max_chrome = self.config.block_size * self.config.max_repeated_table_chrome_ratio;
        let want_repeat_head = table.thead.as_ref().is_some_and(|s| s.repeat_on_break);
        let want_repeat_foot = table.tfoot.as_ref().is_some_and(|s| s.repeat_on_break);
        let repeated_chrome =
            (if want_repeat_head { thead_h } else { 0.0 })
                + (if want_repeat_foot { tfoot_h } else { 0.0 });

        let (repeat_head, repeat_foot) = if repeated_chrome > max_chrome && (want_repeat_head || want_repeat_foot) {
            self.metrics.suppressed_table_repetitions += 1;
            (false, false)
        } else {
            (want_repeat_head, want_repeat_foot)
        };

        let mut row_cursor = 0usize;
        let mut frag_idx = 0usize;
        let mut placed_refs: Vec<(usize, usize)> = Vec::new();
        let mut slice_bg_offset_y = 0.0f32;
        let mut caption_placed_top = false;

        // Handle empty-body table cleanly (still renders caption + thead + tfoot once)
        let total_rows = all_body_rows.len();

        loop {
            let is_first = frag_idx == 0;
            let top_m = if is_first {
                self.compute_effective_top_margin(table.margin.top)
            } else {
                0.0
            };

            let include_top_caption = is_first
                && !caption_placed_top
                && table
                    .caption
                    .as_ref()
                    .is_some_and(|c| c.side == CaptionSide::Top);
            let top_cap_h = if include_top_caption {
                table.caption.as_ref().map_or(0.0, |c| c.height)
            } else {
                0.0
            };

            let include_head = table.thead.is_some() && (is_first || repeat_head);
            let head_h_here = if include_head { thead_h } else { 0.0 };

            let (tc, bc_split) =
                fragment_chrome_budget(mode, table.border, table.padding, is_first, false);
            let (_, bc_last) =
                fragment_chrome_budget(mode, table.border, table.padding, is_first, true);

            // Minimum needed on this page to place at least 1 body row (if any remain)
            let next_row_h = all_body_rows.get(row_cursor).map_or(0.0, |r| r.height);
            let reserved_foot_h = if table.tfoot.is_some() && repeat_foot {
                tfoot_h
            } else {
                0.0
            };
            let min_needed = top_m + tc + top_cap_h + head_h_here + next_row_h + reserved_foot_h + bc_split;

            if !self.current().is_at_start()
                && min_needed > self.current().remaining_block_size() + 0.001
            {
                self.advance_fragmentainer(false, None);
                continue;
            }

            let y_start = self.current().used_block_size + top_m;
            let mut local_y = y_start + tc;
            let mut children = Vec::new();

            // Top caption (first page only)
            if include_top_caption {
                if let Some(cap) = &table.caption {
                    children.push(BoxFragment {
                        node_id: cap.node_id,
                        kind: FragmentKind::TableCaption,
                        fragment_index: 0,
                        total_fragments: 1,
                        rect: Rect::new(inner_x, local_y, inner_w, cap.height),
                        decoration: SlicedDecoration::default(),
                        line_range: None,
                        is_repeated: false,
                        children: Vec::new(),
                    });
                    local_y += cap.height;
                    caption_placed_top = true;
                }
            }

            // `<thead>` placement (first page or repeated on continuation pages!)
            if include_head {
                if let Some(thead) = &table.thead {
                    let is_rep = !is_first;
                    if is_rep {
                        self.metrics.repeated_table_headers += 1;
                    }
                    children.push(BoxFragment {
                        node_id: thead.section_id,
                        kind: FragmentKind::TableHeader,
                        fragment_index: frag_idx,
                        total_fragments: 0,
                        rect: Rect::new(inner_x, local_y, inner_w, head_h_here),
                        decoration: SlicedDecoration::default(),
                        line_range: None,
                        is_repeated: is_rep,
                        children: Vec::new(),
                    });
                    local_y += head_h_here + if total_rows > row_cursor { sp } else { 0.0 };
                }
            }

            // Fill as many `<tbody>` rows as fit before the reserved footer + bottom chrome!
            let page_bottom = self.current().block_size;
            let mut rows_placed_here = 0usize;
            let mut prev_row_ba = BreakBeforeAfter::Auto;

            while row_cursor < total_rows {
                let row = all_body_rows[row_cursor];

                // Row-level forced break between rows
                if rows_placed_here > 0 {
                    if let CombinedBreakDecision::Forced { .. } = combine_sibling_breaks(
                        prev_row_ba,
                        row.break_before,
                        self.config.kind,
                        self.config.page_progression,
                    ) {
                        break;
                    }
                }

                let is_final_row = row_cursor + 1 == total_rows;
                let foot_reserve = if table.tfoot.is_some() && (repeat_foot || is_final_row) {
                    tfoot_h + sp
                } else {
                    0.0
                };
                let bottom_cap_reserve = if is_final_row
                    && table
                        .caption
                        .as_ref()
                        .is_some_and(|c| c.side == CaptionSide::Bottom)
                {
                    table.caption.as_ref().map_or(0.0, |c| c.height)
                } else {
                    0.0
                };
                let chrome_reserve = if is_final_row { bc_last } else { bc_split };

                let projected_end =
                    local_y + row.height + foot_reserve + bottom_cap_reserve + chrome_reserve;

                if projected_end > page_bottom + 0.001 && rows_placed_here > 0 {
                    break;
                }

                children.push(BoxFragment {
                    node_id: row.row_id,
                    kind: FragmentKind::TableBodyRow,
                    fragment_index: 0,
                    total_fragments: 1,
                    rect: Rect::new(inner_x, local_y, inner_w, row.height),
                    decoration: SlicedDecoration::default(),
                    line_range: None,
                    is_repeated: false,
                    children: Vec::new(),
                });
                local_y += row.height + sp;
                rows_placed_here += 1;
                prev_row_ba = row.break_after;
                row_cursor += 1;
            }

            let is_last = row_cursor >= total_rows;

            // `<tfoot>` placement (repeated on non-final pages when `repeat_foot`, and always on final page!)
            if let Some(tfoot) = &table.tfoot {
                if is_last || repeat_foot {
                    let is_rep = !is_last;
                    if is_rep {
                        self.metrics.repeated_table_footers += 1;
                    }
                    children.push(BoxFragment {
                        node_id: tfoot.section_id,
                        kind: FragmentKind::TableFooter,
                        fragment_index: frag_idx,
                        total_fragments: 0,
                        rect: Rect::new(inner_x, local_y, inner_w, tfoot_h),
                        decoration: SlicedDecoration::default(),
                        line_range: None,
                        is_repeated: is_rep,
                        children: Vec::new(),
                    });
                    local_y += tfoot_h;
                }
            }

            // Bottom caption (final page only)
            if is_last {
                if let Some(cap) = &table.caption {
                    if cap.side == CaptionSide::Bottom {
                        children.push(BoxFragment {
                            node_id: cap.node_id,
                            kind: FragmentKind::TableCaption,
                            fragment_index: 0,
                            total_fragments: 1,
                            rect: Rect::new(inner_x, local_y, inner_w, cap.height),
                            decoration: SlicedDecoration::default(),
                            line_range: None,
                            is_repeated: false,
                            children: Vec::new(),
                        });
                        local_y += cap.height;
                    }
                }
            }

            let bc = if is_last { bc_last } else { bc_split };
            let frag_h = (local_y - y_start) + bc;
            let bg_total = match mode {
                BoxDecorationBreak::Slice => unbroken_h,
                BoxDecorationBreak::Clone => frag_h,
            };
            let deco = SlicedDecoration::compute(
                mode,
                table.border,
                table.padding,
                table.margin,
                table.radii,
                is_first,
                is_last,
                self.entered_via_forced_break,
                slice_bg_offset_y,
                bg_total,
            );

            let f_pos = self.current().fragments.len();
            let p_idx = self.current().index;
            self.current_mut().fragments.push(BoxFragment {
                node_id: table.node_id,
                kind: FragmentKind::Table,
                fragment_index: frag_idx,
                total_fragments: 0,
                rect: Rect::new(inline_x + table.margin.left, y_start, width, frag_h),
                decoration: deco,
                line_range: None,
                is_repeated: false,
                children,
            });
            placed_refs.push((p_idx, f_pos));

            self.current_mut().used_block_size =
                y_start + frag_h + if is_last { table.margin.bottom } else { 0.0 };
            self.prev_margin_bottom = if is_last { table.margin.bottom } else { 0.0 };
            slice_bg_offset_y += frag_h;
            frag_idx += 1;

            if is_last {
                break;
            }
            self.advance_fragmentainer(false, None);
        }

        // Back-fill `total_fragments` on all table fragments and repeated headers/footers
        let total_frags = placed_refs.len();
        for (p_idx, f_pos) in placed_refs {
            if let Some(f) = self.fragmentainers[p_idx].fragments.get_mut(f_pos) {
                f.total_fragments = total_frags;
                for c in &mut f.children {
                    if matches!(c.kind, FragmentKind::TableHeader | FragmentKind::TableFooter) {
                        c.total_fragments = total_frags;
                    }
                }
            }
        }
    }

    fn finalize(mut self) -> FragmentationResult {
        self.metrics.total_fragmentainers = self.fragmentainers.len();
        FragmentationResult {
            kind: self.config.kind,
            fragmentainers: self.fragmentainers,
            metrics: self.metrics,
        }
    }
}

/// Convenience entry point for paginated (paged media / print) fragmentation.
pub fn fragment_into_pages(
    items: &[FlowItem],
    page_inline_size: f32,
    page_block_size: f32,
) -> FragmentationResult {
    FragmentationEngine::new(FragmentainerConfig::paged(page_inline_size, page_block_size))
        .fragment_flow(items)
}

/// Convenience entry point for multi-column fragmentation.
pub fn fragment_into_columns(
    items: &[FlowItem],
    column_inline_size: f32,
    column_block_size: f32,
) -> FragmentationResult {
    FragmentationEngine::new(FragmentainerConfig::columns(
        column_inline_size,
        column_block_size,
    ))
    .fragment_flow(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn break_property_parsing_and_combination() {
        assert_eq!(BreakBeforeAfter::parse("avoid-page"), BreakBeforeAfter::AvoidPage);
        assert_eq!(BreakBeforeAfter::parse("column"), BreakBeforeAfter::Column);
        assert_eq!(BreakInside::parse("avoid-column"), BreakInside::AvoidColumn);
        assert_eq!(BoxDecorationBreak::parse("clone"), BoxDecorationBreak::Clone);

        // Forced break overrides avoid break
        let d = combine_sibling_breaks(
            BreakBeforeAfter::Avoid,
            BreakBeforeAfter::Page,
            FragmentainerKind::Page,
            PageProgression::Ltr,
        );
        assert_eq!(d, CombinedBreakDecision::Forced { required_side: None });

        // `avoid-column` does NOT trigger in `Page` context
        assert!(!BreakBeforeAfter::AvoidColumn.is_avoid_for(FragmentainerKind::Page));
        assert!(BreakBeforeAfter::AvoidColumn.is_avoid_for(FragmentainerKind::Column));
    }
}
