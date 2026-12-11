//! CSS Abstract Syntax Tree (AST) definitions and Specificity calculation.

use nirvana_core::color::Rgba;
use std::cmp::Ordering;

/// Attribute comparison operators for CSS `[attr...]` selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrOp {
    Exists,
    Exact,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Contains,
}

/// A relative selector used inside `:has(...)`, e.g. `> img`, `+ p`, `~ .item`, or `.badge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativeSelector {
    pub combinator: Combinator,
    pub selector: Selector,
}

/// Simple selector components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleSelector {
    /// Matches any element (`*`).
    Universal,
    /// Matches element tag name (e.g. `div`, `h1`).
    Tag(String),
    /// Matches element class name (e.g. `.container`).
    Class(String),
    /// Matches element id (e.g. `#main`).
    Id(String),
    /// Matches an element attribute (e.g. `[type="hidden"]`).
    Attribute {
        name: String,
        op: AttrOp,
        value: Option<String>,
    },
    /// Matches a CSS pseudo-class or pseudo-element (e.g. `:hover`, `:first-child`, `::after`).
    PseudoClass(String),
    /// `:is(S1, S2, ...)` — matches if any selector matches; specificity = max argument specificity.
    Is(Vec<Selector>),
    /// `:where(S1, S2, ...)` — matches if any selector matches; specificity = `(0, 0, 0)`.
    Where(Vec<Selector>),
    /// `:not(S1, S2, ...)` — matches if none match; specificity = max argument specificity.
    Not(Vec<Selector>),
    /// `:has(S1, S2, ...)` — relational selector matching descendants/siblings.
    Has(Vec<RelativeSelector>),
    /// CSS Nesting `&` selector placeholder (desugared into flattened selectors during parsing).
    Nesting,
}

/// Combinator linking a selector segment to the next segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// An ancestor or sibling compound selector constraint evaluated right-to-left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorSegment {
    pub combinator: Combinator,
    pub simple_selectors: Vec<SimpleSelector>,
}

/// CSS Selector Specificity tuple: (a, b, c)
/// - a: ID selectors count
/// - b: Class, attribute, and pseudo-class selectors count
/// - c: Type (tag) selectors count
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Specificity {
    pub ids: u32,
    pub classes: u32,
    pub tags: u32,
}

impl Specificity {
    /// Creates a new `Specificity` tuple.
    pub const fn new(ids: u32, classes: u32, tags: u32) -> Self {
        Self { ids, classes, tags }
    }
}

impl Ord for Specificity {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.ids, self.classes, self.tags).cmp(&(other.ids, other.classes, other.tags))
    }
}

impl PartialOrd for Specificity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A CSS complex selector consisting of a subject compound selector (`simple_selectors`)
/// and optional right-to-left combinator chain (`ancestors`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub simple_selectors: Vec<SimpleSelector>,
    pub ancestors: Vec<SelectorSegment>,
}

impl Selector {
    /// Creates a new simple/compound `Selector` with no ancestor combinators.
    pub fn new(simple_selectors: Vec<SimpleSelector>) -> Self {
        Self {
            simple_selectors,
            ancestors: Vec::new(),
        }
    }

    /// Creates a complex `Selector` with right-to-left combinator segments.
    pub fn with_ancestors(
        simple_selectors: Vec<SimpleSelector>,
        ancestors: Vec<SelectorSegment>,
    ) -> Self {
        Self {
            simple_selectors,
            ancestors,
        }
    }

