//! Layout box types and node representations.

use crate::dimensions::Dimensions;
use nirvana_core::arena::Id;
use nirvana_core::geometry::{Rect, Size};
use nirvana_dom::node::Node;
use nirvana_style::values::{Display, Position};

/// A single shaped, positioned line of text produced during inline flow layout.
#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    pub text: String,
    pub rect: Rect,
    pub font_size: f32,
    /// Concrete face (plus synthetic styling) the run must be painted with.
    pub font: nirvana_font::ResolvedFont,
    /// Inter-character spacing applied after every glyph.
    pub letter_spacing: f32,
}

/// The formatting type of a layout box.
#[derive(Debug, Clone, PartialEq)]
pub enum BoxType {
    /// A block-level container backed by a DOM node (e.g. `div`, `p`, `html`, `body`, `table`, `flex`).
    BlockNode(Id<Node>),
    /// An inline-level box backed by a DOM node (e.g. `span`, `a`, text node, `img`, `inline-block`).
    InlineNode(Id<Node>),
    /// An anonymous block box generated to wrap inline children inside a block container
    /// that also contains block-level children (CSS 2.1 §9.2.1.1).
    AnonymousBlock,
    /// A generated `::before` / `::after` box belonging to a host element.
    PseudoElement {
        /// Element that generated this box.
        host: Id<Node>,
        /// True for `::after`, false for `::before`.
        after: bool,
    },
}

/// A node in the Layout Tree representing a formatted box with box-model dimensions.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    pub box_type: BoxType,
    pub display_mode: Display,
    pub position_mode: Position,
    pub dimensions: Dimensions,
    pub children: Vec<LayoutBox>,
    /// Intrinsic dimensions for replaced elements (e.g. `<img>`, `<input>`, `<button>`).
    pub intrinsic_size: Option<Size>,
    /// Raw collapsed text for `NodeType::Text` boxes or `<select>` selected text.
    pub text_content: Option<String>,
    /// Laid-out per-line text runs produced by inline flow layout.
    pub text_runs: Vec<TextRun>,
    /// True when this box represents a forced line break (`<br>`).
    pub is_line_break: bool,
    /// A floated box (`float: left | right`), taken out of its parent's flow height.
    pub is_float: bool,
    /// Lowest float bottom in the formatting context this box starts, if it starts one.
    pub float_bottom: Option<f32>,
    /// A table's content bottom including the `border-spacing` below its last row.
    pub table_bottom: Option<f32>,
    /// Widths from a table's `<col>` / `<colgroup>` elements, one per column.
    pub column_widths: Vec<nirvana_style::values::Length>,
    /// Table cell `colspan` (defaults to 1).
    pub colspan: usize,
    /// Table cell `rowspan` (defaults to 1; 0 spans to the end of the row group).
    pub rowspan: usize,
    /// Computed style for generated `::before` / `::after` boxes. Boxed: the style is
    /// ~1.7 KB and only generated boxes carry one, so keeping it inline made every
    /// layout box that large.
    pub pseudo_style: Option<Box<nirvana_style::values::ComputedValues>>,
    /// Block-level boxes that still size to their content when `width: auto`
    /// (HTML §15.5.2: a `<button>` laid out as a block or flex container).
    pub shrink_to_fit: bool,
    /// An anonymous table that is the whole content of an `inline-table` box: it takes the
    /// box's full width instead of shrinking to its columns.
    pub fills_container: bool,
    /// 1 for a `table-header-group`, 2 for a `table-footer-group`, 0 otherwise.
    pub table_group: u8,
    /// A replaced box with no natural width (an `<svg>` without `width` or `viewBox`): it
    /// is 300px wide by default but adds nothing to a min-content size.
    pub no_natural_width: bool,
    /// A replaced box whose default size is not a natural aspect ratio (form controls,
    /// `<iframe>`, `<audio controls>`): setting only its width leaves its height alone,
    /// so a `width: 100%` button stays one line tall (CSS Images 3 §5.1).
    pub no_natural_ratio: bool,
    /// Border-box width a flex container decided for this item (its used main or cross
    /// size); block layout takes it instead of resolving `width` again.
    pub forced_width: Option<f32>,
    /// Border-box height decided by a flex container (column main size, or a stretched
    /// row item's cross size).
    pub forced_height: Option<f32>,
    /// This box's content height when it is definite (a fixed or resolvable `height`, or a
    /// size a flex container decided): what its children's percentage heights and
    /// relative insets resolve against. `None` when it depends on the content.
    pub percent_base_height: Option<f32>,
    /// Set by block layout when this box starts its own block formatting context
    /// (`overflow` other than visible, `display: flow-root`, a float, and so on).
    pub independent_fc: bool,
    /// For an absolutely positioned box: its static position (`content.origin.x` before
    /// positioning) marks its right edge, as in a right-to-left container.
    pub static_from_right: bool,
    /// The outside `::marker` of a list item, painted in the margin beside its first line.
    pub list_marker: Option<Box<ListMarker>>,
    /// This box is an inside `::marker` (an inline at the start of its list item).
    pub is_list_marker: bool,
    /// A form control (`<input>`, `<button>`, `<select>`) drawn as a replaced box whose
    /// baseline is that of its text, not its bottom margin edge.
    pub text_baseline: bool,
    /// Bottom of the last line box of this box's inline content, which can lie below
    /// every box on it (the strut's descent under an image).
    pub inline_bottom: Option<f32>,
    /// This box's own bottom margin, kept when its last child's bottom margin collapsed
    /// into it, so `line-clamp` can undo that collapse when it hides the child.
    pub own_margin_bottom: Option<f32>,
    /// Inside a `line-clamp` container: the ellipsis a last kept line in this block ends
    /// with, in this block's style.
    pub line_ellipsis: Option<Box<crate::line_clamp::Ellipsis>>,
    /// A grid container's tracks, kept for its absolutely positioned children, whose
    /// containing block is the grid area they name (CSS Grid 1 §9).
    pub grid_tracks: Option<Box<GridTracks>>,
}

