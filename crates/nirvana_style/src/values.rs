//! Computed style value representations.

use nirvana_core::color::Rgba;
use std::sync::Arc;
use nirvana_css::ast::Gradient;
use nirvana_font::ResolvedFont;

/// White-space collapsing / wrapping mode.
/// `medium`, the initial `border-*-width`.
pub const BORDER_MEDIUM_PX: f32 = 3.0;

/// `touch-action` allows horizontal panning.
pub const TOUCH_PAN_X: u8 = 1;
/// `touch-action` allows vertical panning.
pub const TOUCH_PAN_Y: u8 = 2;

/// `border-*-style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    /// Parses a `border-style` keyword.
    pub fn parse(k: &str) -> Option<Self> {
        Some(match k.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "hidden" => Self::Hidden,
            "solid" => Self::Solid,
            "dashed" => Self::Dashed,
            "dotted" => Self::Dotted,
            "double" => Self::Double,
            "groove" => Self::Groove,
            "ridge" => Self::Ridge,
            "inset" => Self::Inset,
            "outset" => Self::Outset,
            _ => return None,
        })
    }

    /// Whether the side paints and takes up its width.
    pub fn is_visible(self) -> bool {
        !matches!(self, Self::None | Self::Hidden)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhiteSpace {
    /// Collapse runs of whitespace and wrap lines.
    #[default]
    Normal,
    /// Collapse whitespace but never wrap.
    Nowrap,
    /// Preserve whitespace and newlines, no wrapping.
    Pre,
    /// Preserve whitespace and newlines, wrap when needed.
    PreWrap,
    /// Collapse whitespace, preserve newlines, wrap when needed.
    PreLine,
}

impl WhiteSpace {
    /// True when source newlines are preserved as forced breaks.
    pub fn preserves_newlines(self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine)
    }

    /// True when whitespace inside a line is preserved verbatim.
    pub fn preserves_spaces(self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap)
    }

    /// True when lines may wrap at soft break opportunities.
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::Nowrap | WhiteSpace::Pre)
    }
}

/// Resolved `content` value for a generated box.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ContentKind {
    /// No content.
    #[default]
    None,
    /// Literal text.
    Text(String),
    /// Value of the named attribute on the originating element.
    Attr(String),
    /// A list of strings, attributes, counters and quotes (CSS Generated Content §2).
    /// Counters and quotes depend on document order, so the text comes from the
    /// counters walk ([`crate::lists::generate_content`]).
    Items(Arc<[ContentItem]>),
}

/// One component of a `content` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentItem {
    /// A string.
    Text(String),
    /// `attr(name)`.
    Attr(String),
    /// `counter(name, style)`.
    Counter { name: Arc<str>, style: ListStyleType },
    /// `counters(name, separator, style)`.
    Counters { name: Arc<str>, separator: String, style: ListStyleType },
    /// `open-quote`.
    OpenQuote,
    /// `close-quote`.
    CloseQuote,
    /// `no-open-quote`.
    NoOpenQuote,
    /// `no-close-quote`.
    NoCloseQuote,
}

/// `list-style-type` (CSS Lists 3 §3.3), also the style argument of `counter()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListStyleType {
    /// `none`: no marker.
    None,
    /// A counter style name.
    Named(Arc<str>),
    /// A literal string used as the marker.
    Str(Arc<str>),
}

impl Default for ListStyleType {
    fn default() -> Self {
        ListStyleType::Named(Arc::from("disc"))
    }
}

impl ListStyleType {
    /// The computed value as CSS text.
    pub fn to_css(&self) -> String {
        match self {
            ListStyleType::None => "none".to_string(),
            ListStyleType::Named(n) => n.to_string(),
            ListStyleType::Str(s) => crate::lists::css_string(s),
        }
    }
}

/// One `counter-reset` / `counter-increment` / `counter-set` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterOp {
    pub name: Arc<str>,
    /// The integer given, if any (the defaults are 0 for reset and set, 1 for increment).
    pub value: Option<i64>,
    /// `reversed(name)` in `counter-reset`.
    pub reversed: bool,
}

/// `quotes` (CSS Generated Content §3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Quotes {
    /// `auto`: quotes for the content language.
    #[default]
    Auto,
    /// `none`.
    None,
    /// `match-parent`-free explicit pairs of open and close quotes.
    Pairs(Arc<[(String, String)]>),
}

impl ContentKind {
    /// Resolves the content to a concrete string against the originating element.
    pub fn resolve(
        &self,
        dom: &nirvana_dom::DomTree,
        origin: nirvana_core::arena::Id<nirvana_dom::node::Node>,
    ) -> Option<String> {
        match self {
            ContentKind::None => None,
            ContentKind::Text(t) if t.is_empty() => None,
            ContentKind::Text(t) => Some(t.clone()),
            ContentKind::Attr(name) => dom.get_attribute(origin, name).map(|s| s.to_string()),
            // Counters and quotes need the counters walk; strings and attributes alone
            // resolve here.
            ContentKind::Items(items) => {
                let mut out = String::new();
                for item in items.iter() {
                    match item {
                        ContentItem::Text(t) => out.push_str(t),
                        ContentItem::Attr(a) => out.push_str(dom.get_attribute(origin, a).unwrap_or("")),
                        _ => {}
                    }
                }
                Some(out)
            }
        }
    }
}

/// Text case transformation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextTransform {
    /// Leave text as authored.
    #[default]
    None,
    /// Force upper case.
    Uppercase,
    /// Force lower case.
    Lowercase,
    /// Upper-case the first letter of every word.
    Capitalize,
}

impl TextTransform {
    /// Applies the transform to a text slice.
    pub fn apply(self, text: &str) -> String {
        match self {
            TextTransform::None => text.to_string(),
            TextTransform::Uppercase => text.to_uppercase(),
            TextTransform::Lowercase => text.to_lowercase(),
            TextTransform::Capitalize => {
                let mut out = String::with_capacity(text.len());
                let mut at_word_start = true;
                for c in text.chars() {
                    if c.is_whitespace() {
                        at_word_start = true;
                        out.push(c);
                    } else if at_word_start {
                        out.extend(c.to_uppercase());
                        at_word_start = false;
                    } else {
                        out.push(c);
                    }
                }
                out
            }
        }
    }
}

/// Display layout mode for an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Inline,
    Block,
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
}

impl Display {
    /// True when this element establishes a CSS Grid formatting context.
    pub fn is_grid(self) -> bool {
        matches!(self, Display::Grid | Display::InlineGrid)
    }

