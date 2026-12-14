//! Top-Layer UI, Modal `<dialog>`, HTML `popover`, CSS Anchor Positioning,
//! `<details>` Exclusive Accordions, `@starting-style`, `transition-behavior: allow-discrete`,
//! and CSS `@scope` Engine (`C-25..C-38`).
//!
//! Implements W3C & WHATWG specifications for modern layered UI primitives:
//! 1. **Top-Layer Stack & `<dialog>`** (CSS Positioned Layout 4 §5, HTML §4.11.4):
//!    - Monotonic top-layer stacking above all `z-index` stacking contexts
//!    - `::backdrop` pseudo-element ordering directly beneath its owning top-layer entry
//!    - Modal `inert` background subtree blocking for hit-testing and keyboard focus
//!    - `show()`, `showModal()`, `close(returnValue)`, ESC dismissal (`cancel` event),
//!      `closedby` light-dismiss, and automatic focus restoration
//! 2. **HTML `popover` API** (HTML §6.12):
//!    - `auto`, `manual`, and `hint` popover modes
//!    - Nested `auto` popover stack and ancestor-chain resolution (DOM + invoker chain)
//!    - Two-phase pointer light-dismiss (`pointerdown` + `pointerup` common ancestor)
//!    - Cancelable `beforetoggle` events and coalesced `toggle` events with `source`
//! 3. **CSS Anchor Positioning Level 1**:
//!    - `anchor-name`, `anchor-scope`, `position-anchor`, and implicit popover anchors
//!    - `anchor(top | bottom | left | right | center | start | end | inside | outside | %)`
//!    - `anchor-size(width | height | block | inline | self-block | self-inline)`
//!    - 3×3 `position-area` grid placement with logical/physical axis resolution
//!    - Automatic `position-try-fallbacks` (`flip-block`, `flip-inline`, `flip-start`,
//!      `@position-try` named options, alternate `position-area`), `position-try-order`,
//!      and `position-visibility`
//! 4. **`<details>` / `<summary>` Exclusive Accordion** (HTML §4.11.1, CSS Pseudo 4):
//!    - Mutual exclusion for `<details name="...">` groups
//!    - `::details-content` visibility, `allow-discrete` flip timing, and `interpolate-size`
//! 5. **CSS `@starting-style`, `transition-behavior: allow-discrete`, & `@scope`**:
//!    - Entry-transition before-change style resolution for newly rendered/top-layer elements
//!    - Discrete property flip timing (`0%` on entry, `100%` on exit for `display`/`overlay`/
//!      `content-visibility`; `50%` for general discrete properties)
//!    - `@scope (<root>) [to (<limit>)]` donut-scope matching, `:scope` binding, nested
//!      scopes, and proximity-distance cascade tie-breaking
#![forbid(unsafe_code)]

use nirvana_core::arena::Id;
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

// ============================================================================
// 0. Core Primitives: ElementId, Geometry, Writing Modes, Colors, Hierarchy
// ============================================================================

/// Stable element identifier usable across DOM, style, and layout subsystems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ElementId(pub u64);

impl ElementId {
    /// Creates an `ElementId` from a raw `u64`.
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying raw identifier.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Converts a `nirvana_core::arena::Id<Node>` into an `ElementId`.
    #[inline]
    pub fn from_dom_id(id: Id<Node>) -> Self {
        Self(id.raw() as u64)
    }
}

impl From<u64> for ElementId {
    #[inline]
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<usize> for ElementId {
    #[inline]
    fn from(value: usize) -> Self {
        Self(value as u64)
    }
}

impl fmt::Display for ElementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "el#{}", self.0)
    }
}

/// Axis-aligned 2D rectangle in CSS pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// Creates a new rectangle from origin and size.
    #[inline]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a rectangle from physical edge coordinates.
    #[inline]
    pub fn from_edges(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        }
    }

    /// Left edge (`x`).
    #[inline]
    pub const fn left(self) -> f32 {
        self.x
    }

    /// Top edge (`y`).
    #[inline]
    pub const fn top(self) -> f32 {
        self.y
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

    /// Horizontal midpoint.
    #[inline]
    pub fn center_x(self) -> f32 {
        self.x + self.width * 0.5
    }

    /// Vertical midpoint.
    #[inline]
    pub fn center_y(self) -> f32 {
        self.y + self.height * 0.5
    }

    /// Area of the rectangle (clamped to non-negative).
    #[inline]
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Returns true if the rectangle has zero or negative width or height.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Returns true if `(px, py)` lies inside or on the boundary of this rectangle.
    #[inline]
    pub fn contains_point(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    /// Returns true if `self` overlaps `other` with non-zero area.
    #[inline]
    pub fn intersects(self, other: Rect) -> bool {
        self.left() < other.right()
            && self.right() > other.left()
            && self.top() < other.bottom()
            && self.bottom() > other.top()
    }

    /// Computes the intersection rectangle, or `None` if disjoint.
    pub fn intersection(self, other: Rect) -> Option<Rect> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right > left && bottom > top {
            Some(Rect::from_edges(left, top, right, bottom))
        } else {
            None
        }
    }

    /// Computes the bounding union of two rectangles.
    pub fn union(self, other: Rect) -> Rect {
        let left = self.left().min(other.left());
        let top = self.top().min(other.top());
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::from_edges(left, top, right, bottom)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    /// Shrinks the rectangle inward by `insets`.
    pub fn inset(self, insets: EdgeInsets) -> Rect {
        let left = self.left() + insets.left;
        let top = self.top() + insets.top;
        let right = (self.right() - insets.right).max(left);
        let bottom = (self.bottom() - insets.bottom).max(top);
        Rect::from_edges(left, top, right, bottom)
    }

    /// Expands the rectangle outward by `outsets`.
    pub fn outset(self, outsets: EdgeInsets) -> Rect {
        Rect::from_edges(
            self.left() - outsets.left,
            self.top() - outsets.top,
            self.right() + outsets.right,
            self.bottom() + outsets.bottom,
        )
    }

    /// Computes how far `self` overflows past each edge of `container`.
    pub fn overflow_against(self, container: Rect) -> OverflowEdges {
        OverflowEdges {
            left: (container.left() - self.left()).max(0.0),
            right: (self.right() - container.right()).max(0.0),
            top: (container.top() - self.top()).max(0.0),
            bottom: (self.bottom() - container.bottom()).max(0.0),
        }
    }

    /// Returns true if `self` fits completely inside `container` within `epsilon`.
    #[inline]
    pub fn fits_inside(self, container: Rect, epsilon: f32) -> bool {
        let ov = self.overflow_against(container);
        ov.left <= epsilon && ov.right <= epsilon && ov.top <= epsilon && ov.bottom <= epsilon
    }
}

/// Edge insets (margin / padding / inset offsets) in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeInsets {
    /// Uniform edge insets.
    #[inline]
    pub const fn uniform(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Explicit four-side insets.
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

/// Amount by which a rectangle overflows a bounding container on each side.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OverflowEdges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl OverflowEdges {
    /// Returns true if any edge overflows beyond `epsilon`.
    #[inline]
    pub fn any(self, epsilon: f32) -> bool {
        self.top > epsilon || self.right > epsilon || self.bottom > epsilon || self.left > epsilon
    }

    /// Total summed overflow distance across all four edges.
    #[inline]
    pub fn total(self) -> f32 {
        self.top + self.right + self.bottom + self.left
    }

    /// Returns true if overflow occurs on the vertical axis.
    #[inline]
    pub fn vertical_any(self, epsilon: f32) -> bool {
        self.top > epsilon || self.bottom > epsilon
    }

    /// Returns true if overflow occurs on the horizontal axis.
    #[inline]
    pub fn horizontal_any(self, epsilon: f32) -> bool {
        self.left > epsilon || self.right > epsilon
    }
}

/// CSS writing mode for resolving logical sides and dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
}

impl WritingMode {
    /// True for vertical writing modes (`vertical-rl` or `vertical-lr`).
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::VerticalRl | Self::VerticalLr)
    }
}

/// Inline reading direction (`ltr` vs `rtl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InlineDirection {
    #[default]
    Ltr,
    Rtl,
}

/// Physical side of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl PhysicalSide {
    /// Returns the opposite physical side.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    /// True if this side belongs to the vertical (Y) axis.
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Flow-relative logical side of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalSide {
    BlockStart,
    BlockEnd,
    InlineStart,
    InlineEnd,
}

impl LogicalSide {
    /// Maps a logical side to a physical side under `writing_mode` and `direction`.
    pub const fn to_physical(self, writing_mode: WritingMode, direction: InlineDirection) -> PhysicalSide {
        match writing_mode {
            WritingMode::HorizontalTb => match self {
                Self::BlockStart => PhysicalSide::Top,
                Self::BlockEnd => PhysicalSide::Bottom,
                Self::InlineStart => match direction {
                    InlineDirection::Ltr => PhysicalSide::Left,
                    InlineDirection::Rtl => PhysicalSide::Right,
                },
                Self::InlineEnd => match direction {
                    InlineDirection::Ltr => PhysicalSide::Right,
                    InlineDirection::Rtl => PhysicalSide::Left,
                },
            },
            WritingMode::VerticalRl => match self {
                Self::BlockStart => PhysicalSide::Right,
                Self::BlockEnd => PhysicalSide::Left,
                Self::InlineStart => match direction {
                    InlineDirection::Ltr => PhysicalSide::Top,
                    InlineDirection::Rtl => PhysicalSide::Bottom,
                },
                Self::InlineEnd => match direction {
                    InlineDirection::Ltr => PhysicalSide::Bottom,
                    InlineDirection::Rtl => PhysicalSide::Top,
                },
            },
            WritingMode::VerticalLr => match self {
                Self::BlockStart => PhysicalSide::Left,
                Self::BlockEnd => PhysicalSide::Right,
                Self::InlineStart => match direction {
                    InlineDirection::Ltr => PhysicalSide::Top,
                    InlineDirection::Rtl => PhysicalSide::Bottom,
                },
                Self::InlineEnd => match direction {
                    InlineDirection::Ltr => PhysicalSide::Bottom,
                    InlineDirection::Rtl => PhysicalSide::Top,
                },
            },
        }
    }
}

/// sRGBA 8-bit color representation used for `::backdrop` styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    /// Standard transparent color.
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    /// HTML UA default `dialog::backdrop` color (`rgba(0, 0, 0, 0.1)`).
    pub const DEFAULT_DIALOG_BACKDROP: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 26,
    };

    /// Creates an RGBA color from channels.
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates a color from floating-point alpha (`0.0..=1.0`).
    pub fn from_rgb_alpha(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        let clamped = alpha.clamp(0.0, 1.0);
        Self {
            r,
            g,
            b,
            a: (clamped * 255.0).round() as u8,
        }
    }

    /// Parses common CSS color syntax (`rgba(...)`, `rgb(...)`, `#rgb`, `#rrggbb`, `#rrggbbaa`, named).
    pub fn parse_css(input: &str) -> Option<Self> {
        let s = input.trim().to_ascii_lowercase();
        match s.as_str() {
            "transparent" => return Some(Self::TRANSPARENT),
            "black" => return Some(Self::new(0, 0, 0, 255)),
            "white" => return Some(Self::new(255, 255, 255, 255)),
            "red" => return Some(Self::new(255, 0, 0, 255)),
            "green" => return Some(Self::new(0, 128, 0, 255)),
            "blue" => return Some(Self::new(0, 0, 255, 255)),
            "gray" | "grey" => return Some(Self::new(128, 128, 128, 255)),
            _ => {}
        }
        if let Some(hex) = s.strip_prefix('#') {
            return Self::parse_hex(hex);
        }
        if let Some(inner) = s
            .strip_prefix("rgba(")
            .or_else(|| s.strip_prefix("rgb("))
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let normalized = inner.replace('/', " ").replace(',', " ");
            let parts: Vec<&str> = normalized.split_whitespace().collect();
            if parts.len() == 3 || parts.len() == 4 {
                let r = parse_u8_channel(parts[0])?;
                let g = parse_u8_channel(parts[1])?;
                let b = parse_u8_channel(parts[2])?;
                let a = if parts.len() == 4 {
                    parse_alpha_channel(parts[3])?
                } else {
                    255
                };
                return Some(Self::new(r, g, b, a));
            }
        }
        None
    }

    fn parse_hex(hex: &str) -> Option<Self> {
        let bytes = hex.as_bytes();
        match bytes.len() {
            3 => {
                let r = hex_nibble(bytes[0])?;
                let g = hex_nibble(bytes[1])?;
                let b = hex_nibble(bytes[2])?;
                Some(Self::new(r * 17, g * 17, b * 17, 255))
            }
            4 => {
                let r = hex_nibble(bytes[0])?;
                let g = hex_nibble(bytes[1])?;
                let b = hex_nibble(bytes[2])?;
                let a = hex_nibble(bytes[3])?;
                Some(Self::new(r * 17, g * 17, b * 17, a * 17))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Self::new(r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(Self::new(r, g, b, a))
            }
            _ => None,
        }
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_u8_channel(tok: &str) -> Option<u8> {
    if let Some(pct) = tok.strip_suffix('%') {
        let v: f32 = pct.parse().ok()?;
        Some(((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8)
    } else {
        let v: f32 = tok.parse().ok()?;
        Some(v.clamp(0.0, 255.0).round() as u8)
    }
}

fn parse_alpha_channel(tok: &str) -> Option<u8> {
    if let Some(pct) = tok.strip_suffix('%') {
        let v: f32 = pct.parse().ok()?;
        Some(((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8)
    } else {
        let v: f32 = tok.parse().ok()?;
        Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
    }
}

/// Ordered map of CSS property names (lowercased) to computed/specified string values.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StylePropertyMap {
    props: BTreeMap<String, String>,
}

impl StylePropertyMap {
    /// Creates an empty property map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a property (lowercasing the property name).
    pub fn set(&mut self, property: impl Into<String>, value: impl Into<String>) {
        let key = property.into().trim().to_ascii_lowercase();
        let val = value.into().trim().to_string();
        if !key.is_empty() {
            self.props.insert(key, val);
        }
    }

    /// Builder-style property insertion.
    pub fn with(mut self, property: impl Into<String>, value: impl Into<String>) -> Self {
        self.set(property, value);
        self
    }

    /// Reads a property value (case-insensitive key lookup).
    pub fn get(&self, property: &str) -> Option<&str> {
        self.props
            .get(&property.trim().to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Removes a property and returns its previous value.
    pub fn remove(&mut self, property: &str) -> Option<String> {
        self.props.remove(&property.trim().to_ascii_lowercase())
    }

    /// Returns true if no properties are stored.
    pub fn is_empty(&self) -> bool {
        self.props.is_empty()
    }

    /// Number of stored properties.
    pub fn len(&self) -> usize {
        self.props.len()
    }

    /// Iterates over `(property, value)` pairs in deterministic sorted order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.props.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Overlays all properties from `other` onto `self`.
    pub fn merge_from(&mut self, other: &StylePropertyMap) {
        for (k, v) in &other.props {
            self.props.insert(k.clone(), v.clone());
        }
    }

    /// Parses a semicolon-separated CSS declaration block (`prop: val; ...`).
    pub fn parse_declarations(css: &str) -> Self {
        let mut map = Self::new();
        for decl in split_top_level(css, ';') {
            let trimmed = decl.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(colon) = trimmed.find(':') {
                let name = trimmed[..colon].trim();
                let mut val = trimmed[colon + 1..].trim();
                if let Some(stripped) = val.strip_suffix("!important") {
                    val = stripped.trim();
                }
                if !name.is_empty() && !val.is_empty() {
                    map.set(name, val);
                }
            }
        }
        map
    }

    /// Returns the `display` value if present.
    pub fn display(&self) -> Option<&str> {
        self.get("display")
    }

    /// Returns true when `display` is explicitly `none`.
    pub fn is_display_none(&self) -> bool {
        self.display()
            .is_some_and(|d| d.eq_ignore_ascii_case("none"))
    }

    /// Returns the parsed `overlay` mode (`auto` or `none`).
    pub fn overlay_mode(&self) -> OverlayMode {
        match self.get("overlay").map(|s| s.to_ascii_lowercase()) {
            Some(ref v) if v == "auto" => OverlayMode::Auto,
            _ => OverlayMode::None,
        }
    }

    /// Returns the list of property names whose values differ between `self` and `other`.
    pub fn diff_keys(&self, other: &StylePropertyMap) -> Vec<String> {
        let mut keys = BTreeSet::new();
        for k in self.props.keys() {
            keys.insert(k.as_str());
        }
        for k in other.props.keys() {
            keys.insert(k.as_str());
        }
        keys.into_iter()
            .filter(|k| self.props.get(*k) != other.props.get(*k))
            .map(ToString::to_string)
            .collect()
    }
}

/// Errors produced by top-layer, popover, anchor, details, and scope operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopLayerUiError {
    /// Element is not registered with the controller.
    NotRegistered(ElementId),
    /// Operation is invalid for the element's current state.
    InvalidState(String),
    /// Dialog is already open as modal or non-modal in an incompatible way.
    DialogAlreadyOpen(ElementId),
    /// Element is not connected to the document tree.
    NotConnected(ElementId),
    /// Anchor name is not a valid CSS dashed-ident (`--name`).
    InvalidAnchorName(String),
    /// Failed to parse a CSS function, `position-area`, or `@scope` rule.
    ParseError(String),
    /// Operation was canceled by a `beforetoggle` or `cancel` event listener.
    CancelledByEvent(ElementId),
}

impl fmt::Display for TopLayerUiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegistered(id) => write!(f, "element {id} is not registered"),
            Self::InvalidState(msg) => write!(f, "invalid state: {msg}"),
            Self::DialogAlreadyOpen(id) => write!(f, "dialog {id} is already open"),
            Self::NotConnected(id) => write!(f, "element {id} is not connected to document"),
            Self::InvalidAnchorName(name) => write!(f, "invalid CSS anchor name '{name}'"),
            Self::ParseError(msg) => write!(f, "parse error: {msg}"),
            Self::CancelledByEvent(id) => write!(f, "operation on {id} cancelled by event"),
        }
    }
}

impl std::error::Error for TopLayerUiError {}

/// Abstraction over a DOM element tree used by top-layer inertness, popover
/// ancestor chains, focus management, and `@scope` selector evaluation.
pub trait ElementHierarchy {
    /// Returns the parent element of `id`, if any.
    fn parent(&self, id: ElementId) -> Option<ElementId>;

    /// Returns whether `id` is connected to the document tree.
    fn is_connected(&self, id: ElementId) -> bool;

    /// Returns the element's tag name (lowercased), if known.
    fn tag_name(&self, id: ElementId) -> Option<&str>;

    /// Returns the element's `id` attribute, if present.
    fn attr_id(&self, id: ElementId) -> Option<&str>;

    /// Returns whether the element has CSS class `class_name`.
    fn has_class(&self, id: ElementId, class_name: &str) -> bool;

    /// Returns the value of attribute `name`, if present.
    fn attr(&self, id: ElementId, name: &str) -> Option<&str>;

    /// Returns the previous element sibling of `id`, if any.
    fn prev_sibling(&self, id: ElementId) -> Option<ElementId>;

    /// Returns whether `ancestor` is an inclusive ancestor of `node` (`ancestor == node` or parent chain).
    fn is_inclusive_ancestor(&self, ancestor: ElementId, mut node: ElementId) -> bool {
        let mut depth = 0usize;
        while depth < 4096 {
            if node == ancestor {
                return true;
            }
            match self.parent(node) {
                Some(p) => node = p,
                None => return false,
            }
            depth += 1;
        }
        false
    }

    /// Returns whether `ancestor` is a strict ancestor of `node`.
    fn is_strict_ancestor(&self, ancestor: ElementId, node: ElementId) -> bool {
        self.parent(node)
            .is_some_and(|p| self.is_inclusive_ancestor(ancestor, p))
    }

    /// Returns the generational distance from `node` up to `ancestor` (`0` if `node == ancestor`).
    fn ancestor_distance(&self, ancestor: ElementId, mut node: ElementId) -> Option<u32> {
        let mut dist = 0u32;
        while dist < 4096 {
            if node == ancestor {
                return Some(dist);
            }
            node = self.parent(node)?;
            dist += 1;
        }
        None
    }
}

/// Lightweight in-memory DOM hierarchy for standalone style/layout/UI testing and orchestration.
#[derive(Debug, Clone, Default)]
pub struct SimpleElementTree {
    nodes: HashMap<ElementId, SimpleElementNode>,
}

/// Node metadata stored in [`SimpleElementTree`].
#[derive(Debug, Clone)]
pub struct SimpleElementNode {
    pub id: ElementId,
    pub tag: String,
    pub parent: Option<ElementId>,
    pub children: Vec<ElementId>,
    pub classes: Vec<String>,
    pub attrs: BTreeMap<String, String>,
    pub connected: bool,
    pub focusable: bool,
}

impl SimpleElementTree {
    /// Creates an empty element tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a connected root element (e.g. `<html>` or `<body>`).
    pub fn add_root(&mut self, id: ElementId, tag: impl Into<String>) -> &mut SimpleElementNode {
        let node = SimpleElementNode {
            id,
            tag: tag.into().to_ascii_lowercase(),
            parent: None,
            children: Vec::new(),
            classes: Vec::new(),
            attrs: BTreeMap::new(),
            connected: true,
            focusable: false,
        };
        self.nodes.insert(id, node);
        self.nodes.get_mut(&id).expect("just inserted")
    }

    /// Adds a child element under `parent`.
    pub fn add_child(
        &mut self,
        parent: ElementId,
        id: ElementId,
        tag: impl Into<String>,
    ) -> &mut SimpleElementNode {
        let parent_connected = self.nodes.get(&parent).is_some_and(|n| n.connected);
        if let Some(p) = self.nodes.get_mut(&parent) {
            if !p.children.contains(&id) {
                p.children.push(id);
            }
        }
        let node = SimpleElementNode {
            id,
            tag: tag.into().to_ascii_lowercase(),
            parent: Some(parent),
            children: Vec::new(),
            classes: Vec::new(),
            attrs: BTreeMap::new(),
            connected: parent_connected,
            focusable: false,
        };
        self.nodes.insert(id, node);
        self.nodes.get_mut(&id).expect("just inserted")
    }

    /// Adds a disconnected element (not yet attached to a document).
    pub fn add_disconnected(
        &mut self,
        id: ElementId,
        tag: impl Into<String>,
    ) -> &mut SimpleElementNode {
        let node = SimpleElementNode {
            id,
            tag: tag.into().to_ascii_lowercase(),
            parent: None,
            children: Vec::new(),
            classes: Vec::new(),
            attrs: BTreeMap::new(),
            connected: false,
            focusable: false,
        };
        self.nodes.insert(id, node);
        self.nodes.get_mut(&id).expect("just inserted")
    }

    /// Sets an attribute on `id`.
    pub fn set_attr(&mut self, id: ElementId, name: impl Into<String>, value: impl Into<String>) {
        if let Some(node) = self.nodes.get_mut(&id) {
            let key = name.into().to_ascii_lowercase();
            let val = value.into();
            if key == "class" {
                node.classes = val.split_ascii_whitespace().map(ToString::to_string).collect();
            }
            node.attrs.insert(key, val);
        }
    }

    /// Removes an attribute from `id`.
    pub fn remove_attr(&mut self, id: ElementId, name: &str) {
        if let Some(node) = self.nodes.get_mut(&id) {
            let key = name.to_ascii_lowercase();
            if key == "class" {
                node.classes.clear();
            }
            node.attrs.remove(&key);
        }
    }

    /// Adds a CSS class to `id`.
    pub fn add_class(&mut self, id: ElementId, class_name: impl Into<String>) {
        if let Some(node) = self.nodes.get_mut(&id) {
            let cls = class_name.into();
            if !node.classes.iter().any(|c| c == &cls) {
                node.classes.push(cls);
                let joined = node.classes.join(" ");
                node.attrs.insert("class".to_string(), joined);
            }
        }
    }

    /// Marks whether `id` is keyboard-focusable.
    pub fn set_focusable(&mut self, id: ElementId, focusable: bool) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.focusable = focusable;
        }
    }

    /// Returns whether `id` is marked focusable.
    pub fn is_focusable(&self, id: ElementId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.focusable)
    }

    /// Returns direct children of `id`.
    pub fn children(&self, id: ElementId) -> &[ElementId] {
        self.nodes
            .get(&id)
            .map(|n| n.children.as_slice())
            .unwrap_or(&[])
    }

    /// Collects all focusable descendants of `root` in pre-order tree traversal.
    pub fn focusable_descendants(&self, root: ElementId) -> Vec<ElementId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            if cur != root && self.is_focusable(cur) {
                out.push(cur);
            }
            if let Some(node) = self.nodes.get(&cur) {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// Returns a reference to node metadata.
    pub fn get(&self, id: ElementId) -> Option<&SimpleElementNode> {
        self.nodes.get(&id)
    }
}

impl ElementHierarchy for SimpleElementTree {
    fn parent(&self, id: ElementId) -> Option<ElementId> {
        self.nodes.get(&id)?.parent
    }

    fn is_connected(&self, id: ElementId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.connected)
    }

    fn tag_name(&self, id: ElementId) -> Option<&str> {
        self.nodes.get(&id).map(|n| n.tag.as_str())
    }

    fn attr_id(&self, id: ElementId) -> Option<&str> {
        self.nodes.get(&id)?.attrs.get("id").map(String::as_str)
    }

    fn has_class(&self, id: ElementId, class_name: &str) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|n| n.classes.iter().any(|c| c == class_name))
    }

    fn attr(&self, id: ElementId, name: &str) -> Option<&str> {
        self.nodes
            .get(&id)?
            .attrs
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn prev_sibling(&self, id: ElementId) -> Option<ElementId> {
        let parent_id = self.nodes.get(&id)?.parent?;
        let parent = self.nodes.get(&parent_id)?;
        let pos = parent.children.iter().position(|&c| c == id)?;
        if pos > 0 {
            Some(parent.children[pos - 1])
        } else {
            None
        }
    }
}

/// Adapter exposing a live `nirvana_dom::DomTree` as an [`ElementHierarchy`].
pub struct DomTreeHierarchy<'a> {
    dom: &'a DomTree,
    id_map: HashMap<ElementId, Id<Node>>,
}

impl<'a> DomTreeHierarchy<'a> {
    /// Builds a lookup table from `ElementId` to arena `Id<Node>` by walking the DOM.
    pub fn new(dom: &'a DomTree) -> Self {
        let mut id_map = HashMap::new();
        let root = dom.root_id();
        let mut stack = vec![root];
        while let Some(node_id) = stack.pop() {
            id_map.insert(ElementId::from_dom_id(node_id), node_id);
            for child in dom.children(node_id) {
                stack.push(child);
            }
        }
        Self { dom, id_map }
    }