/// Where a grid container's tracks lie, relative to its content box's origin.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridTracks {
    /// (start, end) of each column, in x.
    pub cols: Vec<(f32, f32)>,
    /// (start, end) of each row, in y.
    pub rows: Vec<(f32, f32)>,
    /// Columns and rows of the explicit grid (negative line numbers count back from its end).
    pub explicit_cols: usize,
    pub explicit_rows: usize,
}

/// An outside list marker (CSS Lists 3 §3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ListMarker {
    /// The marker's text, for example `"3. "` or `"• "`.
    pub text: String,
    /// `list-style-image`, drawn instead of the text once it loads.
    pub image: Option<std::sync::Arc<str>>,
    /// The `::marker` style (colour, font).
    pub style: Box<nirvana_style::values::ComputedValues>,
    /// How far floats beside the first line push its start in from the content edge
    /// (left in ltr, right in rtl): an outside marker hangs before that line start.
    pub float_inset: f32,
}

impl LayoutBox {
    /// Creates a new `LayoutBox` with default dimensions and no children.
    pub fn new(box_type: BoxType) -> Self {
        let display_mode = match box_type {
            BoxType::BlockNode(_) | BoxType::AnonymousBlock => Display::Block,
            BoxType::InlineNode(_) | BoxType::PseudoElement { .. } => Display::Inline,
        };
        Self {
            box_type,
            display_mode,
            position_mode: Position::Static,
            dimensions: Dimensions::default(),
            children: Vec::new(),
            intrinsic_size: None,
            text_content: None,
            text_runs: Vec::new(),
            is_line_break: false,
            is_float: false,
            float_bottom: None,
            table_bottom: None,
            column_widths: Vec::new(),
            colspan: 1,
            rowspan: 1,
            pseudo_style: None,
            shrink_to_fit: false,
            text_baseline: false,
            inline_bottom: None,
            own_margin_bottom: None,
            line_ellipsis: None,
            grid_tracks: None,
            fills_container: false,
            table_group: 0,
            no_natural_width: false,
            no_natural_ratio: false,
            forced_width: None,
            forced_height: None,
            percent_base_height: None,
            independent_fc: false,
            static_from_right: false,
            list_marker: None,
            is_list_marker: false,
        }
    }