    /// True when this element establishes a CSS Flex formatting context.
    pub fn is_flex(self) -> bool {
        matches!(self, Display::Flex | Display::InlineFlex)
    }

    /// Whether layout and paint containment can apply to a box of this display type:
    /// not to non-atomic inlines, internal table boxes or boxless elements.
    pub fn takes_paint_containment(self) -> bool {
        !matches!(
            self,
            Display::Inline
                | Display::TableRowGroup
                | Display::TableRow
                | Display::TableCell
                | Display::Contents
                | Display::None
        )
    }

    /// Whether size containment can apply to a box of this display type: not to
    /// non-atomic inlines, tables, internal table boxes or boxless elements
    /// (CSS Contain 2 §3.1).
    pub fn takes_size_containment(self) -> bool {
        !matches!(
            self,
            Display::Inline
                | Display::Table
                | Display::TableRowGroup
                | Display::TableRow
                | Display::TableCell
                | Display::Contents
                | Display::None
        )
    }
}

/// CSS `float` positioning mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FloatMode {
    #[default]
    None,
    Left,
    Right,
}

/// CSS `clear` float-clearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClearMode {
    #[default]
    None,
    Left,
    Right,
    Both,
}

/// How an explicit `line-height: 0` (or `0px`, or a zero factor) is stored in
/// [`ComputedValues::line_height`]: a length that is zero for layout but not `0.0`,
/// which means `normal`.
pub const LINE_HEIGHT_ZERO: f32 = 1e-4;

/// CSS `vertical-align` mode for inline / table-cell alignment.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Top,
    Middle,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    Px(f32),
    /// The box's middle on the middle of the line box (CSS Inline 3 `baseline-shift:
    /// center`).
    Center,
}

/// One axis of CSS `overflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

impl Overflow {
    pub fn parse(k: &str) -> Option<Self> {
        Some(match k.trim().to_ascii_lowercase().as_str() {
            "visible" => Overflow::Visible,
            "hidden" => Overflow::Hidden,
            "clip" => Overflow::Clip,
            "scroll" => Overflow::Scroll,
            // `overlay` is a legacy alias of `auto`.
            "auto" | "overlay" => Overflow::Auto,
            _ => return None,
        })
    }

    /// The user can scroll this axis (scrollbars, touch, wheel).
    pub fn user_scrollable(self) -> bool {
        matches!(self, Overflow::Scroll | Overflow::Auto)
    }
}

/// CSS `text-overflow` handling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
}

/// CSS `overflow-wrap` / `word-wrap` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverflowWrap {
    #[default]
    Normal,
    BreakWord,
    Anywhere,
}

/// CSS `word-break` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
}

/// CSS `object-fit` mode for replaced elements (`<img>`, `<video>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// CSS `direction` writing direction for BiDi reordering and layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// CSS `mix-blend-mode` compositing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixBlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Exclusion,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Hue,
    Saturation,
    Color,
    Luminosity,
    PlusLighter,
}

/// CSS positioning scheme for layout flow handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// Text horizontal alignment mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// 2D CSS transform components (`translate`, `scale`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2d {
    pub tx: f32,
    pub ty: f32,
    pub scale_x: f32,
    pub scale_y: f32,
}

impl Default for Transform2d {
    fn default() -> Self {
        Self {
            tx: 0.0,
            ty: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
        }
    }
}

impl Transform2d {
    pub fn is_identity(&self) -> bool {
        self.tx.abs() < 0.01
            && self.ty.abs() < 0.01
            && (self.scale_x - 1.0).abs() < 0.001
            && (self.scale_y - 1.0).abs() < 0.001
    }
}

/// One axis of a corner radius: pixels plus a percentage of the box's side on that axis.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RadiusLen {
    pub px: f32,
    pub pct: f32,
}

impl RadiusLen {
    pub const ZERO: RadiusLen = RadiusLen { px: 0.0, pct: 0.0 };

    pub fn px(px: f32) -> Self {
        RadiusLen { px, pct: 0.0 }
    }

    /// The length in px for a box side of `side` px; never negative.
    pub fn resolve(self, side: f32) -> f32 {
        let v = self.px + self.pct * side.max(0.0) / 100.0;
        if v.is_finite() { v.max(0.0) } else { 0.0 }
    }
}

/// CSS `background-size` / `mask-size` sizing mode.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BackgroundSize {
    #[default]
    Auto,
    Cover,
    Contain,
    Explicit(f32, f32),
    /// Single-axis explicit width with `auto` height (preserves image aspect ratio).
    WidthAuto(f32),
    /// Percentage width/height relative to the positioning area (`50%`, `100% 50%`).
    Percent(f32, f32),
    /// Single-axis percentage width with `auto` height.
    PercentAuto(f32),
}

/// One axis of CSS `background-position` / `mask-position`: `pct * (box - img) + px`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PosCoord {
    pub pct: f32,
    pub px: f32,
    /// A `min()` / `max()` / `clamp()` position, whose value depends on the sign and size
    /// of `box - item` and so can't fold into `pct` and `px`. When set, it replaces them.
    pub math: Option<CalcLength>,
}

impl PosCoord {
    pub const ZERO: Self = Self { pct: 0.0, px: 0.0, math: None };
    pub const CENTER: Self = Self { pct: 0.5, px: 0.0, math: None };
    pub const END: Self = Self { pct: 1.0, px: 0.0, math: None };

    /// `pct` (a fraction, 0.5 = 50%) of the free space plus `px`.
    pub const fn linear(pct: f32, px: f32) -> Self {
        Self { pct, px, math: None }
    }

    #[inline]
    pub fn resolve(self, box_dim: f32, item_dim: f32) -> f32 {
        match self.math {
            Some(m) => m.resolve(box_dim - item_dim),
            None => (box_dim - item_dim) * self.pct + self.px,
        }
    }
}

/// 2D CSS `background-position` / `mask-position`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BackgroundPosition {
    pub x: PosCoord,
    pub y: PosCoord,
}

/// CSS `background-repeat` tiling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundRepeat {
    #[default]
    Repeat,
    NoRepeat,
    RepeatX,
    RepeatY,
}

/// CSS Grid track sizing definition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrack {
    Px(f32),
    Percent(f32),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    /// `minmax(min_px, max_fr)` where `max_fr` defaults to 1.0 when flexible.
    MinMax(f32, f32),
    /// `minmax(<length>, <length>)`: both bounds in px.
    MinMaxPx(f32, f32),
}