    /// Calculates specificity according to W3C Selectors Level 4 across all segments.
    pub fn specificity(&self) -> Specificity {
        let mut ids = 0;
        let mut classes = 0;
        let mut tags = 0;

        let mut count_simples = |simples: &[SimpleSelector]| {
            for s in simples {
                match s {
                    SimpleSelector::Id(_) => ids += 1,
                    SimpleSelector::Class(_) | SimpleSelector::Attribute { .. } => classes += 1,
                    SimpleSelector::PseudoClass(p) => {
                        if p.starts_with(':') {
                            tags += 1;
                        } else {
                            classes += 1;
                        }
                    }
                    SimpleSelector::Tag(_) => tags += 1,
                    SimpleSelector::Is(list) | SimpleSelector::Not(list) => {
                        if let Some(max_sp) = list.iter().map(Selector::specificity).max() {
                            ids += max_sp.ids;
                            classes += max_sp.classes;
                            tags += max_sp.tags;
                        }
                    }
                    SimpleSelector::Has(list) => {
                        if let Some(max_sp) =
                            list.iter().map(|r| r.selector.specificity()).max()
                        {
                            ids += max_sp.ids;
                            classes += max_sp.classes;
                            tags += max_sp.tags;
                        }
                    }
                    SimpleSelector::Where(_)
                    | SimpleSelector::Universal
                    | SimpleSelector::Nesting => {}
                }
            }
        };

        count_simples(&self.simple_selectors);
        for seg in &self.ancestors {
            count_simples(&seg.simple_selectors);
        }

        Specificity::new(ids, classes, tags)
    }
}

/// Direction family of a parsed gradient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientKind {
    /// `linear-gradient(...)`, drawn at [`Gradient::angle_deg`].
    Linear,
    /// `radial-gradient(...)`, drawn as an ellipse centred on the box.
    Radial,
}

/// A single colour stop in a gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Stop colour (alpha honoured).
    pub color: Rgba,
    /// Position along the gradient line in the 0.0..=1.0 range.
    pub position: f32,
}

/// Parsed CSS gradient ready for rasterization.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    /// Gradient geometry family.
    pub kind: GradientKind,
    /// Angle in degrees clockwise from "to top" (0 = bottom-to-top).
    pub angle_deg: f32,
    /// Ordered stops, always at least two.
    pub stops: Vec<GradientStop>,
    /// First declared colour of `background` / `background-image` shorthand, if any.
    pub fallback: Rgba,
}

/// Typed CSS Grid track definition in the CSS AST (replaces stringly-typed encoding).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrackDef {
    Px(f32),
    Percent(f32),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    MinMax(f32, f32),
    /// `minmax(<length>, <length>)`: both bounds in px.
    MinMaxPx(f32, f32),
}

/// Typed CSS Grid line placement (`grid-column`, `grid-row`, `*-start`, `*-end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridPlacement {
    pub start: Option<i16>,
    pub end: Option<i16>,
    pub span: Option<u16>,
}

/// One layer of a `box-shadow` list (CSS Backgrounds 3 §7.1). Lengths stay as parsed
/// (`Px`, `Em`, `Calc`, ...) so they resolve against the element's own font size.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowLayer {
    pub offset_x: PropertyValue,
    pub offset_y: PropertyValue,
    pub blur: PropertyValue,
    pub spread: PropertyValue,
    /// `None` means `currentcolor`.
    pub color: Option<Rgba>,
    pub inset: bool,
}

/// Resolved property value representation in the CSS AST.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// Identifier or keyword (e.g. `block`, `inline`, `none`).
    Keyword(String),
    /// Ordered CSS `font-family` list in declaration order.
    FontFamily(Vec<String>),
    /// Typed CSS Grid track list (`grid-template-columns` / `grid-template-rows`).
    GridTracks(Vec<GridTrackDef>),
    /// A track list with `[name]` line names: `(1-based line, name)` pairs.
    GridTracksNamed(Vec<GridTrackDef>, Vec<(u16, String)>),
    /// Typed CSS Grid `repeat(auto-fit|auto-fill, minmax(min_px, 1fr))`.
    GridAutoFit(f32),
    /// Typed CSS Grid `grid-template-areas` rows of area names.
    GridAreas(Vec<Vec<String>>),
    /// Typed CSS Grid line placement (`grid-column`, `grid-row`).
    GridLine(GridPlacement),
    /// Parsed gradient (from `background`, `background-image`, or a gradient function).
    Gradient(Gradient),
    /// Unresolved `url(...)` reference for background images.
    ImageUrl(String),
    /// Parsed `box-shadow` (offset x/y, blur radius, colour).
    Shadow {
        /// Horizontal offset in CSS pixels.
        x: f32,
        /// Vertical offset in CSS pixels.
        y: f32,
        /// Blur radius in CSS pixels.
        blur: f32,
        /// Shadow colour including alpha.
        color: Rgba,
    },
    /// Every layer of a `box-shadow` list, first layer on top.
    BoxShadows(Vec<ShadowLayer>),
    /// RGBA Color value.
    Color(Rgba),
    /// CSS Color 5 `light-dark(<light>, <dark>)` resolved against inherited `color-scheme`.
    LightDark(Box<PropertyValue>, Box<PropertyValue>),
    /// Unitless numeric value (e.g. `font-weight: 700`, `line-height: 1.5`).
    Number(f32),
    /// Explicit pixel dimension.
    Px(f32),
    /// Relative percentage dimension.
    Percent(f32),
    /// Relative `em` font-size dimension.
    Em(f32),
    /// Relative `rem` root font-size dimension.
    Rem(f32),
    /// Typographic point dimension (`1pt = 4/3 px`).
    Pt(f32),
    /// Viewport width percentage (`vw`).
    Vw(f32),
    /// Viewport height percentage (`vh`).
    Vh(f32),
    /// A math function (`calc()`, `min()`, `max()`, `clamp()`) mixing units that can
    /// only be resolved later (font size, viewport, percentage basis).
    Calc(Box<crate::calc::CalcNode>),
    /// Automatic sizing (`auto`).
    Auto,
}