    /// Resolves an `ElementId` back to its `Id<Node>`.
    pub fn dom_id(&self, id: ElementId) -> Option<Id<Node>> {
        self.id_map.get(&id).copied()
    }
}

impl ElementHierarchy for DomTreeHierarchy<'_> {
    fn parent(&self, id: ElementId) -> Option<ElementId> {
        let dom_id = *self.id_map.get(&id)?;
        let p = self.dom.parent(dom_id)?;
        if self.dom.node_type(p) == Some(NodeType::Element) {
            Some(ElementId::from_dom_id(p))
        } else {
            None
        }
    }

    fn is_connected(&self, id: ElementId) -> bool {
        self.id_map.contains_key(&id)
    }

    fn tag_name(&self, id: ElementId) -> Option<&str> {
        let dom_id = *self.id_map.get(&id)?;
        self.dom.tag_name(dom_id)
    }

    fn attr_id(&self, id: ElementId) -> Option<&str> {
        let dom_id = *self.id_map.get(&id)?;
        self.dom.get_attribute(dom_id, "id")
    }

    fn has_class(&self, id: ElementId, class_name: &str) -> bool {
        let Some(&dom_id) = self.id_map.get(&id) else {
            return false;
        };
        self.dom
            .get_attribute(dom_id, "class")
            .is_some_and(|cls| cls.split_ascii_whitespace().any(|c| c == class_name))
    }

    fn attr(&self, id: ElementId, name: &str) -> Option<&str> {
        let dom_id = *self.id_map.get(&id)?;
        self.dom.get_attribute(dom_id, name)
    }

    fn prev_sibling(&self, id: ElementId) -> Option<ElementId> {
        let dom_id = *self.id_map.get(&id)?;
        let mut cur = self.dom.get_node(dom_id)?.prev_sibling;
        while let Some(s) = cur {
            if self.dom.node_type(s) == Some(NodeType::Element) {
                return Some(ElementId::from_dom_id(s));
            }
            cur = self.dom.get_node(s)?.prev_sibling;
        }
        None
    }
}

/// Splits `input` by `delim`, ignoring delimiters inside parentheses `(...)` or brackets `[...]`.
fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            c if c == delim && paren_depth == 0 && bracket_depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

// ============================================================================
// 1. Top-Layer Stack & <dialog> Controller (C-25..C-27)
// ============================================================================

/// Classification of an entry in the browser's CSS top layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TopLayerKind {
    /// Modal `<dialog>` opened via `showModal()`.
    ModalDialog,
    /// HTML `popover` element opened via `showPopover()`.
    Popover,
    /// Fullscreen element opened via `requestFullscreen()`.
    Fullscreen,
    /// Browser-managed overlay (e.g. `<select>` picker in top layer).
    BrowserOverlay,
}

/// CSS `overlay` property value (CSS Positioned Layout Level 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OverlayMode {
    /// Element is not retained in the top layer once closed.
    #[default]
    None,
    /// Element stays in the top layer while exiting (until exit transition reaches 100%).
    Auto,
}

/// Transition lifecycle phase of a `::backdrop` pseudo-element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackdropTransitionState {
    #[default]
    Hidden,
    Entering,
    Visible,
    Exiting,
}

/// Computed styling for a top-layer element's `::backdrop` pseudo-element.
#[derive(Debug, Clone, PartialEq)]
pub struct BackdropStyle {
    /// Fill color of the viewport-covering backdrop.
    pub background: ColorRgba,
    /// Optional CSS `backdrop-filter` expression (e.g. `"blur(6px)"`).
    pub backdrop_filter: Option<String>,
    /// Backdrop opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Whether the backdrop intercepts pointer hit-testing for underlying layers.
    pub blocks_pointer_events: bool,
    /// Current entry/exit animation phase.
    pub transition_state: BackdropTransitionState,
    /// Additional authored CSS properties on `::backdrop`.
    pub custom_properties: StylePropertyMap,
}

impl Default for BackdropStyle {
    fn default() -> Self {
        Self::default_modal_dialog()
    }
}

impl BackdropStyle {
    /// Default UA stylesheet `dialog::backdrop` style (`rgba(0, 0, 0, 0.1)`).
    pub fn default_modal_dialog() -> Self {
        Self {
            background: ColorRgba::DEFAULT_DIALOG_BACKDROP,
            backdrop_filter: None,
            opacity: 1.0,
            blocks_pointer_events: true,
            transition_state: BackdropTransitionState::Visible,
            custom_properties: StylePropertyMap::new(),
        }
    }

    /// Transparent non-blocking backdrop (default for `popover::backdrop`).
    pub fn transparent_popover() -> Self {
        Self {
            background: ColorRgba::TRANSPARENT,
            backdrop_filter: None,
            opacity: 1.0,
            blocks_pointer_events: false,
            transition_state: BackdropTransitionState::Visible,
            custom_properties: StylePropertyMap::new(),
        }
    }

    /// Parses `::backdrop` CSS declarations into a [`BackdropStyle`].
    pub fn from_declarations(decls: &StylePropertyMap) -> Self {
        let mut style = Self::default_modal_dialog();
        if let Some(bg) = decls.get("background-color").or_else(|| decls.get("background")) {
            if let Some(color) = ColorRgba::parse_css(bg) {
                style.background = color;
            }
        }
        if let Some(filter) = decls.get("backdrop-filter") {
            if !filter.eq_ignore_ascii_case("none") {
                style.backdrop_filter = Some(filter.to_string());
            }
        }
        if let Some(op) = decls.get("opacity").and_then(|v| v.parse::<f32>().ok()) {
            style.opacity = op.clamp(0.0, 1.0);
        }
        if let Some(pe) = decls.get("pointer-events") {
            style.blocks_pointer_events = !pe.eq_ignore_ascii_case("none");
        }
        style.custom_properties = decls.clone();
        style
    }

    /// Sets the backdrop background color.
    pub fn with_background(mut self, color: ColorRgba) -> Self {
        self.background = color;
        self
    }

    /// Sets the `backdrop-filter` CSS string.
    pub fn with_backdrop_filter(mut self, filter: impl Into<String>) -> Self {
        self.backdrop_filter = Some(filter.into());
        self
    }

    /// Sets the backdrop opacity.
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }
}

/// A single entry currently residing in the document's CSS top layer.
#[derive(Debug, Clone, PartialEq)]
pub struct TopLayerEntry {
    /// Element promoted to the top layer.
    pub element_id: ElementId,
    /// Kind of top-layer promotion.
    pub kind: TopLayerKind,
    /// Monotonic insertion sequence number (higher = painted later / on top).
    pub sequence: u64,
    /// Whether this entry generates a `::backdrop` pseudo-element.
    pub has_backdrop: bool,
    /// Styling for `::backdrop` if `has_backdrop` is true.
    pub backdrop_style: Option<BackdropStyle>,
    /// CSS `overlay` mode controlling exit-transition retention.
    pub overlay_mode: OverlayMode,
    /// True when logically closed but retained in the top layer during an `overlay: auto` exit transition.
    pub pending_removal: bool,
    /// Layout bounding box in viewport coordinates (used for hit-testing).
    pub bounds: Option<Rect>,
}

/// Paint-order item emitted by [`TopLayerStack::paint_order`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TopLayerPaintItem {
    /// The `::backdrop` pseudo-element belonging to `element_id`.
    Backdrop(ElementId),
    /// The top-layer element itself.
    Element(ElementId),
}

/// Result of hit-testing a viewport point against the top layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopLayerHitResult {
    /// Hit landed directly on a top-layer element.
    HitElement(ElementId),
    /// Hit landed on the `::backdrop` of a modal top-layer entry (blocking underlying content).
    HitBackdrop(ElementId),
    /// No top-layer element or blocking backdrop intercepted the point.
    PassThroughToDocument,
}

/// Manages the CSS top layer (CSS Positioned Layout 4 §5) above all normal stacking contexts.
#[derive(Debug, Clone, Default)]
pub struct TopLayerStack {
    entries: Vec<TopLayerEntry>,
    next_sequence: u64,
}

impl TopLayerStack {
    /// Creates an empty top-layer stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of entries currently in the top layer (including pending-removal entries).
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if the top layer is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns true if `element_id` is currently in the top layer (and not pending removal).
    pub fn contains_active(&self, element_id: ElementId) -> bool {
        self.entries
            .iter()
            .any(|e| e.element_id == element_id && !e.pending_removal)
    }

    /// Returns true if `element_id` is physically present in the top layer (active or exiting).
    pub fn contains(&self, element_id: ElementId) -> bool {
        self.entries.iter().any(|e| e.element_id == element_id)
    }

    /// Returns the zero-based stack index of `element_id`.
    pub fn index_of(&self, element_id: ElementId) -> Option<usize> {
        self.entries.iter().position(|e| e.element_id == element_id)
    }

    /// Returns a reference to an entry by element ID.
    pub fn get(&self, element_id: ElementId) -> Option<&TopLayerEntry> {
        self.entries.iter().find(|e| e.element_id == element_id)
    }

    /// Returns a mutable reference to an entry by element ID.
    pub fn get_mut(&mut self, element_id: ElementId) -> Option<&mut TopLayerEntry> {
        self.entries.iter_mut().find(|e| e.element_id == element_id)
    }

    /// Returns all entries in bottom-to-top paint order.
    pub fn entries(&self) -> &[TopLayerEntry] {
        &self.entries
    }

    /// Pushes an element onto the top of the top-layer stack.
    /// If already present, removes the previous slot and promotes it to the top.
    pub fn push(
        &mut self,
        element_id: ElementId,
        kind: TopLayerKind,
        backdrop_style: Option<BackdropStyle>,
        overlay_mode: OverlayMode,
    ) -> &TopLayerEntry {
        self.entries.retain(|e| e.element_id != element_id);
        self.next_sequence += 1;
        let has_backdrop = backdrop_style.is_some();
        let entry = TopLayerEntry {
            element_id,
            kind,
            sequence: self.next_sequence,
            has_backdrop,
            backdrop_style,
            overlay_mode,
            pending_removal: false,
            bounds: None,
        };
        self.entries.push(entry);
        self.entries.last().expect("just pushed")
    }

    /// Updates the viewport layout bounds for a top-layer element.
    pub fn set_bounds(&mut self, element_id: ElementId, bounds: Rect) {
        if let Some(entry) = self.get_mut(element_id) {
            entry.bounds = Some(bounds);
        }
    }

    /// Updates the `::backdrop` style for a top-layer element.
    pub fn set_backdrop_style(&mut self, element_id: ElementId, style: BackdropStyle) {
        if let Some(entry) = self.get_mut(element_id) {
            entry.has_backdrop = true;
            entry.backdrop_style = Some(style);
        }
    }

    /// Immediately removes `element_id` from the top layer.
    pub fn remove(&mut self, element_id: ElementId) -> Option<TopLayerEntry> {
        let pos = self.index_of(element_id)?;
        Some(self.entries.remove(pos))
    }

    /// Requests removal of `element_id`: if `overlay_mode == OverlayMode::Auto` and
    /// `has_exit_transition` is true, marks `pending_removal = true` and retains the entry
    /// in the top layer until [`Self::finalize_removal`] is called.
    /// Returns `true` if removed immediately, `false` if retained for exit transition.
    pub fn request_removal(&mut self, element_id: ElementId, has_exit_transition: bool) -> bool {
        if let Some(entry) = self.get_mut(element_id) {
            if entry.overlay_mode == OverlayMode::Auto && has_exit_transition {
                entry.pending_removal = true;
                if let Some(ref mut bd) = entry.backdrop_style {
                    bd.transition_state = BackdropTransitionState::Exiting;
                }
                return false;
            }
        }
        self.remove(element_id);
        true
    }

    /// Completes a deferred `overlay: auto` removal after its exit transition finishes.
    pub fn finalize_removal(&mut self, element_id: ElementId) -> Option<TopLayerEntry> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.element_id == element_id && e.pending_removal)?;
        Some(self.entries.remove(pos))
    }

    /// Returns the topmost active entry in the top layer.
    pub fn top_active(&self) -> Option<&TopLayerEntry> {
        self.entries.iter().rev().find(|e| !e.pending_removal)
    }

    /// Returns the topmost active modal `<dialog>` in the top layer.
    pub fn top_modal_dialog(&self) -> Option<&TopLayerEntry> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.kind == TopLayerKind::ModalDialog && !e.pending_removal)
    }

    /// Computes exact W3C CSS Position 4 paint order for the top layer:
    /// each entry's `::backdrop` paints immediately before its owning element,
    /// placing it above the entire document and above all earlier top-layer entries,
    /// while staying strictly beneath its own element and later top-layer entries.
    pub fn paint_order(&self) -> Vec<TopLayerPaintItem> {
        let mut order = Vec::with_capacity(self.entries.len() * 2);
        for entry in &self.entries {
            if entry.has_backdrop {
                order.push(TopLayerPaintItem::Backdrop(entry.element_id));
            }
            order.push(TopLayerPaintItem::Element(entry.element_id));
        }
        order
    }

    /// Hit-tests a viewport coordinate `(px, py)` from top to bottom of the top layer.
    pub fn hit_test(&self, px: f32, py: f32) -> TopLayerHitResult {
        for entry in self.entries.iter().rev() {
            if entry.pending_removal {
                continue;
            }
            if let Some(bounds) = entry.bounds {
                if bounds.contains_point(px, py) {
                    return TopLayerHitResult::HitElement(entry.element_id);
                }
            }
            if entry.has_backdrop {
                if let Some(ref bd) = entry.backdrop_style {
                    if bd.blocks_pointer_events {
                        return TopLayerHitResult::HitBackdrop(entry.element_id);
                    }
                }
            }
        }
        TopLayerHitResult::PassThroughToDocument
    }
}

/// Reason why a DOM node is currently inert (blocked from pointer hit-testing and focus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InertReason {
    /// Element directly has the HTML `inert` attribute.
    ExplicitAttribute,
    /// An ancestor element has the HTML `inert` attribute.
    AncestorInert(ElementId),
    /// A modal `<dialog>` is open in the top layer and this element is outside its subtree.
    ModalDialogAbove(ElementId),
}

/// Tracks both explicit `inert` subtrees and modal-dialog-induced document inertness.
#[derive(Debug, Clone, Default)]
pub struct InertSubtreeTracker {
    explicit_inert: HashSet<ElementId>,
}

impl InertSubtreeTracker {
    /// Creates an empty inert tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks or unmarks an element as explicitly `inert`.
    pub fn set_explicit_inert(&mut self, element_id: ElementId, inert: bool) {
        if inert {
            self.explicit_inert.insert(element_id);
        } else {
            self.explicit_inert.remove(&element_id);
        }
    }

    /// Determines why `element_id` is inert, or `None` if it is interactive.
    pub fn inert_reason(
        &self,
        element_id: ElementId,
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
    ) -> Option<InertReason> {
        // 1. Topmost active modal <dialog> renders everything outside its subtree inert.
        if let Some(modal) = top_layer.top_modal_dialog() {
            if !hierarchy.is_inclusive_ancestor(modal.element_id, element_id) {
                return Some(InertReason::ModalDialogAbove(modal.element_id));
            }
        }
        // 2. Explicit `inert` attribute on self or any ancestor.
        if self.explicit_inert.contains(&element_id) || hierarchy.attr(element_id, "inert").is_some()
        {
            return Some(InertReason::ExplicitAttribute);
        }
        let mut cur = hierarchy.parent(element_id);
        let mut depth = 0usize;
        while let Some(anc) = cur {
            if depth >= 4096 {
                break;
            }
            if self.explicit_inert.contains(&anc) || hierarchy.attr(anc, "inert").is_some() {
                return Some(InertReason::AncestorInert(anc));
            }
            cur = hierarchy.parent(anc);
            depth += 1;
        }
        None
    }

    /// Returns true if `element_id` is inert (blocked from hit-testing and keyboard focus).
    pub fn is_inert(
        &self,
        element_id: ElementId,
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
    ) -> bool {
        self.inert_reason(element_id, top_layer, hierarchy).is_some()
    }

    /// Filters a list of candidate focusable elements, keeping only non-inert ones.
    pub fn filter_interactive(
        &self,
        candidates: &[ElementId],
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
    ) -> Vec<ElementId> {
        candidates
            .iter()
            .copied()
            .filter(|&id| !self.is_inert(id, top_layer, hierarchy))
            .collect()
    }
}

/// Tracks keyboard focus and enforces inertness blocking + dialog focus restoration.
#[derive(Debug, Clone, Default)]
pub struct FocusManager {
    focused: Option<ElementId>,
    history: Vec<ElementId>,
}

impl FocusManager {
    /// Creates a new focus manager with no focused element.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently focused element, if any.
    #[inline]
    pub const fn focused(&self) -> Option<ElementId> {
        self.focused
    }

    /// Attempts to focus `target`. Fails and leaves focus unchanged if `target` is inert
    /// or disconnected.
    pub fn focus(
        &mut self,
        target: ElementId,
        inert_tracker: &InertSubtreeTracker,
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
    ) -> bool {
        if !hierarchy.is_connected(target) {
            return false;
        }
        if inert_tracker.is_inert(target, top_layer, hierarchy) {
            return false;
        }
        if let Some(prev) = self.focused {
            if prev != target {
                self.history.push(prev);
            }
        }
        self.focused = Some(target);
        true
    }

    /// Clears current focus (blur).
    pub fn blur(&mut self) {
        self.focused = None;
    }

    /// Restores focus to `previous` if it is still connected and non-inert; otherwise blurs.
    pub fn restore_focus(
        &mut self,
        previous: Option<ElementId>,
        inert_tracker: &InertSubtreeTracker,
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
    ) -> Option<ElementId> {
        if let Some(prev) = previous {
            if hierarchy.is_connected(prev) && !inert_tracker.is_inert(prev, top_layer, hierarchy) {
                self.focused = Some(prev);
                return Some(prev);
            }
        }
        self.focused = None;
        None
    }

    /// Returns the focus history stack.
    pub fn history(&self) -> &[ElementId] {
        &self.history
    }
}

/// HTML `<dialog closedby="...">` dismissal policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DialogClosedBy {
    /// Light-dismiss (clicking outside/backdrop) AND close request (ESC) close the dialog.
    Any,
    /// Only explicit close requests (ESC) close the dialog (default for modal `<dialog>`).
    #[default]
    CloseRequest,
    /// Neither ESC nor light-dismiss closes the dialog; only script `close()` can close it.
    None,
}

impl DialogClosedBy {
    /// Parses the HTML `closedby` attribute value.
    pub fn parse(attr: Option<&str>, is_modal: bool) -> Self {
        match attr.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("any") => Self::Any,
            Some("closerequest") => Self::CloseRequest,
            Some("none") => Self::None,
            _ => {
                if is_modal {
                    Self::CloseRequest
                } else {
                    Self::None
                }
            }
        }
    }
}

/// Open state of an HTML `<dialog>` element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DialogOpenState {
    #[default]
    Closed,
    OpenNonModal,
    OpenModal,
}

/// Per-`<dialog>` state managed by [`DialogController`].
#[derive(Debug, Clone, PartialEq)]
pub struct DialogRecord {
    pub element_id: ElementId,
    pub state: DialogOpenState,
    pub return_value: String,
    pub previously_focused: Option<ElementId>,
    pub autofocus_target: Option<ElementId>,
    pub closed_by: DialogClosedBy,
    pub backdrop_style: BackdropStyle,
    pub overlay_mode: OverlayMode,
    pub open_sequence: u64,
}

/// Events emitted by [`DialogController`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    /// Fired when a user close request (ESC or light-dismiss) targets a modal `<dialog>`.
    Cancel {
        dialog_id: ElementId,
        cancelable: bool,
        prevented: bool,
    },
    /// Fired when a `<dialog>` closes.
    Close {
        dialog_id: ElementId,
        return_value: String,
    },
    /// Fired when dialog opening/closing moves keyboard focus.
    FocusRestored {
        dialog_id: ElementId,
        restored_to: Option<ElementId>,
    },
}

/// Controller for HTML `<dialog>` elements (`show()`, `showModal()`, `close()`, ESC, focus restore).
#[derive(Debug, Clone, Default)]
pub struct DialogController {
    dialogs: HashMap<ElementId, DialogRecord>,
    events: Vec<DialogEvent>,
    sequence: u64,
}

impl DialogController {
    /// Creates a new `<dialog>` controller.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a `<dialog>` element with default state (`Closed`).
    pub fn register_dialog(&mut self, element_id: ElementId) -> &mut DialogRecord {
        self.dialogs
            .entry(element_id)
            .or_insert_with(|| DialogRecord {
                element_id,
                state: DialogOpenState::Closed,
                return_value: String::new(),
                previously_focused: None,
                autofocus_target: None,
                closed_by: DialogClosedBy::CloseRequest,
                backdrop_style: BackdropStyle::default_modal_dialog(),
                overlay_mode: OverlayMode::None,
                open_sequence: 0,
            })
    }

    /// Unregisters a `<dialog>` element.
    pub fn unregister_dialog(&mut self, element_id: ElementId) -> Option<DialogRecord> {
        self.dialogs.remove(&element_id)
    }

    /// Returns an immutable reference to a registered dialog record.
    pub fn get(&self, element_id: ElementId) -> Option<&DialogRecord> {
        self.dialogs.get(&element_id)
    }

    /// Sets custom `::backdrop` styling on a registered dialog.
    pub fn set_backdrop_style(&mut self, element_id: ElementId, style: BackdropStyle) {
        if let Some(rec) = self.dialogs.get_mut(&element_id) {
            rec.backdrop_style = style;
        }
    }

    /// Configures `closedby` policy on a registered dialog.
    pub fn set_closed_by(&mut self, element_id: ElementId, policy: DialogClosedBy) {
        if let Some(rec) = self.dialogs.get_mut(&element_id) {
            rec.closed_by = policy;
        }
    }

    /// Configures CSS `overlay` mode (`auto` retains dialog in top layer during exit transitions).
    pub fn set_overlay_mode(&mut self, element_id: ElementId, mode: OverlayMode) {
        if let Some(rec) = self.dialogs.get_mut(&element_id) {
            rec.overlay_mode = mode;
        }
    }

    /// Configures an explicit `[autofocus]` descendant for initial dialog focus.
    pub fn set_autofocus_target(&mut self, element_id: ElementId, target: Option<ElementId>) {
        if let Some(rec) = self.dialogs.get_mut(&element_id) {
            rec.autofocus_target = target;
        }
    }

    /// Opens a `<dialog>` non-modally (`dialog.show()`).
    /// Does not push to the top layer or make background elements inert.
    pub fn show(
        &mut self,
        dialog_id: ElementId,
        focus_mgr: &mut FocusManager,
        inert_tracker: &InertSubtreeTracker,
        top_layer: &TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
        focusable_descendants: &[ElementId],
    ) -> Result<(), TopLayerUiError> {
        if !hierarchy.is_connected(dialog_id) {
            return Err(TopLayerUiError::NotConnected(dialog_id));
        }
        let rec = self
            .dialogs
            .get_mut(&dialog_id)
            .ok_or(TopLayerUiError::NotRegistered(dialog_id))?;
        if rec.state != DialogOpenState::Closed {
            return Ok(());
        }
        self.sequence += 1;
        rec.state = DialogOpenState::OpenNonModal;
        rec.previously_focused = focus_mgr.focused();
        rec.open_sequence = self.sequence;

        let target = rec
            .autofocus_target
            .filter(|&t| hierarchy.is_inclusive_ancestor(dialog_id, t))
            .or_else(|| focusable_descendants.first().copied())
            .unwrap_or(dialog_id);
        focus_mgr.focus(target, inert_tracker, top_layer, hierarchy);
        Ok(())
    }

    /// Opens a `<dialog>` modally (`dialog.showModal()`).
    ///
    /// - Rejects if disconnected or already open (HTML spec throws `InvalidStateError`).
    /// - Saves `previously_focused` for restoration on close.
    /// - Pushes onto `TopLayerStack` with its `::backdrop`.
    /// - Moves focus into the dialog (`autofocus` descendant, first focusable descendant, or dialog itself).
    pub fn show_modal(
        &mut self,
        dialog_id: ElementId,
        top_layer: &mut TopLayerStack,
        inert_tracker: &InertSubtreeTracker,
        focus_mgr: &mut FocusManager,
        hierarchy: &dyn ElementHierarchy,
        focusable_descendants: &[ElementId],
    ) -> Result<(), TopLayerUiError> {
        if !hierarchy.is_connected(dialog_id) {
            return Err(TopLayerUiError::NotConnected(dialog_id));
        }
        let rec = self
            .dialogs
            .get_mut(&dialog_id)
            .ok_or(TopLayerUiError::NotRegistered(dialog_id))?;
        if rec.state != DialogOpenState::Closed {
            return Err(TopLayerUiError::DialogAlreadyOpen(dialog_id));
        }
        self.sequence += 1;
        rec.state = DialogOpenState::OpenModal;
        rec.previously_focused = focus_mgr.focused();
        rec.open_sequence = self.sequence;
        let mut bd = rec.backdrop_style.clone();
        bd.transition_state = BackdropTransitionState::Visible;
        let overlay_mode = rec.overlay_mode;
        let autofocus = rec.autofocus_target;

        top_layer.push(dialog_id, TopLayerKind::ModalDialog, Some(bd), overlay_mode);

        // Move focus into the newly opened modal dialog.
        let focus_target = autofocus
            .filter(|&t| {
                hierarchy.is_inclusive_ancestor(dialog_id, t)
                    && !inert_tracker.is_inert(t, top_layer, hierarchy)
            })
            .or_else(|| {
                focusable_descendants
                    .iter()
                    .copied()
                    .find(|&t| !inert_tracker.is_inert(t, top_layer, hierarchy))
            })
            .unwrap_or(dialog_id);
        focus_mgr.focus(focus_target, inert_tracker, top_layer, hierarchy);
        Ok(())
    }