/// Per-item cross-axis alignment override (`align-self`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignSelf {
    #[default]
    Auto,
    Start,
    Center,
    End,
    Stretch,
}

/// Dimension or length property value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    /// A `calc()` / `min()` / `max()` / `clamp()` length that still depends on its
    /// percentage basis (font and viewport units are already resolved).
    Calc(CalcLength),
}

/// Operation applied to the linear terms of a [`CalcLength`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcOp {
    /// `args[0]`
    Linear,
    /// `min(args[..len])`
    Min,
    /// `max(args[..len])`
    Max,
    /// `clamp(args[0], args[1], args[2])`
    Clamp,
}

/// A percentage-dependent math length in a fixed-size form: up to three linear terms
/// `px + pct% of basis`, combined by [`CalcOp`]. Covers `calc(100% - 2rem)`,
/// `min(100%, 72rem)`, `clamp(1rem, 50% - 10px, 40rem)` and the like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalcLength {
    pub op: CalcOp,
    /// `(px, pct)` pairs.
    pub args: [(f32, f32); 3],
    pub len: u8,
}

impl CalcLength {
    pub fn linear(px: f32, pct: f32) -> Self {
        Self { op: CalcOp::Linear, args: [(px, pct), (0.0, 0.0), (0.0, 0.0)], len: 1 }
    }

    /// The length in px for a percentage basis (e.g. the containing block width).
    pub fn resolve(&self, basis: f32) -> f32 {
        let term = |i: usize| self.args[i].0 + self.args[i].1 / 100.0 * basis;
        let n = (self.len as usize).clamp(1, 3);
        match self.op {
            CalcOp::Linear => term(0),
            CalcOp::Min => (0..n).map(term).fold(f32::INFINITY, f32::min),
            CalcOp::Max => (0..n).map(term).fold(f32::NEG_INFINITY, f32::max),
            CalcOp::Clamp => term(1).min(term(2)).max(term(0)),
        }
    }
}

/// One computed `box-shadow` layer, lengths in CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadowLayer {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    /// `None` means `currentcolor` (the element's `color`).
    pub color: Option<Rgba>,
    pub inset: bool,
}

