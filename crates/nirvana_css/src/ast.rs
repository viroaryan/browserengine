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
        /// The `i` flag (`[type=email i]`): the value compares ASCII case-insensitively.
        case_insensitive: bool,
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

/// Geometry family of a parsed gradient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientKind {
    /// `linear-gradient(...)`, drawn at [`Gradient::angle_deg`] (or towards [`Gradient::corner`]).
    Linear,
    /// `radial-gradient(...)`: [`Gradient::shape`] and [`Gradient::size`] around [`Gradient::position`].
    Radial,
    /// `conic-gradient(...)`: colours turn around [`Gradient::position`], starting at
    /// [`Gradient::angle_deg`] (0 = up, clockwise).
    Conic,
}

/// A length or position inside a gradient.
///
/// Font- and viewport-relative units are turned into px when the element's style is
/// computed (see [`Gradient::resolve_lengths`]); percentages stay relative to the gradient
/// line (stops) or the box (positions and radii) until paint time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradLen {
    Px(f32),
    Percent(f32),
    Em(f32),
    Rem(f32),
    Vw(f32),
    Vh(f32),
    /// Conic stop positions are angles (degrees).
    Deg(f32),
    /// `percent% + px`, from offsets such as `right 10px` (= 100% - 10px).
    PercentPlusPx(f32, f32),
    /// A `vmin`, `vmax` or container query (`cq*`) length, resolved at style time.
    Unit(f32, crate::token::DimensionUnit),
}

impl GradLen {
    /// Length in px against `basis` (what 100% means). Angles count as fractions of a turn.
    pub fn to_px(self, basis: f32) -> f32 {
        // Huge and infinite lengths clamp to the largest layout length, as in Blink.
        const MAX: f32 = 33_554_428.0;
        let v = match self {
            GradLen::Px(v) => v,
            GradLen::Percent(p) => p / 100.0 * basis,
            GradLen::Deg(d) => d / 360.0 * basis,
            GradLen::PercentPlusPx(p, px) => p / 100.0 * basis + px,
            // Not resolved at style time: assume the usual 16px font and a 0 viewport.
            GradLen::Em(v) | GradLen::Rem(v) => v * 16.0,
            GradLen::Vw(_) | GradLen::Vh(_) | GradLen::Unit(..) => 0.0,
        };
        if v.is_nan() { 0.0 } else { v.clamp(-MAX, MAX) }
    }
}

/// `radial-gradient` ending shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

/// `radial-gradient` size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    /// Explicit radii (horizontal, vertical); a circle uses the first for both.
    Explicit(GradLen, GradLen),
}

/// A single colour stop (or colour hint) in a gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Stop colour (alpha honoured). Unused for a hint.
    pub color: Rgba,
    /// Where the stop sits on the gradient line; `None` spreads it evenly between its
    /// positioned neighbours (CSS colour-stop fix-up).
    pub position: Option<GradLen>,
    /// `currentcolor`: the paint step uses the element's `color` instead of [`Self::color`].
    pub current_color: bool,
    /// A colour hint (`red, 30%, blue`): moves the midpoint of the transition between its
    /// neighbours.
    pub hint: bool,
}

impl GradientStop {
    /// A colour stop at a fraction (0..=1) of the gradient line.
    pub fn at(color: Rgba, fraction: f32) -> Self {
        GradientStop { color, position: Some(GradLen::Percent(fraction * 100.0)), current_color: false, hint: false }
    }

    /// A colour stop without a position.
    pub fn auto(color: Rgba) -> Self {
        GradientStop { color, position: None, current_color: false, hint: false }
    }
}

/// Parsed CSS gradient ready for rasterization.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    /// Gradient geometry family.
    pub kind: GradientKind,
    /// `repeating-*-gradient`: the stops repeat along the line.
    pub repeating: bool,
    /// Linear: angle in degrees clockwise from "to top" (180 = top-to-bottom).
    /// Conic: the `from` angle.
    pub angle_deg: f32,
    /// Linear `to <corner>`: (horizontal, vertical) signs, e.g. `(1, -1)` = `to top right`.
    /// The angle then depends on the box's shape, so it is worked out at paint time.
    pub corner: Option<(i8, i8)>,
    /// Radial ending shape.
    pub shape: RadialShape,
    /// Radial size.
    pub size: RadialSize,
    /// Centre of a radial or conic gradient, from the box's top-left corner.
    pub position: (GradLen, GradLen),
    /// Colour stops and hints in declaration order, at least two colour stops.
    pub stops: Vec<GradientStop>,
    /// First declared colour of `background` / `background-image` shorthand, if any.
    pub fallback: Rgba,
    /// Colour space the stops blend in: `in oklab`, `in hsl longer hue`. Without `in`,
    /// sRGB when every stop is a legacy colour (hex, named, rgb(), hsl(), hwb()) and
    /// OKLab otherwise (CSS Images 4 §3.1, CSS Color 4 §12.1).
    pub interpolation: nirvana_core::colorspace::ColorInterp,
}