    /// Closes an open `<dialog>` (`dialog.close(returnValue)`).
    ///
    /// - Updates `return_value` when `Some`.
    /// - Removes from `TopLayerStack` (or schedules deferred removal if `overlay: auto` + `has_exit_transition`).
    /// - Restores keyboard focus to `previously_focused` (respecting any lower modal dialog's inertness).
    /// - Emits a [`DialogEvent::Close`] event.
    pub fn close(
        &mut self,
        dialog_id: ElementId,
        return_value: Option<&str>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        inert_tracker: &InertSubtreeTracker,
        focus_mgr: &mut FocusManager,
        hierarchy: &dyn ElementHierarchy,
    ) -> Result<bool, TopLayerUiError> {
        let rec = self
            .dialogs
            .get_mut(&dialog_id)
            .ok_or(TopLayerUiError::NotRegistered(dialog_id))?;
        if rec.state == DialogOpenState::Closed {
            return Ok(false);
        }
        let was_modal = rec.state == DialogOpenState::OpenModal;
        rec.state = DialogOpenState::Closed;
        if let Some(val) = return_value {
            rec.return_value = val.to_string();
        }
        let prev_focus = rec.previously_focused.take();
        let ret_val = rec.return_value.clone();

        if was_modal {
            top_layer.request_removal(dialog_id, has_exit_transition);
        }

        let restored = focus_mgr.restore_focus(prev_focus, inert_tracker, top_layer, hierarchy);
        self.events.push(DialogEvent::FocusRestored {
            dialog_id,
            restored_to: restored,
        });
        self.events.push(DialogEvent::Close {
            dialog_id,
            return_value: ret_val,
        });
        Ok(true)
    }

    /// Handles an `Escape` key press against the topmost active modal `<dialog>`.
    ///
    /// `cancel_hook` receives the dialog's `ElementId` and returns `true` to call
    /// `event.preventDefault()` on the `cancel` event, blocking dismissal.
    /// Returns `Ok(Some(dialog_id))` if a dialog was closed, `Ok(None)` if none closed.
    pub fn handle_escape_key<F>(
        &mut self,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        inert_tracker: &InertSubtreeTracker,
        focus_mgr: &mut FocusManager,
        hierarchy: &dyn ElementHierarchy,
        mut cancel_hook: F,
    ) -> Result<Option<ElementId>, TopLayerUiError>
    where
        F: FnMut(ElementId) -> bool,
    {
        let Some(modal_entry) = top_layer.top_modal_dialog() else {
            return Ok(None);
        };
        let dialog_id = modal_entry.element_id;
        let policy = self
            .dialogs
            .get(&dialog_id)
            .map(|d| d.closed_by)
            .unwrap_or(DialogClosedBy::CloseRequest);
        if policy == DialogClosedBy::None {
            return Ok(None);
        }
        let prevented = cancel_hook(dialog_id);
        self.events.push(DialogEvent::Cancel {
            dialog_id,
            cancelable: true,
            prevented,
        });
        if prevented {
            return Ok(None);
        }
        self.close(
            dialog_id,
            None,
            has_exit_transition,
            top_layer,
            inert_tracker,
            focus_mgr,
            hierarchy,
        )?;
        Ok(Some(dialog_id))
    }

    /// Handles a click at viewport `(px, py)` for `<dialog closedby="any">` backdrop light-dismiss.
    pub fn handle_backdrop_click<F>(
        &mut self,
        px: f32,
        py: f32,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        inert_tracker: &InertSubtreeTracker,
        focus_mgr: &mut FocusManager,
        hierarchy: &dyn ElementHierarchy,
        mut cancel_hook: F,
    ) -> Result<Option<ElementId>, TopLayerUiError>
    where
        F: FnMut(ElementId) -> bool,
    {
        if let TopLayerHitResult::HitBackdrop(dialog_id) = top_layer.hit_test(px, py) {
            let policy = self
                .dialogs
                .get(&dialog_id)
                .map(|d| d.closed_by)
                .unwrap_or(DialogClosedBy::CloseRequest);
            if policy != DialogClosedBy::Any {
                return Ok(None);
            }
            let prevented = cancel_hook(dialog_id);
            self.events.push(DialogEvent::Cancel {
                dialog_id,
                cancelable: true,
                prevented,
            });
            if prevented {
                return Ok(None);
            }
            self.close(
                dialog_id,
                None,
                has_exit_transition,
                top_layer,
                inert_tracker,
                focus_mgr,
                hierarchy,
            )?;
            return Ok(Some(dialog_id));
        }
        Ok(None)
    }

    /// Returns whether `dialog_id` is currently open (modal or non-modal).
    pub fn is_open(&self, dialog_id: ElementId) -> bool {
        self.dialogs
            .get(&dialog_id)
            .is_some_and(|d| d.state != DialogOpenState::Closed)
    }

    /// Returns whether `dialog_id` is currently open modally (`:modal` pseudo-class).
    pub fn is_modal(&self, dialog_id: ElementId) -> bool {
        self.dialogs
            .get(&dialog_id)
            .is_some_and(|d| d.state == DialogOpenState::OpenModal)
    }

    /// Drains all emitted [`DialogEvent`]s.
    pub fn drain_events(&mut self) -> Vec<DialogEvent> {
        std::mem::take(&mut self.events)
    }
}

// ============================================================================
// 2. HTML Popover API (C-28..C-30)
// ============================================================================

/// HTML `popover` attribute mode (WHATWG HTML §6.12 + Popover `hint` extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PopoverMode {
    /// Light-dismissable, mutually exclusive with unrelated `auto` popovers,
    /// supports nested ancestor stacks.
    #[default]
    Auto,
    /// Never light-dismissed, never auto-closes other popovers.
    Manual,
    /// Tooltip-like hint popover: light-dismissable and mutually exclusive with
    /// other `hint` popovers, but does NOT close open `auto` popovers.
    Hint,
}

impl PopoverMode {
    /// Parses the HTML `popover` attribute value (`""` / `"auto"`, `"manual"`, `"hint"`).
    /// Per HTML spec, an empty or invalid non-null attribute value maps to `Auto`.
    pub fn parse_attr(value: Option<&str>) -> Option<Self> {
        let v = value?;
        match v.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            "hint" => Some(Self::Hint),
            _ => Some(Self::Manual),
        }
    }
}

/// Visibility state of an HTML popover (`"closed"` vs `"open"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PopoverState {
    #[default]
    Closed,
    Open,
}

impl PopoverState {
    /// CSS/DOM string representation (`"open"` or `"closed"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
        }
    }
}

/// Action specified by `popovertargetaction` on an invoking button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PopoverTriggerAction {
    #[default]
    Toggle,
    Show,
    Hide,
}

impl PopoverTriggerAction {
    /// Parses the HTML `popovertargetaction` attribute.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("show") => Self::Show,
            Some("hide") => Self::Hide,
            _ => Self::Toggle,
        }
    }
}

/// Kind of popover toggle event (`beforetoggle` vs coalesced `toggle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PopoverEventKind {
    /// Synchronous event fired before state transition (cancelable when opening).
    BeforeToggle,
    /// Asynchronous coalesced event fired after state transition.
    Toggle,
}

/// Event payload for HTML `beforetoggle` and `toggle` (`ToggleEvent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopoverToggleEvent {
    pub kind: PopoverEventKind,
    pub popover_id: ElementId,
    pub old_state: PopoverState,
    pub new_state: PopoverState,
    pub source: Option<ElementId>,
    pub cancelable: bool,
    pub default_prevented: bool,
}

/// Per-popover metadata tracked by [`PopoverController`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopoverRecord {
    pub element_id: ElementId,
    pub mode: PopoverMode,
    pub state: PopoverState,
    /// Invoker element that opened this popover (used for ancestor chain + implicit anchor).
    pub invoker: Option<ElementId>,
    /// Element that held focus before this popover opened.
    pub previously_focused: Option<ElementId>,
    /// CSS `overlay` retention mode for exit transitions.
    pub overlay_mode: OverlayMode,
    /// Monotonic open sequence number.
    pub open_sequence: u64,
}

/// Manages HTML `popover` elements: nested `auto` & `hint` stacks, ancestor-chain
/// light-dismiss, `showPopover` / `hidePopover` / `togglePopover`, cancelable
/// `beforetoggle`, and coalesced `toggle` events.
#[derive(Debug, Clone, Default)]
pub struct PopoverController {
    popovers: HashMap<ElementId, PopoverRecord>,
    /// Stack of currently open `PopoverMode::Auto` popovers (bottom to top).
    auto_stack: Vec<ElementId>,
    /// Stack of currently open `PopoverMode::Hint` popovers (bottom to top).
    hint_stack: Vec<ElementId>,
    /// Currently open `PopoverMode::Manual` popovers.
    manual_open: Vec<ElementId>,
    /// Coalesced pending `toggle` events keyed by popover ID.
    pending_toggle_events: HashMap<ElementId, PopoverToggleEvent>,
    /// Delivery order of pending `toggle` events.
    pending_toggle_order: VecDeque<ElementId>,
    /// Audit log of synchronous `beforetoggle` events.
    before_toggle_log: Vec<PopoverToggleEvent>,
    /// Target recorded on `pointerdown` for two-phase light-dismiss.
    pointer_down_target: Option<ElementId>,
    /// Monotonic sequence counter.
    sequence: u64,
}

impl PopoverController {
    /// Creates an empty popover controller.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a popover element with the given mode.
    pub fn register_popover(
        &mut self,
        element_id: ElementId,
        mode: PopoverMode,
    ) -> &mut PopoverRecord {
        self.popovers
            .entry(element_id)
            .and_modify(|rec| rec.mode = mode)
            .or_insert_with(|| PopoverRecord {
                element_id,
                mode,
                state: PopoverState::Closed,
                invoker: None,
                previously_focused: None,
                overlay_mode: OverlayMode::None,
                open_sequence: 0,
            })
    }

    /// Unregisters a popover element.
    pub fn unregister_popover(&mut self, element_id: ElementId) -> Option<PopoverRecord> {
        self.auto_stack.retain(|&id| id != element_id);
        self.hint_stack.retain(|&id| id != element_id);
        self.manual_open.retain(|&id| id != element_id);
        self.pending_toggle_events.remove(&element_id);
        self.popovers.remove(&element_id)
    }

    /// Configures CSS `overlay` mode on a registered popover.
    pub fn set_overlay_mode(&mut self, element_id: ElementId, mode: OverlayMode) {
        if let Some(rec) = self.popovers.get_mut(&element_id) {
            rec.overlay_mode = mode;
        }
    }

    /// Returns the record for `element_id`.
    pub fn get(&self, element_id: ElementId) -> Option<&PopoverRecord> {
        self.popovers.get(&element_id)
    }

    /// Returns whether `element_id` is currently showing (`:popover-open`).
    pub fn is_open(&self, element_id: ElementId) -> bool {
        self.popovers
            .get(&element_id)
            .is_some_and(|p| p.state == PopoverState::Open)
    }

    /// Returns the current nested `auto` popover stack (bottom to top).
    pub fn auto_stack(&self) -> &[ElementId] {
        &self.auto_stack
    }

    /// Returns the current `hint` popover stack (bottom to top).
    pub fn hint_stack(&self) -> &[ElementId] {
        &self.hint_stack
    }

    /// Returns all currently open `manual` popovers.
    pub fn manual_open(&self) -> &[ElementId] {
        &self.manual_open
    }

    /// Finds the topmost open `auto` popover that is an ancestor of `node` (walking both
    /// DOM parent pointers AND popover invoker chains per WHATWG HTML §6.12).
    pub fn topmost_auto_popover_ancestor(
        &self,
        node: ElementId,
        source: Option<ElementId>,
        hierarchy: &dyn ElementHierarchy,
    ) -> Option<ElementId> {
        let mut best: Option<(usize, ElementId)> = None;
        let mut seeds = vec![node];
        if let Some(src) = source {
            seeds.push(src);
        }
        let mut visited = HashSet::new();
        while let Some(mut cur) = seeds.pop() {
            let mut hops = 0usize;
            while hops < 1024 && visited.insert(cur) {
                if let Some(pos) = self.auto_stack.iter().position(|&id| id == cur) {
                    if best.is_none_or(|(best_pos, _)| pos > best_pos) {
                        best = Some((pos, cur));
                    }
                }
                if let Some(rec) = self.popovers.get(&cur) {
                    if let Some(inv) = rec.invoker {
                        if !visited.contains(&inv) {
                            seeds.push(inv);
                        }
                    }
                }
                match hierarchy.parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
                hops += 1;
            }
        }
        best.map(|(_, id)| id)
    }

    /// Finds the topmost open `hint` popover that is an ancestor of `node`.
    pub fn topmost_hint_popover_ancestor(
        &self,
        node: ElementId,
        source: Option<ElementId>,
        hierarchy: &dyn ElementHierarchy,
    ) -> Option<ElementId> {
        let mut best: Option<(usize, ElementId)> = None;
        let mut seeds = vec![node];
        if let Some(src) = source {
            seeds.push(src);
        }
        let mut visited = HashSet::new();
        while let Some(mut cur) = seeds.pop() {
            let mut hops = 0usize;
            while hops < 1024 && visited.insert(cur) {
                if let Some(pos) = self.hint_stack.iter().position(|&id| id == cur) {
                    if best.is_none_or(|(best_pos, _)| pos > best_pos) {
                        best = Some((pos, cur));
                    }
                }
                if let Some(rec) = self.popovers.get(&cur) {
                    if let Some(inv) = rec.invoker {
                        if !visited.contains(&inv) {
                            seeds.push(inv);
                        }
                    }
                }
                match hierarchy.parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
                hops += 1;
            }
        }
        best.map(|(_, id)| id)
    }

    /// Shows a popover (`element.showPopover({ source })`).
    ///
    /// - Fires cancelable `beforetoggle` (`closed -> open`). If `before_toggle_hook` returns
    ///   `true` (meaning `preventDefault()`), aborts and returns `Err(CancelledByEvent)`.
    /// - For `Auto`: hides all open `hint` popovers and all open `auto` popovers above the
    ///   nearest ancestor `auto` popover.
    /// - For `Hint`: hides all open `hint` popovers above the nearest ancestor `hint` popover,
    ///   leaving open `auto` popovers untouched!
    /// - For `Manual`: opens independently without closing any other popover.
    /// - Pushes onto `TopLayerStack` and queues a coalesced `toggle` event.
    pub fn show_popover<F>(
        &mut self,
        popover_id: ElementId,
        source: Option<ElementId>,
        top_layer: &mut TopLayerStack,
        focus_mgr: &FocusManager,
        hierarchy: &dyn ElementHierarchy,
        mut before_toggle_hook: F,
    ) -> Result<(), TopLayerUiError>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        if !hierarchy.is_connected(popover_id) {
            return Err(TopLayerUiError::NotConnected(popover_id));
        }
        let (mode, current_state, overlay_mode) = {
            let rec = self
                .popovers
                .get(&popover_id)
                .ok_or(TopLayerUiError::NotRegistered(popover_id))?;
            (rec.mode, rec.state, rec.overlay_mode)
        };
        if current_state == PopoverState::Open {
            return Ok(());
        }

        // 1. Fire cancelable `beforetoggle` (closed -> open).
        let mut before_ev = PopoverToggleEvent {
            kind: PopoverEventKind::BeforeToggle,
            popover_id,
            old_state: PopoverState::Closed,
            new_state: PopoverState::Open,
            source,
            cancelable: true,
            default_prevented: false,
        };
        if before_toggle_hook(&before_ev) {
            before_ev.default_prevented = true;
            self.before_toggle_log.push(before_ev);
            return Err(TopLayerUiError::CancelledByEvent(popover_id));
        }
        self.before_toggle_log.push(before_ev);

        // 2. Enforce stack exclusivity per PopoverMode.
        match mode {
            PopoverMode::Auto => {
                // Hide all open hint popovers first.
                let hints_to_close: Vec<ElementId> = self.hint_stack.iter().rev().copied().collect();
                for h in hints_to_close {
                    let _ = self.hide_popover_internal(h, false, top_layer, &mut before_toggle_hook);
                }
                // Find topmost auto popover ancestor and hide everything above it.
                let ancestor = self.topmost_auto_popover_ancestor(popover_id, source, hierarchy);
                self.hide_auto_popovers_until(ancestor, false, top_layer, &mut before_toggle_hook);
            }
            PopoverMode::Hint => {
                let ancestor = self.topmost_hint_popover_ancestor(popover_id, source, hierarchy);
                self.hide_hint_popovers_until(ancestor, false, top_layer, &mut before_toggle_hook);
            }
            PopoverMode::Manual => {}
        }

        // 3. Transition state to Open and push to TopLayerStack.
        self.sequence += 1;
        if let Some(rec) = self.popovers.get_mut(&popover_id) {
            rec.state = PopoverState::Open;
            rec.invoker = source;
            rec.previously_focused = focus_mgr.focused();
            rec.open_sequence = self.sequence;
        }
        match mode {
            PopoverMode::Auto => {
                self.auto_stack.retain(|&id| id != popover_id);
                self.auto_stack.push(popover_id);
            }
            PopoverMode::Hint => {
                self.hint_stack.retain(|&id| id != popover_id);
                self.hint_stack.push(popover_id);
            }
            PopoverMode::Manual => {
                if !self.manual_open.contains(&popover_id) {
                    self.manual_open.push(popover_id);
                }
            }
        }
        top_layer.push(popover_id, TopLayerKind::Popover, None, overlay_mode);