/// Fully computed and resolved style properties for a DOM element.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedValues {
    pub display: Display,
    pub position: Position,
    pub color: Rgba,
    pub background_color: Rgba,
    pub margin_top: Length,
    pub margin_right: Length,
    pub margin_bottom: Length,
    pub margin_left: Length,
    pub padding_top: Length,
    pub padding_right: Length,
    pub padding_bottom: Length,
    pub padding_left: Length,
    pub border_width: f32,
    pub border_top_width: f32,
    pub border_right_width: f32,
    pub border_bottom_width: f32,
    pub border_left_width: f32,
    /// Per-side colours, top/right/bottom/left; `None` is `currentcolor`.
    pub border_colors: [Option<Rgba>; 4],
    /// Per-side `border-*-style`, top/right/bottom/left.
    pub border_styles: [BorderStyle; 4],
    /// Per-side specified widths (before `border-style: none` zeroes the used width).
    pub border_spec_widths: [f32; 4],
    pub border_radius: f32,
    pub border_radius_pct: f32,
    /// Every corner's `(horizontal, vertical)` radius, top-left first and clockwise
    /// (CSS Backgrounds 3 §5.1). `border_radius` / `border_radius_pct` mirror the
    /// top-left horizontal one for code that only knows a single radius.
    pub corner_radii: [(RadiusLen, RadiusLen); 4],
    pub aspect_ratio: f32,
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub max_width: Length,
    pub min_height: Length,
    pub max_height: Length,
    pub font_size: f32,
    /// The font size before generic-monospace adjustment, while the size still derives
    /// from the initial `medium` keyword (through keywords, `em` or `%`). Chromium shows
    /// such text at 13/16 of that size when the family is the `monospace` generic; an
    /// explicit absolute size (`px`, `rem`, ...) clears it.
    pub keyword_font_size: Option<f32>,
    pub font_weight: u16,
    pub font_style_italic: bool,
    /// Ordered CSS `font-family` list. Shared: every element inherits its parent's list,
    /// and cloning a `Vec<String>` per element was a large share of style time.
    pub font_family: std::sync::Arc<[String]>,
    /// Concrete face resolved from `font_family` + weight + style.
    pub font: ResolvedFont,
    /// Extra inter-character spacing in CSS pixels.
    pub letter_spacing: f32,
    /// Extra inter-word spacing in CSS pixels.
    pub word_spacing: f32,
    /// White-space collapsing / wrapping mode.
    pub white_space: WhiteSpace,
    /// Text case transformation.
    pub text_transform: TextTransform,
    /// Element opacity in the 0.0..=1.0 range.
    pub opacity: f32,
    /// 2D CSS transform (`translate`, `scale`).
    pub transform: Transform2d,
    /// `filter: blur(Npx)` radius in CSS pixels.
    pub blur_radius: f32,
    /// Full `transform` list when it does more than translate (rotate, scale, skew,
    /// matrix, 3D); painted through a compositing layer.
    pub transform_ops: Vec<crate::effects::TransformOp>,
    pub transform_origin: (Length, Length),
    /// `transform-origin` was set by the author (SVG elements default to `0 0` otherwise).
    pub transform_origin_set: bool,
    /// `transform-box`: 0 = initial, 1 content-box, 2 border-box, 3 fill-box,
    /// 4 stroke-box, 5 view-box.
    pub transform_box: u8,
    /// An element inside an `<svg>` (not the outer `<svg>` box itself).
    pub svg_inner: bool,
    /// SVG presentation properties set by the page's CSS (`stroke-width: 2`, ...), last
    /// declaration wins, as text for the SVG renderer (CSS beats the attributes).
    pub svg_decls: Vec<(String, String)>,
    /// The `translate`, `rotate` and `scale` properties, applied in that order before
    /// `transform` (folded into `transform_ops` once the cascade is done).
    pub indiv_translate: Vec<crate::effects::TransformOp>,
    pub indiv_rotate: Vec<crate::effects::TransformOp>,
    pub indiv_scale: Vec<crate::effects::TransformOp>,
    /// `perspective` of this element (applies to its children); 0 = none.
    pub perspective: f32,
    /// The parent's `perspective` (what this element is seen through); 0 = none.
    pub parent_perspective: f32,
    pub backface_hidden: bool,
    /// `filter` functions other than a lone blur keep their full list here.
    pub filters: Vec<crate::effects::FilterOp>,
    pub clip_path: Option<crate::effects::ClipShape>,
    /// `backdrop-filter: blur(Npx)` radius in CSS pixels.
    pub backdrop_blur_radius: f32,
    /// `backdrop-filter` (Filter Effects 2 §3): the filter list run on what lies behind
    /// the box, clipped to its border box.
    pub backdrop_filters: Vec<crate::effects::FilterOp>,
    /// `background-size` mode.
    pub background_size: BackgroundSize,
    /// `background-position` offset/alignment.
    pub background_position: BackgroundPosition,
    /// `background-repeat` mode.
    pub background_repeat: BackgroundRepeat,
    /// Parsed background gradient, if any.
    pub background_image: Option<Gradient>,
    /// Unresolved background image URL, if any.
    pub background_image_url: Option<String>,
    /// Per-layer background lists (`None` = every property at its initial value and the
    /// single image in `background_image` / `background_image_url`).
    pub bg: Option<std::sync::Arc<crate::background::BgLists>>,
    /// `-webkit-text-fill-color` override when set (`None` uses `color`).
    pub text_fill_color: Option<Rgba>,
    /// `background-clip: text` / `-webkit-background-clip: text`: paints text without a box background fill.
    pub background_clip_text: bool,
    /// Unresolved CSS `mask-image` / `-webkit-mask-image` URL, if any.
    pub mask_image_url: Option<String>,
    /// Every `mask-*` list (`None` = no mask layers at all).
    pub mask: Option<std::sync::Arc<crate::background::MaskLists>>,
    /// `mask-size` / `-webkit-mask-size` mode.
    pub mask_size: BackgroundSize,
    /// `mask-position` / `-webkit-mask-position` alignment.
    pub mask_position: BackgroundPosition,
    /// `mask-repeat` / `-webkit-mask-repeat` tiling mode.
    pub mask_repeat: BackgroundRepeat,
    /// Inherited CSS `color-scheme: dark` flag used to resolve `light-dark(l, d)`.
    pub color_scheme_dark: bool,
    /// First outer `box-shadow` layer as (x, y, blur, colour), kept for older callers.
    pub box_shadow: Option<(f32, f32, f32, Rgba)>,
    /// Every `box-shadow` layer, first on top.
    pub box_shadows: Option<std::sync::Arc<[BoxShadowLayer]>>,
    /// Resolved generated `content` (for `::before` / `::after`).
    pub content: ContentKind,
    pub text_decoration_underline: bool,
    pub text_align: TextAlign,
    /// Used line-height in px; `0.0` means `normal` (derived from font metrics). An
    /// explicit `line-height: 0` is stored as [`LINE_HEIGHT_ZERO`] so it stays apart
    /// from `normal`.
    pub line_height: f32,
    /// Set when line-height was given as a unitless number: the value inherits as
    /// this factor and `line_height` is recomputed against each element's font-size.
    pub line_height_factor: Option<f32>,
    pub flex_direction_column: bool,
    pub flex_reverse: bool,
    pub flex_wrap: bool,
    /// `flex-wrap: balance`: as many lines as `wrap`, with the items spread evenly.
    pub flex_wrap_balance: bool,
    /// `flex-wrap: wrap-reverse`: lines stack from the cross-end side.
    pub flex_wrap_reverse: bool,
    pub is_grid: bool,
    /// `display: flow-root`: a block box that starts a new block formatting context.
    pub flow_root: bool,
    pub grid_auto_flow_column: bool,
    pub grid_auto_flow_dense: bool,
    pub grid_cols: usize,
    pub grid_tracks: Vec<GridTrack>,
    pub grid_rows: Vec<GridTrack>,
    pub grid_auto_columns: Vec<GridTrack>,
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_area: Option<String>,
    pub grid_auto_fit_min: f32,
    pub grid_col_span: usize,
    pub grid_col_start: Option<i16>,
    pub grid_col_end: Option<i16>,
    pub grid_row_span: usize,
    pub grid_row_start: Option<i16>,
    pub grid_row_end: Option<i16>,
    /// `[name]` line names of `grid-template-columns`: `(1-based line, name)`.
    pub grid_col_line_names: Vec<(u16, String)>,
    /// `[name]` line names of `grid-template-rows`.
    pub grid_row_line_names: Vec<(u16, String)>,
    /// Named start/end lines of a grid item (`grid-column: content`, `grid-column-end: x-end`),
    /// resolved against the container's line names at layout time.
    pub grid_col_start_name: Option<String>,
    pub grid_col_end_name: Option<String>,
    pub grid_row_start_name: Option<String>,
    pub grid_row_end_name: Option<String>,
    pub overflow_hidden: bool,
    pub overflow_x_scroll: bool,
    /// `overflow-x` / `overflow-y` as specified (CSS Overflow 3).
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    /// `pointer-events: none`: the box is never the target of a tap or click.
    pub pointer_events_none: bool,
    /// `appearance: none` / `-webkit-appearance: none` suppresses UA widget decorations.
    pub appearance_none: bool,
    pub gap: f32,
    pub row_gap: f32,
    pub column_gap: f32,
    /// Percentage `row-gap` / `column-gap` (of the container's content box), resolved at layout.
    pub row_gap_pct: Option<f32>,
    pub column_gap_pct: Option<f32>,
    pub box_sizing_border_box: bool,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_shrink_zero: bool,
    pub min_width_fit_content: bool,
    /// `width: fit-content | max-content`: an auto-like width that shrinks to the content
    /// (capped at the available width) instead of filling the containing block.
    pub width_fit_content: bool,
    /// `min-height: min-content | max-content | fit-content`: the box's content height.
    pub min_height_content: bool,
    /// `max-height: min-content | max-content | fit-content` (the content height caps it).
    pub max_height_content: bool,
    /// `writing-mode: vertical-*` / `sideways-*` (inherited). Layout is horizontal-only, so
    /// main-axis flexing of a column is skipped in vertical text.
    pub vertical_writing_mode: bool,
    pub flex_basis: Length,
    pub flex_order: i32,
    pub justify_center: bool,
    pub justify_space_between: bool,
    pub justify_space_around: bool,
    pub justify_space_evenly: bool,
    pub justify_end: bool,
    /// `align-items: center` (cross-axis alignment of every item).
    pub align_center: bool,
    pub align_end: bool,
    /// `align-items: flex-start | start | self-start | baseline`: items keep their own
    /// cross size instead of stretching to the line.
    pub align_start: bool,
    /// `align-items: baseline | first baseline | last baseline` (a subset of
    /// `align_start`): flex layout aligns these items by their baselines.
    pub align_items_baseline: bool,
    /// The `safe` overflow keyword on `align-items`, `align-self` and `justify-content`:
    /// a box that would overflow its container is aligned to the start instead.
    pub align_items_safe: bool,
    pub align_self_safe: bool,
    pub justify_content_safe: bool,
    /// `-webkit-box-flex`: in a legacy `display: -webkit-box` both how much an item grows
    /// and how much it shrinks.
    pub webkit_box_flex: f32,
    /// `animation-*` (CSS Animations 1); not inherited.
    pub animation: Option<std::sync::Arc<crate::animation::AnimationList>>,
    /// `transition-*` (CSS Transitions 1); not inherited.
    pub transition: Option<std::sync::Arc<crate::animation::TransitionList>>,
    /// `scroll-timeline-*`, `view-timeline-*` and `timeline-scope` (Scroll-driven
    /// Animations 1); not inherited. `None` when all are initial.
    pub timelines: Option<std::sync::Arc<crate::scroll_timeline::TimelineDecls>>,
    /// `align-content`: how a multi-line flex container (or grid) spreads its lines/tracks.
    pub align_content_center: bool,
    pub align_content_end: bool,
    /// `align-content: flex-start`/`start` (lines packed at the start, not stretched).
    pub align_content_start: bool,
    pub align_content_space_between: bool,
    pub align_content_space_around: bool,
    /// `justify-items` (grid only; flexbox ignores it).
    pub justify_items_center: bool,
    pub justify_items_end: bool,
    pub align_self: AlignSelf,
    pub justify_self: AlignSelf,
    pub top: Length,
    pub right: Length,
    pub bottom: Length,
    pub left: Length,
    pub z_index: Option<i32>,
    pub isolation_isolate: bool,
    /// `will-change` names a property whose non-initial value creates a stacking
    /// context (CSS Will Change 1 §3).
    pub will_change_stacking: bool,
    /// `will-change` names a property whose non-initial value creates a Backdrop Root
    /// (Filter Effects 2 §3.1): filter, opacity, mask, clip-path, backdrop-filter or
    /// mix-blend-mode.
    pub will_change_backdrop_root: bool,
    pub visibility_hidden: bool,
    pub offscreen_hidden: bool,
    pub list_style_none: bool,
    /// `list-style-type`.
    pub list_style_type: ListStyleType,
    /// `list-style-position: inside`.
    pub list_style_inside: bool,
    /// `list-style-image` URL, if any.
    pub list_style_image: Option<Arc<str>>,
    /// `counter-reset`.
    pub counter_reset: Option<Arc<[CounterOp]>>,
    /// `counter-increment`.
    pub counter_increment: Option<Arc<[CounterOp]>>,
    /// `counter-set`.
    pub counter_set: Option<Arc<[CounterOp]>>,
    /// `quotes`.
    pub quotes: Quotes,
    /// `content: none` (as opposed to `normal`); both compute to [`ContentKind::None`]
    /// on `::before` and `::after`, but `none` suppresses a `::marker`.
    pub content_none: bool,
    pub float_active: bool,
    pub float_mode: FloatMode,
    pub clear: ClearMode,
    pub vertical_align: VerticalAlign,
    pub text_overflow: TextOverflow,
    /// `line-clamp` / `-webkit-line-clamp`: maximum lines shown before an ellipsis (0 = none).
    pub line_clamp: u32,
    /// `line-clamp: auto`: keep the lines that fit inside the box's `max-height`.
    pub line_clamp_auto: bool,
    /// `-webkit-line-clamp` as written. It takes effect (through `line_clamp`) only on a
    /// `display: -webkit-box` / `-webkit-inline-box` with `-webkit-box-orient: vertical`.
    pub webkit_line_clamp: u32,
    /// `display: -webkit-box` (1) or `-webkit-inline-box` (2); 0 for any other display.
    pub webkit_box: u8,
    /// `-webkit-box-orient: vertical` (or `block-axis`).
    pub webkit_box_vertical: bool,
    /// The box was inline-level before `position: absolute | fixed` blockified it: its
    /// static position is where it would sit on the line, not below it.
    pub inline_before_blockify: bool,
    /// `transform` slides the box a whole box-width (or far) away, as drawers do. Only a
    /// `position: fixed` box with it is treated as hidden; any other box is drawn moved.
    pub transform_offscreen: bool,
    pub overflow_wrap: OverflowWrap,
    pub word_break: WordBreak,
    pub object_fit: ObjectFit,
    /// The page set `overflow: visible` itself. Replaced content (`<img>`) is clipped to
    /// its box unless this is set (the UA sheet's `overflow: clip` for replaced elements).
    pub overflow_visible_declared: bool,
    /// `contain: paint` (or `strict` / `content`). A root or body with it keeps its
    /// background to itself instead of giving it to the canvas (CSS Contain 2 §3.3).
    pub contain_paint: bool,
    /// `contain: style` (or `strict` / `content`): counters changed inside stay inside
    /// (CSS Contain 2 §3.4).
    pub contain_style: bool,
    /// `contain: layout` (or `strict` / `content`): the box has no baseline for its
    /// parent's alignment, among other things (CSS Contain 2 §3.2).
    pub contain_layout: bool,
    /// `image-orientation: none`: images are shown as stored, ignoring their EXIF
    /// orientation (CSS Images 3 §5.2). Inherited.
    pub image_orientation_none: bool,
    /// `contain: size` / `strict`: the box is sized as if it were empty (CSS Contain 2 §3.1).
    /// `container-type: size` implies it too; see [`ComputedValues::block_size_contained`].
    pub contain_size: bool,
    /// `contain: inline-size`: the inline size ignores the contents (CSS Contain 3 §3.2).
    pub contain_inline_size: bool,
    /// `contain-intrinsic-width` / `-height` in px: the size a size-contained box takes
    /// "as if empty" instead of zero (CSS Sizing 4 §6).
    pub contain_intrinsic_width: Option<f32>,
    pub contain_intrinsic_height: Option<f32>,
    /// `content-visibility` (CSS Contain 2 §4).
    pub content_visibility: ContentVisibility,
    /// `display: inline-table`: laid out as an inline-level box holding a table that
    /// fills it (CSS 2.1 §17.2).
    pub inline_table: bool,
    /// Which kind of table part this is: 0 for a body group or none, 1 for
    /// `table-header-group`, 2 for `table-footer-group`, 3 for `table-caption`, 4 for `table-column`, 5 for
    /// `table-column-group` (CSS 2.1 §17.2).
    pub table_group: u8,
    /// `border-spacing` between table cells, horizontal and vertical (inherited).
    pub border_spacing_h: f32,
    pub border_spacing_v: f32,
    /// `border-collapse: collapse` (inherited): cells share borders and have no spacing.
    pub border_collapse: bool,
    /// `table-layout: fixed`: column widths come from the table's width, its columns and
    /// its first row, not from the cells' content (CSS 2.1 §17.5.2.1).
    pub table_layout_fixed: bool,
    /// `object-position`: where a replaced element's image sits in its box (default centered).
    pub object_position: BackgroundPosition,
    pub direction: Direction,
    pub text_indent: Length,
    pub text_shadow: Option<(f32, f32, f32, Rgba)>,
    pub outline_width: f32,
    /// `outline-style` (`auto` paints as `solid`); `none` and `hidden` paint nothing.
    pub outline_style: BorderStyle,
    /// `outline-style: auto` (painted as a solid focus-ring style outline).
    pub outline_auto: bool,
    /// `outline-color: auto` (the initial value): with an `auto` style the outline takes
    /// `accent-color`, otherwise `currentcolor`.
    pub outline_color_auto: bool,
    /// `outline-offset: inset`: the outline is drawn inside the border box.
    pub outline_offset_inset: bool,
    /// `accent-color` (inherited); `None` is `auto`.
    pub accent_color: Option<Rgba>,
    /// `caret-color` (inherited); `None` is `auto` (the text colour).
    pub caret_color: Option<Rgba>,
    /// `touch-action` (not inherited) as the pans it allows: [`TOUCH_PAN_X`] |
    /// [`TOUCH_PAN_Y`]. `auto` and `manipulation` allow both, `none` neither.
    pub touch_action: u8,
    pub outline_color: Option<Rgba>,
    pub outline_offset: f32,
    pub mix_blend_mode: MixBlendMode,
    /// SVG `fill` set on this element by CSS (or a `var()` presentation attribute), as an
    /// SVG paint string with `currentColor` and `var()` already resolved. `None` leaves the
    /// element's own attribute / SVG inheritance in charge.
    pub svg_fill: Option<String>,
    /// SVG `stroke`, same rules as [`Self::svg_fill`].
    pub svg_stroke: Option<String>,
    /// SVG `stop-color` resolved via CSS / `var()`, `None` leaves the element attribute.
    pub svg_stop_color: Option<String>,
    /// `container-type` (CSS Conditional 5): which of this box's sizes `@container`
    /// queries may read. Not inherited.
    pub container_type: ContainerKind,
    /// `container-name`: the names `@container <name>` queries can select this box by.
    /// Not inherited.
    pub container_names: Arc<[String]>,
    /// The query containers among this element's ancestors, nearest first. Bookkeeping for
    /// `@container`, filled in while styles are computed; not a CSS property.
    pub query_containers: Option<Arc<QueryContainerLink>>,
}