impl Gradient {
    /// A plain linear gradient at `angle_deg` with the given stops.
    pub fn linear(angle_deg: f32, stops: Vec<GradientStop>) -> Self {
        let fallback = stops.first().map(|s| s.color).unwrap_or(Rgba::new(0, 0, 0, 0));
        Gradient {
            kind: GradientKind::Linear,
            repeating: false,
            angle_deg,
            corner: None,
            shape: RadialShape::Ellipse,
            size: RadialSize::FarthestCorner,
            position: (GradLen::Percent(50.0), GradLen::Percent(50.0)),
            stops,
            fallback,
            interpolation: nirvana_core::colorspace::ColorInterp::SRGB,
        }
    }

    /// A centred `radial-gradient(<shape> farthest-corner, ...)`.
    pub fn radial(shape: RadialShape, stops: Vec<GradientStop>) -> Self {
        Gradient { kind: GradientKind::Radial, shape, ..Gradient::linear(180.0, stops) }
    }

    /// Turns em/rem/vw/vh lengths into px with the given sizes (in px per unit).
    /// Container query units fall back to the viewport.
    pub fn resolve_lengths(&mut self, em: f32, rem: f32, vw: f32, vh: f32) {
        let (w, h) = (vw * 100.0, vh * 100.0);
        self.resolve_lengths_in(em, rem, vw, vh, [w, h, w, h]);
    }

    /// Turns `lh` lengths into px with the element's used line height `lh`, ahead of
    /// [`Gradient::resolve_lengths_in`] (which only knows the font size).
    pub fn resolve_lh(&mut self, lh: f32) {
        let fix = |l: &mut GradLen| {
            if let GradLen::Unit(v, crate::token::DimensionUnit::Lh) = *l {
                *l = GradLen::Px(v * lh);
            }
        };
        fix(&mut self.position.0);
        fix(&mut self.position.1);
        if let RadialSize::Explicit(a, b) = &mut self.size {
            fix(a);
            fix(b);
        }
        for s in &mut self.stops {
            if let Some(p) = &mut s.position {
                fix(p);
            }
        }
    }

    /// Like [`Gradient::resolve_lengths`], with the query container's content box
    /// `[width, height, inline size, block size]` for the `cq*` units.
    pub fn resolve_lengths_in(&mut self, em: f32, rem: f32, vw: f32, vh: f32, container: [f32; 4]) {
        let fix = |l: &mut GradLen| {
            *l = match *l {
                GradLen::Em(v) => GradLen::Px(v * em),
                GradLen::Rem(v) => GradLen::Px(v * rem),
                GradLen::Vw(v) => GradLen::Px(v * vw),
                GradLen::Vh(v) => GradLen::Px(v * vh),
                GradLen::Unit(v, unit) => match crate::calc::CalcTerms::from_dimension(v, unit) {
                    Some(t) => {
                        let mut cx = crate::calc::CalcContext::new(em, rem, vw * 100.0, vh * 100.0, 0.0);
                        cx.container = container;
                        GradLen::Px(crate::calc::CalcNode::Leaf(t).eval(&cx))
                    }
                    None => GradLen::Px(0.0),
                },
                other => other,
            }
        };
        fix(&mut self.position.0);
        fix(&mut self.position.1);
        if let RadialSize::Explicit(a, b) = &mut self.size {
            fix(a);
            fix(b);
        }
        for s in &mut self.stops {
            if let Some(p) = &mut s.position {
                fix(p);
            }
        }
    }

    /// True when a stop, the position or the size uses a container query unit.
    pub fn uses_container_units(&self) -> bool {
        let cq = |l: &GradLen| matches!(l, GradLen::Unit(_, u) if u.is_container_relative());
        cq(&self.position.0)
            || cq(&self.position.1)
            || matches!(&self.size, RadialSize::Explicit(a, b) if cq(a) || cq(b))
            || self.stops.iter().any(|s| s.position.as_ref().is_some_and(cq))
    }