        // 4. Queue coalesced `toggle` event.
        self.queue_coalesced_toggle_event(popover_id, PopoverState::Closed, PopoverState::Open, source);
        Ok(())
    }

    /// Hides a popover (`element.hidePopover()`).
    ///
    /// For `Auto` popovers, also hides any nested `auto` popovers opened above it in the stack.
    pub fn hide_popover<F>(
        &mut self,
        popover_id: ElementId,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        mut before_toggle_hook: F,
    ) -> Result<bool, TopLayerUiError>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let (mode, state) = {
            let rec = self
                .popovers
                .get(&popover_id)
                .ok_or(TopLayerUiError::NotRegistered(popover_id))?;
            (rec.mode, rec.state)
        };
        if state == PopoverState::Closed {
            return Ok(false);
        }

        // Hide descendant popovers sitting above this one in the stack.
        match mode {
            PopoverMode::Auto => {
                if let Some(pos) = self.auto_stack.iter().position(|&id| id == popover_id) {
                    let above: Vec<ElementId> =
                        self.auto_stack[pos + 1..].iter().rev().copied().collect();
                    for child in above {
                        let _ = self.hide_popover_internal(
                            child,
                            has_exit_transition,
                            top_layer,
                            &mut before_toggle_hook,
                        );
                    }
                }
            }
            PopoverMode::Hint => {
                if let Some(pos) = self.hint_stack.iter().position(|&id| id == popover_id) {
                    let above: Vec<ElementId> =
                        self.hint_stack[pos + 1..].iter().rev().copied().collect();
                    for child in above {
                        let _ = self.hide_popover_internal(
                            child,
                            has_exit_transition,
                            top_layer,
                            &mut before_toggle_hook,
                        );
                    }
                }
            }
            PopoverMode::Manual => {}
        }

        self.hide_popover_internal(
            popover_id,
            has_exit_transition,
            top_layer,
            &mut before_toggle_hook,
        )
    }

    fn hide_popover_internal<F>(
        &mut self,
        popover_id: ElementId,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        before_toggle_hook: &mut F,
    ) -> Result<bool, TopLayerUiError>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let (mode, state) = match self.popovers.get(&popover_id) {
            Some(rec) => (rec.mode, rec.state),
            None => return Err(TopLayerUiError::NotRegistered(popover_id)),
        };
        if state == PopoverState::Closed {
            return Ok(false);
        }

        // Per HTML spec, closing `beforetoggle` is NOT cancelable.
        let before_ev = PopoverToggleEvent {
            kind: PopoverEventKind::BeforeToggle,
            popover_id,
            old_state: PopoverState::Open,
            new_state: PopoverState::Closed,
            source: None,
            cancelable: false,
            default_prevented: false,
        };
        let _ = before_toggle_hook(&before_ev);
        self.before_toggle_log.push(before_ev);

        if let Some(rec) = self.popovers.get_mut(&popover_id) {
            rec.state = PopoverState::Closed;
            rec.invoker = None;
        }
        match mode {
            PopoverMode::Auto => self.auto_stack.retain(|&id| id != popover_id),
            PopoverMode::Hint => self.hint_stack.retain(|&id| id != popover_id),
            PopoverMode::Manual => self.manual_open.retain(|&id| id != popover_id),
        }
        top_layer.request_removal(popover_id, has_exit_transition);
        self.queue_coalesced_toggle_event(popover_id, PopoverState::Open, PopoverState::Closed, None);
        Ok(true)
    }

    fn hide_auto_popovers_until<F>(
        &mut self,
        endpoint: Option<ElementId>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        before_toggle_hook: &mut F,
    ) where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let keep_len = match endpoint {
            Some(ep) => self
                .auto_stack
                .iter()
                .position(|&id| id == ep)
                .map(|idx| idx + 1)
                .unwrap_or(0),
            None => 0,
        };
        let to_close: Vec<ElementId> = self.auto_stack[keep_len..].iter().rev().copied().collect();
        for id in to_close {
            let _ = self.hide_popover_internal(id, has_exit_transition, top_layer, before_toggle_hook);
        }
    }

    fn hide_hint_popovers_until<F>(
        &mut self,
        endpoint: Option<ElementId>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        before_toggle_hook: &mut F,
    ) where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let keep_len = match endpoint {
            Some(ep) => self
                .hint_stack
                .iter()
                .position(|&id| id == ep)
                .map(|idx| idx + 1)
                .unwrap_or(0),
            None => 0,
        };
        let to_close: Vec<ElementId> = self.hint_stack[keep_len..].iter().rev().copied().collect();
        for id in to_close {
            let _ = self.hide_popover_internal(id, has_exit_transition, top_layer, before_toggle_hook);
        }
    }

    /// Toggles a popover (`element.togglePopover(force)`). Returns the new open boolean (`true` if open).
    pub fn toggle_popover<F>(
        &mut self,
        popover_id: ElementId,
        force: Option<bool>,
        source: Option<ElementId>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        focus_mgr: &FocusManager,
        hierarchy: &dyn ElementHierarchy,
        before_toggle_hook: F,
    ) -> Result<bool, TopLayerUiError>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let currently_open = self.is_open(popover_id);
        let want_open = force.unwrap_or(!currently_open);
        if want_open {
            self.show_popover(
                popover_id,
                source,
                top_layer,
                focus_mgr,
                hierarchy,
                before_toggle_hook,
            )?;
            Ok(true)
        } else {
            self.hide_popover(popover_id, has_exit_transition, top_layer, before_toggle_hook)?;
            Ok(false)
        }
    }

    /// Handles activation of an element with `popovertarget` + `popovertargetaction`.
    pub fn invoke_trigger<F>(
        &mut self,
        invoker_id: ElementId,
        target_popover_id: ElementId,
        action: PopoverTriggerAction,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        focus_mgr: &FocusManager,
        hierarchy: &dyn ElementHierarchy,
        before_toggle_hook: F,
    ) -> Result<bool, TopLayerUiError>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let force = match action {
            PopoverTriggerAction::Toggle => None,
            PopoverTriggerAction::Show => Some(true),
            PopoverTriggerAction::Hide => Some(false),
        };
        self.toggle_popover(
            target_popover_id,
            force,
            Some(invoker_id),
            has_exit_transition,
            top_layer,
            focus_mgr,
            hierarchy,
            before_toggle_hook,
        )
    }

    /// Phase 1 of HTML light-dismiss: record the element targeted by `pointerdown`.
    pub fn handle_light_dismiss_pointer_down(&mut self, target: Option<ElementId>) {
        self.pointer_down_target = target;
    }

    /// Phase 2 of HTML light-dismiss (`pointerup`): dismisses all non-ancestor `auto` and
    /// `hint` popovers above the lowest common ancestor of `pointerdown` and `pointerup` targets.
    /// Returns the list of popover IDs that were dismissed.
    pub fn handle_light_dismiss_pointer_up<F>(
        &mut self,
        target: Option<ElementId>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
        mut before_toggle_hook: F,
    ) -> Vec<ElementId>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        let down_target = self.pointer_down_target.take();
        let mut dismissed = Vec::new();

        // Determine common ancestor in `auto_stack`.
        let auto_anc_down =
            down_target.and_then(|t| self.topmost_auto_popover_ancestor(t, None, hierarchy));
        let auto_anc_up =
            target.and_then(|t| self.topmost_auto_popover_ancestor(t, None, hierarchy));
        let auto_keep = match (auto_anc_down, auto_anc_up) {
            (Some(a), Some(b)) => {
                let pa = self.auto_stack.iter().position(|&id| id == a);
                let pb = self.auto_stack.iter().position(|&id| id == b);
                match (pa, pb) {
                    (Some(ia), Some(ib)) => Some(self.auto_stack[ia.min(ib)]),
                    _ => None,
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let auto_keep_len = match auto_keep {
            Some(ep) => self
                .auto_stack
                .iter()
                .position(|&id| id == ep)
                .map(|i| i + 1)
                .unwrap_or(0),
            None => 0,
        };
        let auto_to_close: Vec<ElementId> = self.auto_stack[auto_keep_len..]
            .iter()
            .rev()
            .copied()
            .collect();
        for id in auto_to_close {
            if self
                .hide_popover_internal(id, has_exit_transition, top_layer, &mut before_toggle_hook)
                .unwrap_or(false)
            {
                dismissed.push(id);
            }
        }

        // Determine common ancestor in `hint_stack`.
        let hint_anc_down =
            down_target.and_then(|t| self.topmost_hint_popover_ancestor(t, None, hierarchy));
        let hint_anc_up =
            target.and_then(|t| self.topmost_hint_popover_ancestor(t, None, hierarchy));
        let hint_keep = match (hint_anc_down, hint_anc_up) {
            (Some(a), Some(b)) => {
                let pa = self.hint_stack.iter().position(|&id| id == a);
                let pb = self.hint_stack.iter().position(|&id| id == b);
                match (pa, pb) {
                    (Some(ia), Some(ib)) => Some(self.hint_stack[ia.min(ib)]),
                    _ => None,
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let hint_keep_len = match hint_keep {
            Some(ep) => self
                .hint_stack
                .iter()
                .position(|&id| id == ep)
                .map(|i| i + 1)
                .unwrap_or(0),
            None => 0,
        };
        let hint_to_close: Vec<ElementId> = self.hint_stack[hint_keep_len..]
            .iter()
            .rev()
            .copied()
            .collect();
        for id in hint_to_close {
            if self
                .hide_popover_internal(id, has_exit_transition, top_layer, &mut before_toggle_hook)
                .unwrap_or(false)
            {
                dismissed.push(id);
            }
        }

        dismissed
    }

    /// Convenience single-step click light-dismiss (equivalent to pointerdown + pointerup on `target`).
    pub fn light_dismiss_click<F>(
        &mut self,
        target: Option<ElementId>,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        hierarchy: &dyn ElementHierarchy,
        before_toggle_hook: F,
    ) -> Vec<ElementId>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        self.handle_light_dismiss_pointer_down(target);
        self.handle_light_dismiss_pointer_up(
            target,
            has_exit_transition,
            top_layer,
            hierarchy,
            before_toggle_hook,
        )
    }

    /// Dismisses the topmost `hint` or `auto` popover on `Escape`.
    pub fn handle_escape_key<F>(
        &mut self,
        has_exit_transition: bool,
        top_layer: &mut TopLayerStack,
        mut before_toggle_hook: F,
    ) -> Option<ElementId>
    where
        F: FnMut(&PopoverToggleEvent) -> bool,
    {
        if let Some(&top_hint) = self.hint_stack.last() {
            let _ = self.hide_popover_internal(
                top_hint,
                has_exit_transition,
                top_layer,
                &mut before_toggle_hook,
            );
            return Some(top_hint);
        }
        if let Some(&top_auto) = self.auto_stack.last() {
            let _ = self.hide_popover_internal(
                top_auto,
                has_exit_transition,
                top_layer,
                &mut before_toggle_hook,
            );
            return Some(top_auto);
        }
        None
    }

    /// Queues a `toggle` event with WHATWG HTML coalescing semantics:
    /// if a pending `toggle` event already exists for `popover_id`, keep its original
    /// `old_state` and update `new_state` (and `source`).
    fn queue_coalesced_toggle_event(
        &mut self,
        popover_id: ElementId,
        old_state: PopoverState,
        new_state: PopoverState,
        source: Option<ElementId>,
    ) {
        if let Some(existing) = self.pending_toggle_events.get_mut(&popover_id) {
            existing.new_state = new_state;
            if source.is_some() {
                existing.source = source;
            }
        } else {
            self.pending_toggle_events.insert(
                popover_id,
                PopoverToggleEvent {
                    kind: PopoverEventKind::Toggle,
                    popover_id,
                    old_state,
                    new_state,
                    source,
                    cancelable: false,
                    default_prevented: false,
                },
            );
            self.pending_toggle_order.push_back(popover_id);
        }
    }

    /// Flushes all coalesced pending `toggle` events in FIFO order.
    pub fn flush_toggle_events(&mut self) -> Vec<PopoverToggleEvent> {
        let mut out = Vec::with_capacity(self.pending_toggle_order.len());
        while let Some(id) = self.pending_toggle_order.pop_front() {
            if let Some(ev) = self.pending_toggle_events.remove(&id) {
                out.push(ev);
            }
        }
        out
    }

    /// Drains the synchronous `beforetoggle` event log.
    pub fn drain_before_toggle_events(&mut self) -> Vec<PopoverToggleEvent> {
        std::mem::take(&mut self.before_toggle_log)
    }
}

// ============================================================================
// 3. CSS Anchor Positioning Level 1 (C-31..C-33)
// ============================================================================

/// Validated CSS dashed-ident anchor name (`--my-anchor`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnchorName(String);

impl AnchorName {
    /// Validates and constructs an [`AnchorName`]. Must begin with `"--"` and have length >= 3.
    pub fn parse(input: &str) -> Result<Self, TopLayerUiError> {
        let trimmed = input.trim();
        if !trimmed.starts_with("--") || trimmed.len() < 3 {
            return Err(TopLayerUiError::InvalidAnchorName(trimmed.to_string()));
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err(TopLayerUiError::InvalidAnchorName(trimmed.to_string()));
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Returns the raw dashed-ident string.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AnchorName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Side keyword or percentage inside `anchor(<side>)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    Top,
    Bottom,
    Left,
    Right,
    Center,
    Start,
    End,
    SelfStart,
    SelfEnd,
    Inside,
    Outside,
    /// Percentage along the axis (`0.0` = start/top/left, `100.0` = end/bottom/right).
    Percentage(f32),
}

impl AnchorSide {
    /// Parses an `anchor()` side token (`top`, `bottom`, `left`, `right`, `center`, `%`, etc.).
    pub fn parse(token: &str) -> Result<Self, TopLayerUiError> {
        let lower = token.trim().to_ascii_lowercase();
        if let Some(pct) = lower.strip_suffix('%') {
            let v: f32 = pct
                .parse()
                .map_err(|_| TopLayerUiError::ParseError(format!("invalid anchor %: {token}")))?;
            return Ok(Self::Percentage(v));
        }
        match lower.as_str() {
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "center" => Ok(Self::Center),
            "start" => Ok(Self::Start),
            "end" => Ok(Self::End),
            "self-start" => Ok(Self::SelfStart),
            "self-end" => Ok(Self::SelfEnd),
            "inside" => Ok(Self::Inside),
            "outside" => Ok(Self::Outside),
            _ => Err(TopLayerUiError::ParseError(format!(
                "unknown anchor side '{token}'"
            ))),
        }
    }

    /// Mirrors an anchor side across the specified physical axis for `flip-block`/`flip-inline`.
    pub fn flip_vertical(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Start => Self::End,
            Self::End => Self::Start,
            Self::SelfStart => Self::SelfEnd,
            Self::SelfEnd => Self::SelfStart,
            Self::Percentage(p) => Self::Percentage(100.0 - p),
            other => other,
        }
    }

    /// Mirrors an anchor side across the horizontal axis.
    pub fn flip_horizontal(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Start => Self::End,
            Self::End => Self::Start,
            Self::SelfStart => Self::SelfEnd,
            Self::SelfEnd => Self::SelfStart,
            Self::Percentage(p) => Self::Percentage(100.0 - p),
            other => other,
        }
    }

    /// Swaps block/inline axes (`top <-> left`, `bottom <-> right`) for `flip-start`.
    pub fn flip_start_diagonal(self) -> Self {
        match self {
            Self::Top => Self::Left,
            Self::Left => Self::Top,
            Self::Bottom => Self::Right,
            Self::Right => Self::Bottom,
            other => other,
        }
    }
}

/// Parsed CSS `anchor([<anchor-name>] <anchor-side> [, <fallback>])` function.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorFunction {
    /// Explicit `--anchor-name`, or `None` to use the element's `position-anchor`.
    pub anchor_name: Option<AnchorName>,
    /// Target side or percentage of the anchor box.
    pub side: AnchorSide,
    /// Optional fallback pixel length if the anchor cannot be resolved.
    pub fallback_px: Option<f32>,
}

impl AnchorFunction {
    /// Creates an `AnchorFunction` referencing the default `position-anchor`.
    pub fn new(side: AnchorSide) -> Self {
        Self {
            anchor_name: None,
            side,
            fallback_px: None,
        }
    }

    /// Attaches an explicit `--anchor-name`.
    pub fn with_name(mut self, name: AnchorName) -> Self {
        self.anchor_name = Some(name);
        self
    }

    /// Attaches a fallback pixel value.
    pub fn with_fallback(mut self, px: f32) -> Self {
        self.fallback_px = Some(px);
        self
    }

    /// Parses CSS `anchor(...)` syntax, e.g. `anchor(--btn bottom, 12px)` or `anchor(50%)`.
    pub fn parse(input: &str) -> Result<Self, TopLayerUiError> {
        let trimmed = input.trim();
        let inner = trimmed
            .strip_prefix("anchor(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| {
                TopLayerUiError::ParseError(format!("expected anchor(...) syntax, got '{input}'"))
            })?;
        let comma_parts = split_top_level(inner, ',');
        if comma_parts.is_empty() || comma_parts.len() > 2 {
            return Err(TopLayerUiError::ParseError(format!(
                "invalid anchor() argument count in '{input}'"
            )));
        }
        let main_tokens: Vec<&str> = comma_parts[0].split_whitespace().collect();
        let (anchor_name, side) = match main_tokens.len() {
            1 => (None, AnchorSide::parse(main_tokens[0])?),
            2 => {
                if main_tokens[0].starts_with("--") {
                    (
                        Some(AnchorName::parse(main_tokens[0])?),
                        AnchorSide::parse(main_tokens[1])?,
                    )
                } else if main_tokens[1].starts_with("--") {
                    (
                        Some(AnchorName::parse(main_tokens[1])?),
                        AnchorSide::parse(main_tokens[0])?,
                    )
                } else {
                    return Err(TopLayerUiError::ParseError(format!(
                        "expected dashed-ident anchor name in '{input}'"
                    )));
                }
            }
            _ => {
                return Err(TopLayerUiError::ParseError(format!(
                    "invalid anchor() tokens in '{input}'"
                )));
            }
        };
        let fallback_px = if comma_parts.len() == 2 {
            Some(parse_css_px(comma_parts[1].trim())?)
        } else {
            None
        };
        Ok(Self {
            anchor_name,
            side,
            fallback_px,
        })
    }
}

/// Dimension keyword inside `anchor-size(<dimension>)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorSizeDimension {
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

impl AnchorSizeDimension {
    /// Parses an `anchor-size()` dimension keyword.
    pub fn parse(token: &str) -> Result<Self, TopLayerUiError> {
        match token.trim().to_ascii_lowercase().as_str() {
            "width" => Ok(Self::Width),
            "height" => Ok(Self::Height),
            "block" => Ok(Self::Block),
            "inline" => Ok(Self::Inline),
            "self-block" => Ok(Self::SelfBlock),
            "self-inline" => Ok(Self::SelfInline),
            _ => Err(TopLayerUiError::ParseError(format!(
                "unknown anchor-size dimension '{token}'"
            ))),
        }
    }

    /// Evaluates this dimension against `anchor_rect` under `writing_mode`.
    pub fn resolve(self, anchor_rect: Rect, writing_mode: WritingMode) -> f32 {
        match self {
            Self::Width => anchor_rect.width,
            Self::Height => anchor_rect.height,
            Self::Block | Self::SelfBlock => {
                if writing_mode.is_vertical() {
                    anchor_rect.width
                } else {
                    anchor_rect.height
                }
            }
            Self::Inline | Self::SelfInline => {
                if writing_mode.is_vertical() {
                    anchor_rect.height
                } else {
                    anchor_rect.width
                }
            }
        }
    }
}

/// Parsed CSS `anchor-size([<anchor-name>] [<dimension>] [, <fallback>])` function.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorSizeFunction {
    pub anchor_name: Option<AnchorName>,
    pub dimension: AnchorSizeDimension,
    pub fallback_px: Option<f32>,
}

impl AnchorSizeFunction {
    /// Creates an `AnchorSizeFunction` for the default anchor.
    pub fn new(dimension: AnchorSizeDimension) -> Self {
        Self {
            anchor_name: None,
            dimension,
            fallback_px: None,
        }
    }

    /// Attaches an explicit `--anchor-name`.
    pub fn with_name(mut self, name: AnchorName) -> Self {
        self.anchor_name = Some(name);
        self
    }

    /// Attaches a fallback pixel length.
    pub fn with_fallback(mut self, px: f32) -> Self {
        self.fallback_px = Some(px);
        self
    }

    /// Parses CSS `anchor-size(...)` syntax, e.g. `anchor-size(--btn width, 160px)`.
    pub fn parse(input: &str) -> Result<Self, TopLayerUiError> {
        let trimmed = input.trim();
        let inner = trimmed
            .strip_prefix("anchor-size(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| {
                TopLayerUiError::ParseError(format!(
                    "expected anchor-size(...) syntax, got '{input}'"
                ))
            })?;
        let comma_parts = split_top_level(inner, ',');
        if comma_parts.is_empty() || comma_parts.len() > 2 {
            return Err(TopLayerUiError::ParseError(format!(
                "invalid anchor-size() argument count in '{input}'"
            )));
        }
        let main_tokens: Vec<&str> = comma_parts[0].split_whitespace().collect();
        let (anchor_name, dimension) = match main_tokens.len() {
            1 => (None, AnchorSizeDimension::parse(main_tokens[0])?),
            2 => {
                if main_tokens[0].starts_with("--") {
                    (
                        Some(AnchorName::parse(main_tokens[0])?),
                        AnchorSizeDimension::parse(main_tokens[1])?,
                    )
                } else if main_tokens[1].starts_with("--") {
                    (
                        Some(AnchorName::parse(main_tokens[1])?),
                        AnchorSizeDimension::parse(main_tokens[0])?,
                    )
                } else {
                    return Err(TopLayerUiError::ParseError(format!(
                        "expected dashed-ident anchor name in '{input}'"
                    )));
                }
            }
            _ => {
                return Err(TopLayerUiError::ParseError(format!(
                    "invalid anchor-size() tokens in '{input}'"
                )));
            }
        };
        let fallback_px = if comma_parts.len() == 2 {
            Some(parse_css_px(comma_parts[1].trim())?)
        } else {
            None
        };
        Ok(Self {
            anchor_name,
            dimension,
            fallback_px,
        })
    }
}

/// 1D track selection across the 3-track anchor grid (`[0: before, 1: anchor, 2: after]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GridTrackSpan {
    /// Track 0 only (top / left / start).
    Start,
    /// Track 1 only (center / anchor).
    Center,
    /// Track 2 only (bottom / right / end).
    End,
    /// Tracks 0..=1 (`span-start` / `span-top` / `span-left`).
    SpanStart,
    /// Tracks 1..=2 (`span-end` / `span-bottom` / `span-right`).
    SpanEnd,
    /// Tracks 0..=2 (`span-all`).
    SpanAll,
}

impl GridTrackSpan {
    /// Flips a track span to the opposite side of the anchor (`Start <-> End`, `SpanStart <-> SpanEnd`).
    #[inline]
    pub const fn flip(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::End => Self::Start,
            Self::SpanStart => Self::SpanEnd,
            Self::SpanEnd => Self::SpanStart,
            Self::Center => Self::Center,
            Self::SpanAll => Self::SpanAll,
        }
    }

    /// Resolves `[min, max]` interval along one axis given containing block `[cb_min, cb_max]`
    /// and anchor `[a_min, a_max]`.
    pub fn resolve_interval(self, cb_min: f32, cb_max: f32, a_min: f32, a_max: f32) -> (f32, f32) {
        let a_min_c = a_min.clamp(cb_min, cb_max);
        let a_max_c = a_max.clamp(a_min_c, cb_max);
        match self {
            Self::Start => (cb_min, a_min_c),
            Self::Center => (a_min_c, a_max_c),
            Self::End => (a_max_c, cb_max),
            Self::SpanStart => (cb_min, a_max_c),
            Self::SpanEnd => (a_min_c, cb_max),
            Self::SpanAll => (cb_min, cb_max),
        }
    }

    /// Default self-alignment along this axis per CSS Anchor Positioning Level 1 §3.2:
    /// elements placed in `Start` align toward the anchor (`End` of track 0),
    /// elements placed in `End` align toward the anchor (`Start` of track 2),
    /// `Center` / `SpanAll` center, `SpanStart` aligns to end, `SpanEnd` aligns to start.
    pub const fn default_alignment(self) -> AxisAlignment {
        match self {
            Self::Start | Self::SpanStart => AxisAlignment::End,
            Self::End | Self::SpanEnd => AxisAlignment::Start,
            Self::Center | Self::SpanAll => AxisAlignment::Center,
        }
    }
}

/// Alignment of the positioned element within its resolved `position-area` grid region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AxisAlignment {
    Start,
    Center,
    End,
}

/// CSS `position-area` 3×3 grid specification around an anchor element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PositionArea {
    /// Vertical (Y / block in horizontal-tb) track span.
    pub vertical: GridTrackSpan,
    /// Horizontal (X / inline in horizontal-tb) track span.
    pub horizontal: GridTrackSpan,
}

impl PositionArea {
    /// Creates an explicit `(vertical, horizontal)` 3×3 grid position area.
    #[inline]
    pub const fn new(vertical: GridTrackSpan, horizontal: GridTrackSpan) -> Self {
        Self {
            vertical,
            horizontal,
        }
    }

    /// Convenience preset: `top` (`Start` vertical, `Center` horizontal).
    pub const TOP: Self = Self::new(GridTrackSpan::Start, GridTrackSpan::Center);
    /// Convenience preset: `bottom` (`End` vertical, `Center` horizontal).
    pub const BOTTOM: Self = Self::new(GridTrackSpan::End, GridTrackSpan::Center);
    /// Convenience preset: `left` (`Center` vertical, `Start` horizontal).
    pub const LEFT: Self = Self::new(GridTrackSpan::Center, GridTrackSpan::Start);
    /// Convenience preset: `right` (`Center` vertical, `End` horizontal).
    pub const RIGHT: Self = Self::new(GridTrackSpan::Center, GridTrackSpan::End);
    /// Convenience preset: `center` (`Center`, `Center`).
    pub const CENTER: Self = Self::new(GridTrackSpan::Center, GridTrackSpan::Center);
    /// Convenience preset: `span-all`.
    pub const SPAN_ALL: Self = Self::new(GridTrackSpan::SpanAll, GridTrackSpan::SpanAll);

    /// Parses CSS `position-area` 1-value or 2-value syntax (physical and logical keywords).
    ///
    /// Examples: `"top"`, `"bottom"`, `"top left"`, `"bottom span-right"`, `"left span-top"`,
    /// `"block-end span-inline-end"`, `"center"`, `"span-all"`.
    pub fn parse(input: &str) -> Result<Self, TopLayerUiError> {
        let tokens: Vec<String> = input
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        if tokens.is_empty() || tokens.len() > 2 {
            return Err(TopLayerUiError::ParseError(format!(
                "invalid position-area '{input}'"
            )));
        }

        if tokens.len() == 1 {
            return match tokens[0].as_str() {
                "top" | "block-start" | "y-start" => {
                    Ok(Self::new(GridTrackSpan::Start, GridTrackSpan::Center))
                }
                "bottom" | "block-end" | "y-end" => {
                    Ok(Self::new(GridTrackSpan::End, GridTrackSpan::Center))
                }
                "left" | "inline-start" | "x-start" => {
                    Ok(Self::new(GridTrackSpan::Center, GridTrackSpan::Start))
                }
                "right" | "inline-end" | "x-end" => {
                    Ok(Self::new(GridTrackSpan::Center, GridTrackSpan::End))
                }
                "center" => Ok(Self::CENTER),
                "span-all" => Ok(Self::SPAN_ALL),
                "span-top" | "span-block-start" | "span-y-start" => {
                    Ok(Self::new(GridTrackSpan::SpanStart, GridTrackSpan::Center))
                }
                "span-bottom" | "span-block-end" | "span-y-end" => {
                    Ok(Self::new(GridTrackSpan::SpanEnd, GridTrackSpan::Center))
                }
                "span-left" | "span-inline-start" | "span-x-start" => {
                    Ok(Self::new(GridTrackSpan::Center, GridTrackSpan::SpanStart))
                }
                "span-right" | "span-inline-end" | "span-x-end" => {
                    Ok(Self::new(GridTrackSpan::Center, GridTrackSpan::SpanEnd))
                }
                "start" => Ok(Self::new(GridTrackSpan::Start, GridTrackSpan::Start)),
                "end" => Ok(Self::new(GridTrackSpan::End, GridTrackSpan::End)),
                "span-start" => Ok(Self::new(GridTrackSpan::SpanStart, GridTrackSpan::SpanStart)),
                "span-end" => Ok(Self::new(GridTrackSpan::SpanEnd, GridTrackSpan::SpanEnd)),
                other => Err(TopLayerUiError::ParseError(format!(
                    "unknown position-area token '{other}'"
                ))),
            };
        }

        // Two-token syntax: classify each token as vertical, horizontal, or axis-ambiguous.
        let mut vert: Option<GridTrackSpan> = None;
        let mut horiz: Option<GridTrackSpan> = None;
        let mut ambig: Vec<GridTrackSpan> = Vec::new();

        for tok in &tokens {
            match classify_area_token(tok)? {
                AreaTokenAxis::Vertical(s) => {
                    if vert.is_some() {
                        return Err(TopLayerUiError::ParseError(format!(
                            "duplicate vertical axis in position-area '{input}'"
                        )));
                    }
                    vert = Some(s);
                }
                AreaTokenAxis::Horizontal(s) => {
                    if horiz.is_some() {
                        return Err(TopLayerUiError::ParseError(format!(
                            "duplicate horizontal axis in position-area '{input}'"
                        )));
                    }
                    horiz = Some(s);
                }
                AreaTokenAxis::Ambiguous(s) => ambig.push(s),
            }
        }

        // Fill missing axes from ambiguous tokens (block/vertical first, then inline/horizontal).
        for s in ambig {
            if vert.is_none() {
                vert = Some(s);
            } else if horiz.is_none() {
                horiz = Some(s);
            }
        }

        Ok(Self {
            vertical: vert.unwrap_or(GridTrackSpan::SpanAll),
            horizontal: horiz.unwrap_or(GridTrackSpan::SpanAll),
        })
    }

    /// Flips the block axis (`vertical` in `horizontal-tb`, `horizontal` in vertical writing modes).
    pub fn flip_block(self, writing_mode: WritingMode) -> Self {
        if writing_mode.is_vertical() {
            Self {
                vertical: self.vertical,
                horizontal: self.horizontal.flip(),
            }
        } else {
            Self {
                vertical: self.vertical.flip(),
                horizontal: self.horizontal,
            }
        }
    }

    /// Flips the inline axis (`horizontal` in `horizontal-tb`, `vertical` in vertical writing modes).
    pub fn flip_inline(self, writing_mode: WritingMode) -> Self {
        if writing_mode.is_vertical() {
            Self {
                vertical: self.vertical.flip(),
                horizontal: self.horizontal,
            }
        } else {
            Self {
                vertical: self.vertical,
                horizontal: self.horizontal.flip(),
            }
        }
    }

    /// Swaps vertical and horizontal tracks (`flip-start` diagonal reflection).
    pub const fn flip_start(self) -> Self {
        Self {
            vertical: self.horizontal,
            horizontal: self.vertical,
        }
    }

    /// Resolves the 3×3 grid sub-rectangle inside `containing_block` around `anchor`.
    pub fn resolve_grid_rect(self, anchor: Rect, containing_block: Rect) -> Rect {
        let (x0, x1) = self.horizontal.resolve_interval(
            containing_block.left(),
            containing_block.right(),
            anchor.left(),
            anchor.right(),
        );
        let (y0, y1) = self.vertical.resolve_interval(
            containing_block.top(),
            containing_block.bottom(),
            anchor.top(),
            anchor.bottom(),
        );
        Rect::from_edges(x0, y0, x1, y1)
    }
}

enum AreaTokenAxis {
    Vertical(GridTrackSpan),
    Horizontal(GridTrackSpan),
    Ambiguous(GridTrackSpan),
}

fn classify_area_token(tok: &str) -> Result<AreaTokenAxis, TopLayerUiError> {
    match tok {
        "top" | "block-start" | "y-start" => Ok(AreaTokenAxis::Vertical(GridTrackSpan::Start)),
        "bottom" | "block-end" | "y-end" => Ok(AreaTokenAxis::Vertical(GridTrackSpan::End)),
        "span-top" | "span-block-start" | "span-y-start" => {
            Ok(AreaTokenAxis::Vertical(GridTrackSpan::SpanStart))
        }
        "span-bottom" | "span-block-end" | "span-y-end" => {
            Ok(AreaTokenAxis::Vertical(GridTrackSpan::SpanEnd))
        }
        "left" | "inline-start" | "x-start" => Ok(AreaTokenAxis::Horizontal(GridTrackSpan::Start)),
        "right" | "inline-end" | "x-end" => Ok(AreaTokenAxis::Horizontal(GridTrackSpan::End)),
        "span-left" | "span-inline-start" | "span-x-start" => {
            Ok(AreaTokenAxis::Horizontal(GridTrackSpan::SpanStart))
        }
        "span-right" | "span-inline-end" | "span-x-end" => {
            Ok(AreaTokenAxis::Horizontal(GridTrackSpan::SpanEnd))
        }
        "start" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::Start)),
        "center" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::Center)),
        "end" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::End)),
        "span-start" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::SpanStart)),
        "span-end" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::SpanEnd)),
        "span-all" => Ok(AreaTokenAxis::Ambiguous(GridTrackSpan::SpanAll)),
        _ => Err(TopLayerUiError::ParseError(format!(
            "unknown position-area token '{tok}'"
        ))),
    }
}

/// Fallback tactic listed in CSS `position-try-fallbacks`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PositionTryFallback {
    /// Mirrors placement across the block axis (`flip-block`).
    FlipBlock,
    /// Mirrors placement across the inline axis (`flip-inline`).
    FlipInline,
    /// Reflects placement across the start-to-start diagonal (`flip-start`).
    FlipStart,
    /// Mirrors both block and inline axes simultaneously (`flip-block flip-inline`).
    FlipBlockAndInline,
    /// Applies a named `@position-try --custom { ... }` rule.
    NamedOption(String),
    /// Directly tries an alternate `position-area` grid placement.
    Area(PositionArea),
}

impl PositionTryFallback {
    /// Parses a comma-separated `position-try-fallbacks` CSS property value.
    pub fn parse_list(input: &str) -> Result<Vec<Self>, TopLayerUiError> {
        let trimmed = input.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for item in split_top_level(trimmed, ',') {
            let s = item.trim();
            if s.is_empty() {
                continue;
            }
            let lower = s.to_ascii_lowercase();
            let toks: Vec<&str> = lower.split_whitespace().collect();
            let fb = match toks.as_slice() {
                ["flip-block"] => Self::FlipBlock,
                ["flip-inline"] => Self::FlipInline,
                ["flip-start"] => Self::FlipStart,
                ["flip-block", "flip-inline"] | ["flip-inline", "flip-block"] => {
                    Self::FlipBlockAndInline
                }
                [name] if name.starts_with("--") => Self::NamedOption((*name).to_string()),
                _ => Self::Area(PositionArea::parse(s)?),
            };
            out.push(fb);
        }
        Ok(out)
    }
}

/// CSS `position-try-order` preference when evaluating try-fallbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PositionTryOrder {
    /// Try base first, then fallbacks in author order; pick first that fits.
    #[default]
    Normal,
    /// Prefer the candidate with the largest available width.
    MostWidth,
    /// Prefer the candidate with the largest available height.
    MostHeight,
    /// Prefer the candidate with the largest available block size.
    MostBlockSize,
    /// Prefer the candidate with the largest available inline size.
    MostInlineSize,
}