/// `content-visibility` (CSS Contain 2 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentVisibility {
    #[default]
    Visible,
    /// The contents are rendered only while the element is relevant to the user;
    /// the element always has size containment.
    Auto,
    /// The contents are skipped: not laid out, painted or hit-tested.
    Hidden,
}

/// `container-type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerKind {
    /// `normal`: not a size container (it can still answer `style()` queries).
    #[default]
    Normal,
    /// `inline-size`: queries can read the inline size.
    InlineSize,
    /// `size`: queries can read both sizes.
    Size,
}

/// One query container in an element's ancestor chain.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryContainerLink {
    /// The container element.
    pub node: nirvana_core::arena::Id<nirvana_dom::node::Node>,
    pub kind: ContainerKind,
    pub names: Arc<[String]>,
    /// The container's font size, for `em` in its queries.
    pub font_size: f32,
    /// The next query container further up the tree.
    pub parent: Option<Arc<QueryContainerLink>>,
}

impl ComputedValues {
    /// Size containment on the block axis: `contain: size` / `strict`, a `size` query
    /// container, or skipped contents (`content-visibility: hidden`). An `auto` element
    /// is contained only while its contents are skipped; the engine renders them, so it
    /// is not (CSS Contain 2 §4.1).
    pub fn block_size_contained(&self) -> bool {
        // An inline-table is a table: size containment does not apply to it.
        !self.inline_table
            && (self.contain_size
                || self.container_type == ContainerKind::Size
                || self.content_visibility == ContentVisibility::Hidden)
    }