/// A single CSS property declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: PropertyValue,
    pub important: bool,
}

impl Declaration {
    /// Creates a normal (non-important) CSS property declaration.
    pub fn new(name: impl Into<String>, value: PropertyValue) -> Self {
        Self {
            name: name.into(),
            value,
            important: false,
        }
    }

    /// Creates a declaration with explicit `!important` flag.
    pub fn with_importance(
        name: impl Into<String>,
        value: PropertyValue,
        important: bool,
    ) -> Self {
        Self {
            name: name.into(),
            value,
            important,
        }
    }
}

/// A CSS rule set consisting of a list of selectors, property declarations, and optional `@layer`.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleSet {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// Cascade layer name if declared inside `@layer` (`None` = unlayered).
    pub layer: Option<String>,
}

impl RuleSet {
    /// Looks up the declared value for a given property name (case-insensitive, last declaration wins).
    pub fn get_property(&self, name: &str) -> Option<&PropertyValue> {
        self.declarations
            .iter()
            .rev()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .map(|d| &d.value)
    }
}

/// A parsed `@font-face` rule declaring an author web font family and source URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFaceRule {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    pub src_urls: Vec<String>,
    /// `unicode-range` as inclusive code point ranges; empty means every code point.
    pub unicode_ranges: Vec<(u32, u32)>,
}

impl FontFaceRule {
    /// Whether this face's `unicode-range` covers `cp` (no range covers everything).
    pub fn covers(&self, cp: u32) -> bool {
        self.unicode_ranges.is_empty() || self.unicode_ranges.iter().any(|&(lo, hi)| lo <= cp && cp <= hi)
    }
}

/// A complete parsed CSS stylesheet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StyleSheet {
    pub rules: Vec<RuleSet>,
    pub font_faces: Vec<FontFaceRule>,
    /// Ordered cascade layer names in declaration order (earlier = lower normal priority,
    /// higher `!important` priority per CSS Cascade Level 5).
    pub layer_order: Vec<String>,
}

impl StyleSheet {
    /// Rewrites every image `url()` in the sheet's declarations through `resolve`, which
    /// returns the replacement or `None` to keep a URL. A stylesheet's relative URLs are
    /// relative to the stylesheet itself, not the document (CSS Values 4 §4.5.1).
    pub fn map_image_urls(&mut self, resolve: impl Fn(&str) -> Option<String>) {
        fn visit(v: &mut PropertyValue, resolve: &dyn Fn(&str) -> Option<String>) {
            match v {
                PropertyValue::ImageUrl(u) => {
                    if let Some(abs) = resolve(u) {
                        *u = abs;
                    }
                }
                PropertyValue::LightDark(a, b) => {
                    visit(a, resolve);
                    visit(b, resolve);
                }
                _ => {}
            }
        }
        for rule in &mut self.rules {
            for decl in &mut rule.declarations {
                visit(&mut decl.value, &resolve);
            }
        }
    }
}