/// CSS `position-visibility` visibility condition for anchor-positioned elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PositionVisibility {
    /// Always render even if anchor is scrolled off-screen or box overflows.
    #[default]
    Always,
    /// Hide if the referenced anchor does not exist.
    AnchorsValid,
    /// Hide if the referenced anchor is completely clipped/scrolled out of the viewport.
    AnchorsVisible,
    /// Hide if the positioned box still overflows the viewport after all fallbacks.
    NoOverflow,
}

/// Inset value for `top`, `right`, `bottom`, or `left` on an anchor-positioned element.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum InsetValue {
    #[default]
    Auto,
    Length(f32),
    Percentage(f32),
    Anchor(AnchorFunction),
    /// `calc(anchor(...) + offset_px)`.
    CalcAnchor {
        anchor: AnchorFunction,
        offset_px: f32,
    },
}

/// Size value for `width` or `height` on an anchor-positioned element.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SizeValue {
    #[default]
    Auto,
    Length(f32),
    AnchorSize(AnchorSizeFunction),
    /// `calc(anchor-size(...) + offset_px)`.
    CalcAnchorSize {
        func: AnchorSizeFunction,
        offset_px: f32,
    },
}

/// Named `@position-try --name { ... }` override rule.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PositionTryOption {
    pub name: String,
    pub position_area: Option<PositionArea>,
    pub top: Option<InsetValue>,
    pub right: Option<InsetValue>,
    pub bottom: Option<InsetValue>,
    pub left: Option<InsetValue>,
    pub width: Option<SizeValue>,
    pub height: Option<SizeValue>,
    pub margin: Option<EdgeInsets>,
}

/// Full CSS Anchor Positioning specification for one positioned element.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorElementSpec {
    pub element_id: ElementId,
    /// Default anchor name (`position-anchor: --foo`).
    pub position_anchor: Option<AnchorName>,
    /// Optional implicit anchor element (e.g. from a popover's invoker button).
    pub implicit_anchor: Option<ElementId>,
    /// Optional `position-area` 3×3 grid specification.
    pub position_area: Option<PositionArea>,
    /// Physical inset properties.
    pub top: InsetValue,
    pub right: InsetValue,
    pub bottom: InsetValue,
    pub left: InsetValue,
    /// Explicit size constraints.
    pub width: SizeValue,
    pub height: SizeValue,
    /// Intrinsic / content size used when `width` or `height` is `Auto`.
    pub intrinsic_width: f32,
    pub intrinsic_height: f32,
    /// Margin applied outside the positioned border box.
    pub margin: EdgeInsets,
    /// Fallback tactics tried in order on viewport overflow.
    pub try_fallbacks: Vec<PositionTryFallback>,
    /// Candidate ordering preference (`position-try-order`).
    pub try_order: PositionTryOrder,
    /// Visibility gating (`position-visibility`).
    pub visibility: PositionVisibility,
    /// Writing mode for logical axis resolution.
    pub writing_mode: WritingMode,
    /// Inline direction (`ltr` / `rtl`).
    pub direction: InlineDirection,
    /// Optional `anchor-scope` owner element restricting visible anchor names.
    pub scope_root: Option<ElementId>,
}

impl AnchorElementSpec {
    /// Creates a minimal anchor-positioned element spec with intrinsic `(width, height)`.
    pub fn new(element_id: ElementId, intrinsic_width: f32, intrinsic_height: f32) -> Self {
        Self {
            element_id,
            position_anchor: None,
            implicit_anchor: None,
            position_area: None,
            top: InsetValue::Auto,
            right: InsetValue::Auto,
            bottom: InsetValue::Auto,
            left: InsetValue::Auto,
            width: SizeValue::Auto,
            height: SizeValue::Auto,
            intrinsic_width,
            intrinsic_height,
            margin: EdgeInsets::default(),
            try_fallbacks: Vec::new(),
            try_order: PositionTryOrder::Normal,
            visibility: PositionVisibility::Always,
            writing_mode: WritingMode::HorizontalTb,
            direction: InlineDirection::Ltr,
            scope_root: None,
        }
    }
}

/// Entry stored inside [`AnchorRegistry`] for a single anchor element.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorRecord {
    pub element_id: ElementId,
    /// One or more `anchor-name` dashed-idents declared on this element.
    pub names: Vec<AnchorName>,
    /// Anchor border-box rectangle in containing-block / viewport coordinates.
    pub rect: Rect,
    /// Optional scroll-container clip rect for `position-visibility: anchors-visible`.
    pub clip_rect: Option<Rect>,
    /// Tree-order index (higher = later in DOM, wins name collisions per spec).
    pub tree_order: u64,
    /// Optional `anchor-scope` root restricting which elements can see this anchor.
    pub scope_root: Option<ElementId>,
}

/// Registry of anchor elements (`anchor-name`, bounds, scroll offsets, `anchor-scope`).
#[derive(Debug, Clone, Default)]
pub struct AnchorRegistry {
    records: HashMap<ElementId, AnchorRecord>,
    by_name: HashMap<AnchorName, Vec<ElementId>>,
    next_tree_order: u64,
}

impl AnchorRegistry {
    /// Creates an empty anchor registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates an anchor element with one or more `anchor-name`s and its box `rect`.
    pub fn register(
        &mut self,
        element_id: ElementId,
        names: Vec<AnchorName>,
        rect: Rect,
    ) -> &mut AnchorRecord {
        self.unregister(element_id);
        self.next_tree_order += 1;
        for name in &names {
            self.by_name.entry(name.clone()).or_default().push(element_id);
        }
        let rec = AnchorRecord {
            element_id,
            names,
            rect,
            clip_rect: None,
            tree_order: self.next_tree_order,
            scope_root: None,
        };
        self.records.insert(element_id, rec);
        self.records.get_mut(&element_id).expect("just inserted")
    }

    /// Registers an anchor element with a single dashed-ident name string (e.g. `"--trigger"`).
    pub fn register_named(
        &mut self,
        element_id: ElementId,
        name: &str,
        rect: Rect,
    ) -> Result<&mut AnchorRecord, TopLayerUiError> {
        let parsed = AnchorName::parse(name)?;
        Ok(self.register(element_id, vec![parsed], rect))
    }

    /// Registers an anonymous/implicit anchor element (e.g., popover invoker without `anchor-name`).
    pub fn register_implicit(&mut self, element_id: ElementId, rect: Rect) -> &mut AnchorRecord {
        self.register(element_id, Vec::new(), rect)
    }

    /// Updates an anchor's bounding rectangle (e.g., after layout or scroll).
    pub fn update_rect(&mut self, element_id: ElementId, rect: Rect) {
        if let Some(rec) = self.records.get_mut(&element_id) {
            rec.rect = rect;
        }
    }

    /// Sets the scroll/overflow clip rect for `position-visibility: anchors-visible`.
    pub fn set_clip_rect(&mut self, element_id: ElementId, clip: Option<Rect>) {
        if let Some(rec) = self.records.get_mut(&element_id) {
            rec.clip_rect = clip;
        }
    }

    /// Sets an `anchor-scope` root on an anchor record.
    pub fn set_scope_root(&mut self, element_id: ElementId, scope_root: Option<ElementId>) {
        if let Some(rec) = self.records.get_mut(&element_id) {
            rec.scope_root = scope_root;
        }
    }

    /// Removes an anchor element from the registry.
    pub fn unregister(&mut self, element_id: ElementId) {
        if let Some(old) = self.records.remove(&element_id) {
            for name in old.names {
                if let Some(list) = self.by_name.get_mut(&name) {
                    list.retain(|&id| id != element_id);
                    if list.is_empty() {
                        self.by_name.remove(&name);
                    }
                }
            }
        }
    }

    /// Resolves an [`AnchorName`] to the winning [`AnchorRecord`] (last in tree order within scope).
    pub fn resolve_by_name(
        &self,
        name: &AnchorName,
        scope_root: Option<ElementId>,
    ) -> Option<&AnchorRecord> {
        let ids = self.by_name.get(name)?;
        ids.iter()
            .filter_map(|id| self.records.get(id))
            .filter(|rec| rec.scope_root.is_none() || rec.scope_root == scope_root)
            .max_by_key(|rec| rec.tree_order)
    }

    /// Resolves an anchor directly by element ID (for implicit popover/dialog anchors).
    pub fn get(&self, element_id: ElementId) -> Option<&AnchorRecord> {
        self.records.get(&element_id)
    }

    /// Translates all anchors within a scroll container by `(-scroll_dx, -scroll_dy)`.
    pub fn apply_scroll_offset(&mut self, anchor_ids: &[ElementId], scroll_dx: f32, scroll_dy: f32) {
        for id in anchor_ids {
            if let Some(rec) = self.records.get_mut(id) {
                rec.rect = rec.rect.translate(-scroll_dx, -scroll_dy);
            }
        }
    }

    /// Number of registered anchors.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns true if no anchors are registered.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// Solved layout output from [`AnchorPositionSolver::solve`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnchoredRect {
    /// Final resolved border-box rectangle in viewport coordinates.
    pub rect: Rect,
    /// Anchor element that was resolved (if any).
    pub resolved_anchor: Option<ElementId>,
    /// The fallback tactic that was selected (`None` if base placement succeeded).
    pub applied_fallback: Option<PositionTryFallback>,
    /// Zero-based index into `try_fallbacks` if a fallback was applied.
    pub fallback_index: Option<usize>,
    /// True if the final placement still overflows the viewport.
    pub overflows_viewport: bool,
    /// Total overflow pixel distance against the viewport.
    pub overflow_amount: f32,
    /// Whether the element should be rendered under `position-visibility`.
    pub is_visible: bool,
}

/// Solver for CSS Anchor Positioning Level 1 (`anchor()`, `anchor-size()`, `position-area`,
/// `position-try-fallbacks`, `position-try-order`, and `position-visibility`).
#[derive(Debug, Clone, Default)]
pub struct AnchorPositionSolver {
    try_options: HashMap<String, PositionTryOption>,
}

impl AnchorPositionSolver {
    /// Creates a new anchor position solver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a named `@position-try --name { ... }` rule.
    pub fn register_try_option(&mut self, option: PositionTryOption) {
        self.try_options.insert(option.name.clone(), option);
    }

    /// Resolves an [`AnchorFunction`] to a physical pixel coordinate along the given inset side.
    pub fn resolve_anchor_coord(
        &self,
        func: &AnchorFunction,
        inset_side: PhysicalSide,
        spec: &AnchorElementSpec,
        registry: &AnchorRegistry,
    ) -> Option<f32> {
        let anchor_rec = self.lookup_anchor(
            func.anchor_name.as_ref().or(spec.position_anchor.as_ref()),
            spec.implicit_anchor,
            spec.scope_root,
            registry,
        );
        let Some(rec) = anchor_rec else {
            return func.fallback_px;
        };
        let a = rec.rect;
        let coord = match func.side {
            AnchorSide::Top => a.top(),
            AnchorSide::Bottom => a.bottom(),
            AnchorSide::Left => a.left(),
            AnchorSide::Right => a.right(),
            AnchorSide::Center => {
                if inset_side.is_vertical() {
                    a.center_y()
                } else {
                    a.center_x()
                }
            }
            AnchorSide::Start | AnchorSide::SelfStart => {
                if inset_side.is_vertical() {
                    a.top()
                } else if spec.direction == InlineDirection::Rtl {
                    a.right()
                } else {
                    a.left()
                }
            }
            AnchorSide::End | AnchorSide::SelfEnd => {
                if inset_side.is_vertical() {
                    a.bottom()
                } else if spec.direction == InlineDirection::Rtl {
                    a.left()
                } else {
                    a.right()
                }
            }
            AnchorSide::Inside => match inset_side {
                PhysicalSide::Top => a.top(),
                PhysicalSide::Bottom => a.bottom(),
                PhysicalSide::Left => a.left(),
                PhysicalSide::Right => a.right(),
            },
            AnchorSide::Outside => match inset_side {
                PhysicalSide::Top => a.bottom(),
                PhysicalSide::Bottom => a.top(),
                PhysicalSide::Left => a.right(),
                PhysicalSide::Right => a.left(),
            },
            AnchorSide::Percentage(pct) => {
                let frac = pct / 100.0;
                if inset_side.is_vertical() {
                    a.top() + a.height * frac
                } else {
                    a.left() + a.width * frac
                }
            }
        };
        Some(coord)
    }

    /// Resolves an [`AnchorSizeFunction`] to a pixel dimension.
    pub fn resolve_anchor_size(
        &self,
        func: &AnchorSizeFunction,
        spec: &AnchorElementSpec,
        registry: &AnchorRegistry,
    ) -> Option<f32> {
        let anchor_rec = self.lookup_anchor(
            func.anchor_name.as_ref().or(spec.position_anchor.as_ref()),
            spec.implicit_anchor,
            spec.scope_root,
            registry,
        );
        match anchor_rec {
            Some(rec) => Some(func.dimension.resolve(rec.rect, spec.writing_mode)),
            None => func.fallback_px,
        }
    }

    /// Solves the final positioned rectangle for `spec` within `containing_block` and `viewport`,
    /// automatically applying `position-try-fallbacks` and `position-try-order` on overflow!
    pub fn solve(
        &self,
        spec: &AnchorElementSpec,
        containing_block: Rect,
        viewport: Rect,
        registry: &AnchorRegistry,
    ) -> AnchoredRect {
        let primary_anchor = self.lookup_anchor(
            spec.position_anchor.as_ref(),
            spec.implicit_anchor,
            spec.scope_root,
            registry,
        );
        let resolved_anchor_id = primary_anchor.map(|r| r.element_id);

        // Evaluate base placement.
        let base_rect = self.evaluate_spec(spec, containing_block, registry);
        let base_ov = base_rect.overflow_against(viewport);
        let base_fits = !base_ov.any(0.01);

        // Build candidate list: (rect, fallback, fallback_index, available_size_metric).
        let mut chosen_rect = base_rect;
        let mut chosen_fb: Option<PositionTryFallback> = None;
        let mut chosen_idx: Option<usize> = None;
        let mut chosen_ov = base_ov;

        if spec.try_order == PositionTryOrder::Normal {
            if !base_fits {
                for (idx, fb) in spec.try_fallbacks.iter().enumerate() {
                    let transformed = self.apply_fallback(spec, fb);
                    let cand_rect = self.evaluate_spec(&transformed, containing_block, registry);
                    let cand_ov = cand_rect.overflow_against(viewport);
                    if !cand_ov.any(0.01) {
                        chosen_rect = cand_rect;
                        chosen_fb = Some(fb.clone());
                        chosen_idx = Some(idx);
                        chosen_ov = cand_ov;
                        break;
                    }
                    // Track least-overflowing fallback if nothing fits completely.
                    if cand_ov.total() + 0.01 < chosen_ov.total() {
                        chosen_rect = cand_rect;
                        chosen_fb = Some(fb.clone());
                        chosen_idx = Some(idx);
                        chosen_ov = cand_ov;
                    }
                }
            }
        } else {
            // `most-width` / `most-height` / `most-block-size` / `most-inline-size`:
            // evaluate base + all fallbacks, prefer fitting candidates ordered by metric descending.
            struct Cand {
                rect: Rect,
                fb: Option<PositionTryFallback>,
                idx: Option<usize>,
                fits: bool,
                ov: OverflowEdges,
                metric: f32,
            }
            let metric_for = |s: &AnchorElementSpec| -> f32 {
                let avail = self.available_region_size(s, containing_block, registry);
                match spec.try_order {
                    PositionTryOrder::MostWidth => avail.0,
                    PositionTryOrder::MostHeight => avail.1,
                    PositionTryOrder::MostBlockSize => {
                        if spec.writing_mode.is_vertical() {
                            avail.0
                        } else {
                            avail.1
                        }
                    }
                    PositionTryOrder::MostInlineSize => {
                        if spec.writing_mode.is_vertical() {
                            avail.1
                        } else {
                            avail.0
                        }
                    }
                    PositionTryOrder::Normal => 0.0,
                }
            };
            let mut cands = Vec::with_capacity(1 + spec.try_fallbacks.len());
            cands.push(Cand {
                rect: base_rect,
                fb: None,
                idx: None,
                fits: base_fits,
                ov: base_ov,
                metric: metric_for(spec),
            });
            for (idx, fb) in spec.try_fallbacks.iter().enumerate() {
                let transformed = self.apply_fallback(spec, fb);
                let cand_rect = self.evaluate_spec(&transformed, containing_block, registry);
                let cand_ov = cand_rect.overflow_against(viewport);
                cands.push(Cand {
                    rect: cand_rect,
                    fb: Some(fb.clone()),
                    idx: Some(idx),
                    fits: !cand_ov.any(0.01),
                    ov: cand_ov,
                    metric: metric_for(&transformed),
                });
            }
            cands.sort_by(|a, b| {
                b.fits
                    .cmp(&a.fits)
                    .then_with(|| b.metric.partial_cmp(&a.metric).unwrap_or(Ordering::Equal))
                    .then_with(|| {
                        a.ov.total()
                            .partial_cmp(&b.ov.total())
                            .unwrap_or(Ordering::Equal)
                    })
            });
            if let Some(best) = cands.into_iter().next() {
                chosen_rect = best.rect;
                chosen_fb = best.fb;
                chosen_idx = best.idx;
                chosen_ov = best.ov;
            }
        }

        let overflows = chosen_ov.any(0.01);
        let is_visible = match spec.visibility {
            PositionVisibility::Always => true,
            PositionVisibility::AnchorsValid => primary_anchor.is_some(),
            PositionVisibility::AnchorsVisible => primary_anchor.is_some_and(|rec| {
                let clip = rec.clip_rect.unwrap_or(viewport);
                rec.rect.intersects(clip)
            }),
            PositionVisibility::NoOverflow => !overflows,
        };

        AnchoredRect {
            rect: chosen_rect,
            resolved_anchor: resolved_anchor_id,
            applied_fallback: chosen_fb,
            fallback_index: chosen_idx,
            overflows_viewport: overflows,
            overflow_amount: chosen_ov.total(),
            is_visible,
        }
    }

    fn lookup_anchor<'a>(
        &self,
        name: Option<&AnchorName>,
        implicit: Option<ElementId>,
        scope_root: Option<ElementId>,
        registry: &'a AnchorRegistry,
    ) -> Option<&'a AnchorRecord> {
        if let Some(n) = name {
            if let Some(rec) = registry.resolve_by_name(n, scope_root) {
                return Some(rec);
            }
        }
        implicit.and_then(|id| registry.get(id))
    }

    fn available_region_size(
        &self,
        spec: &AnchorElementSpec,
        containing_block: Rect,
        registry: &AnchorRegistry,
    ) -> (f32, f32) {
        if let Some(area) = spec.position_area {
            if let Some(anchor) = self.lookup_anchor(
                spec.position_anchor.as_ref(),
                spec.implicit_anchor,
                spec.scope_root,
                registry,
            ) {
                let grid = area.resolve_grid_rect(anchor.rect, containing_block);
                return (grid.width, grid.height);
            }
        }
        (containing_block.width, containing_block.height)
    }

    fn evaluate_spec(
        &self,
        spec: &AnchorElementSpec,
        containing_block: Rect,
        registry: &AnchorRegistry,
    ) -> Rect {
        // Resolve explicit width / height (including `anchor-size()`).
        let explicit_w = self.resolve_size(&spec.width, spec, registry);
        let explicit_h = self.resolve_size(&spec.height, spec, registry);
        let w = explicit_w.unwrap_or(spec.intrinsic_width);
        let h = explicit_h.unwrap_or(spec.intrinsic_height);

        // Path A: `position-area` 3x3 grid placement.
        if let Some(area) = spec.position_area {
            if let Some(anchor) = self.lookup_anchor(
                spec.position_anchor.as_ref(),
                spec.implicit_anchor,
                spec.scope_root,
                registry,
            ) {
                let region = area.resolve_grid_rect(anchor.rect, containing_block);
                let inner = region.inset(spec.margin);
                let x = match area.horizontal.default_alignment() {
                    AxisAlignment::Start => inner.left(),
                    AxisAlignment::Center => inner.center_x() - w * 0.5,
                    AxisAlignment::End => inner.right() - w,
                };
                let y = match area.vertical.default_alignment() {
                    AxisAlignment::Start => inner.top(),
                    AxisAlignment::Center => inner.center_y() - h * 0.5,
                    AxisAlignment::End => inner.bottom() - h,
                };
                return Rect::new(x, y, w, h);
            }
        }

        // Path B: Physical inset positioning (`top`/`bottom`/`left`/`right` with `anchor()`).
        let top_edge = self.resolve_inset(&spec.top, PhysicalSide::Top, containing_block, spec, registry);
        let bottom_edge =
            self.resolve_inset(&spec.bottom, PhysicalSide::Bottom, containing_block, spec, registry);
        let left_edge =
            self.resolve_inset(&spec.left, PhysicalSide::Left, containing_block, spec, registry);
        let right_edge =
            self.resolve_inset(&spec.right, PhysicalSide::Right, containing_block, spec, registry);

        let (x, final_w) = match (left_edge, right_edge) {
            (Some(l), Some(r)) => {
                if let Some(ew) = explicit_w {
                    (l + spec.margin.left, ew)
                } else {
                    let left = l + spec.margin.left;
                    let right = (r - spec.margin.right).max(left);
                    (left, right - left)
                }
            }
            (Some(l), None) => (l + spec.margin.left, w),
            (None, Some(r)) => (r - spec.margin.right - w, w),
            (None, None) => (containing_block.left() + spec.margin.left, w),
        };

        let (y, final_h) = match (top_edge, bottom_edge) {
            (Some(t), Some(b)) => {
                if let Some(eh) = explicit_h {
                    (t + spec.margin.top, eh)
                } else {
                    let top = t + spec.margin.top;
                    let bottom = (b - spec.margin.bottom).max(top);
                    (top, bottom - top)
                }
            }
            (Some(t), None) => (t + spec.margin.top, h),
            (None, Some(b)) => (b - spec.margin.bottom - h, h),
            (None, None) => (containing_block.top() + spec.margin.top, h),
        };

        Rect::new(x, y, final_w, final_h)
    }

    fn resolve_size(
        &self,
        val: &SizeValue,
        spec: &AnchorElementSpec,
        registry: &AnchorRegistry,
    ) -> Option<f32> {
        match val {
            SizeValue::Auto => None,
            SizeValue::Length(px) => Some(*px),
            SizeValue::AnchorSize(func) => self.resolve_anchor_size(func, spec, registry),
            SizeValue::CalcAnchorSize { func, offset_px } => self
                .resolve_anchor_size(func, spec, registry)
                .map(|v| (v + offset_px).max(0.0)),
        }
    }

    /// Resolves an inset property to a viewport-space edge coordinate:
    /// - For `Top`: returns the top Y coordinate.
    /// - For `Bottom`: returns the bottom Y coordinate (i.e. `cb.bottom - bottom_inset`).
    /// - For `Left`: returns the left X coordinate.
    /// - For `Right`: returns the right X coordinate (i.e. `cb.right - right_inset`).
    fn resolve_inset(
        &self,
        inset: &InsetValue,
        side: PhysicalSide,
        cb: Rect,
        spec: &AnchorElementSpec,
        registry: &AnchorRegistry,
    ) -> Option<f32> {
        match inset {
            InsetValue::Auto => None,
            InsetValue::Length(px) => Some(match side {
                PhysicalSide::Top => cb.top() + px,
                PhysicalSide::Bottom => cb.bottom() - px,
                PhysicalSide::Left => cb.left() + px,
                PhysicalSide::Right => cb.right() - px,
            }),
            InsetValue::Percentage(pct) => {
                let frac = pct / 100.0;
                Some(match side {
                    PhysicalSide::Top => cb.top() + cb.height * frac,
                    PhysicalSide::Bottom => cb.bottom() - cb.height * frac,
                    PhysicalSide::Left => cb.left() + cb.width * frac,
                    PhysicalSide::Right => cb.right() - cb.width * frac,
                })
            }
            InsetValue::Anchor(func) => self.resolve_anchor_coord(func, side, spec, registry),
            InsetValue::CalcAnchor { anchor, offset_px } => {
                let base = self.resolve_anchor_coord(anchor, side, spec, registry)?;
                Some(match side {
                    PhysicalSide::Top | PhysicalSide::Left => base + offset_px,
                    PhysicalSide::Bottom | PhysicalSide::Right => base - offset_px,
                })
            }
        }
    }

    /// Applies a [`PositionTryFallback`] transformation to produce a candidate [`AnchorElementSpec`].
    fn apply_fallback(
        &self,
        spec: &AnchorElementSpec,
        fallback: &PositionTryFallback,
    ) -> AnchorElementSpec {
        let mut out = spec.clone();
        match fallback {
            PositionTryFallback::FlipBlock => {
                if let Some(area) = out.position_area {
                    out.position_area = Some(area.flip_block(out.writing_mode));
                }
                if out.writing_mode.is_vertical() {
                    flip_horizontal_insets(&mut out);
                } else {
                    flip_vertical_insets(&mut out);
                }
            }
            PositionTryFallback::FlipInline => {
                if let Some(area) = out.position_area {
                    out.position_area = Some(area.flip_inline(out.writing_mode));
                }
                if out.writing_mode.is_vertical() {
                    flip_vertical_insets(&mut out);
                } else {
                    flip_horizontal_insets(&mut out);
                }
            }
            PositionTryFallback::FlipBlockAndInline => {
                if let Some(area) = out.position_area {
                    out.position_area = Some(
                        area.flip_block(out.writing_mode)
                            .flip_inline(out.writing_mode),
                    );
                }
                flip_vertical_insets(&mut out);
                flip_horizontal_insets(&mut out);
            }
            PositionTryFallback::FlipStart => {
                if let Some(area) = out.position_area {
                    out.position_area = Some(area.flip_start());
                }
                let old_top = flip_inset_diagonal(&out.top);
                let old_left = flip_inset_diagonal(&out.left);
                let old_bottom = flip_inset_diagonal(&out.bottom);
                let old_right = flip_inset_diagonal(&out.right);
                out.top = old_left;
                out.left = old_top;
                out.bottom = old_right;
                out.right = old_bottom;
                std::mem::swap(&mut out.margin.top, &mut out.margin.left);
                std::mem::swap(&mut out.margin.bottom, &mut out.margin.right);
            }
            PositionTryFallback::Area(area) => {
                out.position_area = Some(*area);
            }
            PositionTryFallback::NamedOption(name) => {
                if let Some(opt) = self.try_options.get(name) {
                    if let Some(area) = opt.position_area {
                        out.position_area = Some(area);
                    }
                    if let Some(ref v) = opt.top {
                        out.top = v.clone();
                    }
                    if let Some(ref v) = opt.right {
                        out.right = v.clone();
                    }
                    if let Some(ref v) = opt.bottom {
                        out.bottom = v.clone();
                    }
                    if let Some(ref v) = opt.left {
                        out.left = v.clone();
                    }
                    if let Some(ref v) = opt.width {
                        out.width = v.clone();
                    }
                    if let Some(ref v) = opt.height {
                        out.height = v.clone();
                    }
                    if let Some(m) = opt.margin {
                        out.margin = m;
                    }
                }
            }
        }
        out
    }
}