    /// Paint containment (`contain: paint | content | strict`, or `content-visibility`
    /// other than `visible`): the contents are clipped to the padding box.
    pub fn paint_contained(&self) -> bool {
        self.contain_paint || self.content_visibility != ContentVisibility::Visible
    }

    /// Size containment on the inline axis: any block-axis containment, `contain:
    /// inline-size`, or an `inline-size` query container.
    pub fn inline_size_contained(&self) -> bool {
        self.block_size_contained()
            || (!self.inline_table
                && (self.contain_inline_size || self.container_type == ContainerKind::InlineSize))
    }

    /// Turns the specified border widths and styles into used widths: a side whose style
    /// is `none` or `hidden` has no width (CSS Backgrounds 3 §4.3).
    pub fn finalize_borders(&mut self) {
        let mut used = [0.0f32; 4];
        for (i, slot) in used.iter_mut().enumerate() {
            if self.border_styles[i].is_visible() {
                let w = self.border_spec_widths[i];
                *slot = if w.is_finite() { w.max(0.0) } else { 0.0 };
            }
        }
        self.border_top_width = used[0];
        self.border_right_width = used[1];
        self.border_bottom_width = used[2];
        self.border_left_width = used[3];
        self.border_width = used[0].max(used[1]).max(used[2]).max(used[3]);
    }

    /// The colour of one side (0 top, 1 right, 2 bottom, 3 left), with `currentcolor` resolved.
    /// The background layers to paint, top layer first, and the box that clips
    /// `background-color` (the bottom layer's `background-clip`).
    pub fn background_layers(&self) -> (Vec<crate::background::BgLayer>, crate::background::BoxArea) {
        use crate::background::{BgImage, BgLists};
        let images: Vec<BgImage> = match &self.bg {
            Some(lists) if !lists.images.is_empty() => lists.images.clone(),
            _ => match (&self.background_image, &self.background_image_url) {
                (Some(g), _) => vec![BgImage::Gradient(g.clone())],
                (None, Some(u)) => vec![BgImage::Url(u.clone())],
                (None, None) => Vec::new(),
            },
        };
        let n = images.len();
        match &self.bg {
            Some(lists) => (lists.layers(images), lists.color_clip(n)),
            None => {
                let defaults = BgLists::default();
                (defaults.layers(images), defaults.color_clip(n))
            }
        }
    }