    /// True when no stop shows any colour.
    pub fn is_fully_transparent(&self) -> bool {
        self.stops.iter().filter(|s| !s.hint).all(|s| s.color.a == 0 && !s.current_color)
    }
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
    /// Every layer of a multi-layer `background-image`, first layer on top. Each entry is
    /// a [`PropertyValue::Gradient`], a [`PropertyValue::ImageUrl`] or `none`.
    ImageLayers(Vec<PropertyValue>),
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
    /// `lh`: multiples of the element's own computed line height.
    Lh(f32),
    /// `ch`, `ex`, `cap` or `ic`: multiples of a length of the element's own font, measured
    /// from the face once the font is known.
    FontRel(f32, FontRelUnit),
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
impl PropertyValue {
    /// True when the value uses a container query length unit (`cqw` … `cqmax`), so it
    /// changes when a query container is resized.
    pub fn uses_container_units(&self) -> bool {
        match self {
            PropertyValue::Calc(node) => node.has_container_units(),
            PropertyValue::Gradient(g) => g.uses_container_units(),
            PropertyValue::ImageLayers(layers) => layers.iter().any(PropertyValue::uses_container_units),
            PropertyValue::LightDark(a, b) => a.uses_container_units() || b.uses_container_units(),
            PropertyValue::Keyword(k) => keyword_mentions_container_units(k),
            _ => false,
        }
    }
}

/// Whether raw value text (an unparsed shorthand or a `var()` body) holds a `cq*` length.
fn keyword_mentions_container_units(text: &str) -> bool {
    let b = text.as_bytes();
    b.windows(2).enumerate().any(|(i, w)| {
        w.eq_ignore_ascii_case(b"cq")
            && i > 0
            && (b[i - 1].is_ascii_digit() || b[i - 1] == b'.')
            && matches!(b.get(i + 2).map(u8::to_ascii_lowercase), Some(b'w' | b'h' | b'i' | b'b' | b'm'))
    })
}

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
    /// The `@container` preludes around this rule, outermost first. The rule applies to
    /// an element only when every one matches the element's query containers.
    pub container: Option<std::sync::Arc<[crate::container_query::ContainerQueryList]>>,
    /// The `@scope` rules around this rule, outermost first (CSS Cascade 6 §2.5). The
    /// rule applies only to elements inside every scope.
    pub scope: Option<std::sync::Arc<[ScopeBounds]>>,
}

/// One `@scope (<root>) to (<limit>)` prelude. A missing root is the implicit scope
/// (the style sheet's owner); a missing limit means no lower bound.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScopeBounds {
    pub root: Option<Vec<Selector>>,
    pub limit: Option<Vec<Selector>>,
}

impl RuleSet {
    /// True when the rule depends on query container sizes: it sits inside `@container`
    /// or a declaration uses a container query unit.
    pub fn depends_on_containers(&self) -> bool {
        self.container.is_some() || self.declarations.iter().any(|d| d.value.uses_container_units())
    }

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

/// One keyframe of an `@keyframes` rule: its offset (0 = `from`, 1 = `to`) and the
/// declarations it sets. A selector list like `0%, 100%` gives one keyframe per offset.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    pub offset: f32,
    pub declarations: Vec<Declaration>,
}

/// A parsed `@keyframes name { ... }` rule (CSS Animations 1 §3). Keyframes are kept in
/// source order; several with the same offset each contribute their properties.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframesRule {
    pub name: String,
    pub keyframes: Vec<Keyframe>,
}

/// A complete parsed CSS stylesheet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StyleSheet {
    pub rules: Vec<RuleSet>,
    pub font_faces: Vec<FontFaceRule>,
    /// `@keyframes` rules in source order (a later rule with the same name wins).
    pub keyframes: Vec<KeyframesRule>,
    /// Ordered cascade layer names in declaration order (earlier = lower normal priority,
    /// higher `!important` priority per CSS Cascade Level 5).
    pub layer_order: Vec<String>,
    /// `@counter-style` rules in source order (a later rule with the same name wins).
    pub counter_styles: Vec<CounterStyleRule>,
    /// The raw node id of the element a `<style>` sheet sits in: the root of an
    /// `@scope` with no start selector (CSS Cascade 6 §2.5.2). `None` scopes to the
    /// document.
    pub implicit_scope_root: Option<u32>,
}

/// One component value of a `@counter-style` descriptor.
#[derive(Debug, Clone, PartialEq)]
pub enum CounterStyleToken {
    /// An identifier (`cyclic`, `decimal`, `infinite`, a symbol written as an identifier).
    Ident(String),
    /// A quoted string.
    Str(String),
    /// An integer.
    Int(i64),
    /// A comma.
    Comma,
    /// An image symbol (`url(...)`), kept as its URL.
    Image(String),
    /// A function such as `fixed` written with arguments or anything else the rule does
    /// not use; it makes the descriptor invalid where it appears.
    Other,
}

/// A `@counter-style` rule (CSS Counter Styles 3 §3): its name and descriptors, each a
/// lower-case descriptor name with its component values.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CounterStyleRule {
    pub name: String,
    pub descriptors: Vec<(String, Vec<CounterStyleToken>)>,
}

impl CounterStyleRule {
    /// The values of the last valid-looking declaration of `name`.
    pub fn descriptor(&self, name: &str) -> Option<&[CounterStyleToken]> {
        self.descriptors.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_slice())
    }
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

/// Which length of the element's font a [`PropertyValue::FontRel`] counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRelUnit {
    /// The advance of "0".
    Ch,
    /// The x-height.
    Ex,
    /// The cap height.
    Cap,
    /// The advance of "水".
    Ic,
}

impl FontRelUnit {
    /// The unit as written in CSS.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ch => "ch",
            Self::Ex => "ex",
            Self::Cap => "cap",
            Self::Ic => "ic",
        }
    }

    /// The fallback ratio to the em where no font is known (CSS Values 4 §6.1.1).
    pub const fn em_estimate(self) -> f32 {
        match self {
            Self::Ch | Self::Ex => 0.5,
            Self::Cap => 0.7,
            Self::Ic => 1.0,
        }
    }
}