fn flip_vertical_insets(spec: &mut AnchorElementSpec) {
    let new_top = flip_inset_vertical(&spec.bottom);
    let new_bottom = flip_inset_vertical(&spec.top);
    spec.top = new_top;
    spec.bottom = new_bottom;
    std::mem::swap(&mut spec.margin.top, &mut spec.margin.bottom);
}

fn flip_horizontal_insets(spec: &mut AnchorElementSpec) {
    let new_left = flip_inset_horizontal(&spec.right);
    let new_right = flip_inset_horizontal(&spec.left);
    spec.left = new_left;
    spec.right = new_right;
    std::mem::swap(&mut spec.margin.left, &mut spec.margin.right);
}

fn flip_inset_vertical(inset: &InsetValue) -> InsetValue {
    match inset {
        InsetValue::Anchor(f) => InsetValue::Anchor(AnchorFunction {
            anchor_name: f.anchor_name.clone(),
            side: f.side.flip_vertical(),
            fallback_px: f.fallback_px,
        }),
        InsetValue::CalcAnchor { anchor, offset_px } => InsetValue::CalcAnchor {
            anchor: AnchorFunction {
                anchor_name: anchor.anchor_name.clone(),
                side: anchor.side.flip_vertical(),
                fallback_px: anchor.fallback_px,
            },
            offset_px: *offset_px,
        },
        other => other.clone(),
    }
}

fn flip_inset_horizontal(inset: &InsetValue) -> InsetValue {
    match inset {
        InsetValue::Anchor(f) => InsetValue::Anchor(AnchorFunction {
            anchor_name: f.anchor_name.clone(),
            side: f.side.flip_horizontal(),
            fallback_px: f.fallback_px,
        }),
        InsetValue::CalcAnchor { anchor, offset_px } => InsetValue::CalcAnchor {
            anchor: AnchorFunction {
                anchor_name: anchor.anchor_name.clone(),
                side: anchor.side.flip_horizontal(),
                fallback_px: anchor.fallback_px,
            },
            offset_px: *offset_px,
        },
        other => other.clone(),
    }
}

fn flip_inset_diagonal(inset: &InsetValue) -> InsetValue {
    match inset {
        InsetValue::Anchor(f) => InsetValue::Anchor(AnchorFunction {
            anchor_name: f.anchor_name.clone(),
            side: f.side.flip_start_diagonal(),
            fallback_px: f.fallback_px,
        }),
        InsetValue::CalcAnchor { anchor, offset_px } => InsetValue::CalcAnchor {
            anchor: AnchorFunction {
                anchor_name: anchor.anchor_name.clone(),
                side: anchor.side.flip_start_diagonal(),
                fallback_px: anchor.fallback_px,
            },
            offset_px: *offset_px,
        },
        other => other.clone(),
    }
}

/// Parses a CSS pixel length (e.g. `"12px"`, `"-4.5px"`, `"0"`).
fn parse_css_px(input: &str) -> Result<f32, TopLayerUiError> {
    let trimmed = input.trim();
    if trimmed == "0" {
        return Ok(0.0);
    }
    let num_str = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed);
    num_str
        .trim()
        .parse::<f32>()
        .map_err(|_| TopLayerUiError::ParseError(format!("invalid CSS length '{input}'")))
}

// ============================================================================
// 4. <details> / <summary> Exclusive Accordion (C-34..C-35)
// ============================================================================

/// Visibility & transition phase of the `::details-content` pseudo-element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetailsContentPhase {
    #[default]
    Hidden,
    Entering,
    Visible,
    Exiting,
}

/// Resolved style of a `<details>::details-content` slot.
#[derive(Debug, Clone, PartialEq)]
pub struct DetailsContentStyle {
    /// Effective `content-visibility` (`"hidden"` or `"visible"`).
    pub content_visibility: &'static str,
    /// Effective block-size in pixels (`Some(0.0)` when collapsed, interpolated when transitioning,
    /// `None` when settled at `auto`).
    pub block_size_px: Option<f32>,
    /// Effective opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Normalized transition progress (`0.0..=1.0`).
    pub progress: f32,
    /// Current phase (`Hidden`, `Entering`, `Visible`, `Exiting`).
    pub phase: DetailsContentPhase,
    /// Disclosure triangle (`summary::marker`) rotation in degrees (`0.0` closed -> `90.0` open).
    pub marker_rotation_deg: f32,
}

/// State of a single HTML `<details>` element managed by [`DetailsAccordionManager`].
#[derive(Debug, Clone, PartialEq)]
pub struct DetailsState {
    pub element_id: ElementId,
    /// Direct child `<summary>` element ID, if present.
    pub summary_id: Option<ElementId>,
    /// Exclusive accordion group name (`<details name="...">`).
    pub name: Option<String>,
    /// Whether the `<details>` `open` attribute is currently set.
    pub open: bool,
    /// Current `::details-content` lifecycle phase.
    pub content_phase: DetailsContentPhase,
    /// Intrinsic expanded block-size of the details content slot (in CSS px).
    pub intrinsic_block_size_px: f32,
    /// Configured `::details-content` transition duration in milliseconds (`0.0` = instant).
    pub transition_duration_ms: f32,
    /// Elapsed transition time in milliseconds.
    pub transition_elapsed_ms: f32,
    /// Whether `transition-behavior: allow-discrete` is active on `content-visibility`.
    pub allow_discrete: bool,
    /// Whether `interpolate-size: allow-keywords` is active (enabling `0px <-> auto` animation).
    pub interpolate_size_keywords: bool,
}

impl DetailsState {
    /// Creates a new `<details>` state with sensible defaults.
    pub fn new(element_id: ElementId, name: Option<String>, open: bool) -> Self {
        Self {
            element_id,
            summary_id: None,
            name: name.filter(|s| !s.is_empty()),
            open,
            content_phase: if open {
                DetailsContentPhase::Visible
            } else {
                DetailsContentPhase::Hidden
            },
            intrinsic_block_size_px: 120.0,
            transition_duration_ms: 0.0,
            transition_elapsed_ms: 0.0,
            allow_discrete: false,
            interpolate_size_keywords: false,
        }
    }

    /// Associates a `<summary>` child element.
    pub fn with_summary(mut self, summary_id: ElementId) -> Self {
        self.summary_id = Some(summary_id);
        self
    }

    /// Configures `::details-content` transition behavior and duration.
    pub fn with_transition(
        mut self,
        duration_ms: f32,
        allow_discrete: bool,
        interpolate_size_keywords: bool,
    ) -> Self {
        self.transition_duration_ms = duration_ms.max(0.0);
        self.allow_discrete = allow_discrete;
        self.interpolate_size_keywords = interpolate_size_keywords;
        self
    }

    /// Sets the intrinsic expanded block size in pixels.
    pub fn with_intrinsic_block_size(mut self, px: f32) -> Self {
        self.intrinsic_block_size_px = px.max(0.0);
        self
    }

    /// Computes the current [`DetailsContentStyle`] for rendering/layout.
    pub fn compute_content_style(&self) -> DetailsContentStyle {
        let p = if self.transition_duration_ms > 0.0 {
            (self.transition_elapsed_ms / self.transition_duration_ms).clamp(0.0, 1.0)
        } else {
            1.0
        };

        match self.content_phase {
            DetailsContentPhase::Hidden => DetailsContentStyle {
                content_visibility: "hidden",
                block_size_px: Some(0.0),
                opacity: 0.0,
                progress: 0.0,
                phase: DetailsContentPhase::Hidden,
                marker_rotation_deg: 0.0,
            },
            DetailsContentPhase::Visible => DetailsContentStyle {
                content_visibility: "visible",
                block_size_px: None,
                opacity: 1.0,
                progress: 1.0,
                phase: DetailsContentPhase::Visible,
                marker_rotation_deg: 90.0,
            },
            DetailsContentPhase::Entering => {
                // Per CSS Transitions 2: `content-visibility: hidden -> visible` flips at 0%!
                let cv = if self.allow_discrete || p >= 0.5 {
                    "visible"
                } else {
                    "hidden"
                };
                let bs = if self.interpolate_size_keywords {
                    Some(self.intrinsic_block_size_px * p)
                } else if p >= 1.0 {
                    None
                } else {
                    Some(self.intrinsic_block_size_px)
                };
                DetailsContentStyle {
                    content_visibility: cv,
                    block_size_px: bs,
                    opacity: p,
                    progress: p,
                    phase: DetailsContentPhase::Entering,
                    marker_rotation_deg: 90.0 * p,
                }
            }
            DetailsContentPhase::Exiting => {
                // Per CSS Transitions 2: `content-visibility: visible -> hidden` with
                // `allow-discrete` stays `"visible"` until progress reaches 100%!
                let cv = if self.allow_discrete {
                    if p >= 1.0 {
                        "hidden"
                    } else {
                        "visible"
                    }
                } else if p >= 0.5 {
                    "hidden"
                } else {
                    "visible"
                };
                let bs = if self.interpolate_size_keywords {
                    Some(self.intrinsic_block_size_px * (1.0 - p))
                } else if p >= 1.0 {
                    Some(0.0)
                } else {
                    Some(self.intrinsic_block_size_px)
                };
                DetailsContentStyle {
                    content_visibility: cv,
                    block_size_px: bs,
                    opacity: 1.0 - p,
                    progress: p,
                    phase: DetailsContentPhase::Exiting,
                    marker_rotation_deg: 90.0 * (1.0 - p),
                }
            }
        }
    }
}

/// Toggle event emitted when a `<details>` element opens or closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailsToggleEvent {
    pub details_id: ElementId,
    pub old_open: bool,
    pub new_open: bool,
    /// True when closed automatically because another `<details>` in the same `name` group opened.
    pub closed_by_group_exclusivity: bool,
}

/// Manages `<details>` / `<summary>` exclusive accordion groups (`name="..."`) and
/// `::details-content` visibility / transition states.
#[derive(Debug, Clone, Default)]
pub struct DetailsAccordionManager {
    items: HashMap<ElementId, DetailsState>,
    /// Index from `<summary>` ElementId to owning `<details>` ElementId.
    summary_to_details: HashMap<ElementId, ElementId>,
    /// Ordered membership list per `name` group.
    groups: BTreeMap<String, Vec<ElementId>>,
    /// Coalesced pending `toggle` events keyed by `<details>` ID.
    pending_events: HashMap<ElementId, DetailsToggleEvent>,
    pending_order: VecDeque<ElementId>,
}

impl DetailsAccordionManager {
    /// Creates an empty accordion manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a `<details>` element. If registered with `open == true` inside a `name` group
    /// that already has an open member, closes the existing open peer (HTML §4.11.1 mutual exclusion).
    pub fn register_details(&mut self, state: DetailsState) {
        let id = state.element_id;
        let name = state.name.clone();
        let is_open = state.open;
        if let Some(summary_id) = state.summary_id {
            self.summary_to_details.insert(summary_id, id);
        }
        self.items.insert(id, state);
        if let Some(ref group_name) = name {
            let list = self.groups.entry(group_name.clone()).or_default();
            if !list.contains(&id) {
                list.push(id);
            }
            if is_open {
                self.close_other_group_members(group_name, id);
            }
        }
    }

    /// Unregisters a `<details>` element and removes it from any group index.
    pub fn unregister_details(&mut self, details_id: ElementId) -> Option<DetailsState> {
        let old = self.items.remove(&details_id)?;
        if let Some(summary_id) = old.summary_id {
            self.summary_to_details.remove(&summary_id);
        }
        if let Some(ref group_name) = old.name {
            if let Some(list) = self.groups.get_mut(group_name) {
                list.retain(|&id| id != details_id);
                if list.is_empty() {
                    self.groups.remove(group_name);
                }
            }
        }
        Some(old)
    }

    /// Updates the `name` attribute of a `<details>` element and enforces mutual exclusion
    /// immediately if the element is currently open.
    pub fn set_name(
        &mut self,
        details_id: ElementId,
        new_name: Option<String>,
    ) -> Result<(), TopLayerUiError> {
        let normalized = new_name.filter(|s| !s.is_empty());
        let (old_name, is_open) = {
            let item = self
                .items
                .get_mut(&details_id)
                .ok_or(TopLayerUiError::NotRegistered(details_id))?;
            let old = item.name.clone();
            item.name = normalized.clone();
            (old, item.open)
        };
        if let Some(ref old_g) = old_name {
            if let Some(list) = self.groups.get_mut(old_g) {
                list.retain(|&id| id != details_id);
                if list.is_empty() {
                    self.groups.remove(old_g);
                }
            }
        }
        if let Some(ref new_g) = normalized {
            let list = self.groups.entry(new_g.clone()).or_default();
            if !list.contains(&details_id) {
                list.push(details_id);
            }
            if is_open {
                self.close_other_group_members(new_g, details_id);
            }
        }
        Ok(())
    }

    /// Sets the `open` state of a `<details>` element.
    /// When opening a grouped `<details name="X">`, closes all other open `<details name="X">`.
    pub fn set_open(&mut self, details_id: ElementId, open: bool) -> Result<bool, TopLayerUiError> {
        let (changed, group_name) = {
            let item = self
                .items
                .get_mut(&details_id)
                .ok_or(TopLayerUiError::NotRegistered(details_id))?;
            if item.open == open {
                return Ok(false);
            }
            let old_open = item.open;
            item.open = open;
            if item.transition_duration_ms > 0.0 {
                item.transition_elapsed_ms = 0.0;
                item.content_phase = if open {
                    DetailsContentPhase::Entering
                } else {
                    DetailsContentPhase::Exiting
                };
            } else {
                item.transition_elapsed_ms = item.transition_duration_ms;
                item.content_phase = if open {
                    DetailsContentPhase::Visible
                } else {
                    DetailsContentPhase::Hidden
                };
            }
            let g = item.name.clone();
            let _ = old_open;
            (true, g)
        };

        if changed {
            self.queue_toggle_event(details_id, !open, open, false);
            if open {
                if let Some(ref g) = group_name {
                    self.close_other_group_members(g, details_id);
                }
            }
        }
        Ok(changed)
    }

    /// Toggles the `open` state of `details_id` and returns the new `open` boolean.
    pub fn toggle(&mut self, details_id: ElementId) -> Result<bool, TopLayerUiError> {
        let cur = self
            .items
            .get(&details_id)
            .ok_or(TopLayerUiError::NotRegistered(details_id))?
            .open;
        self.set_open(details_id, !cur)?;
        Ok(!cur)
    }

    /// Handles a user click on a `<summary>` element, toggling its owning `<details>`.
    pub fn click_summary(&mut self, summary_id: ElementId) -> Result<bool, TopLayerUiError> {
        let details_id = self
            .summary_to_details
            .get(&summary_id)
            .copied()
            .ok_or(TopLayerUiError::NotRegistered(summary_id))?;
        self.toggle(details_id)
    }

    /// Advances all active `::details-content` transitions by `dt_ms` milliseconds.
    pub fn advance_transitions(&mut self, dt_ms: f32) {
        if dt_ms <= 0.0 {
            return;
        }
        for item in self.items.values_mut() {
            match item.content_phase {
                DetailsContentPhase::Entering => {
                    item.transition_elapsed_ms += dt_ms;
                    if item.transition_elapsed_ms >= item.transition_duration_ms {
                        item.transition_elapsed_ms = item.transition_duration_ms;
                        item.content_phase = DetailsContentPhase::Visible;
                    }
                }
                DetailsContentPhase::Exiting => {
                    item.transition_elapsed_ms += dt_ms;
                    if item.transition_elapsed_ms >= item.transition_duration_ms {
                        item.transition_elapsed_ms = item.transition_duration_ms;
                        item.content_phase = DetailsContentPhase::Hidden;
                    }
                }
                DetailsContentPhase::Hidden | DetailsContentPhase::Visible => {}
            }
        }
    }

    /// Returns the state of a registered `<details>` element.
    pub fn get(&self, details_id: ElementId) -> Option<&DetailsState> {
        self.items.get(&details_id)
    }

    /// Returns the computed `::details-content` style for `details_id`.
    pub fn details_content_style(&self, details_id: ElementId) -> Option<DetailsContentStyle> {
        self.items.get(&details_id).map(DetailsState::compute_content_style)
    }

    /// Returns the currently open `<details>` ID in exclusive group `group_name`, if any.
    pub fn open_member_in_group(&self, group_name: &str) -> Option<ElementId> {
        self.groups.get(group_name)?.iter().copied().find(|id| {
            self.items.get(id).is_some_and(|s| s.open)
        })
    }

    /// Returns all `<details>` element IDs belonging to `group_name`.
    pub fn group_members(&self, group_name: &str) -> Vec<ElementId> {
        self.groups.get(group_name).cloned().unwrap_or_default()
    }

    /// Flushes all coalesced pending `toggle` events.
    pub fn flush_toggle_events(&mut self) -> Vec<DetailsToggleEvent> {
        let mut out = Vec::with_capacity(self.pending_order.len());
        while let Some(id) = self.pending_order.pop_front() {
            if let Some(ev) = self.pending_events.remove(&id) {
                out.push(ev);
            }
        }
        out
    }

    fn close_other_group_members(&mut self, group_name: &str, active_id: ElementId) {
        let peers: Vec<ElementId> = self
            .groups
            .get(group_name)
            .map(|list| list.iter().copied().filter(|&id| id != active_id).collect())
            .unwrap_or_default();
        for peer_id in peers {
            let closed = if let Some(peer) = self.items.get_mut(&peer_id) {
                if peer.open {
                    peer.open = false;
                    if peer.transition_duration_ms > 0.0 {
                        peer.transition_elapsed_ms = 0.0;
                        peer.content_phase = DetailsContentPhase::Exiting;
                    } else {
                        peer.transition_elapsed_ms = peer.transition_duration_ms;
                        peer.content_phase = DetailsContentPhase::Hidden;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if closed {
                self.queue_toggle_event(peer_id, true, false, true);
            }
        }
    }

    fn queue_toggle_event(
        &mut self,
        details_id: ElementId,
        old_open: bool,
        new_open: bool,
        closed_by_group_exclusivity: bool,
    ) {
        if let Some(existing) = self.pending_events.get_mut(&details_id) {
            existing.new_open = new_open;
            existing.closed_by_group_exclusivity = closed_by_group_exclusivity;
        } else {
            self.pending_events.insert(
                details_id,
                DetailsToggleEvent {
                    details_id,
                    old_open,
                    new_open,
                    closed_by_group_exclusivity,
                },
            );
            self.pending_order.push_back(details_id);
        }
    }
}

// ============================================================================
// 5A. CSS @starting-style Resolver (C-36)
// ============================================================================

/// Selector specificity tuple `(ids, classes_attrs_pseudos, types)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SelectorSpecificity {
    pub ids: u16,
    pub classes: u16,
    pub types: u16,
}

impl SelectorSpecificity {
    /// Zero specificity (`(0, 0, 0)`).
    pub const ZERO: Self = Self {
        ids: 0,
        classes: 0,
        types: 0,
    };

    /// Creates an explicit specificity tuple.
    #[inline]
    pub const fn new(ids: u16, classes: u16, types: u16) -> Self {
        Self {
            ids,
            classes,
            types,
        }
    }

    /// Adds two specificities component-wise with saturation.
    pub const fn add(self, other: Self) -> Self {
        Self {
            ids: self.ids.saturating_add(other.ids),
            classes: self.classes.saturating_add(other.classes),
            types: self.types.saturating_add(other.types),
        }
    }
}

/// Dynamic UI pseudo-class flags evaluated by the `@starting-style` and `@scope` selector engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PseudoClassState {
    pub open: bool,
    pub modal: bool,
    pub popover_open: bool,
    pub hover: bool,
    pub focus: bool,
    pub focus_visible: bool,
    pub disabled: bool,
    pub checked: bool,
}

/// A single rule declared inside `@starting-style { <selector> { <declarations> } }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartingStyleRule {
    /// Selector string (e.g. `"dialog[open]"`, `".toast:popover-open"`, `"dialog::backdrop"`).
    pub selector: String,
    /// Parsed selector AST for fast matching.
    parsed: ParsedSelectorList,
    /// Author declarations applied as entry starting values.
    pub declarations: StylePropertyMap,
    /// Source order index (later wins at equal specificity).
    pub source_order: usize,
    /// True if this rule targets `::backdrop` pseudo-element of the matched element.
    pub targets_backdrop: bool,
}

impl StartingStyleRule {
    /// Parses a `@starting-style` rule from selector + declaration text.
    pub fn parse(
        selector: &str,
        declarations_css: &str,
        source_order: usize,
    ) -> Result<Self, TopLayerUiError> {
        let trimmed_sel = selector.trim();
        let (base_sel, targets_backdrop) = if let Some(stripped) = trimmed_sel.strip_suffix("::backdrop") {
            (stripped.trim(), true)
        } else {
            (trimmed_sel, false)
        };
        let parsed = ParsedSelectorList::parse(if base_sel.is_empty() { "*" } else { base_sel })?;
        Ok(Self {
            selector: trimmed_sel.to_string(),
            parsed,
            declarations: StylePropertyMap::parse_declarations(declarations_css),
            source_order,
            targets_backdrop,
        })
    }
}

/// Describes an element's style-change context for `@starting-style` eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleChangeContext {
    /// True if the element had no prior rendered box (newly inserted or `display: none -> visible`).
    pub had_no_before_change_style: bool,
    /// True if the element just entered the top layer (`showModal()` / `showPopover()`).
    pub newly_entered_top_layer: bool,
    /// Previous computed style (when `had_no_before_change_style == false`).
    pub previous_style: Option<StylePropertyMap>,
    /// Target after-change computed style.
    pub after_change_style: StylePropertyMap,
    /// Dynamic pseudo-class flags (`:open`, `:modal`, `:popover-open`, etc.).
    pub pseudo_state: PseudoClassState,
    /// True when resolving `::backdrop` instead of the element itself.
    pub for_backdrop: bool,
}

/// Result of resolving `@starting-style` for a style-change event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartingStyleResolution {
    /// True if `@starting-style` rules were consulted and applied.
    pub used_starting_style: bool,
    /// The effective before-change style to feed into transition planning.
    pub before_change_style: StylePropertyMap,
    /// The target after-change style.
    pub after_change_style: StylePropertyMap,
    /// Properties whose values differ between before-change and after-change.
    pub transitioning_properties: Vec<String>,
    /// Indices of `@starting-style` rules that matched.
    pub matched_rule_indices: Vec<usize>,
}

/// Resolves CSS `@starting-style` rules per CSS Transitions Level 2 §3.1.
#[derive(Debug, Clone, Default)]
pub struct StartingStyleResolver {
    rules: Vec<StartingStyleRule>,
}

impl StartingStyleResolver {
    /// Creates an empty `@starting-style` resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a pre-parsed [`StartingStyleRule`].
    pub fn add_rule(&mut self, rule: StartingStyleRule) {
        self.rules.push(rule);
    }

    /// Parses a `@starting-style { sel { decls } ... }` block (or inner rules) and registers them.
    pub fn parse_block(&mut self, css: &str) -> Result<usize, TopLayerUiError> {
        let cleaned = strip_css_comments(css);
        let body = if let Some(idx) = cleaned.find("@starting-style") {
            let after = &cleaned[idx + "@starting-style".len()..];
            extract_braced_body(after)?
        } else {
            cleaned.as_str()
        };
        let mut added = 0usize;
        for (selector, decls) in parse_flat_style_rules(body)? {
            let order = self.rules.len();
            let rule = StartingStyleRule::parse(&selector, &decls, order)?;
            self.rules.push(rule);
            added += 1;
        }
        Ok(added)
    }

    /// Number of registered `@starting-style` rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Returns true if no `@starting-style` rules are registered.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Resolves the effective before-change style for `element_id`.
    ///
    /// Per CSS Transitions Level 2 §3.1:
    /// - If the element already had a rendered box (`!had_no_before_change_style` and
    ///   `!newly_entered_top_layer`), `@starting-style` is NOT used; `previous_style` is returned.
    /// - Otherwise, starts from `after_change_style` and overlays all matching `@starting-style`
    ///   declarations in ascending `(specificity, source_order)` cascade order!
    pub fn resolve(
        &self,
        element_id: ElementId,
        ctx: &StyleChangeContext,
        hierarchy: &dyn ElementHierarchy,
    ) -> StartingStyleResolution {
        let eligible = ctx.had_no_before_change_style
            || ctx.newly_entered_top_layer
            || ctx
                .previous_style
                .as_ref()
                .is_none_or(StylePropertyMap::is_display_none);

        if !eligible {
            let before = ctx
                .previous_style
                .clone()
                .unwrap_or_else(|| ctx.after_change_style.clone());
            let changed = before.diff_keys(&ctx.after_change_style);
            return StartingStyleResolution {
                used_starting_style: false,
                before_change_style: before,
                after_change_style: ctx.after_change_style.clone(),
                transitioning_properties: changed,
                matched_rule_indices: Vec::new(),
            };
        }

        // Collect all matching `@starting-style` rules for this element (and pseudo target).
        let mut matches: Vec<(SelectorSpecificity, usize, &StartingStyleRule)> = Vec::new();
        let eval_ctx = SelectorEvalContext {
            scope_root: None,
            pseudo_state: ctx.pseudo_state,
        };
        for (idx, rule) in self.rules.iter().enumerate() {
            if rule.targets_backdrop != ctx.for_backdrop {
                continue;
            }
            if let Some(spec) = rule.parsed.matching_specificity(element_id, hierarchy, &eval_ctx) {
                matches.push((spec, idx, rule));
            }
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.source_order.cmp(&b.2.source_order)));

        // Base before-change style is `after_change_style` (with previous `display`/`overlay`
        // preserved if transitioning from `display: none` or `overlay: none`).
        let mut before = ctx.after_change_style.clone();
        if let Some(ref prev) = ctx.previous_style {
            if let Some(d) = prev.get("display") {
                before.set("display", d);
            }
            if let Some(o) = prev.get("overlay") {
                before.set("overlay", o);
            }
            if let Some(cv) = prev.get("content-visibility") {
                before.set("content-visibility", cv);
            }
        }