    /// Mutable access to the `mask-*` lists, creating them at their initial values.
    pub fn mask_mut(&mut self) -> &mut crate::background::MaskLists {
        std::sync::Arc::make_mut(self.mask.get_or_insert_with(Default::default))
    }

    /// The mask layers when the element is masked (some layer has an image).
    pub fn active_mask(&self) -> Option<&crate::background::MaskLists> {
        self.mask.as_deref().filter(|m| m.is_active())
    }

    /// Mutable access to the per-layer lists, creating them at their initial values.
    pub fn bg_mut(&mut self) -> &mut crate::background::BgLists {
        std::sync::Arc::make_mut(self.bg.get_or_insert_with(Default::default))
    }

    pub fn border_side_color(&self, side: usize) -> Rgba {
        self.border_colors[side.min(3)].unwrap_or(self.color)
    }

    /// Re-resolves the concrete font face after any font-affecting property changed.
    pub fn refresh_font(&mut self) {
        self.font = nirvana_font::resolve_font(
            &self.font_family,
            self.font_weight,
            self.font_style_italic,
        );
    }

    /// Applies element opacity to a colour's alpha channel.
    pub fn fade(&self, color: Rgba) -> Rgba {
        if self.opacity >= 1.0 || color.a == 0 {
            return color;
        }
        Rgba::new(
            color.r,
            color.g,
            color.b,
            (color.a as f32 * self.opacity).round() as u8,
        )
    }

    /// Text colour with element opacity applied.
    pub fn painted_color(&self) -> Rgba {
        if self.background_clip_text
            && (self.text_fill_color.is_some_and(|c| c.a == 0) || self.color.a == 0)
            && let Some(ref g) = self.background_image
            && let Some(first) = g.stops.first()
        {
            return self.fade(first.color);
        }
        self.fade(self.text_fill_color.unwrap_or(self.color))
    }

    /// True when this element establishes a CSS Stacking Context (CSS 2.1 Appendix E / Positioned 3).
    /// A scroll container: `overflow` other than `visible` / `clip` on either axis.
    /// It clips its contents to the padding box and can be scrolled by script; it can be
    /// scrolled by the user only along an axis that is `auto` or `scroll`.
    pub fn is_scroll_container(&self) -> bool {
        let sc = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
        sc(self.overflow_x) || sc(self.overflow_y)
    }

    /// `overflow-x` / `overflow-y` as used: next to a scrolling axis, `visible` becomes
    /// `auto` and `clip` becomes `hidden` (CSS Overflow 3 §3.1).
    pub fn used_overflow(&self) -> (Overflow, Overflow) {
        let (x, y) = (self.overflow_x, self.overflow_y);
        let plain = |o: Overflow| matches!(o, Overflow::Visible | Overflow::Clip);
        if plain(x) == plain(y) {
            return (x, y);
        }
        let fix = |o: Overflow| match o {
            Overflow::Visible => Overflow::Auto,
            Overflow::Clip => Overflow::Hidden,
            o => o,
        };
        (fix(x), fix(y))
    }

    pub fn creates_stacking_context(&self) -> bool {
        (self.position != Position::Static && self.z_index.is_some())
            || matches!(self.position, Position::Fixed | Position::Sticky)
            || self.opacity < 0.999
            || !self.transform.is_identity()
            || self.blur_radius > 0.01
            || !self.transform_ops.is_empty()
            || !self.filters.is_empty()
            || self.clip_path.is_some()
            || self.backdrop_blur_radius > 0.01
            || !self.backdrop_filters.is_empty()
            || self.isolation_isolate
            || self.will_change_stacking
            || self.active_mask().is_some()
            || self.mix_blend_mode != MixBlendMode::Normal
    }

    /// Whether this box is a Backdrop Root (Filter Effects 2 §3.1): what a
    /// `backdrop-filter` inside it sees stops at this box.
    pub fn is_backdrop_root(&self) -> bool {
        !self.filters.is_empty()
            || self.opacity < 0.999
            || self.active_mask().is_some()
            || self.clip_path.is_some()
            || !self.backdrop_filters.is_empty()
            || self.mix_blend_mode != MixBlendMode::Normal
            || self.will_change_backdrop_root
    }

    /// The used corner radii of a `w`×`h` border box: percentages resolve against the
    /// box's width (horizontal) and height (vertical), and radii that overlap are
    /// scaled down together (CSS Backgrounds 3 §5.5).
    pub fn resolved_radii(&self, w: f32, h: f32) -> nirvana_core::Radii {
        let r = self.corner_radii.map(|(x, y)| (x.resolve(w), y.resolve(h)));
        nirvana_core::Radii(r).fit(w, h)
    }

    /// The largest used corner radius of a `w`×`h` box, for painting that only takes
    /// a single radius.
    pub fn resolved_border_radius(&self, w: f32, h: f32) -> f32 {
        self.resolved_radii(w, h).max_radius()
    }

    /// Sets every corner to the same radius and keeps the single-radius mirror fields.
    pub fn set_uniform_radius(&mut self, r: RadiusLen) {
        self.corner_radii = [(r, r); 4];
        self.sync_radius_mirror();
    }

    /// Refreshes `border_radius` / `border_radius_pct` from the top-left corner.
    pub fn sync_radius_mirror(&mut self) {
        let tl = self.corner_radii[0].0;
        self.border_radius = tl.px;
        self.border_radius_pct = tl.pct;
    }
}