    /// Returns `true` if this box is out of normal document flow (`absolute` or `fixed`).
    #[inline]
    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position_mode, Position::Absolute | Position::Fixed)
    }

    /// Returns `true` if this box represents a replaced element (like `<img>`).
    #[inline]
    pub fn is_replaced(&self) -> bool {
        self.intrinsic_size.is_some()
    }

    /// Content height that a non-replaced box's `aspect-ratio` gives it from its used
    /// content width. The ratio applies to the box `box-sizing` names (CSS Sizing 4
    /// §5.1), so with `border-box` padding and border count on both sides.
    pub fn aspect_ratio_content_height(&self, ratio: f32, border_box: bool) -> Option<f32> {
        let w = self.dimensions.content.size.width;
        if !(ratio > 0.0 && ratio.is_finite() && w > 0.0) {
            return None;
        }
        if !border_box {
            return Some(w / ratio);
        }
        let d = &self.dimensions;
        let h_chrome = d.padding.left + d.padding.right + d.border.left + d.border.right;
        let v_chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
        Some(((w + h_chrome) / ratio - v_chrome).max(0.0))
    }

    /// The natural width / height ratio of a replaced box, if it has one.
    pub fn natural_ratio(&self) -> Option<f32> {
        match self.intrinsic_size {
            Some(s) if !self.no_natural_ratio && s.width > 0.0 && s.height > 0.0 => Some(s.width / s.height),
            _ => None,
        }
    }

    /// Returns the DOM node ID associated with this box, if any.
    pub fn node_id(&self) -> Option<Id<Node>> {
        match self.box_type {
            BoxType::BlockNode(id) | BoxType::InlineNode(id) => Some(id),
            BoxType::PseudoElement { host, .. } => Some(host),
            BoxType::AnonymousBlock => None,
        }
    }

    /// Returns `true` if this is a block-level box (`BlockNode` or `AnonymousBlock`).
    pub fn is_block_level(&self) -> bool {
        match self.box_type {
            BoxType::BlockNode(_) | BoxType::AnonymousBlock => true,
            // A generated box is block-level when its `display` is (e.g. `display: block`).
            BoxType::PseudoElement { .. } => !self.pseudo_display_is_inline(),
            BoxType::InlineNode(_) => false,
        }
    }

    fn pseudo_display_is_inline(&self) -> bool {
        matches!(
            self.display_mode,
            Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::None
        )
    }

    /// Returns `true` if this is an inline-level box (`InlineNode`).
    /// True when this box's in-flow children are all inline-level, so they lay out as one
    /// inline formatting context. Absolutely positioned and fixed children take no part
    /// in the flow (CSS 2.1 §9.2.1.1), so they never force block layout of the text.
    pub fn children_flow_inline(&self) -> bool {
        let mut any_inline = false;
        for c in &self.children {
            if c.is_inline_level() {
                any_inline = true;
            } else if !c.is_out_of_flow() && !c.is_float {
                // A float, block-level or not, is placed by the line it occurs on.
                return false;
            }
        }
        any_inline
    }

    pub fn is_inline_level(&self) -> bool {
        match self.box_type {
            BoxType::InlineNode(_) => true,
            BoxType::PseudoElement { .. } => self.pseudo_display_is_inline(),
            _ => false,
        }
    }

    /// Returns the generated-content style when this is a pseudo-element box.
    pub fn pseudo_style(&self) -> Option<&nirvana_style::values::ComputedValues> {
        self.pseudo_style.as_deref()
    }

    /// Returns this box's own pseudo-element style, or looks up its DOM node style.
    pub fn effective_style<'a>(
        &'a self,
        style_tree: &'a nirvana_style::compute::StyleTree,
    ) -> Option<&'a nirvana_style::values::ComputedValues> {
        self.pseudo_style()
            .or_else(|| self.node_id().and_then(|id| style_tree.get_style(id)))
    }

    /// Translates this box, its laid-out text runs, and all descendants by `(dx, dy)`.
    pub fn shift_by(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.dimensions.content.origin.x += dx;
        self.dimensions.content.origin.y += dy;
        for run in &mut self.text_runs {
            run.rect.origin.x += dx;
            run.rect.origin.y += dy;
        }
        for child in &mut self.children {
            child.shift_by(dx, dy);
        }
    }
}