        let mut matched_indices = Vec::with_capacity(matches.len());
        for (_, idx, rule) in matches {
            matched_indices.push(idx);
            before.merge_from(&rule.declarations);
        }

        let changed = before.diff_keys(&ctx.after_change_style);
        StartingStyleResolution {
            used_starting_style: !matched_indices.is_empty(),
            before_change_style: before,
            after_change_style: ctx.after_change_style.clone(),
            transitioning_properties: changed,
            matched_rule_indices: matched_indices,
        }
    }
}

// ============================================================================
// 5B. CSS `transition-behavior: allow-discrete` Planner (C-37)
// ============================================================================

/// CSS `transition-behavior` property value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransitionBehavior {
    /// Discrete properties do NOT start transitions (CSS Transitions Level 1 default).
    #[default]
    Normal,
    /// Discrete properties (`display`, `overlay`, `content-visibility`, etc.) ARE transitioned!
    AllowDiscrete,
}

impl TransitionBehavior {
    /// Parses a `transition-behavior` keyword.
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "allow-discrete" => Some(Self::AllowDiscrete),
            _ => None,
        }
    }
}

/// Classification of how a CSS property animates during a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyAnimationType {
    /// Continuous numeric/color/transform interpolation (`opacity`, `transform`, `width`, ...).
    Continuous,
    /// `display` (`none <-> <visible>`): flips at 0% on entry, 100% on exit!
    DiscreteDisplay,
    /// `overlay` (`none <-> auto`): flips at 0% on entry, 100% on exit (retaining top layer)!
    DiscreteOverlay,
    /// `content-visibility` (`hidden <-> visible`): flips at 0% on entry, 100% on exit!
    DiscreteContentVisibility,
    /// `visibility` (`hidden/collapse <-> visible`): flips at 0% on entry, 100% on exit!
    DiscreteVisibility,
    /// Any other discrete property (`font-style`, `justify-content`, `pointer-events`, ...): 50% flip.
    DiscreteMidpoint,
}

/// Exact normalized progress threshold at which a discrete property flips from `from` to `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscreteFlipTiming {
    /// Smooth continuous interpolation.
    Continuous,
    /// Flips immediately when `p > 0.0` (entry: `display: none -> block`, `overlay: none -> auto`).
    AtEntryZeroPercent,
    /// Holds `from` value until `p >= 1.0` (exit: `display: block -> none`, `overlay: auto -> none`).
    AtExitHundredPercent,
    /// Standard discrete midpoint flip at `p >= 0.5`.
    AtFiftyPercent,
}

/// Easing function for continuous transitions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TransitionEasing {
    Linear,
    #[default]
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
}

impl TransitionEasing {
    /// Evaluates the easing curve at normalized time `t` in `0.0..=1.0`.
    pub fn evaluate(self, t: f32) -> f32 {
        let x = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => x,
            Self::Ease => cubic_bezier_y(x, 0.25, 0.1, 0.25, 1.0),
            Self::EaseIn => cubic_bezier_y(x, 0.42, 0.0, 1.0, 1.0),
            Self::EaseOut => cubic_bezier_y(x, 0.0, 0.0, 0.58, 1.0),
            Self::EaseInOut => cubic_bezier_y(x, 0.42, 0.0, 0.58, 1.0),
            Self::CubicBezier(x1, y1, x2, y2) => cubic_bezier_y(x, x1, y1, x2, y2),
        }
    }

    /// Parses an easing keyword.
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "linear" => Some(Self::Linear),
            "ease" => Some(Self::Ease),
            "ease-in" => Some(Self::EaseIn),
            "ease-out" => Some(Self::EaseOut),
            "ease-in-out" => Some(Self::EaseInOut),
            _ => None,
        }
    }
}

fn cubic_bezier_y(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    // Solve B_x(u) = t using Newton-Raphson + bisection fallback, then evaluate B_y(u).
    let mut u = t;
    for _ in 0..6 {
        let bx = sample_bezier_1d(u, x1, x2) - t;
        let dx = sample_bezier_deriv(u, x1, x2);
        if dx.abs() < 1e-6 {
            break;
        }
        u = (u - bx / dx).clamp(0.0, 1.0);
    }
    sample_bezier_1d(u, y1, y2)
}

#[inline]
fn sample_bezier_1d(u: f32, p1: f32, p2: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

#[inline]
fn sample_bezier_deriv(u: f32, p1: f32, p2: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

/// Authored CSS transition rule for one property (or `"all"`).
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionPropertySpec {
    pub property: String,
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub behavior: TransitionBehavior,
    pub easing: TransitionEasing,
}

impl TransitionPropertySpec {
    /// Creates a new transition spec.
    pub fn new(
        property: impl Into<String>,
        duration_ms: f32,
        behavior: TransitionBehavior,
    ) -> Self {
        Self {
            property: property.into().trim().to_ascii_lowercase(),
            duration_ms: duration_ms.max(0.0),
            delay_ms: 0.0,
            behavior,
            easing: TransitionEasing::Ease,
        }
    }

    /// Sets delay in milliseconds.
    pub fn with_delay(mut self, delay_ms: f32) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    /// Sets easing function.
    pub fn with_easing(mut self, easing: TransitionEasing) -> Self {
        self.easing = easing;
        self
    }
}

/// A concrete scheduled transition produced by [`DiscreteTransitionPlanner`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledTransition {
    pub element_id: ElementId,
    pub property: String,
    pub from_value: String,
    pub to_value: String,
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub easing: TransitionEasing,
    pub animation_type: PropertyAnimationType,
    pub flip_timing: DiscreteFlipTiming,
}

/// Sampled value of a [`ScheduledTransition`] at a specific elapsed time.
#[derive(Debug, Clone, PartialEq)]
pub struct SampledTransitionValue {
    pub property: String,
    pub value: String,
    pub progress: f32,
    pub finished: bool,
    /// True if this transition is `overlay: auto -> none` and is still holding the element in top layer.
    pub retains_top_layer: bool,
}

/// Plans and samples CSS transitions with full `transition-behavior: allow-discrete` support
/// for `display`, `overlay`, `content-visibility`, `visibility`, and general discrete properties.
#[derive(Debug, Clone, Default)]
pub struct DiscreteTransitionPlanner;

impl DiscreteTransitionPlanner {
    /// Creates a new planner instance.
    pub const fn new() -> Self {
        Self
    }

    /// Classifies a CSS property into its continuous vs discrete animation type.
    pub fn classify_property(property: &str) -> PropertyAnimationType {
        match property.trim().to_ascii_lowercase().as_str() {
            "display" => PropertyAnimationType::DiscreteDisplay,
            "overlay" => PropertyAnimationType::DiscreteOverlay,
            "content-visibility" => PropertyAnimationType::DiscreteContentVisibility,
            "visibility" => PropertyAnimationType::DiscreteVisibility,
            "opacity" | "transform" | "translate" | "scale" | "rotate" | "width" | "height"
            | "block-size" | "inline-size" | "top" | "right" | "bottom" | "left" | "margin"
            | "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "padding"
            | "border-radius" | "color" | "background-color" | "border-color" | "filter"
            | "backdrop-filter" | "box-shadow" | "gap" | "font-size" | "line-height" => {
                PropertyAnimationType::Continuous
            }
            _ => PropertyAnimationType::DiscreteMidpoint,
        }
    }

    /// Determines the W3C CSS Transitions 2 flip timing for `(animation_type, from, to)`.
    pub fn compute_flip_timing(
        anim_type: PropertyAnimationType,
        from: &str,
        to: &str,
    ) -> DiscreteFlipTiming {
        let from_l = from.trim().to_ascii_lowercase();
        let to_l = to.trim().to_ascii_lowercase();
        match anim_type {
            PropertyAnimationType::Continuous => DiscreteFlipTiming::Continuous,
            PropertyAnimationType::DiscreteDisplay => {
                if from_l == "none" && to_l != "none" {
                    DiscreteFlipTiming::AtEntryZeroPercent
                } else if from_l != "none" && to_l == "none" {
                    DiscreteFlipTiming::AtExitHundredPercent
                } else {
                    DiscreteFlipTiming::AtFiftyPercent
                }
            }
            PropertyAnimationType::DiscreteOverlay => {
                if from_l == "none" && to_l == "auto" {
                    DiscreteFlipTiming::AtEntryZeroPercent
                } else if from_l == "auto" && to_l == "none" {
                    DiscreteFlipTiming::AtExitHundredPercent
                } else {
                    DiscreteFlipTiming::AtFiftyPercent
                }
            }
            PropertyAnimationType::DiscreteContentVisibility => {
                if from_l == "hidden" && to_l != "hidden" {
                    DiscreteFlipTiming::AtEntryZeroPercent
                } else if from_l != "hidden" && to_l == "hidden" {
                    DiscreteFlipTiming::AtExitHundredPercent
                } else {
                    DiscreteFlipTiming::AtFiftyPercent
                }
            }
            PropertyAnimationType::DiscreteVisibility => {
                if from_l != "visible" && to_l == "visible" {
                    DiscreteFlipTiming::AtEntryZeroPercent
                } else if from_l == "visible" && to_l != "visible" {
                    DiscreteFlipTiming::AtExitHundredPercent
                } else {
                    DiscreteFlipTiming::AtFiftyPercent
                }
            }
            PropertyAnimationType::DiscreteMidpoint => DiscreteFlipTiming::AtFiftyPercent,
        }
    }

    /// Parses a CSS `transition` shorthand list, including `allow-discrete`!
    ///
    /// Example: `"opacity 0.3s ease, display 0.3s allow-discrete, overlay 0.3s allow-discrete"`.
    pub fn parse_transition_shorthand(
        &self,
        css: &str,
    ) -> Result<Vec<TransitionPropertySpec>, TopLayerUiError> {
        let mut specs = Vec::new();
        for item in split_top_level(css, ',') {
            let trimmed = item.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                continue;
            }
            let mut property = "all".to_string();
            let mut duration_ms = 0.0f32;
            let mut delay_ms = 0.0f32;
            let mut saw_duration = false;
            let mut behavior = TransitionBehavior::Normal;
            let mut easing = TransitionEasing::Ease;

            for tok in trimmed.split_whitespace() {
                if let Some(b) = TransitionBehavior::parse(tok) {
                    behavior = b;
                } else if let Some(e) = TransitionEasing::parse(tok) {
                    easing = e;
                } else if let Some(ms) = parse_css_time_ms(tok) {
                    if !saw_duration {
                        duration_ms = ms;
                        saw_duration = true;
                    } else {
                        delay_ms = ms;
                    }
                } else {
                    property = tok.to_ascii_lowercase();
                }
            }
            specs.push(TransitionPropertySpec {
                property,
                duration_ms,
                delay_ms,
                behavior,
                easing,
            });
        }
        Ok(specs)
    }

    /// Plans transitions for all changed properties between `before` and `after` using `specs`.
    pub fn plan(
        &self,
        element_id: ElementId,
        before: &StylePropertyMap,
        after: &StylePropertyMap,
        specs: &[TransitionPropertySpec],
    ) -> Vec<ScheduledTransition> {
        let mut scheduled = Vec::new();
        for prop in before.diff_keys(after) {
            let Some(from_val) = before.get(&prop) else {
                continue;
            };
            let Some(to_val) = after.get(&prop) else {
                continue;
            };
            if from_val.eq_ignore_ascii_case(to_val) {
                continue;
            }
            // Find the last matching spec (exact property name or "all").
            let matched = specs
                .iter()
                .rev()
                .find(|s| s.property == prop || s.property == "all");
            let Some(spec) = matched else {
                continue;
            };
            if spec.duration_ms + spec.delay_ms <= 0.0 {
                continue;
            }
            let anim_type = Self::classify_property(&prop);
            let is_discrete = anim_type != PropertyAnimationType::Continuous;
            // Under `TransitionBehavior::Normal`, discrete properties (except `visibility`) do NOT transition!
            if is_discrete
                && anim_type != PropertyAnimationType::DiscreteVisibility
                && spec.behavior != TransitionBehavior::AllowDiscrete
            {
                continue;
            }
            let flip_timing = Self::compute_flip_timing(anim_type, from_val, to_val);
            scheduled.push(ScheduledTransition {
                element_id,
                property: prop,
                from_value: from_val.to_string(),
                to_value: to_val.to_string(),
                duration_ms: spec.duration_ms,
                delay_ms: spec.delay_ms,
                easing: spec.easing,
                animation_type: anim_type,
                flip_timing,
            });
        }
        scheduled
    }

    /// Samples a [`ScheduledTransition`] at `elapsed_ms`.
    pub fn sample(&self, tr: &ScheduledTransition, elapsed_ms: f32) -> SampledTransitionValue {
        let active_ms = elapsed_ms - tr.delay_ms;
        let raw_p = if tr.duration_ms <= 0.0 {
            if active_ms >= 0.0 {
                1.0
            } else {
                0.0
            }
        } else {
            (active_ms / tr.duration_ms).clamp(0.0, 1.0)
        };
        let finished = active_ms >= tr.duration_ms;

        let value = match tr.flip_timing {
            DiscreteFlipTiming::AtEntryZeroPercent => {
                // Flips to `to_value` as soon as progress > 0.0 (or at start when active_ms >= 0.0).
                if active_ms >= 0.0 {
                    tr.to_value.clone()
                } else {
                    tr.from_value.clone()
                }
            }
            DiscreteFlipTiming::AtExitHundredPercent => {
                // Holds `from_value` throughout 0%..100%, flipping only once finished (`p >= 1.0`)!
                if finished {
                    tr.to_value.clone()
                } else {
                    tr.from_value.clone()
                }
            }
            DiscreteFlipTiming::AtFiftyPercent => {
                let eased = tr.easing.evaluate(raw_p);
                if eased >= 0.5 || finished {
                    tr.to_value.clone()
                } else {
                    tr.from_value.clone()
                }
            }
            DiscreteFlipTiming::Continuous => {
                let eased = tr.easing.evaluate(raw_p);
                interpolate_css_value(&tr.from_value, &tr.to_value, eased)
            }
        };

        let retains_top_layer = tr.animation_type == PropertyAnimationType::DiscreteOverlay
            && tr.flip_timing == DiscreteFlipTiming::AtExitHundredPercent
            && !finished;

        SampledTransitionValue {
            property: tr.property.clone(),
            value,
            progress: raw_p,
            finished,
            retains_top_layer,
        }
    }

    /// Returns true if any active `overlay: auto -> none` transition is still retaining
    /// the element in the CSS top layer at `elapsed_ms`.
    pub fn retains_in_top_layer(&self, transitions: &[ScheduledTransition], elapsed_ms: f32) -> bool {
        transitions
            .iter()
            .any(|tr| self.sample(tr, elapsed_ms).retains_top_layer)
    }
}

fn parse_css_time_ms(token: &str) -> Option<f32> {
    let lower = token.trim().to_ascii_lowercase();
    if let Some(ms) = lower.strip_suffix("ms") {
        ms.parse::<f32>().ok()
    } else if let Some(s) = lower.strip_suffix('s') {
        s.parse::<f32>().ok().map(|v| v * 1000.0)
    } else {
        None
    }
}

fn interpolate_css_value(from: &str, to: &str, t: f32) -> String {
    if t <= 0.0 {
        return from.to_string();
    }
    if t >= 1.0 {
        return to.to_string();
    }
    // Plain float interpolation (e.g. `opacity: 0` -> `1`).
    if let (Ok(a), Ok(b)) = (from.trim().parse::<f32>(), to.trim().parse::<f32>()) {
        let v = a + (b - a) * t;
        return format!("{v:.4}");
    }
    // Pixel length interpolation (e.g. `10px` -> `40px`).
    if let (Some(a_str), Some(b_str)) = (
        from.trim().strip_suffix("px"),
        to.trim().strip_suffix("px"),
    ) {
        if let (Ok(a), Ok(b)) = (a_str.trim().parse::<f32>(), b_str.trim().parse::<f32>()) {
            let v = a + (b - a) * t;
            return format!("{v:.2}px");
        }
    }
    if t < 0.5 {
        from.to_string()
    } else {
        to.to_string()
    }
}

// ============================================================================
// 5C. CSS @scope Engine & Selector Matcher (C-38)
// ============================================================================

/// Context for evaluating parsed selectors (active `:scope` root + UI pseudo-classes).
#[derive(Debug, Clone, Copy, Default)]
pub struct SelectorEvalContext {
    /// Element matched by `:scope` inside a `@scope` block.
    pub scope_root: Option<ElementId>,
    /// Dynamic pseudo-class flags for the subject element.
    pub pseudo_state: PseudoClassState,
}

/// Combinator between compound selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// Attribute matching operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Equals,
    IncludesWord,
    DashPrefix,
    StartsWith,
    EndsWith,
    Contains,
}

/// Single simple selector atom inside a compound selector.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SimpleSelector {
    Universal,
    Type(String),
    Id(String),
    Class(String),
    Attr {
        name: String,
        op: AttrOp,
        value: Option<String>,
        case_insensitive: bool,
    },
    ScopePseudo,
    PseudoClass(String),
    Not(ParsedSelectorList),
    Is(ParsedSelectorList),
    Where(ParsedSelectorList),
}

/// A compound selector (sequence of simple selectors that must all match one element).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompoundSelector {
    parts: Vec<SimpleSelector>,
}

/// A complex selector (sequence of compound selectors joined by combinators).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ComplexSelector {
    /// Stored left-to-right; `combinators.len() + 1 == compounds.len()`.
    compounds: Vec<CompoundSelector>,
    combinators: Vec<Combinator>,
}

/// A comma-separated selector list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSelectorList {
    selectors: Vec<ComplexSelector>,
}

impl ParsedSelectorList {
    fn parse(input: &str) -> Result<Self, TopLayerUiError> {
        let mut selectors = Vec::new();
        for part in split_top_level(input, ',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            selectors.push(parse_complex_selector(trimmed)?);
        }
        if selectors.is_empty() {
            return Err(TopLayerUiError::ParseError(format!(
                "empty selector list '{input}'"
            )));
        }
        Ok(Self { selectors })
    }

    fn matches(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
    ) -> bool {
        self.selectors
            .iter()
            .any(|sel| sel.matches(element_id, hierarchy, ctx))
    }

    fn matching_specificity(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
    ) -> Option<SelectorSpecificity> {
        self.selectors
            .iter()
            .filter(|sel| sel.matches(element_id, hierarchy, ctx))
            .map(ComplexSelector::specificity)
            .max()
    }

    fn max_specificity(&self) -> SelectorSpecificity {
        self.selectors
            .iter()
            .map(ComplexSelector::specificity)
            .max()
            .unwrap_or(SelectorSpecificity::ZERO)
    }
}

impl ComplexSelector {
    fn specificity(&self) -> SelectorSpecificity {
        let mut total = SelectorSpecificity::ZERO;
        for comp in &self.compounds {
            for atom in &comp.parts {
                total = total.add(atom.specificity());
            }
        }
        total
    }

    fn matches(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
    ) -> bool {
        let last_idx = self.compounds.len().saturating_sub(1);
        self.matches_from(last_idx, element_id, hierarchy, ctx, true)
    }

    fn matches_from(
        &self,
        idx: usize,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
        is_subject: bool,
    ) -> bool {
        if !self.compounds[idx].matches(element_id, hierarchy, ctx, is_subject) {
            return false;
        }
        if idx == 0 {
            return true;
        }
        let comb = self.combinators[idx - 1];
        match comb {
            Combinator::Child => hierarchy
                .parent(element_id)
                .is_some_and(|p| self.matches_from(idx - 1, p, hierarchy, ctx, false)),
            Combinator::Descendant => {
                let mut cur = hierarchy.parent(element_id);
                let mut depth = 0usize;
                while let Some(anc) = cur {
                    if depth >= 4096 {
                        break;
                    }
                    if self.matches_from(idx - 1, anc, hierarchy, ctx, false) {
                        return true;
                    }
                    cur = hierarchy.parent(anc);
                    depth += 1;
                }
                false
            }
            Combinator::NextSibling => hierarchy
                .prev_sibling(element_id)
                .is_some_and(|s| self.matches_from(idx - 1, s, hierarchy, ctx, false)),
            Combinator::SubsequentSibling => {
                let mut cur = hierarchy.prev_sibling(element_id);
                let mut steps = 0usize;
                while let Some(sib) = cur {
                    if steps >= 4096 {
                        break;
                    }
                    if self.matches_from(idx - 1, sib, hierarchy, ctx, false) {
                        return true;
                    }
                    cur = hierarchy.prev_sibling(sib);
                    steps += 1;
                }
                false
            }
        }
    }
}

impl CompoundSelector {
    fn matches(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
        is_subject: bool,
    ) -> bool {
        self.parts
            .iter()
            .all(|part| part.matches(element_id, hierarchy, ctx, is_subject))
    }
}

impl SimpleSelector {
    fn specificity(&self) -> SelectorSpecificity {
        match self {
            Self::Universal => SelectorSpecificity::ZERO,
            Self::Type(_) => SelectorSpecificity::new(0, 0, 1),
            Self::Id(_) => SelectorSpecificity::new(1, 0, 0),
            Self::Class(_) | Self::Attr { .. } | Self::ScopePseudo | Self::PseudoClass(_) => {
                SelectorSpecificity::new(0, 1, 0)
            }
            Self::Not(list) | Self::Is(list) => list.max_specificity(),
            Self::Where(_) => SelectorSpecificity::ZERO,
        }
    }

    fn matches(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        ctx: &SelectorEvalContext,
        is_subject: bool,
    ) -> bool {
        match self {
            Self::Universal => true,
            Self::Type(tag) => hierarchy
                .tag_name(element_id)
                .is_some_and(|t| t.eq_ignore_ascii_case(tag)),
            Self::Id(expected) => hierarchy.attr_id(element_id) == Some(expected.as_str()),
            Self::Class(cls) => hierarchy.has_class(element_id, cls),
            Self::Attr {
                name,
                op,
                value,
                case_insensitive,
            } => {
                let Some(actual) = hierarchy.attr(element_id, name) else {
                    return false;
                };
                match op {
                    AttrOp::Exists => true,
                    AttrOp::Equals => value.as_deref().is_some_and(|v| {
                        if *case_insensitive {
                            actual.eq_ignore_ascii_case(v)
                        } else {
                            actual == v
                        }
                    }),
                    AttrOp::IncludesWord => value.as_deref().is_some_and(|v| {
                        !v.is_empty()
                            && actual.split_ascii_whitespace().any(|w| {
                                if *case_insensitive {
                                    w.eq_ignore_ascii_case(v)
                                } else {
                                    w == v
                                }
                            })
                    }),
                    AttrOp::DashPrefix => value.as_deref().is_some_and(|v| {
                        if *case_insensitive {
                            let a = actual.to_ascii_lowercase();
                            let vl = v.to_ascii_lowercase();
                            a == vl || a.starts_with(&format!("{vl}-"))
                        } else {
                            actual == v || actual.starts_with(&format!("{v}-"))
                        }
                    }),
                    AttrOp::StartsWith => value.as_deref().is_some_and(|v| {
                        !v.is_empty()
                            && if *case_insensitive {
                                actual.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase())
                            } else {
                                actual.starts_with(v)
                            }
                    }),
                    AttrOp::EndsWith => value.as_deref().is_some_and(|v| {
                        !v.is_empty()
                            && if *case_insensitive {
                                actual.to_ascii_lowercase().ends_with(&v.to_ascii_lowercase())
                            } else {
                                actual.ends_with(v)
                            }
                    }),
                    AttrOp::Contains => value.as_deref().is_some_and(|v| {
                        !v.is_empty()
                            && if *case_insensitive {
                                actual.to_ascii_lowercase().contains(&v.to_ascii_lowercase())
                            } else {
                                actual.contains(v)
                            }
                    }),
                }
            }
            Self::ScopePseudo => ctx.scope_root == Some(element_id),
            Self::PseudoClass(name) => match name.as_str() {
                "open" => {
                    (is_subject && ctx.pseudo_state.open) || hierarchy.attr(element_id, "open").is_some()
                }
                "modal" => is_subject && ctx.pseudo_state.modal,
                "popover-open" => is_subject && ctx.pseudo_state.popover_open,
                "hover" => is_subject && ctx.pseudo_state.hover,
                "focus" => is_subject && ctx.pseudo_state.focus,
                "focus-visible" => is_subject && ctx.pseudo_state.focus_visible,
                "disabled" => {
                    (is_subject && ctx.pseudo_state.disabled)
                        || hierarchy.attr(element_id, "disabled").is_some()
                }
                "checked" => {
                    (is_subject && ctx.pseudo_state.checked)
                        || hierarchy.attr(element_id, "checked").is_some()
                }
                "first-child" => hierarchy.prev_sibling(element_id).is_none(),
                "root" => hierarchy.parent(element_id).is_none(),
                _ => false,
            },
            Self::Not(list) => !list.matches(element_id, hierarchy, ctx),
            Self::Is(list) | Self::Where(list) => list.matches(element_id, hierarchy, ctx),
        }
    }
}

fn parse_complex_selector(input: &str) -> Result<ComplexSelector, TopLayerUiError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut compounds = Vec::new();
    let mut combinators = Vec::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let (comp, next_i) = parse_compound_selector(input, i)?;
        compounds.push(comp);
        i = next_i;

        // Check for combinator.
        let mut saw_ws = false;
        while i < len && bytes[i].is_ascii_whitespace() {
            saw_ws = true;
            i += 1;
        }
        if i >= len {
            break;
        }
        let comb = match bytes[i] {
            b'>' => {
                i += 1;
                Combinator::Child
            }
            b'+' => {
                i += 1;
                Combinator::NextSibling
            }
            b'~' => {
                i += 1;
                Combinator::SubsequentSibling
            }
            _ if saw_ws => Combinator::Descendant,
            _ => {
                return Err(TopLayerUiError::ParseError(format!(
                    "unexpected character in selector '{input}' at byte {i}"
                )));
            }
        };
        combinators.push(comb);
    }

    if compounds.is_empty() {
        return Err(TopLayerUiError::ParseError(format!(
            "empty complex selector '{input}'"
        )));
    }
    Ok(ComplexSelector {
        compounds,
        combinators,
    })
}