impl Default for ComputedValues {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            position: Position::Static,
            color: Rgba::new(0, 0, 0, 255),
            background_color: Rgba::new(0, 0, 0, 0),
            margin_top: Length::Px(0.0),
            margin_right: Length::Px(0.0),
            margin_bottom: Length::Px(0.0),
            margin_left: Length::Px(0.0),
            padding_top: Length::Px(0.0),
            padding_right: Length::Px(0.0),
            padding_bottom: Length::Px(0.0),
            padding_left: Length::Px(0.0),
            border_width: 0.0,
            border_top_width: 0.0,
            border_right_width: 0.0,
            border_bottom_width: 0.0,
            border_left_width: 0.0,
            border_colors: [None; 4],
            border_styles: [BorderStyle::None; 4],
            border_spec_widths: [BORDER_MEDIUM_PX; 4],
            border_radius: 0.0,
            border_radius_pct: 0.0,
            corner_radii: [(RadiusLen::ZERO, RadiusLen::ZERO); 4],
            aspect_ratio: 0.0,
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            max_width: Length::Auto,
            min_height: Length::Auto,
            max_height: Length::Auto,
            font_size: 16.0,
            keyword_font_size: Some(16.0),
            font_weight: 400,
            font_style_italic: false,
            font_family: std::sync::Arc::from([]),
            font: nirvana_font::default_resolved(),
            letter_spacing: 0.0,
            word_spacing: 0.0,
            white_space: WhiteSpace::Normal,
            text_transform: TextTransform::None,
            opacity: 1.0,
            transform: Transform2d::default(),
            blur_radius: 0.0,
            transform_ops: Vec::new(),
            transform_origin: (Length::Percent(50.0), Length::Percent(50.0)),
            transform_origin_set: false,
            transform_box: 0,
            svg_inner: false,
            svg_decls: Vec::new(),
            indiv_translate: Vec::new(),
            indiv_rotate: Vec::new(),
            indiv_scale: Vec::new(),
            perspective: 0.0,
            parent_perspective: 0.0,
            backface_hidden: false,
            filters: Vec::new(),
            clip_path: None,
            backdrop_blur_radius: 0.0,
            backdrop_filters: Vec::new(),
            background_size: BackgroundSize::Auto,
            background_position: BackgroundPosition::default(),
            background_repeat: BackgroundRepeat::Repeat,
            background_image: None,
            background_image_url: None,
            bg: None,
            text_fill_color: None,
            background_clip_text: false,
            mask_image_url: None,
            mask: None,
            mask_size: BackgroundSize::Auto,
            mask_position: BackgroundPosition::default(),
            mask_repeat: BackgroundRepeat::Repeat,
            color_scheme_dark: false,
            box_shadow: None,
            box_shadows: None,
            content: ContentKind::None,
            text_decoration_underline: false,
            text_align: TextAlign::Left,
            line_height: 0.0,
            line_height_factor: None,
            flex_direction_column: false,
            flex_reverse: false,
            flex_wrap: false,
            is_grid: false,
            flow_root: false,
            grid_auto_flow_column: false,
            grid_auto_flow_dense: false,
            grid_cols: 1,
            grid_tracks: Vec::new(),
            grid_rows: Vec::new(),
            grid_auto_columns: Vec::new(),
            grid_template_areas: Vec::new(),
            grid_area: None,
            grid_auto_fit_min: 0.0,
            grid_col_span: 1,
            grid_col_start: None,
            grid_col_end: None,
            grid_row_span: 1,
            grid_row_start: None,
            grid_row_end: None,
            grid_col_line_names: Vec::new(),
            grid_row_line_names: Vec::new(),
            grid_col_start_name: None,
            grid_col_end_name: None,
            grid_row_start_name: None,
            grid_row_end_name: None,
            overflow_hidden: false,
            overflow_x_scroll: false,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            pointer_events_none: false,
            appearance_none: false,
            gap: 0.0,
            row_gap: 0.0,
            column_gap: 0.0,
            row_gap_pct: None,
            column_gap_pct: None,
            box_sizing_border_box: false,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_shrink_zero: false,
            min_width_fit_content: false,
            width_fit_content: false,
            min_height_content: false,
            max_height_content: false,
            flex_wrap_balance: false,
            flex_wrap_reverse: false,
            vertical_writing_mode: false,
            flex_basis: Length::Auto,
            flex_order: 0,
            justify_center: false,
            justify_space_between: false,
            justify_space_around: false,
            justify_space_evenly: false,
            justify_end: false,
            align_center: false,
            align_content_center: false,
            align_content_end: false,
            align_content_start: false,
            align_content_space_between: false,
            align_content_space_around: false,
            justify_items_center: false,
            justify_items_end: false,
            align_end: false,
            align_start: false,
            align_items_baseline: false,
            align_items_safe: false,
            align_self_safe: false,
            justify_content_safe: false,
            webkit_box_flex: 0.0,
            animation: None,
            transition: None,
            timelines: None,
            align_self: AlignSelf::Auto,
            justify_self: AlignSelf::Auto,
            top: Length::Auto,
            right: Length::Auto,
            bottom: Length::Auto,
            left: Length::Auto,
            z_index: None,
            isolation_isolate: false,
            will_change_stacking: false,
            will_change_backdrop_root: false,
            visibility_hidden: false,
            offscreen_hidden: false,
            list_style_none: false,
            list_style_type: ListStyleType::default(),
            list_style_inside: false,
            list_style_image: None,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            quotes: Quotes::Auto,
            content_none: false,
            float_active: false,
            float_mode: FloatMode::None,
            clear: ClearMode::None,
            vertical_align: VerticalAlign::Baseline,
            text_overflow: TextOverflow::Clip,
            line_clamp: 0,
            line_clamp_auto: false,
            webkit_line_clamp: 0,
            webkit_box: 0,
            webkit_box_vertical: false,
            inline_before_blockify: false,
            transform_offscreen: false,
            overflow_wrap: OverflowWrap::Normal,
            word_break: WordBreak::Normal,
            object_fit: ObjectFit::Fill,
            overflow_visible_declared: false,
            contain_paint: false,
            contain_style: false,
            contain_layout: false,
            image_orientation_none: false,
            contain_size: false,
            contain_inline_size: false,
            contain_intrinsic_width: None,
            contain_intrinsic_height: None,
            content_visibility: ContentVisibility::Visible,
            inline_table: false,
            table_group: 0,
            border_spacing_h: 0.0,
            border_spacing_v: 0.0,
            border_collapse: false,
            table_layout_fixed: false,
            object_position: BackgroundPosition { x: PosCoord::linear(0.5, 0.0), y: PosCoord::linear(0.5, 0.0) },
            direction: Direction::Ltr,
            text_indent: Length::Px(0.0),
            text_shadow: None,
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_auto: false,
            outline_color_auto: true,
            outline_offset_inset: false,
            accent_color: None,
            caret_color: None,
            touch_action: TOUCH_PAN_X | TOUCH_PAN_Y,
            outline_color: None,
            outline_offset: 0.0,
            mix_blend_mode: MixBlendMode::Normal,
            svg_fill: None,
            svg_stroke: None,
            svg_stop_color: None,
            container_type: ContainerKind::Normal,
            container_names: Arc::from(Vec::<String>::new()),
            query_containers: None,
        }
    }
}