fn parse_compound_selector(
    input: &str,
    mut i: usize,
) -> Result<(CompoundSelector, usize), TopLayerUiError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut parts = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~' | b',') {
            break;
        }
        match b {
            b'*' => {
                parts.push(SimpleSelector::Universal);
                i += 1;
            }
            b'#' => {
                i += 1;
                let (ident, next_i) = read_css_ident(input, i)?;
                parts.push(SimpleSelector::Id(ident));
                i = next_i;
            }
            b'.' => {
                i += 1;
                let (ident, next_i) = read_css_ident(input, i)?;
                parts.push(SimpleSelector::Class(ident));
                i = next_i;
            }
            b'[' => {
                let (attr_sel, next_i) = parse_attr_selector(input, i)?;
                parts.push(attr_sel);
                i = next_i;
            }
            b':' => {
                i += 1;
                if i < len && bytes[i] == b':' {
                    // Pseudo-element suffix inside compound: consume ident.
                    i += 1;
                    let (_pe, next_i) = read_css_ident(input, i)?;
                    i = next_i;
                    continue;
                }
                let (pseudo_name, next_i) = read_css_ident(input, i)?;
                i = next_i;
                let lower = pseudo_name.to_ascii_lowercase();
                if i < len && bytes[i] == b'(' {
                    let (inner, after_paren) = read_balanced_parens(input, i)?;
                    i = after_paren;
                    match lower.as_str() {
                        "not" => parts.push(SimpleSelector::Not(ParsedSelectorList::parse(inner)?)),
                        "is" => parts.push(SimpleSelector::Is(ParsedSelectorList::parse(inner)?)),
                        "where" => {
                            parts.push(SimpleSelector::Where(ParsedSelectorList::parse(inner)?))
                        }
                        _ => parts.push(SimpleSelector::PseudoClass(lower)),
                    }
                } else if lower == "scope" {
                    parts.push(SimpleSelector::ScopePseudo);
                } else {
                    parts.push(SimpleSelector::PseudoClass(lower));
                }
            }
            b'&' => {
                // CSS Nesting `&` inside `@scope` acts like `:scope`.
                parts.push(SimpleSelector::ScopePseudo);
                i += 1;
            }
            _ => {
                let (tag, next_i) = read_css_ident(input, i)?;
                parts.push(SimpleSelector::Type(tag.to_ascii_lowercase()));
                i = next_i;
            }
        }
    }

    if parts.is_empty() {
        return Err(TopLayerUiError::ParseError(format!(
            "expected compound selector in '{input}' at byte {i}"
        )));
    }
    Ok((CompoundSelector { parts }, i))
}

fn read_css_ident(input: &str, start: usize) -> Result<(String, usize), TopLayerUiError> {
    let bytes = input.as_bytes();
    let mut i = start;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_'))
    {
        i += 1;
    }
    if i == start {
        return Err(TopLayerUiError::ParseError(format!(
            "expected CSS identifier in '{input}' at byte {start}"
        )));
    }
    Ok((input[start..i].to_string(), i))
}

fn read_balanced_parens(input: &str, open_idx: usize) -> Result<(&str, usize), TopLayerUiError> {
    let bytes = input.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return Err(TopLayerUiError::ParseError("expected '('".to_string()));
    }
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok((&input[open_idx + 1..i], i + 1));
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    Err(TopLayerUiError::ParseError(format!(
        "unclosed '(' in '{input}'"
    )))
}

fn parse_attr_selector(
    input: &str,
    open_idx: usize,
) -> Result<(SimpleSelector, usize), TopLayerUiError> {
    let rest = &input[open_idx + 1..];
    let close_rel = rest
        .find(']')
        .ok_or_else(|| TopLayerUiError::ParseError(format!("unclosed '[' in '{input}'")))?;
    let inside = rest[..close_rel].trim();
    let next_i = open_idx + 1 + close_rel + 1;

    // Split on operator if present.
    let ops = [
        ("~=", AttrOp::IncludesWord),
        ("|=", AttrOp::DashPrefix),
        ("^=", AttrOp::StartsWith),
        ("$=", AttrOp::EndsWith),
        ("*=", AttrOp::Contains),
        ("=", AttrOp::Equals),
    ];
    for (op_str, op) in ops {
        if let Some(pos) = inside.find(op_str) {
            let name = inside[..pos].trim().to_ascii_lowercase();
            let mut val_part = inside[pos + op_str.len()..].trim();
            let mut case_insensitive = false;
            if let Some(stripped) = val_part.strip_suffix(" i").or_else(|| val_part.strip_suffix(" I"))
            {
                case_insensitive = true;
                val_part = stripped.trim();
            }
            let unquoted = val_part
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| val_part.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(val_part);
            return Ok((
                SimpleSelector::Attr {
                    name,
                    op,
                    value: Some(unquoted.to_string()),
                    case_insensitive,
                },
                next_i,
            ));
        }
    }

    Ok((
        SimpleSelector::Attr {
            name: inside.to_ascii_lowercase(),
            op: AttrOp::Exists,
            value: None,
            case_insensitive: false,
        },
        next_i,
    ))
}

/// A single style rule inside a CSS `@scope` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedStyleRule {
    /// Selector string inside the `@scope` body (e.g. `"p"`, `":scope > h2"`, `".title"`).
    pub selector: String,
    parsed: ParsedSelectorList,
    /// Declarations with per-declaration `!important` flag.
    pub declarations: Vec<(String, String, bool)>,
    /// Global stylesheet source order.
    pub source_order: usize,
}

/// Represents a parsed CSS `@scope (<root>) [to (<limit>)] { ... }` rule (CSS Cascade Level 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeRule {
    /// Optional `<scope-start>` root selector (if `None`, uses `implicit_owner_root`).
    pub root_selector: Option<String>,
    parsed_root: Option<ParsedSelectorList>,
    /// Optional `<scope-end>` limit selector defining the donut-scope exclusion boundary.
    pub limit_selector: Option<String>,
    parsed_limit: Option<ParsedSelectorList>,
    /// Implicit scope root element when `@scope { ... }` has no prelude (parent of `<style>`).
    pub implicit_owner_root: Option<ElementId>,
    /// Rules nested directly inside this `@scope` block.
    pub rules: Vec<ScopedStyleRule>,
    /// Nested child `@scope` blocks (must satisfy BOTH outer and inner scope!).
    pub nested_scopes: Vec<ScopeRule>,
    /// Source order of the `@scope` rule.
    pub source_order: usize,
}

impl ScopeRule {
    /// Parses a `@scope (<root>) [to (<limit>)] { ... }` block.
    pub fn parse(
        root_selector: Option<&str>,
        limit_selector: Option<&str>,
        implicit_owner_root: Option<ElementId>,
        body_css: &str,
        source_order: &mut usize,
    ) -> Result<Self, TopLayerUiError> {
        let parsed_root = match root_selector {
            Some(s) if !s.trim().is_empty() => Some(ParsedSelectorList::parse(s.trim())?),
            _ => None,
        };
        let parsed_limit = match limit_selector {
            Some(s) if !s.trim().is_empty() => Some(ParsedSelectorList::parse(s.trim())?),
            _ => None,
        };

        let mut rules = Vec::new();
        let mut nested_scopes = Vec::new();
        parse_scope_body(
            body_css,
            implicit_owner_root,
            source_order,
            &mut rules,
            &mut nested_scopes,
        )?;

        Ok(Self {
            root_selector: root_selector.map(|s| s.trim().to_string()),
            parsed_root,
            limit_selector: limit_selector.map(|s| s.trim().to_string()),
            parsed_limit,
            implicit_owner_root,
            rules,
            nested_scopes,
            source_order: *source_order,
        })
    }

    /// Evaluates whether `element_id` lies inside this `@scope` donut and returns the
    /// nearest valid `(scope_root, proximity_hops)` pair!
    ///
    /// Per CSS Cascade Level 6 §2.5:
    /// - Walks up from `element_id` (inclusive) to find every ancestor matching `<root>` (or `implicit_owner_root`).
    /// - For each candidate root `R`, checks that NO element `L` on the path from `element_id`
    ///   (inclusive) up to `R` (exclusive — note `:scope` in `<limit>` binds to `R`!) matches `<limit>`.
    /// - Returns the closest valid scope root (smallest hop distance `0, 1, 2, ...`).
    pub fn match_scope_for_element(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        pseudo_state: PseudoClassState,
    ) -> Option<(ElementId, u32)> {
        // Collect ancestor chain `[element_id, parent, grandparent, ...]` with distances `0, 1, 2, ...`.
        let mut chain = Vec::new();
        let mut cur = Some(element_id);
        let mut depth = 0u32;
        while let Some(node) = cur {
            if depth >= 4096 {
                break;
            }
            chain.push((node, depth));
            cur = hierarchy.parent(node);
            depth += 1;
        }

        // Test each candidate scope root from closest (smallest distance) to farthest.
        for (root_idx, &(candidate_root, dist)) in chain.iter().enumerate() {
            let root_matches = if let Some(ref root_sel) = self.parsed_root {
                let root_ctx = SelectorEvalContext {
                    scope_root: None,
                    pseudo_state: if candidate_root == element_id {
                        pseudo_state
                    } else {
                        PseudoClassState::default()
                    },
                };
                root_sel.matches(candidate_root, hierarchy, &root_ctx)
            } else {
                self.implicit_owner_root == Some(candidate_root)
            };

            if !root_matches {
                continue;
            }

            // Check `<limit>` donut hole: no node from `element_id` (idx 0) up to `candidate_root`
            // (exclusive, i.e. `0..root_idx`, or `0..=0` if limit matches root's descendant)
            // may match `parsed_limit`!
            if let Some(ref limit_sel) = self.parsed_limit {
                let limit_ctx = SelectorEvalContext {
                    scope_root: Some(candidate_root),
                    pseudo_state: PseudoClassState::default(),
                };
                let excluded = chain[..root_idx].iter().any(|&(node, _)| {
                    let node_ctx = SelectorEvalContext {
                        scope_root: Some(candidate_root),
                        pseudo_state: if node == element_id {
                            pseudo_state
                        } else {
                            PseudoClassState::default()
                        },
                    };
                    limit_sel.matches(node, hierarchy, &node_ctx)
                });
                let _ = limit_ctx;
                if excluded {
                    // This scope root is blocked by a donut limit; keep checking outer roots.
                    continue;
                }
            }

            return Some((candidate_root, dist));
        }
        None
    }
}

/// Winning declaration produced by [`CssScopeResolver::resolve_properties`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedCascadeWinner {
    pub property: String,
    pub value: String,
    pub important: bool,
    pub specificity: SelectorSpecificity,
    /// Generational hop distance from target element to its winning scope root (`u32::MAX` if unscoped).
    pub scope_proximity: u32,
    pub scope_root: Option<ElementId>,
    pub source_order: usize,
}

/// Evaluates CSS `@scope` rules (donut scopes, nested scopes, `:scope`, and proximity tie-breaking).
#[derive(Debug, Clone, Default)]
pub struct CssScopeResolver {
    scopes: Vec<ScopeRule>,
    unscoped_rules: Vec<ScopedStyleRule>,
    next_source_order: usize,
}

impl CssScopeResolver {
    /// Creates an empty `@scope` resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a pre-built [`ScopeRule`].
    pub fn add_scope_rule(&mut self, rule: ScopeRule) {
        self.scopes.push(rule);
    }

    /// Parses a stylesheet containing `@scope (<root>) [to (<limit>)] { ... }` blocks and
    /// optional regular unscoped rules.
    pub fn parse_stylesheet(
        &mut self,
        css: &str,
        implicit_owner_root: Option<ElementId>,
    ) -> Result<usize, TopLayerUiError> {
        let cleaned = strip_css_comments(css);
        let before_count = self.scopes.len() + self.unscoped_rules.len();
        parse_scope_body(
            &cleaned,
            implicit_owner_root,
            &mut self.next_source_order,
            &mut self.unscoped_rules,
            &mut self.scopes,
        )?;
        Ok((self.scopes.len() + self.unscoped_rules.len()).saturating_sub(before_count))
    }

    /// Returns all top-level [`ScopeRule`]s.
    pub fn scopes(&self) -> &[ScopeRule] {
        &self.scopes
    }

    /// Resolves all winning CSS properties for `element_id` using CSS Cascade Level 6 ordering:
    /// 1. `!important` beats normal declarations.
    /// 2. Higher selector specificity wins.
    /// 3. **Smaller `@scope` proximity distance wins** (when specificity is tied!).
    /// 4. Later source order wins.
    pub fn resolve_properties(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        pseudo_state: PseudoClassState,
    ) -> BTreeMap<String, ScopedCascadeWinner> {
        let mut winners: BTreeMap<String, ScopedCascadeWinner> = BTreeMap::new();

        // 1. Evaluate unscoped rules (proximity = u32::MAX, i.e. infinite / weakest proximity).
        let base_ctx = SelectorEvalContext {
            scope_root: None,
            pseudo_state,
        };
        for rule in &self.unscoped_rules {
            if let Some(spec) = rule.parsed.matching_specificity(element_id, hierarchy, &base_ctx) {
                for (prop, val, important) in &rule.declarations {
                    consider_scoped_candidate(
                        &mut winners,
                        ScopedCascadeWinner {
                            property: prop.clone(),
                            value: val.clone(),
                            important: *important,
                            specificity: spec,
                            scope_proximity: u32::MAX,
                            scope_root: None,
                            source_order: rule.source_order,
                        },
                    );
                }
            }
        }

        // 2. Evaluate all `@scope` blocks (including nested scopes).
        for scope in &self.scopes {
            evaluate_scope_recursive(scope, element_id, hierarchy, pseudo_state, &mut winners);
        }

        winners
    }

    /// Convenience helper returning just the winning property values as a [`StylePropertyMap`].
    pub fn compute_style_map(
        &self,
        element_id: ElementId,
        hierarchy: &dyn ElementHierarchy,
        pseudo_state: PseudoClassState,
    ) -> StylePropertyMap {
        let winners = self.resolve_properties(element_id, hierarchy, pseudo_state);
        let mut map = StylePropertyMap::new();
        for (k, w) in winners {
            map.set(k, w.value);
        }
        map
    }
}

fn evaluate_scope_recursive(
    scope: &ScopeRule,
    element_id: ElementId,
    hierarchy: &dyn ElementHierarchy,
    pseudo_state: PseudoClassState,
    winners: &mut BTreeMap<String, ScopedCascadeWinner>,
) {
    let Some((scope_root, proximity)) =
        scope.match_scope_for_element(element_id, hierarchy, pseudo_state)
    else {
        return;
    };

    let ctx = SelectorEvalContext {
        scope_root: Some(scope_root),
        pseudo_state,
    };

    for rule in &scope.rules {
        if let Some(spec) = rule.parsed.matching_specificity(element_id, hierarchy, &ctx) {
            for (prop, val, important) in &rule.declarations {
                consider_scoped_candidate(
                    winners,
                    ScopedCascadeWinner {
                        property: prop.clone(),
                        value: val.clone(),
                        important: *important,
                        specificity: spec,
                        scope_proximity: proximity,
                        scope_root: Some(scope_root),
                        source_order: rule.source_order,
                    },
                );
            }
        }
    }

    // Nested `@scope` blocks must satisfy BOTH outer (already matched above) and inner scope!
    for nested in &scope.nested_scopes {
        evaluate_scope_recursive(nested, element_id, hierarchy, pseudo_state, winners);
    }
}

fn consider_scoped_candidate(
    winners: &mut BTreeMap<String, ScopedCascadeWinner>,
    cand: ScopedCascadeWinner,
) {
    let replace = match winners.get(&cand.property) {
        None => true,
        Some(existing) => compare_scoped_cascade(&cand, existing) == Ordering::Greater,
    };
    if replace {
        winners.insert(cand.property.clone(), cand);
    }
}

/// Compares two cascade candidates per CSS Cascade Level 6 §6.1:
/// 1. `important` (true > false)
/// 2. `specificity` (higher > lower)
/// 3. `scope_proximity` (**smaller** distance > larger distance!)
/// 4. `source_order` (later > earlier)
fn compare_scoped_cascade(a: &ScopedCascadeWinner, b: &ScopedCascadeWinner) -> Ordering {
    a.important
        .cmp(&b.important)
        .then_with(|| a.specificity.cmp(&b.specificity))
        .then_with(|| b.scope_proximity.cmp(&a.scope_proximity))
        .then_with(|| a.source_order.cmp(&b.source_order))
}

fn parse_scope_body(
    css: &str,
    implicit_owner_root: Option<ElementId>,
    source_order: &mut usize,
    out_rules: &mut Vec<ScopedStyleRule>,
    out_scopes: &mut Vec<ScopeRule>,
) -> Result<(), TopLayerUiError> {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if css[i..].starts_with("@scope") {
            let after_kw = i + "@scope".len();
            let brace_rel = css[after_kw..].find('{').ok_or_else(|| {
                TopLayerUiError::ParseError("missing '{' after @scope prelude".to_string())
            })?;
            let prelude = css[after_kw..after_kw + brace_rel].trim();
            let brace_idx = after_kw + brace_rel;
            let (body, next_i) = read_balanced_braces(css, brace_idx)?;
            let (root_sel, limit_sel) = parse_scope_prelude(prelude)?;
            *source_order += 1;
            let scope_rule = ScopeRule::parse(
                root_sel.as_deref(),
                limit_sel.as_deref(),
                implicit_owner_root,
                body,
                source_order,
            )?;
            out_scopes.push(scope_rule);
            i = next_i;
        } else {
            let brace_rel = match css[i..].find('{') {
                Some(pos) => pos,
                None => break,
            };
            let selector_str = css[i..i + brace_rel].trim();
            let brace_idx = i + brace_rel;
            let (body, next_i) = read_balanced_braces(css, brace_idx)?;
            if !selector_str.is_empty() && !selector_str.starts_with('@') {
                *source_order += 1;
                let parsed = ParsedSelectorList::parse(selector_str)?;
                let declarations = parse_declarations_with_importance(body);
                out_rules.push(ScopedStyleRule {
                    selector: selector_str.to_string(),
                    parsed,
                    declarations,
                    source_order: *source_order,
                });
            }
            i = next_i;
        }
    }
    Ok(())
}

/// Parses `@scope` prelude: `(<root>) to (<limit>)`, `(<root>)`, `to (<limit>)`, or empty.
fn parse_scope_prelude(prelude: &str) -> Result<(Option<String>, Option<String>), TopLayerUiError> {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return Ok((None, None));
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut root_sel: Option<String> = None;
    let mut limit_sel: Option<String> = None;

    if bytes.get(i) == Some(&b'(') {
        let (inner, next_i) = read_balanced_parens(trimmed, i)?;
        root_sel = Some(inner.trim().to_string());
        i = next_i;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() {
        let rest = &trimmed[i..];
        let after_to = rest
            .strip_prefix("to")
            .or_else(|| rest.strip_prefix("TO"))
            .ok_or_else(|| {
                TopLayerUiError::ParseError(format!("expected 'to (...)' in @scope prelude '{prelude}'"))
            })?
            .trim_start();
        if !after_to.starts_with('(') {
            return Err(TopLayerUiError::ParseError(format!(
                "expected '(' after 'to' in @scope prelude '{prelude}'"
            )));
        }
        let (inner, _) = read_balanced_parens(after_to, 0)?;
        limit_sel = Some(inner.trim().to_string());
    }
    Ok((root_sel, limit_sel))
}

fn parse_declarations_with_importance(body: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for decl in split_top_level(body, ';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(colon) = trimmed.find(':') {
            let name = trimmed[..colon].trim().to_ascii_lowercase();
            let raw_val = trimmed[colon + 1..].trim();
            let (val, important) = if let Some(stripped) = raw_val.strip_suffix("!important") {
                (stripped.trim().to_string(), true)
            } else if let Some(stripped) = raw_val.strip_suffix("!IMPORTANT") {
                (stripped.trim().to_string(), true)
            } else {
                (raw_val.to_string(), false)
            };
            if !name.is_empty() && !val.is_empty() {
                out.push((name, val, important));
            }
        }
    }
    out
}

fn strip_css_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = input[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn read_balanced_braces(input: &str, open_idx: usize) -> Result<(&str, usize), TopLayerUiError> {
    let bytes = input.as_bytes();
    if bytes.get(open_idx) != Some(&b'{') {
        return Err(TopLayerUiError::ParseError("expected '{'".to_string()));
    }
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok((&input[open_idx + 1..i], i + 1));
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    Err(TopLayerUiError::ParseError("unclosed '{' in CSS block".to_string()))
}

fn extract_braced_body(input: &str) -> Result<&str, TopLayerUiError> {
    let open_idx = input
        .find('{')
        .ok_or_else(|| TopLayerUiError::ParseError("missing '{' in at-rule".to_string()))?;
    let (body, _) = read_balanced_braces(input, open_idx)?;
    Ok(body)
}

fn parse_flat_style_rules(body: &str) -> Result<Vec<(String, String)>, TopLayerUiError> {
    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let brace_rel = match body[i..].find('{') {
            Some(pos) => pos,
            None => break,
        };
        let sel = body[i..i + brace_rel].trim().to_string();
        let (decls, next_i) = read_balanced_braces(body, i + brace_rel)?;
        if !sel.is_empty() {
            out.push((sel, decls.trim().to_string()));
        }
        i = next_i;
    }
    Ok(out)
}

// ============================================================================
// 6. Unified TopLayerUiEngine Coordinator
// ============================================================================

/// Active transition set tracked per element by [`TopLayerUiEngine`].
#[derive(Debug, Clone)]
pub struct ActiveElementTransitions {
    pub element_id: ElementId,
    pub elapsed_ms: f32,
    pub transitions: Vec<ScheduledTransition>,
}

/// Unified coordinator integrating Top-Layer `<dialog>`, HTML `popover`, CSS Anchor Positioning,
/// `<details>` Exclusive Accordions, `@starting-style`, `allow-discrete`, and `@scope`.
#[derive(Debug, Clone, Default)]
pub struct TopLayerUiEngine {
    pub top_layer: TopLayerStack,
    pub inert: InertSubtreeTracker,
    pub focus: FocusManager,
    pub dialogs: DialogController,
    pub popovers: PopoverController,
    pub anchors: AnchorRegistry,
    pub anchor_solver: AnchorPositionSolver,
    pub details: DetailsAccordionManager,
    pub starting_styles: StartingStyleResolver,
    pub transition_planner: DiscreteTransitionPlanner,
    pub scope_resolver: CssScopeResolver,
    active_transitions: HashMap<ElementId, ActiveElementTransitions>,
}

impl TopLayerUiEngine {
    /// Creates a new unified top-layer UI engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a modal `<dialog>` and automatically computes its `@starting-style` entry
    /// transitions (`display`/`overlay` + continuous properties).
    pub fn open_modal_dialog_with_transitions(
        &mut self,
        dialog_id: ElementId,
        after_style: StylePropertyMap,
        transition_specs: &[TransitionPropertySpec],
        hierarchy: &dyn ElementHierarchy,
        focusable_descendants: &[ElementId],
    ) -> Result<Vec<ScheduledTransition>, TopLayerUiError> {
        self.dialogs.show_modal(
            dialog_id,
            &mut self.top_layer,
            &self.inert,
            &mut self.focus,
            hierarchy,
            focusable_descendants,
        )?;
        let ctx = StyleChangeContext {
            had_no_before_change_style: true,
            newly_entered_top_layer: true,
            previous_style: Some(
                StylePropertyMap::new()
                    .with("display", "none")
                    .with("overlay", "none"),
            ),
            after_change_style: after_style,
            pseudo_state: PseudoClassState {
                open: true,
                modal: true,
                ..PseudoClassState::default()
            },
            for_backdrop: false,
        };
        let resolved = self.starting_styles.resolve(dialog_id, &ctx, hierarchy);
        let scheduled = self.transition_planner.plan(
            dialog_id,
            &resolved.before_change_style,
            &resolved.after_change_style,
            transition_specs,
        );
        if !scheduled.is_empty() {
            self.active_transitions.insert(
                dialog_id,
                ActiveElementTransitions {
                    element_id: dialog_id,
                    elapsed_ms: 0.0,
                    transitions: scheduled.clone(),
                },
            );
        }
        Ok(scheduled)
    }

    /// Closes a modal `<dialog>` with optional `overlay: auto` + `allow-discrete` exit transitions,
    /// retaining it in the top layer until [`Self::tick`] completes the exit animation!
    pub fn close_modal_dialog_with_transitions(
        &mut self,
        dialog_id: ElementId,
        return_value: Option<&str>,
        before_style: &StylePropertyMap,
        after_style: &StylePropertyMap,
        transition_specs: &[TransitionPropertySpec],
        hierarchy: &dyn ElementHierarchy,
    ) -> Result<Vec<ScheduledTransition>, TopLayerUiError> {
        let scheduled =
            self.transition_planner
                .plan(dialog_id, before_style, after_style, transition_specs);
        let retains = self
            .transition_planner
            .retains_in_top_layer(&scheduled, 0.0);
        self.dialogs.close(
            dialog_id,
            return_value,
            retains,
            &mut self.top_layer,
            &self.inert,
            &mut self.focus,
            hierarchy,
        )?;
        if !scheduled.is_empty() {
            self.active_transitions.insert(
                dialog_id,
                ActiveElementTransitions {
                    element_id: dialog_id,
                    elapsed_ms: 0.0,
                    transitions: scheduled.clone(),
                },
            );
        }
        Ok(scheduled)
    }

    /// Advances all active transitions and `<details>` accordion animations by `dt_ms` milliseconds,
    /// finalizing any deferred `overlay: auto` top-layer removals whose exit transitions completed.
    pub fn tick(&mut self, dt_ms: f32) -> Vec<ElementId> {
        self.details.advance_transitions(dt_ms);
        let mut finalized_top_layer = Vec::new();
        let mut completed_ids = Vec::new();

        for (id, active) in &mut self.active_transitions {
            active.elapsed_ms += dt_ms;
            let all_done = active
                .transitions
                .iter()
                .all(|tr| self.transition_planner.sample(tr, active.elapsed_ms).finished);
            let still_retains = self
                .transition_planner
                .retains_in_top_layer(&active.transitions, active.elapsed_ms);
            if !still_retains && self.top_layer.finalize_removal(*id).is_some() {
                finalized_top_layer.push(*id);
            }
            if all_done {
                completed_ids.push(*id);
            }
        }
        for id in completed_ids {
            self.active_transitions.remove(&id);
        }
        finalized_top_layer
    }

    /// Returns sampled transition values for `element_id` at its current elapsed time.
    pub fn sample_active_transitions(&self, element_id: ElementId) -> Vec<SampledTransitionValue> {
        let Some(active) = self.active_transitions.get(&element_id) else {
            return Vec::new();
        };
        active
            .transitions
            .iter()
            .map(|tr| self.transition_planner.sample(tr, active.elapsed_ms))
            .collect()
    }
}
