//! Incremental style invalidation, ancestor bloom filtering, dirty-subtree restyle
//! scheduling, style-diff classification, and sibling style-sharing cache (`L-14`, `L-15`).
//!
//! This module implements a production incremental restyle pipeline modeled after Blink's
//! `RuleFeatureSet` / `InvalidationSet` architecture and Servo/Stylo's ancestor bloom
//! filter and style-sharing cache:
//!
//! - **Rule-derived Invalidation Sets** ([`InvalidationSet`], [`InvalidationSetMap`],
//!   [`InvalidationRuleCollector`]): statically analyzes parsed CSS stylesheets to build
//!   class, ID, attribute, tag, and pseudo-class invalidation sets separating
//!   self-invalidation, descendant invalidation, and bounded/unbounded sibling invalidation.
//! - **Counting Ancestor Bloom Filter** ([`AncestorBloomFilter`], [`BloomFilter64`],
//!   [`SelectorBloomKey`]): provides `O(1)` push/pop during tree traversal and `O(1)` fast
//!   rejection of descendant/child selectors.
//! - **Style Diff Engine** ([`StyleDiff`], [`StyleDiffFlags`], [`compute_style_diff`]):
//!   classifies style mutations into `None`, `CompositorOnly`, `RepaintOnly`,
//!   `RelayoutRequired`, or `ReattachRequired` so opacity/transform animations skip layout
//!   and main-thread repaint.
//! - **Style-Sharing Candidate Cache** ([`StyleSharingCache`]): sound LRU cache matching
//!   tag, namespace, classes, attributes, pseudo-state, and parent style pointer so repeated
//!   siblings in lists and tables reuse `Arc<ComputedValues>` in `O(1)`.
//! - **Dirty-Subtree Restyle Scheduler** ([`StyleInvalidationEngine`], [`RestyleDirtyBits`],
//!   [`NodeDirtyState`], [`RestylePlan`], [`IncrementalStyleStats`]): propagates minimal
//!   dirty bits, builds minimal visit plans, prunes clean subtrees, and reports telemetry.

#![forbid(unsafe_code)]

use crate::compute::StyleTree;
use crate::effects::{
    parse_clip_path, parse_filter, parse_origin, parse_rotate_prop, parse_scale_prop,
    parse_transform, parse_translate_prop,
};
use crate::matcher::matches_selector;
use crate::properties::{apply_css_wide_keyword, inherit_from_parent};
use crate::user_agent::user_agent_stylesheet;
use crate::values::{
    AlignSelf, BorderStyle, BoxShadowLayer, ClearMode, ComputedValues, Direction,
    Display, FloatMode, GridTrack, Length, MixBlendMode, ObjectFit, Overflow, OverflowWrap,
    Position, TextAlign, TextOverflow, TextTransform, Transform2d, VerticalAlign, WhiteSpace,
    WordBreak, BORDER_MEDIUM_PX,
};
use nirvana_core::color::Rgba;
use nirvana_css::ast::{
    AttrOp, Combinator, Declaration, GridTrackDef, PropertyValue, RelativeSelector, RuleSet,
    Selector, SimpleSelector, Specificity, StyleSheet,
};
use nirvana_css::parser::parse_inline_declarations;
use nirvana_dom::node::{Namespace, NodeData, NodeId};
use nirvana_dom::{DomTree, ElementState, NodeType};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// Maximum length of an attribute value hashed into the ancestor bloom filter.
const BLOOM_ATTR_VALUE_MAX: usize = 64;

/// Default root font-size in CSS pixels.
const DEFAULT_ROOT_FONT_SIZE_PX: f32 = 16.0;

/// Default viewport width in CSS pixels.
const DEFAULT_VIEWPORT_W: f32 = 1280.0;

/// Default viewport height in CSS pixels.
const DEFAULT_VIEWPORT_H: f32 = 720.0;

/// Default LRU capacity for [`StyleSharingCache`].
const DEFAULT_SHARING_CACHE_CAPACITY: usize = 128;

// ============================================================================
// Section 1: Pseudo-Class Bitflags, Feature Keys, and DOM Mutation Events
// ============================================================================

/// Bitset of dynamic and form-control CSS pseudo-classes tracked for invalidation
/// and style-sharing equivalence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PseudoStateFlags(u32);

impl PseudoStateFlags {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const FOCUS: Self = Self(1 << 1);
    pub const ACTIVE: Self = Self(1 << 2);
    pub const CHECKED: Self = Self(1 << 3);
    pub const DISABLED: Self = Self(1 << 4);
    pub const FOCUS_WITHIN: Self = Self(1 << 5);
    pub const FOCUS_VISIBLE: Self = Self(1 << 6);
    pub const TARGET: Self = Self(1 << 7);
    pub const ENABLED: Self = Self(1 << 8);
    pub const INDETERMINATE: Self = Self(1 << 9);
    pub const READ_ONLY: Self = Self(1 << 10);
    pub const READ_WRITE: Self = Self(1 << 11);
    pub const REQUIRED: Self = Self(1 << 12);
    pub const OPTIONAL: Self = Self(1 << 13);
    pub const VALID: Self = Self(1 << 14);
    pub const INVALID: Self = Self(1 << 15);
    pub const EMPTY: Self = Self(1 << 16);
    pub const VISITED: Self = Self(1 << 17);
    pub const LINK: Self = Self(1 << 18);
    pub const ANY_LINK: Self = Self(1 << 19);
    pub const DEFINED: Self = Self(1 << 20);
    pub const OPEN: Self = Self(1 << 21);
    pub const POPOVER_OPEN: Self = Self(1 << 22);
    pub const PLACEHOLDER_SHOWN: Self = Self(1 << 23);
    pub const MODAL: Self = Self(1 << 24);
    pub const FULLSCREEN: Self = Self(1 << 25);

    /// All tracked pseudo-state bits combined.
    pub const ALL: Self = Self((1 << 26) - 1);

    /// Creates an empty pseudo-state bitset.
    #[inline]
    pub const fn empty() -> Self {
        Self::NONE
    }

    /// Returns the raw underlying bitmask.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Constructs a bitset from raw bits, masking out unknown bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// True when no pseudo-class bits are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// True when all bits in `other` are present in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when any bit in `other` is present in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Inserts all bits from `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Removes all bits in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Returns the union of two pseudo-state sets.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of two pseudo-state sets.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns bits in `self` that are not in `other`.
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns bits that differ between `self` and `other`.
    #[inline]
    pub const fn symmetric_difference(self, other: Self) -> Self {
        Self(self.0 ^ other.0)
    }

    /// Number of active pseudo-class bits.
    #[inline]
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// Parses a CSS pseudo-class name (with or without leading `:`) into a single flag.
    pub fn from_pseudo_name(name: &str) -> Option<Self> {
        let trimmed = name.trim().trim_start_matches(':').to_ascii_lowercase();
        match trimmed.as_str() {
            "hover" => Some(Self::HOVER),
            "focus" => Some(Self::FOCUS),
            "active" => Some(Self::ACTIVE),
            "checked" => Some(Self::CHECKED),
            "disabled" => Some(Self::DISABLED),
            "focus-within" => Some(Self::FOCUS_WITHIN),
            "focus-visible" => Some(Self::FOCUS_VISIBLE),
            "target" => Some(Self::TARGET),
            "enabled" => Some(Self::ENABLED),
            "indeterminate" => Some(Self::INDETERMINATE),
            "read-only" => Some(Self::READ_ONLY),
            "read-write" => Some(Self::READ_WRITE),
            "required" => Some(Self::REQUIRED),
            "optional" => Some(Self::OPTIONAL),
            "valid" => Some(Self::VALID),
            "invalid" => Some(Self::INVALID),
            "empty" => Some(Self::EMPTY),
            "visited" => Some(Self::VISITED),
            "link" => Some(Self::LINK),
            "any-link" => Some(Self::ANY_LINK),
            "defined" => Some(Self::DEFINED),
            "open" => Some(Self::OPEN),
            "popover-open" => Some(Self::POPOVER_OPEN),
            "placeholder-shown" => Some(Self::PLACEHOLDER_SHOWN),
            "modal" => Some(Self::MODAL),
            "fullscreen" => Some(Self::FULLSCREEN),
            _ => None,
        }
    }

    /// Returns the canonical CSS names for every set bit in this bitset.
    pub fn to_pseudo_names(self) -> Vec<&'static str> {
        const TABLE: &[(PseudoStateFlags, &str)] = &[
            (PseudoStateFlags::HOVER, "hover"),
            (PseudoStateFlags::FOCUS, "focus"),
            (PseudoStateFlags::ACTIVE, "active"),
            (PseudoStateFlags::CHECKED, "checked"),
            (PseudoStateFlags::DISABLED, "disabled"),
            (PseudoStateFlags::FOCUS_WITHIN, "focus-within"),
            (PseudoStateFlags::FOCUS_VISIBLE, "focus-visible"),
            (PseudoStateFlags::TARGET, "target"),
            (PseudoStateFlags::ENABLED, "enabled"),
            (PseudoStateFlags::INDETERMINATE, "indeterminate"),
            (PseudoStateFlags::READ_ONLY, "read-only"),
            (PseudoStateFlags::READ_WRITE, "read-write"),
            (PseudoStateFlags::REQUIRED, "required"),
            (PseudoStateFlags::OPTIONAL, "optional"),
            (PseudoStateFlags::VALID, "valid"),
            (PseudoStateFlags::INVALID, "invalid"),
            (PseudoStateFlags::EMPTY, "empty"),
            (PseudoStateFlags::VISITED, "visited"),
            (PseudoStateFlags::LINK, "link"),
            (PseudoStateFlags::ANY_LINK, "any-link"),
            (PseudoStateFlags::DEFINED, "defined"),
            (PseudoStateFlags::OPEN, "open"),
            (PseudoStateFlags::POPOVER_OPEN, "popover-open"),
            (PseudoStateFlags::PLACEHOLDER_SHOWN, "placeholder-shown"),
            (PseudoStateFlags::MODAL, "modal"),
            (PseudoStateFlags::FULLSCREEN, "fullscreen"),
        ];
        let mut names = Vec::new();
        for &(flag, name) in TABLE {
            if self.contains(flag) {
                names.push(name);
            }
        }
        names
    }

    /// Iterates over every individual set bit as its own single-bit [`PseudoStateFlags`].
    pub fn iter_single_flags(self) -> PseudoStateFlagIter {
        PseudoStateFlagIter { remaining: self.0 }
    }

    /// True when changing this pseudo-class on an element also affects its ancestor chain
    /// (such as `:hover`, `:active`, and `:focus-within`).
    #[inline]
    pub const fn propagates_to_ancestors(self) -> bool {
        self.intersects(Self(Self::HOVER.0 | Self::ACTIVE.0 | Self::FOCUS_WITHIN.0))
    }

    /// Computes the live [`PseudoStateFlags`] of a DOM element directly from `DomTree`.
    pub fn from_dom_node(dom: &DomTree, node: NodeId) -> Self {
        if dom.node_type(node) != Some(NodeType::Element) {
            return Self::NONE;
        }
        let mut flags = Self::NONE;
        let state = dom.element_state();

        if state.focused == Some(node) {
            flags.insert(Self::FOCUS);
            flags.insert(Self::FOCUS_VISIBLE);
            flags.insert(Self::FOCUS_WITHIN);
        } else if let Some(focused) = state.focused
            && dom.is_inclusive_ancestor(node, focused)
        {
            flags.insert(Self::FOCUS_WITHIN);
        }

        if let Some(hovered) = state.hovered
            && dom.is_inclusive_ancestor(node, hovered)
        {
            flags.insert(Self::HOVER);
        }

        if let Some(active) = state.active
            && dom.is_inclusive_ancestor(node, active)
        {
            flags.insert(Self::ACTIVE);
        }

        if state.target == Some(node) {
            flags.insert(Self::TARGET);
        }

        let tag = dom.tag_name(node).unwrap_or("");
        let is_disabled = dom.get_attribute(node, "disabled").is_some();
        if is_disabled {
            flags.insert(Self::DISABLED);
        } else if matches!(
            tag,
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        ) {
            flags.insert(Self::ENABLED);
        }

        if (tag.eq_ignore_ascii_case("input") && dom.checkedness(node))
            || (tag.eq_ignore_ascii_case("option") && dom.option_is_selected(node))
        {
            flags.insert(Self::CHECKED);
        }

        if dom.get_attribute(node, "required").is_some() {
            flags.insert(Self::REQUIRED);
        } else if matches!(tag, "input" | "select" | "textarea") {
            flags.insert(Self::OPTIONAL);
        }

        if dom.get_attribute(node, "readonly").is_some() {
            flags.insert(Self::READ_ONLY);
        } else if matches!(tag, "input" | "textarea")
            || dom.get_attribute(node, "contenteditable").is_some()
        {
            flags.insert(Self::READ_WRITE);
        }

        if dom.get_attribute(node, "open").is_some()
            && (tag.eq_ignore_ascii_case("details") || tag.eq_ignore_ascii_case("dialog"))
        {
            flags.insert(Self::OPEN);
        }
        if dom.is_popover_open(node) {
            flags.insert(Self::POPOVER_OPEN);
        }
        if dom.is_modal(node) {
            flags.insert(Self::MODAL);
        }
        if dom.is_fullscreen(node) {
            flags.insert(Self::FULLSCREEN);
        }

        if dom.get_node(node).is_none_or(|n| n.first_child.is_none()) {
            flags.insert(Self::EMPTY);
        }

        if matches!(tag, "a" | "area") && dom.get_attribute(node, "href").is_some() {
            flags.insert(Self::LINK);
            flags.insert(Self::ANY_LINK);
        }

        if !tag.contains('-') || dom.is_custom_element_defined(tag) {
            flags.insert(Self::DEFINED);
        }

        flags
    }
}

/// Iterator yielding each individual bit set in a [`PseudoStateFlags`].
#[derive(Debug, Clone)]
pub struct PseudoStateFlagIter {
    remaining: u32,
}

impl Iterator for PseudoStateFlagIter {
    type Item = PseudoStateFlags;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let bit = self.remaining & self.remaining.wrapping_neg();
        self.remaining &= !bit;
        Some(PseudoStateFlags(bit))
    }
}

/// Identifies a single selector feature that can trigger style invalidation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InvalidationFeatureKey {
    /// CSS class token (`.foo`).
    Class(String),
    /// Element ID (`#bar`).
    Id(String),
    /// Attribute name (lowercased, `[data-state]`).
    Attribute(String),
    /// Element tag name (lowercased, `div`).
    Tag(String),
    /// Single dynamic/UI pseudo-class (`:hover`, `:focus`, etc.).
    PseudoClass(PseudoStateFlags),
}

/// High-level DOM or state mutation fed into [`StyleInvalidationEngine::notify_mutation`].
#[derive(Debug, Clone, PartialEq)]
pub enum DomMutation {
    /// A single class was added to `node`.
    ClassAdded { node: NodeId, class: String },
    /// A single class was removed from `node`.
    ClassRemoved { node: NodeId, class: String },
    /// The element's class list was replaced from `old_classes` to `new_classes`.
    ClassListReplaced {
        node: NodeId,
        old_classes: Vec<String>,
        new_classes: Vec<String>,
    },
    /// The element's `id` attribute changed.
    IdChanged {
        node: NodeId,
        old_id: Option<String>,
        new_id: Option<String>,
    },
    /// An attribute other than `class`/`id`/`style` was added, modified, or removed.
    AttributeChanged {
        node: NodeId,
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    /// Dynamic pseudo-class flags changed on `node`.
    PseudoStateChanged {
        node: NodeId,
        old_state: PseudoStateFlags,
        new_state: PseudoStateFlags,
    },
    /// Inline `style="..."` attribute changed on `node`.
    InlineStyleChanged { node: NodeId },
    /// A child node was inserted under `parent`.
    NodeInserted {
        parent: NodeId,
        node: NodeId,
        next_sibling: Option<NodeId>,
    },
    /// A child node was removed from `parent`.
    NodeRemoved {
        parent: NodeId,
        next_sibling: Option<NodeId>,
    },
    /// Text node content changed (may affect `:empty` on parent).
    TextChanged { parent: NodeId },
    /// Stylesheets were added, removed, or mutated.
    StylesheetsChanged,
    /// Viewport dimensions changed (invalidates `vw`/`vh` units).
    ViewportResized { width: f32, height: f32 },
}

/// Scope of an [`InvalidationSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvalidationScope {
    /// Only the mutated element itself needs recalc.
    SelfOnly,
    /// Descendants of the mutated element matching the set's features need recalc.
    Descendant,
    /// Following siblings of the mutated element (up to `max_direct_adjacent`) need recalc.
    Sibling,
    /// The entire subtree rooted at the mutated element needs recalc.
    WholeSubtree,
}

// ============================================================================
// Section 2: Rule-Derived Invalidation Sets
// ============================================================================

/// A Blink-style invalidation set describing which elements must be restyled when a
/// selector feature (class, ID, attribute, tag, or pseudo-class) changes on an element.
///
/// Separate sets are maintained for descendant invalidation and sibling invalidation
/// (`+` / `~`). A sibling invalidation set may additionally carry a nested
/// `descendant_set` to handle combinator chains such as `.toggle:checked ~ .panel .item`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidationSet {
    /// Scope of this invalidation set.
    scope: InvalidationScope,
    /// Whether the element where the feature changed must itself be restyled.
    invalidates_self: bool,
    /// Whether the entire subtree must be unconditionally restyled (e.g., `.dark *`).
    whole_subtree_invalid: bool,
    /// Whether structural `:nth-*` / `:first-child` / `:last-child` rules depend on this feature.
    invalidates_nth: bool,
    /// Target classes to invalidate in the descendant or sibling range.
    classes: BTreeSet<String>,
    /// Target IDs to invalidate in the descendant or sibling range.
    ids: BTreeSet<String>,
    /// Target lowercased tag names to invalidate.
    tags: BTreeSet<String>,
    /// Target lowercased attribute names to invalidate.
    attributes: BTreeSet<String>,
    /// Target pseudo-classes to invalidate.
    pseudo_classes: PseudoStateFlags,
    /// For sibling invalidation sets: maximum number of following element siblings to scan.
    /// `1` for a single `+`, `k` for `k` chained `+` combinators, `u32::MAX` for `~`.
    max_direct_adjacent_selectors: u32,
    /// Optional descendant invalidation set to apply to any sibling that matches this set.
    descendant_set: Option<Box<InvalidationSet>>,
}

impl InvalidationSet {
    /// Creates an empty self-only invalidation set.
    pub fn new_self() -> Self {
        Self {
            scope: InvalidationScope::SelfOnly,
            invalidates_self: true,
            whole_subtree_invalid: false,
            invalidates_nth: false,
            classes: BTreeSet::new(),
            ids: BTreeSet::new(),
            tags: BTreeSet::new(),
            attributes: BTreeSet::new(),
            pseudo_classes: PseudoStateFlags::NONE,
            max_direct_adjacent_selectors: 0,
            descendant_set: None,
        }
    }

    /// Creates an empty descendant invalidation set.
    pub fn new_descendant() -> Self {
        Self {
            scope: InvalidationScope::Descendant,
            invalidates_self: false,
            whole_subtree_invalid: false,
            invalidates_nth: false,
            classes: BTreeSet::new(),
            ids: BTreeSet::new(),
            tags: BTreeSet::new(),
            attributes: BTreeSet::new(),
            pseudo_classes: PseudoStateFlags::NONE,
            max_direct_adjacent_selectors: 0,
            descendant_set: None,
        }
    }

    /// Creates an empty sibling invalidation set with the given maximum sibling scan distance.
    pub fn new_sibling(max_direct_adjacent: u32) -> Self {
        Self {
            scope: InvalidationScope::Sibling,
            invalidates_self: false,
            whole_subtree_invalid: false,
            invalidates_nth: false,
            classes: BTreeSet::new(),
            ids: BTreeSet::new(),
            tags: BTreeSet::new(),
            attributes: BTreeSet::new(),
            pseudo_classes: PseudoStateFlags::NONE,
            max_direct_adjacent_selectors: max_direct_adjacent.max(1),
            descendant_set: None,
        }
    }

    /// Returns the scope of this invalidation set.
    #[inline]
    pub fn scope(&self) -> InvalidationScope {
        if self.whole_subtree_invalid {
            InvalidationScope::WholeSubtree
        } else {
            self.scope
        }
    }

    /// True when the mutated element itself should be invalidated.
    #[inline]
    pub fn invalidates_self(&self) -> bool {
        self.invalidates_self
    }

    /// Marks whether the mutated element itself should be invalidated.
    #[inline]
    pub fn set_invalidates_self(&mut self, value: bool) {
        self.invalidates_self = value;
    }

    /// True when the entire subtree must be unconditionally restyled.
    #[inline]
    pub fn whole_subtree_invalid(&self) -> bool {
        self.whole_subtree_invalid
    }

    /// Marks the entire subtree as invalid, clearing redundant individual feature sets.
    pub fn set_whole_subtree_invalid(&mut self) {
        self.whole_subtree_invalid = true;
        self.classes.clear();
        self.ids.clear();
        self.tags.clear();
        self.attributes.clear();
        self.pseudo_classes = PseudoStateFlags::NONE;
    }

    /// True when structural `:nth-*` rules are invalidated by this set.
    #[inline]
    pub fn invalidates_nth(&self) -> bool {
        self.invalidates_nth
    }

    /// Marks this set as invalidating `:nth-*` structural selectors.
    #[inline]
    pub fn set_invalidates_nth(&mut self, value: bool) {
        self.invalidates_nth = value;
    }

    /// Maximum number of following element siblings to inspect (`u32::MAX` for `~`).
    #[inline]
    pub fn max_direct_adjacent_selectors(&self) -> u32 {
        self.max_direct_adjacent_selectors
    }

    /// Updates the maximum direct adjacent sibling distance to the max of current and `dist`.
    #[inline]
    pub fn update_max_direct_adjacent(&mut self, dist: u32) {
        if dist > self.max_direct_adjacent_selectors {
            self.max_direct_adjacent_selectors = dist;
        }
    }

    /// Adds a target class to this invalidation set.
    pub fn add_class(&mut self, class: &str) {
        if !self.whole_subtree_invalid && !class.is_empty() {
            self.classes.insert(class.to_string());
        }
    }

    /// Adds a target ID to this invalidation set.
    pub fn add_id(&mut self, id: &str) {
        if !self.whole_subtree_invalid && !id.is_empty() {
            self.ids.insert(id.to_string());
        }
    }

    /// Adds a target tag name (lowercased) to this invalidation set.
    pub fn add_tag(&mut self, tag: &str) {
        if !self.whole_subtree_invalid && !tag.is_empty() && tag != "*" {
            self.tags.insert(tag.to_ascii_lowercase());
        }
    }

    /// Adds a target attribute name (lowercased) to this invalidation set.
    pub fn add_attribute(&mut self, attr: &str) {
        if !self.whole_subtree_invalid && !attr.is_empty() {
            self.attributes.insert(attr.to_ascii_lowercase());
        }
    }

    /// Adds target pseudo-class flags to this invalidation set.
    pub fn add_pseudo(&mut self, pseudo: PseudoStateFlags) {
        if !self.whole_subtree_invalid {
            self.pseudo_classes.insert(pseudo);
        }
    }

    /// Returns the target class set.
    #[inline]
    pub fn classes(&self) -> &BTreeSet<String> {
        &self.classes
    }

    /// Returns the target ID set.
    #[inline]
    pub fn ids(&self) -> &BTreeSet<String> {
        &self.ids
    }

    /// Returns the target tag name set.
    #[inline]
    pub fn tags(&self) -> &BTreeSet<String> {
        &self.tags
    }

    /// Returns the target attribute name set.
    #[inline]
    pub fn attributes(&self) -> &BTreeSet<String> {
        &self.attributes
    }

    /// Returns the target pseudo-class flags.
    #[inline]
    pub fn pseudo_classes(&self) -> PseudoStateFlags {
        self.pseudo_classes
    }

    /// Returns the nested descendant invalidation set (for sibling-then-descendant chains).
    #[inline]
    pub fn descendant_set(&self) -> Option<&InvalidationSet> {
        self.descendant_set.as_deref()
    }

    /// Ensures and returns a mutable reference to the nested descendant invalidation set.
    pub fn ensure_descendant_set(&mut self) -> &mut InvalidationSet {
        self.descendant_set
            .get_or_insert_with(|| Box::new(InvalidationSet::new_descendant()))
    }

    /// True when this invalidation set has no effects at all.
    pub fn is_empty(&self) -> bool {
        !self.invalidates_self
            && !self.whole_subtree_invalid
            && !self.invalidates_nth
            && self.classes.is_empty()
            && self.ids.is_empty()
            && self.tags.is_empty()
            && self.attributes.is_empty()
            && self.pseudo_classes.is_empty()
            && self.descendant_set.as_ref().is_none_or(|d| d.is_empty())
    }

    /// Total number of distinct feature entries recorded in this set.
    pub fn feature_count(&self) -> usize {
        self.classes.len()
            + self.ids.len()
            + self.tags.len()
            + self.attributes.len()
            + self.pseudo_classes.count() as usize
    }

    /// Merges all invalidation targets from `other` into `self`.
    pub fn merge_from(&mut self, other: &InvalidationSet) {
        self.invalidates_self |= other.invalidates_self;
        self.invalidates_nth |= other.invalidates_nth;
        self.update_max_direct_adjacent(other.max_direct_adjacent_selectors);

        if other.whole_subtree_invalid {
            self.set_whole_subtree_invalid();
        } else if !self.whole_subtree_invalid {
            for c in &other.classes {
                self.classes.insert(c.clone());
            }
            for id in &other.ids {
                self.ids.insert(id.clone());
            }
            for t in &other.tags {
                self.tags.insert(t.clone());
            }
            for a in &other.attributes {
                self.attributes.insert(a.clone());
            }
            self.pseudo_classes.insert(other.pseudo_classes);
        }

        if let Some(other_desc) = &other.descendant_set {
            self.ensure_descendant_set().merge_from(other_desc);
        }
    }

    /// Tests whether a candidate DOM element matches any target feature in this invalidation set.
    pub fn matches_element(
        &self,
        dom: &DomTree,
        node: NodeId,
        pseudo_state: PseudoStateFlags,
    ) -> bool {
        if self.whole_subtree_invalid {
            return true;
        }
        if dom.node_type(node) != Some(NodeType::Element) {
            return false;
        }
        if !self.pseudo_classes.is_empty() && pseudo_state.intersects(self.pseudo_classes) {
            return true;
        }
        if !self.tags.is_empty()
            && let Some(tag) = dom.tag_name(node)
            && self.tags.contains(&tag.to_ascii_lowercase())
        {
            return true;
        }
        if !self.ids.is_empty()
            && let Some(id_val) = dom.get_attribute(node, "id")
            && self.ids.contains(id_val)
        {
            return true;
        }
        if !self.classes.is_empty()
            && let Some(class_attr) = dom.get_attribute(node, "class")
        {
            for token in class_attr.split_ascii_whitespace() {
                if self.classes.contains(token) {
                    return true;
                }
            }
        }
        if !self.attributes.is_empty()
            && let Some(node_ref) = dom.get_node(node)
            && let NodeData::Element(ref elem) = node_ref.data
        {
            for (attr_name, _) in &elem.attributes {
                if self.attributes.contains(&attr_name.to_ascii_lowercase()) {
                    return true;
                }
            }
        }
        false
    }
}

/// Pair of descendant and sibling invalidation sets associated with a single selector feature.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidationSetPair {
    /// True when changing this feature can directly change rules matching the element itself.
    pub invalidates_self: bool,
    /// Optional descendant invalidation set (triggered by ` ` or `>` combinators).
    pub descendant: Option<InvalidationSet>,
    /// Optional sibling invalidation set (triggered by `+` or `~` combinators).
    pub sibling: Option<InvalidationSet>,
}

impl InvalidationSetPair {
    /// Ensures a descendant invalidation set exists and returns a mutable reference to it.
    pub fn ensure_descendant(&mut self) -> &mut InvalidationSet {
        self.descendant
            .get_or_insert_with(InvalidationSet::new_descendant)
    }

    /// Ensures a sibling invalidation set exists with at least `max_adjacent` scan distance.
    pub fn ensure_sibling(&mut self, max_adjacent: u32) -> &mut InvalidationSet {
        let set = self
            .sibling
            .get_or_insert_with(|| InvalidationSet::new_sibling(max_adjacent));
        set.update_max_direct_adjacent(max_adjacent);
        set
    }

    /// Merges another pair into `self`.
    pub fn merge_from(&mut self, other: &InvalidationSetPair) {
        self.invalidates_self |= other.invalidates_self;
        if let Some(ref d) = other.descendant {
            self.ensure_descendant().merge_from(d);
        }
        if let Some(ref s) = other.sibling {
            self.ensure_sibling(s.max_direct_adjacent_selectors())
                .merge_from(s);
        }
    }

    /// True when neither self, descendant, nor sibling invalidation is recorded.
    pub fn is_empty(&self) -> bool {
        !self.invalidates_self
            && self.descendant.as_ref().is_none_or(InvalidationSet::is_empty)
            && self.sibling.as_ref().is_none_or(InvalidationSet::is_empty)
    }
}

/// Summary statistics of an [`InvalidationSetMap`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InvalidationMapSummary {
    pub class_entries: usize,
    pub id_entries: usize,
    pub attribute_entries: usize,
    pub tag_entries: usize,
    pub pseudo_entries: usize,
    pub rules_indexed: usize,
    pub selectors_indexed: usize,
    pub has_nth_sibling_rules: bool,
    pub has_focus_within_rules: bool,
    pub has_relational_has_rules: bool,
}

/// Complete map from selector features (class, ID, attribute, tag, pseudo-class)
/// to their derived [`InvalidationSetPair`]s.
#[derive(Debug, Clone, Default)]
pub struct InvalidationSetMap {
    classes: HashMap<String, InvalidationSetPair>,
    ids: HashMap<String, InvalidationSetPair>,
    attributes: HashMap<String, InvalidationSetPair>,
    tags: HashMap<String, InvalidationSetPair>,
    pseudos: HashMap<u32, InvalidationSetPair>,
    has_nth_sibling_rules: bool,
    has_focus_within_rules: bool,
    has_relational_has_rules: bool,
    rules_indexed: usize,
    selectors_indexed: usize,
}

impl InvalidationSetMap {
    /// Creates an empty invalidation map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all entries and metadata.
    pub fn clear(&mut self) {
        self.classes.clear();
        self.ids.clear();
        self.attributes.clear();
        self.tags.clear();
        self.pseudos.clear();
        self.has_nth_sibling_rules = false;
        self.has_focus_within_rules = false;
        self.has_relational_has_rules = false;
        self.rules_indexed = 0;
        self.selectors_indexed = 0;
    }

    /// Returns the invalidation pair for a class name, if any rule references it.
    #[inline]
    pub fn get_class(&self, class: &str) -> Option<&InvalidationSetPair> {
        self.classes.get(class)
    }

    /// Returns the invalidation pair for an element ID, if any rule references it.
    #[inline]
    pub fn get_id(&self, id: &str) -> Option<&InvalidationSetPair> {
        self.ids.get(id)
    }

    /// Returns the invalidation pair for an attribute name (case-insensitive).
    #[inline]
    pub fn get_attribute(&self, name: &str) -> Option<&InvalidationSetPair> {
        self.attributes.get(&name.to_ascii_lowercase())
    }

    /// Returns the invalidation pair for a tag name (case-insensitive).
    #[inline]
    pub fn get_tag(&self, tag: &str) -> Option<&InvalidationSetPair> {
        self.tags.get(&tag.to_ascii_lowercase())
    }

    /// Returns the invalidation pair for a single pseudo-class flag.
    #[inline]
    pub fn get_pseudo(&self, flag: PseudoStateFlags) -> Option<&InvalidationSetPair> {
        self.pseudos.get(&flag.bits())
    }

    /// Returns a mutable entry for a class name.
    pub fn ensure_class(&mut self, class: &str) -> &mut InvalidationSetPair {
        self.classes.entry(class.to_string()).or_default()
    }

    /// Returns a mutable entry for an ID.
    pub fn ensure_id(&mut self, id: &str) -> &mut InvalidationSetPair {
        self.ids.entry(id.to_string()).or_default()
    }

    /// Returns a mutable entry for an attribute name (normalized to lowercase).
    pub fn ensure_attribute(&mut self, attr: &str) -> &mut InvalidationSetPair {
        self.attributes.entry(attr.to_ascii_lowercase()).or_default()
    }

    /// Returns a mutable entry for a tag name (normalized to lowercase).
    pub fn ensure_tag(&mut self, tag: &str) -> &mut InvalidationSetPair {
        self.tags.entry(tag.to_ascii_lowercase()).or_default()
    }

    /// Returns a mutable entry for a single pseudo-class flag.
    pub fn ensure_pseudo(&mut self, flag: PseudoStateFlags) -> &mut InvalidationSetPair {
        self.pseudos.entry(flag.bits()).or_default()
    }

    /// True when any indexed rule uses `:nth-child`, `:nth-of-type`, `:last-child`, etc.
    #[inline]
    pub fn has_nth_sibling_rules(&self) -> bool {
        self.has_nth_sibling_rules
    }

    /// True when any indexed rule uses `:focus-within`.
    #[inline]
    pub fn has_focus_within_rules(&self) -> bool {
        self.has_focus_within_rules
    }

    /// True when any indexed rule uses relational `:has(...)`.
    #[inline]
    pub fn has_relational_has_rules(&self) -> bool {
        self.has_relational_has_rules
    }

    /// Returns a summary of all indexed feature counts and global flags.
    pub fn summary(&self) -> InvalidationMapSummary {
        InvalidationMapSummary {
            class_entries: self.classes.len(),
            id_entries: self.ids.len(),
            attribute_entries: self.attributes.len(),
            tag_entries: self.tags.len(),
            pseudo_entries: self.pseudos.len(),
            rules_indexed: self.rules_indexed,
            selectors_indexed: self.selectors_indexed,
            has_nth_sibling_rules: self.has_nth_sibling_rules,
            has_focus_within_rules: self.has_focus_within_rules,
            has_relational_has_rules: self.has_relational_has_rules,
        }
    }

    /// Merges another invalidation map into `self`.
    pub fn merge_from(&mut self, other: &InvalidationSetMap) {
        for (k, v) in &other.classes {
            self.ensure_class(k).merge_from(v);
        }
        for (k, v) in &other.ids {
            self.ensure_id(k).merge_from(v);
        }
        for (k, v) in &other.attributes {
            self.ensure_attribute(k).merge_from(v);
        }
        for (k, v) in &other.tags {
            self.ensure_tag(k).merge_from(v);
        }
        for (&k, v) in &other.pseudos {
            self.pseudos.entry(k).or_default().merge_from(v);
        }
        self.has_nth_sibling_rules |= other.has_nth_sibling_rules;
        self.has_focus_within_rules |= other.has_focus_within_rules;
        self.has_relational_has_rules |= other.has_relational_has_rules;
        self.rules_indexed += other.rules_indexed;
        self.selectors_indexed += other.selectors_indexed;
    }

    /// Looks up invalidation effects for a [`InvalidationFeatureKey`].
    pub fn get_feature(&self, key: &InvalidationFeatureKey) -> Option<&InvalidationSetPair> {
        match key {
            InvalidationFeatureKey::Class(c) => self.get_class(c),
            InvalidationFeatureKey::Id(id) => self.get_id(id),
            InvalidationFeatureKey::Attribute(a) => self.get_attribute(a),
            InvalidationFeatureKey::Tag(t) => self.get_tag(t),
            InvalidationFeatureKey::PseudoClass(p) => self.get_pseudo(*p),
        }
    }
}

/// Soundness metadata collected alongside invalidation sets so [`StyleSharingCache`]
/// never shares styles across elements that could differ due to ID, attribute,
/// structural (`:nth-child`, `:first-child`, `:last-child`), or sibling (`+`, `~`) rules.
#[derive(Debug, Clone, Default)]
pub struct RuleSharingSafety {
    /// IDs that appear in any selector (elements with unreferenced IDs can still share!).
    pub referenced_ids: HashSet<String>,
    /// Lowercased attribute names that appear in any selector.
    pub referenced_attributes: HashSet<String>,
    /// True when any selector uses sibling combinators (`+` or `~`).
    pub has_sibling_combinators: bool,
    /// True when any selector uses positional structural pseudos (`:first-child`, `:nth-child`, etc.).
    pub has_positional_pseudos: bool,
    /// True when any selector uses `:empty`.
    pub has_empty_pseudo: bool,
    /// True when any selector uses `:has(...)`.
    pub has_relational_has: bool,
}

impl RuleSharingSafety {
    /// Clears all recorded safety metadata.
    pub fn clear(&mut self) {
        self.referenced_ids.clear();
        self.referenced_attributes.clear();
        self.has_sibling_combinators = false;
        self.has_positional_pseudos = false;
        self.has_empty_pseudo = false;
        self.has_relational_has = false;
    }

    /// True if `id` is referenced by at least one CSS rule in the active stylesheets.
    #[inline]
    pub fn is_id_referenced(&self, id: &str) -> bool {
        self.referenced_ids.contains(id)
    }

    /// True if `attr_name` (case-insensitive) is referenced by at least one CSS rule.
    #[inline]
    pub fn is_attribute_referenced(&self, attr_name: &str) -> bool {
        self.referenced_attributes
            .contains(&attr_name.to_ascii_lowercase())
    }
}

/// Extracted features from a single compound selector (e.g. `div.card#hero[data-open]:hover`).
#[derive(Debug, Clone, Default)]
struct CompoundFeatures {
    classes: Vec<String>,
    ids: Vec<String>,
    tags: Vec<String>,
    attributes: Vec<String>,
    pseudos: PseudoStateFlags,
    has_universal: bool,
    has_nth_or_structural: bool,
    has_has_pseudo: bool,
}

impl CompoundFeatures {
    fn is_empty_for_targeting(&self) -> bool {
        self.classes.is_empty()
            && self.ids.is_empty()
            && self.tags.is_empty()
            && self.attributes.is_empty()
            && self.pseudos.is_empty()
    }

    /// Populates an [`InvalidationSet`] with the targeting features of this compound.
    /// If the compound has no specific features (e.g. `*` or `:first-child`), marks
    /// `whole_subtree_invalid` so no matching descendant is ever missed.
    fn populate_target_set(&self, set: &mut InvalidationSet) {
        if self.has_nth_or_structural {
            set.set_invalidates_nth(true);
        }
        if self.has_universal || self.is_empty_for_targeting() {
            set.set_whole_subtree_invalid();
            return;
        }
        // Prefer the most selective feature class when available (Blink heuristic):
        // IDs > classes > attributes > tags > pseudo-classes. Still add all features of
        // the compound that narrow the match, or all of them when combined via `:is()`.
        if !self.ids.is_empty() {
            for id in &self.ids {
                set.add_id(id);
            }
        }
        if !self.classes.is_empty() {
            for cls in &self.classes {
                set.add_class(cls);
            }
        }
        if !self.attributes.is_empty() {
            for attr in &self.attributes {
                set.add_attribute(attr);
            }
        }
        if !self.tags.is_empty() {
            for tag in &self.tags {
                set.add_tag(tag);
            }
        }
        if !self.pseudos.is_empty() {
            set.add_pseudo(self.pseudos);
        }
    }

    fn merge_from(&mut self, other: CompoundFeatures) {
        self.classes.extend(other.classes);
        self.ids.extend(other.ids);
        self.tags.extend(other.tags);
        self.attributes.extend(other.attributes);
        self.pseudos.insert(other.pseudos);
        self.has_universal |= other.has_universal;
        self.has_nth_or_structural |= other.has_nth_or_structural;
        self.has_has_pseudo |= other.has_has_pseudo;
    }
}

/// Telemetry counters produced by [`InvalidationRuleCollector`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InvalidationCollectorStats {
    pub rules_processed: usize,
    pub selectors_processed: usize,
    pub self_invalidation_features: usize,
    pub descendant_sets_updated: usize,
    pub sibling_sets_updated: usize,
    pub whole_subtree_fallbacks: usize,
}

/// Compiles parsed CSS stylesheets into an [`InvalidationSetMap`] and [`RuleSharingSafety`].
///
/// Handles complex right-to-left combinator chains including:
/// - Self-invalidation (`.btn`, `#header`, `[disabled]`, `a:hover`)
/// - Descendant/child invalidation (`.theme-dark .card`, `.nav > .item`)
/// - Adjacent & general sibling invalidation (`.tab:checked + .panel`, `.err ~ .hint`)
/// - Multi-hop adjacent sibling chains (`.a + .b + .c` -> `max_direct_adjacent = 2`)
/// - Sibling-then-descendant chains (`.toggle:checked ~ .drawer .link`)
/// - Functional pseudo-classes (`:is(...)`, `:where(...)`, `:not(...)`, `:has(...)`)
#[derive(Debug, Clone, Default)]
pub struct InvalidationRuleCollector {
    map: InvalidationSetMap,
    safety: RuleSharingSafety,
    stats: InvalidationCollectorStats,
}

impl InvalidationRuleCollector {
    /// Creates a new collector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Collects invalidation sets from a slice of stylesheets.
    pub fn collect_stylesheets(&mut self, stylesheets: &[&StyleSheet]) {
        for sheet in stylesheets {
            self.collect_stylesheet(sheet);
        }
    }

    /// Collects invalidation sets from a single [`StyleSheet`].
    pub fn collect_stylesheet(&mut self, sheet: &StyleSheet) {
        for rule in &sheet.rules {
            self.collect_rule(rule);
        }
    }

    /// Collects invalidation sets from a single [`RuleSet`].
    pub fn collect_rule(&mut self, rule: &RuleSet) {
        self.map.rules_indexed += 1;
        self.stats.rules_processed += 1;
        for selector in &rule.selectors {
            self.collect_selector(selector);
        }
    }

    /// Collects invalidation sets from a single [`Selector`].
    pub fn collect_selector(&mut self, selector: &Selector) {
        self.map.selectors_indexed += 1;
        self.stats.selectors_processed += 1;

        // 1. Extract subject compound features (the rightmost compound).
        let subject = self.extract_compound_features(&selector.simple_selectors);
        self.record_safety_from_compound(&subject);

        // Every feature in the subject compound invalidates the element itself.
        self.mark_self_invalidation(&subject);

        if selector.ancestors.is_empty() {
            return;
        }

        // 2. Walk right-to-left through combinator segments.
        // We track the current invalidation target flowing leftwards:
        // - Crossing `Child` / `Descendant`: target becomes a Descendant invalidation set.
        // - Crossing `NextSibling` (`+`): target becomes a Sibling invalidation set with
        //   distance += 1 (accumulating consecutive `+` hops!).
        // - Crossing `SubsequentSibling` (`~`): target becomes a Sibling invalidation set
        //   with distance = u32::MAX.
        // - Crossing Sibling AFTER a Descendant: the sibling set targets the intermediate
        //   compound AND carries the descendant set as its nested `descendant_set`!
        let mut active_descendant: Option<InvalidationSet> = None;
        let mut active_sibling: Option<InvalidationSet> = None;
        let mut consecutive_adjacent_hops: u32 = 0;
        let mut right_compound = subject;

        for seg in &selector.ancestors {
            let left_compound = self.extract_compound_features(&seg.simple_selectors);
            self.record_safety_from_compound(&left_compound);

            match seg.combinator {
                Combinator::Descendant | Combinator::Child => {
                    consecutive_adjacent_hops = 0;

                    // Build or extend the descendant invalidation set targeting `right_compound`.
                    let mut desc_set = match active_descendant.take() {
                        Some(existing) => existing,
                        None => {
                            let mut s = InvalidationSet::new_descendant();
                            right_compound.populate_target_set(&mut s);
                            if s.whole_subtree_invalid() {
                                self.stats.whole_subtree_fallbacks += 1;
                            }
                            s
                        }
                    };

                    // If we crossed a sibling combinator earlier (to the right of this
                    // descendant combinator), e.g., `.parent .a + .b`: mutating `.parent`
                    // can affect `.b` (a descendant of `.parent`), so include the sibling's
                    // targets in the descendant set too!
                    if let Some(ref sib) = active_sibling {
                        desc_set.merge_from(sib);
                    }
                    active_sibling = None;

                    self.attach_descendant_set_to_compound(&left_compound, &desc_set);
                    active_descendant = Some(desc_set);
                }
                Combinator::NextSibling => {
                    self.safety.has_sibling_combinators = true;
                    consecutive_adjacent_hops = consecutive_adjacent_hops.saturating_add(1);

                    let mut sib_set = InvalidationSet::new_sibling(consecutive_adjacent_hops);
                    if let Some(ref desc) = active_descendant {
                        // Pattern: `left + right descendant_of_right`
                        // Sibling `right` gets matched, and its descendants matching `desc`
                        // are invalidated!
                        right_compound.populate_target_set(&mut sib_set);
                        sib_set.ensure_descendant_set().merge_from(desc);
                    } else if let Some(ref prev_sib) = active_sibling {
                        // Chained `+` siblings: `.a + .b + .c`
                        sib_set.merge_from(prev_sib);
                        sib_set.update_max_direct_adjacent(consecutive_adjacent_hops);
                    } else {
                        right_compound.populate_target_set(&mut sib_set);
                    }

                    if sib_set.whole_subtree_invalid() {
                        self.stats.whole_subtree_fallbacks += 1;
                    }
                    self.attach_sibling_set_to_compound(&left_compound, &sib_set);
                    active_sibling = Some(sib_set);
                }
                Combinator::SubsequentSibling => {
                    self.safety.has_sibling_combinators = true;
                    consecutive_adjacent_hops = u32::MAX;

                    let mut sib_set = InvalidationSet::new_sibling(u32::MAX);
                    if let Some(ref desc) = active_descendant {
                        right_compound.populate_target_set(&mut sib_set);
                        sib_set.ensure_descendant_set().merge_from(desc);
                    } else if let Some(ref prev_sib) = active_sibling {
                        sib_set.merge_from(prev_sib);
                        sib_set.update_max_direct_adjacent(u32::MAX);
                    } else {
                        right_compound.populate_target_set(&mut sib_set);
                    }

                    if sib_set.whole_subtree_invalid() {
                        self.stats.whole_subtree_fallbacks += 1;
                    }
                    self.attach_sibling_set_to_compound(&left_compound, &sib_set);
                    active_sibling = Some(sib_set);
                }
            }

            right_compound = left_compound;
        }
    }

    /// Consumes the collector and returns the compiled `(InvalidationSetMap, RuleSharingSafety)`.
    pub fn finish(self) -> (InvalidationSetMap, RuleSharingSafety) {
        (self.map, self.safety)
    }

    /// Returns a reference to the built [`InvalidationSetMap`].
    #[inline]
    pub fn map(&self) -> &InvalidationSetMap {
        &self.map
    }

    /// Returns a reference to the built [`RuleSharingSafety`].
    #[inline]
    pub fn safety(&self) -> &RuleSharingSafety {
        &self.safety
    }

    /// Returns collector statistics.
    #[inline]
    pub fn stats(&self) -> InvalidationCollectorStats {
        self.stats
    }

    fn extract_compound_features(&mut self, simples: &[SimpleSelector]) -> CompoundFeatures {
        let mut features = CompoundFeatures::default();
        for simple in simples {
            match simple {
                SimpleSelector::Universal => {
                    features.has_universal = true;
                }
                SimpleSelector::Tag(t) => {
                    let lower = t.to_ascii_lowercase();
                    if lower == "*" {
                        features.has_universal = true;
                    } else {
                        features.tags.push(lower);
                    }
                }
                SimpleSelector::Class(c) => {
                    features.classes.push(c.clone());
                }
                SimpleSelector::Id(id) => {
                    features.ids.push(id.clone());
                }
                SimpleSelector::Attribute { name, .. } => {
                    features.attributes.push(name.to_ascii_lowercase());
                }
                SimpleSelector::PseudoClass(raw) => {
                    let lower = raw.trim().trim_start_matches(':').to_ascii_lowercase();
                    if lower == "focus-within" {
                        self.map.has_focus_within_rules = true;
                    }
                    if lower == "empty" {
                        self.safety.has_empty_pseudo = true;
                    }
                    if is_structural_positional_pseudo(&lower) {
                        features.has_nth_or_structural = true;
                        self.map.has_nth_sibling_rules = true;
                        self.safety.has_positional_pseudos = true;
                    }
                    if let Some(flag) = PseudoStateFlags::from_pseudo_name(&lower) {
                        features.pseudos.insert(flag);
                    }
                }
                SimpleSelector::Is(list) | SimpleSelector::Where(list) | SimpleSelector::Not(list) => {
                    for sub_sel in list {
                        let sub_features =
                            self.extract_compound_features(&sub_sel.simple_selectors);
                        features.merge_from(sub_features);
                        // Also analyze any nested combinators inside `:is()`/`:not()`.
                        if !sub_sel.ancestors.is_empty() {
                            self.collect_selector(sub_sel);
                        }
                    }
                }
                SimpleSelector::Has(rels) => {
                    features.has_has_pseudo = true;
                    self.map.has_relational_has_rules = true;
                    self.safety.has_relational_has = true;
                    for rel in rels {
                        self.collect_relative_has_selector(rel);
                    }
                }
                SimpleSelector::Nesting => {}
            }
        }
        features
    }

    fn collect_relative_has_selector(&mut self, rel: &RelativeSelector) {
        // Any feature inside `:has(...)` can trigger ancestor/sibling invalidation.
        let sub = self.extract_compound_features(&rel.selector.simple_selectors);
        self.record_safety_from_compound(&sub);
        self.mark_self_invalidation(&sub);
        if !rel.selector.ancestors.is_empty() {
            self.collect_selector(&rel.selector);
        }
    }

    fn record_safety_from_compound(&mut self, features: &CompoundFeatures) {
        for id in &features.ids {
            self.safety.referenced_ids.insert(id.clone());
        }
        for attr in &features.attributes {
            self.safety.referenced_attributes.insert(attr.clone());
        }
    }

    fn mark_self_invalidation(&mut self, features: &CompoundFeatures) {
        for cls in &features.classes {
            self.map.ensure_class(cls).invalidates_self = true;
            self.stats.self_invalidation_features += 1;
        }
        for id in &features.ids {
            self.map.ensure_id(id).invalidates_self = true;
            self.stats.self_invalidation_features += 1;
        }
        for attr in &features.attributes {
            self.map.ensure_attribute(attr).invalidates_self = true;
            self.stats.self_invalidation_features += 1;
        }
        for tag in &features.tags {
            self.map.ensure_tag(tag).invalidates_self = true;
            self.stats.self_invalidation_features += 1;
        }
        for flag in features.pseudos.iter_single_flags() {
            self.map.ensure_pseudo(flag).invalidates_self = true;
            self.stats.self_invalidation_features += 1;
        }
    }

    fn attach_descendant_set_to_compound(
        &mut self,
        features: &CompoundFeatures,
        desc_set: &InvalidationSet,
    ) {
        for cls in &features.classes {
            self.map
                .ensure_class(cls)
                .ensure_descendant()
                .merge_from(desc_set);
            self.stats.descendant_sets_updated += 1;
        }
        for id in &features.ids {
            self.map
                .ensure_id(id)
                .ensure_descendant()
                .merge_from(desc_set);
            self.stats.descendant_sets_updated += 1;
        }
        for attr in &features.attributes {
            self.map
                .ensure_attribute(attr)
                .ensure_descendant()
                .merge_from(desc_set);
            self.stats.descendant_sets_updated += 1;
        }
        for tag in &features.tags {
            self.map
                .ensure_tag(tag)
                .ensure_descendant()
                .merge_from(desc_set);
            self.stats.descendant_sets_updated += 1;
        }
        for flag in features.pseudos.iter_single_flags() {
            self.map
                .ensure_pseudo(flag)
                .ensure_descendant()
                .merge_from(desc_set);
            self.stats.descendant_sets_updated += 1;
        }
    }

    fn attach_sibling_set_to_compound(
        &mut self,
        features: &CompoundFeatures,
        sib_set: &InvalidationSet,
    ) {
        let dist = sib_set.max_direct_adjacent_selectors();
        for cls in &features.classes {
            self.map
                .ensure_class(cls)
                .ensure_sibling(dist)
                .merge_from(sib_set);
            self.stats.sibling_sets_updated += 1;
        }
        for id in &features.ids {
            self.map
                .ensure_id(id)
                .ensure_sibling(dist)
                .merge_from(sib_set);
            self.stats.sibling_sets_updated += 1;
        }
        for attr in &features.attributes {
            self.map
                .ensure_attribute(attr)
                .ensure_sibling(dist)
                .merge_from(sib_set);
            self.stats.sibling_sets_updated += 1;
        }
        for tag in &features.tags {
            self.map
                .ensure_tag(tag)
                .ensure_sibling(dist)
                .merge_from(sib_set);
            self.stats.sibling_sets_updated += 1;
        }
        for flag in features.pseudos.iter_single_flags() {
            self.map
                .ensure_pseudo(flag)
                .ensure_sibling(dist)
                .merge_from(sib_set);
            self.stats.sibling_sets_updated += 1;
        }
    }
}

/// Returns true if a lowercased pseudo-class name depends on sibling index/position.
#[inline]
fn is_structural_positional_pseudo(name: &str) -> bool {
    matches!(
        name,
        "first-child"
            | "last-child"
            | "only-child"
            | "first-of-type"
            | "last-of-type"
            | "only-of-type"
    ) || name.starts_with("nth-child(")
        || name.starts_with("nth-last-child(")
        || name.starts_with("nth-of-type(")
        || name.starts_with("nth-last-of-type(")
}

// ============================================================================
// Section 3: 64-bit / 256-bit Counting Ancestor Bloom Filter
// ============================================================================

/// Domain-separated hash salts for bloom filter feature namespaces.
const BLOOM_SALT_TAG: u64 = 0x1111_2222_3333_4444;
const BLOOM_SALT_ID: u64 = 0x5555_6666_7777_8888;
const BLOOM_SALT_CLASS: u64 = 0x9999_aaaa_bbbb_cccc;
const BLOOM_SALT_ATTR_NAME: u64 = 0xdddd_eeee_ffff_1234;
const BLOOM_SALT_ATTR_VALUE: u64 = 0x4321_8765_cba9_fed0;

/// FNV-1a 64-bit hash followed by a SplitMix64/Murmur3-style avalanche finalizer.
#[inline]
fn bloom_hash_bytes(salt: u64, bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ salt;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Computes the 64-bit bloom hash for a tag name (case-insensitive).
#[inline]
pub fn hash_bloom_tag(tag: &str) -> u64 {
    bloom_hash_bytes(BLOOM_SALT_TAG, tag.bytes().map(|b| b.to_ascii_lowercase()))
}

/// Computes the 64-bit bloom hash for an element ID (case-sensitive).
#[inline]
pub fn hash_bloom_id(id: &str) -> u64 {
    bloom_hash_bytes(BLOOM_SALT_ID, id.bytes())
}

/// Computes the 64-bit bloom hash for a CSS class token (case-sensitive).
#[inline]
pub fn hash_bloom_class(class: &str) -> u64 {
    bloom_hash_bytes(BLOOM_SALT_CLASS, class.bytes())
}

/// Computes the 64-bit bloom hash for an attribute name (case-insensitive).
#[inline]
pub fn hash_bloom_attr_name(name: &str) -> u64 {
    bloom_hash_bytes(
        BLOOM_SALT_ATTR_NAME,
        name.bytes().map(|b| b.to_ascii_lowercase()),
    )
}

/// Computes the 64-bit bloom hash for an exact `[name="value"]` pair.
#[inline]
pub fn hash_bloom_attr_exact(name: &str, value: &str) -> u64 {
    bloom_hash_bytes(
        BLOOM_SALT_ATTR_VALUE,
        name.bytes()
            .map(|b| b.to_ascii_lowercase())
            .chain(std::iter::once(b'='))
            .chain(value.bytes()),
    )
}

/// Extracts two 8-bit bit positions `[0..256)` for the 256-bit bloom filter.
#[inline]
const fn bloom_positions_256(hash: u64) -> (usize, usize) {
    let b1 = (hash & 0xff) as usize;
    let b2 = ((hash >> 16) & 0xff) as usize;
    (b1, b2)
}

/// Extracts two 6-bit bit positions `[0..64)` for the 64-bit compact bloom filter.
#[inline]
const fn bloom_positions_64(hash: u64) -> (usize, usize) {
    let b1 = (hash & 0x3f) as usize;
    let b2 = ((hash >> 24) & 0x3f) as usize;
    (b1, b2)
}

/// Precomputed 256-bit and 64-bit ancestor bloom masks for a single CSS [`Selector`].
///
/// Only features appearing in `Descendant` (` `) and `Child` (`>`) ancestor segments are
/// included — sibling segments (`+`, `~`) and negated `:not(...)` compounds are excluded
/// so false negatives are mathematically impossible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SelectorBloomKey {
    mask256: [u64; 4],
    mask64: u64,
    feature_count: u16,
}

impl SelectorBloomKey {
    /// Empty key (matches any ancestor chain).
    pub const EMPTY: Self = Self {
        mask256: [0; 4],
        mask64: 0,
        feature_count: 0,
    };

    /// Inserts a precomputed 64-bit feature hash into this selector key.
    #[inline]
    pub fn insert_hash(&mut self, hash: u64) {
        let (a, b) = bloom_positions_256(hash);
        self.mask256[a >> 6] |= 1u64 << (a & 63);
        self.mask256[b >> 6] |= 1u64 << (b & 63);

        let (c, d) = bloom_positions_64(hash);
        self.mask64 |= (1u64 << c) | (1u64 << d);
        self.feature_count = self.feature_count.saturating_add(1);
    }

    /// Derives the ancestor bloom key from a parsed CSS [`Selector`].
    pub fn from_selector(selector: &Selector) -> Self {
        let mut key = Self::EMPTY;
        for seg in &selector.ancestors {
            if !matches!(seg.combinator, Combinator::Descendant | Combinator::Child) {
                continue;
            }
            for simple in &seg.simple_selectors {
                match simple {
                    SimpleSelector::Tag(t) if t != "*" => {
                        key.insert_hash(hash_bloom_tag(t));
                    }
                    SimpleSelector::Id(id) => {
                        key.insert_hash(hash_bloom_id(id));
                    }
                    SimpleSelector::Class(cls) => {
                        key.insert_hash(hash_bloom_class(cls));
                    }
                    SimpleSelector::Attribute { name, op, value } => {
                        key.insert_hash(hash_bloom_attr_name(name));
                        if *op == AttrOp::Exact
                            && let Some(val) = value
                            && val.len() <= BLOOM_ATTR_VALUE_MAX
                        {
                            key.insert_hash(hash_bloom_attr_exact(name, val));
                        }
                    }
                    _ => {}
                }
            }
        }
        key
    }

    /// True when this selector has no ancestor bloom requirements.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.mask256[0] == 0
            && self.mask256[1] == 0
            && self.mask256[2] == 0
            && self.mask256[3] == 0
    }

    /// Number of ancestor features encoded in this key.
    #[inline]
    pub const fn feature_count(&self) -> u16 {
        self.feature_count
    }

    /// Number of set bits in the 256-bit mask.
    #[inline]
    pub const fn popcount_256(&self) -> u32 {
        self.mask256[0].count_ones()
            + self.mask256[1].count_ones()
            + self.mask256[2].count_ones()
            + self.mask256[3].count_ones()
    }

    /// Number of set bits in the 64-bit mask.
    #[inline]
    pub const fn popcount_64(&self) -> u32 {
        self.mask64.count_ones()
    }

    /// Raw 256-bit mask words.
    #[inline]
    pub const fn mask256(&self) -> [u64; 4] {
        self.mask256
    }

    /// Raw 64-bit compact mask.
    #[inline]
    pub const fn mask64(&self) -> u64 {
        self.mask64
    }
}

/// Compact 64-bit counting bloom filter with 64 saturating `u8` counters and an
/// `O(1)` bitmask fast-path for shallow DOM trees and tight loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BloomFilter64 {
    counters: [u8; 64],
    mask: u64,
    pushed_count: usize,
}

impl Default for BloomFilter64 {
    fn default() -> Self {
        Self::new()
    }
}

impl BloomFilter64 {
    /// Creates an empty 64-bit counting bloom filter.
    pub const fn new() -> Self {
        Self {
            counters: [0; 64],
            mask: 0,
            pushed_count: 0,
        }
    }

    /// Clears all counters and resets the bitmask to zero.
    pub fn clear(&mut self) {
        self.counters = [0; 64];
        self.mask = 0;
        self.pushed_count = 0;
    }

    /// Increments the two counter slots for `hash` (saturating at `u8::MAX`).
    #[inline]
    pub fn insert_hash(&mut self, hash: u64) {
        let (a, b) = bloom_positions_64(hash);
        self.increment_slot(a);
        self.increment_slot(b);
    }

    /// Decrements the two counter slots for `hash` (saturated slots stay saturated).
    #[inline]
    pub fn remove_hash(&mut self, hash: u64) {
        let (a, b) = bloom_positions_64(hash);
        self.decrement_slot(a);
        self.decrement_slot(b);
    }

    #[inline]
    fn increment_slot(&mut self, idx: usize) {
        let c = self.counters[idx];
        if c < u8::MAX {
            self.counters[idx] = c + 1;
        }
        self.mask |= 1u64 << idx;
    }

    #[inline]
    fn decrement_slot(&mut self, idx: usize) {
        let c = self.counters[idx];
        if c > 0 && c < u8::MAX {
            let next = c - 1;
            self.counters[idx] = next;
            if next == 0 {
                self.mask &= !(1u64 << idx);
            }
        }
    }

    /// Pushes all bloom features of a DOM element into the 64-bit filter.
    pub fn push_element(&mut self, dom: &DomTree, node: NodeId) {
        let Some(node_ref) = dom.get_node(node) else {
            return;
        };
        let NodeData::Element(ref elem) = node_ref.data else {
            return;
        };
        self.insert_hash(hash_bloom_tag(&elem.tag_name));
        for (name, value) in &elem.attributes {
            if name.eq_ignore_ascii_case("id") {
                if !value.is_empty() {
                    self.insert_hash(hash_bloom_id(value));
                }
            } else if name.eq_ignore_ascii_case("class") {
                for cls in value.split_ascii_whitespace() {
                    self.insert_hash(hash_bloom_class(cls));
                }
            } else {
                self.insert_hash(hash_bloom_attr_name(name));
                if value.len() <= BLOOM_ATTR_VALUE_MAX {
                    self.insert_hash(hash_bloom_attr_exact(name, value));
                }
            }
        }
        self.pushed_count += 1;
    }

    /// Pops all bloom features of a previously pushed DOM element.
    pub fn pop_element(&mut self, dom: &DomTree, node: NodeId) {
        let Some(node_ref) = dom.get_node(node) else {
            return;
        };
        let NodeData::Element(ref elem) = node_ref.data else {
            return;
        };
        self.remove_hash(hash_bloom_tag(&elem.tag_name));
        for (name, value) in &elem.attributes {
            if name.eq_ignore_ascii_case("id") {
                if !value.is_empty() {
                    self.remove_hash(hash_bloom_id(value));
                }
            } else if name.eq_ignore_ascii_case("class") {
                for cls in value.split_ascii_whitespace() {
                    self.remove_hash(hash_bloom_class(cls));
                }
            } else {
                self.remove_hash(hash_bloom_attr_name(name));
                if value.len() <= BLOOM_ATTR_VALUE_MAX {
                    self.remove_hash(hash_bloom_attr_exact(name, value));
                }
            }
        }
        self.pushed_count = self.pushed_count.saturating_sub(1);
    }

    /// Returns `false` if the selector's ancestor requirements are guaranteed absent (`O(1)`).
    #[inline]
    pub const fn might_match(&self, key: &SelectorBloomKey) -> bool {
        (self.mask & key.mask64) == key.mask64
    }

    /// Returns the raw 64-bit mask.
    #[inline]
    pub const fn mask(&self) -> u64 {
        self.mask
    }

    /// Fraction of bits currently set in `[0.0, 1.0]`.
    #[inline]
    pub fn fill_ratio(&self) -> f64 {
        self.mask.count_ones() as f64 / 64.0
    }

    /// Number of elements currently pushed onto the filter.
    #[inline]
    pub const fn depth(&self) -> usize {
        self.pushed_count
    }
}

/// 256-bit counting ancestor bloom filter with synchronized 64-bit fast-path mask.
///
/// Supports `O(1)` `push_element` and `pop_element` during top-down incremental tree
/// traversal using 256 saturating `u8` counters. A selector whose [`SelectorBloomKey`]
/// requires bits absent from `mask256` is rejected in 4 bitwise ANDs without ever
/// walking the DOM ancestor chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AncestorBloomFilter {
    counters: [u8; 256],
    mask256: [u64; 4],
    compact64: BloomFilter64,
    depth: usize,
}

impl Default for AncestorBloomFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl AncestorBloomFilter {
    /// Creates an empty 256-bit counting ancestor bloom filter.
    pub const fn new() -> Self {
        Self {
            counters: [0; 256],
            mask256: [0; 4],
            compact64: BloomFilter64::new(),
            depth: 0,
        }
    }

    /// Clears all counters and resets both 256-bit and 64-bit masks.
    pub fn clear(&mut self) {
        self.counters = [0; 256];
        self.mask256 = [0; 4];
        self.compact64.clear();
        self.depth = 0;
    }

    /// Builds an ancestor bloom filter containing all element ancestors strictly above `node`.
    ///
    /// Used when starting an incremental restyle mid-tree at a dirty subtree root.
    pub fn build_for_ancestors(dom: &DomTree, node: NodeId) -> Self {
        let mut filter = Self::new();
        let mut ancestors = Vec::new();
        let mut cur = dom.parent(node);
        while let Some(anc) = cur {
            if dom.node_type(anc) == Some(NodeType::Element) {
                ancestors.push(anc);
            }
            cur = dom.parent(anc);
        }
        for anc in ancestors.into_iter().rev() {
            filter.push_element(dom, anc);
        }
        filter
    }

    /// Inserts a precomputed 64-bit feature hash into the filter.
    #[inline]
    pub fn push_hash(&mut self, hash: u64) {
        let (a, b) = bloom_positions_256(hash);
        self.increment_slot(a);
        self.increment_slot(b);
        self.compact64.insert_hash(hash);
    }

    /// Removes a previously inserted 64-bit feature hash from the filter.
    #[inline]
    pub fn pop_hash(&mut self, hash: u64) {
        let (a, b) = bloom_positions_256(hash);
        self.decrement_slot(a);
        self.decrement_slot(b);
        self.compact64.remove_hash(hash);
    }

    #[inline]
    fn increment_slot(&mut self, idx: usize) {
        let c = self.counters[idx];
        if c < u8::MAX {
            self.counters[idx] = c + 1;
        }
        self.mask256[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    fn decrement_slot(&mut self, idx: usize) {
        let c = self.counters[idx];
        if c > 0 && c < u8::MAX {
            let next = c - 1;
            self.counters[idx] = next;
            if next == 0 {
                self.mask256[idx >> 6] &= !(1u64 << (idx & 63));
            }
        }
    }

    /// Pushes a tag name into the filter.
    #[inline]
    pub fn push_tag(&mut self, tag: &str) {
        self.push_hash(hash_bloom_tag(tag));
    }

    /// Pops a tag name from the filter.
    #[inline]
    pub fn pop_tag(&mut self, tag: &str) {
        self.pop_hash(hash_bloom_tag(tag));
    }

    /// Pushes an element ID into the filter.
    #[inline]
    pub fn push_id(&mut self, id: &str) {
        self.push_hash(hash_bloom_id(id));
    }

    /// Pops an element ID from the filter.
    #[inline]
    pub fn pop_id(&mut self, id: &str) {
        self.pop_hash(hash_bloom_id(id));
    }

    /// Pushes a CSS class token into the filter.
    #[inline]
    pub fn push_class(&mut self, class: &str) {
        self.push_hash(hash_bloom_class(class));
    }

    /// Pops a CSS class token from the filter.
    #[inline]
    pub fn pop_class(&mut self, class: &str) {
        self.pop_hash(hash_bloom_class(class));
    }

    /// Pushes an attribute name (and exact value if short) into the filter.
    #[inline]
    pub fn push_attribute(&mut self, name: &str, value: &str) {
        self.push_hash(hash_bloom_attr_name(name));
        if value.len() <= BLOOM_ATTR_VALUE_MAX {
            self.push_hash(hash_bloom_attr_exact(name, value));
        }
    }

    /// Pops an attribute name (and exact value if short) from the filter.
    #[inline]
    pub fn pop_attribute(&mut self, name: &str, value: &str) {
        self.pop_hash(hash_bloom_attr_name(name));
        if value.len() <= BLOOM_ATTR_VALUE_MAX {
            self.pop_hash(hash_bloom_attr_exact(name, value));
        }
    }

    /// Pushes all tag, ID, class, and attribute features of a DOM element.
    pub fn push_element(&mut self, dom: &DomTree, node: NodeId) {
        let Some(node_ref) = dom.get_node(node) else {
            return;
        };
        let NodeData::Element(ref elem) = node_ref.data else {
            return;
        };
        self.push_tag(&elem.tag_name);
        for (name, value) in &elem.attributes {
            if name.eq_ignore_ascii_case("id") {
                if !value.is_empty() {
                    self.push_id(value);
                }
            } else if name.eq_ignore_ascii_case("class") {
                for cls in value.split_ascii_whitespace() {
                    self.push_class(cls);
                }
            } else {
                self.push_attribute(name, value);
            }
        }
        self.depth += 1;
    }

    /// Pops all tag, ID, class, and attribute features of a previously pushed DOM element.
    pub fn pop_element(&mut self, dom: &DomTree, node: NodeId) {
        let Some(node_ref) = dom.get_node(node) else {
            return;
        };
        let NodeData::Element(ref elem) = node_ref.data else {
            return;
        };
        self.pop_tag(&elem.tag_name);
        for (name, value) in &elem.attributes {
            if name.eq_ignore_ascii_case("id") {
                if !value.is_empty() {
                    self.pop_id(value);
                }
            } else if name.eq_ignore_ascii_case("class") {
                for cls in value.split_ascii_whitespace() {
                    self.pop_class(cls);
                }
            } else {
                self.pop_attribute(name, value);
            }
        }
        self.depth = self.depth.saturating_sub(1);
    }

    /// `O(1)` 256-bit ancestor bloom test.
    ///
    /// Returns `false` if `key` is guaranteed not to match any ancestor currently in the
    /// filter (zero false negatives).
    #[inline]
    pub const fn might_match(&self, key: &SelectorBloomKey) -> bool {
        (self.mask256[0] & key.mask256[0]) == key.mask256[0]
            && (self.mask256[1] & key.mask256[1]) == key.mask256[1]
            && (self.mask256[2] & key.mask256[2]) == key.mask256[2]
            && (self.mask256[3] & key.mask256[3]) == key.mask256[3]
    }

    /// `O(1)` 64-bit compact ancestor bloom test.
    #[inline]
    pub const fn might_match_64(&self, key: &SelectorBloomKey) -> bool {
        self.compact64.might_match(key)
    }

    /// Tests whether a raw feature hash is potentially present in the 256-bit filter.
    #[inline]
    pub const fn might_contain_hash(&self, hash: u64) -> bool {
        let (a, b) = bloom_positions_256(hash);
        ((self.mask256[a >> 6] >> (a & 63)) & 1) == 1
            && ((self.mask256[b >> 6] >> (b & 63)) & 1) == 1
    }

    /// Returns the raw 256-bit ancestor bloom bitmask.
    #[inline]
    pub const fn mask256(&self) -> [u64; 4] {
        self.mask256
    }

    /// Returns a reference to the synchronized 64-bit counting filter.
    #[inline]
    pub fn compact_64(&self) -> &BloomFilter64 {
        &self.compact64
    }

    /// Number of ancestor elements currently pushed onto the filter.
    #[inline]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    /// Fraction of the 256 bits currently set in `[0.0, 1.0]`.
    pub fn fill_ratio(&self) -> f64 {
        let bits = self.mask256[0].count_ones()
            + self.mask256[1].count_ones()
            + self.mask256[2].count_ones()
            + self.mask256[3].count_ones();
        bits as f64 / 256.0
    }

    /// Number of counter slots that have saturated at `u8::MAX`.
    pub fn saturated_slots(&self) -> usize {
        self.counters.iter().filter(|&&c| c == u8::MAX).count()
    }
}

/// Manages a stack of pushed ancestor [`NodeId`]s paired with an [`AncestorBloomFilter`]
/// so iterative/recursive DOM walks always pop in exact LIFO order.
#[derive(Debug, Clone, Default)]
pub struct AncestorBloomStack {
    filter: AncestorBloomFilter,
    stack: Vec<NodeId>,
}

impl AncestorBloomStack {
    /// Creates an empty ancestor bloom stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Initializes the stack with all element ancestors strictly above `node`.
    pub fn for_node(dom: &DomTree, node: NodeId) -> Self {
        let mut ancestors = Vec::new();
        let mut cur = dom.parent(node);
        while let Some(anc) = cur {
            if dom.node_type(anc) == Some(NodeType::Element) {
                ancestors.push(anc);
            }
            cur = dom.parent(anc);
        }
        ancestors.reverse();
        let mut out = Self::new();
        for anc in ancestors {
            out.push(dom, anc);
        }
        out
    }

    /// Pushes an element onto the ancestor stack and filter.
    pub fn push(&mut self, dom: &DomTree, node: NodeId) {
        self.filter.push_element(dom, node);
        self.stack.push(node);
    }

    /// Pops the most recently pushed element from both stack and filter.
    pub fn pop(&mut self, dom: &DomTree) -> Option<NodeId> {
        let node = self.stack.pop()?;
        self.filter.pop_element(dom, node);
        Some(node)
    }

    /// Pops elements until `self.stack.len() == target_depth`.
    pub fn truncate(&mut self, dom: &DomTree, target_depth: usize) {
        while self.stack.len() > target_depth {
            self.pop(dom);
        }
    }

    /// Returns a reference to the underlying [`AncestorBloomFilter`].
    #[inline]
    pub fn filter(&self) -> &AncestorBloomFilter {
        &self.filter
    }

    /// Current ancestor stack depth.
    #[inline]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }
}

// ============================================================================
// Section 4: Style Diff Classification Engine
// ============================================================================

/// Minimum rendering pipeline stage required after an element's computed style changes.
///
/// Ordered from cheapest (`None`) to most expensive (`ReattachRequired`) so callers can
/// combine diffs across a subtree with [`StyleDiff::combine`] / `Ord::max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum StyleDiff {
    /// Computed style is identical — skip layout, paint, and compositor updates.
    #[default]
    None = 0,
    /// Only GPU-compositable properties changed (e.g. `opacity`, `transform`, `filter`,
    /// `clip-path`, `backdrop-filter`). Skips BOTH layout AND main-thread repaint!
    CompositorOnly = 1,
    /// Visual paint properties changed (e.g. `color`, `background-color`, `box-shadow`,
    /// `border-color`, `border-radius`, `outline`, `visibility`). Skips layout!
    RepaintOnly = 2,
    /// Geometry, sizing, spacing, typography, flex/grid, or flow properties changed.
    /// Requires layout recomputation and repaint.
    RelayoutRequired = 3,
    /// Structural box-tree properties changed (e.g. `display`, positioning scheme,
    /// generated `content`, table box type). Requires layout box reattachment.
    ReattachRequired = 4,
}

impl StyleDiff {
    /// Returns the more severe of two [`StyleDiff`] classifications.
    #[inline]
    pub const fn combine(self, other: Self) -> Self {
        if (self as u8) >= (other as u8) {
            self
        } else {
            other
        }
    }

    /// True if any visual or structural work is required.
    #[inline]
    pub const fn is_change(self) -> bool {
        !matches!(self, Self::None)
    }

    /// True if the compositor must update layer properties.
    #[inline]
    pub const fn needs_compositor(self) -> bool {
        !matches!(self, Self::None)
    }

    /// True if main-thread paint/display-list rebuild is needed.
    #[inline]
    pub const fn needs_repaint(self) -> bool {
        (self as u8) >= (Self::RepaintOnly as u8)
    }

    /// True if layout geometry must be recomputed.
    #[inline]
    pub const fn needs_layout(self) -> bool {
        (self as u8) >= (Self::RelayoutRequired as u8)
    }

    /// True if the layout box subtree must be torn down and rebuilt.
    #[inline]
    pub const fn needs_reattach(self) -> bool {
        matches!(self, Self::ReattachRequired)
    }

    /// True when the change can be serviced entirely on the GPU compositor thread.
    #[inline]
    pub const fn is_compositor_only(self) -> bool {
        matches!(self, Self::CompositorOnly)
    }
}

/// Granular category bitflags indicating which CSS property groups changed between two
/// [`ComputedValues`] snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct StyleDiffFlags(u32);

impl StyleDiffFlags {
    pub const NONE: Self = Self(0);
    pub const OPACITY: Self = Self(1 << 0);
    pub const TRANSFORM: Self = Self(1 << 1);
    pub const FILTER: Self = Self(1 << 2);
    pub const CLIP_PATH: Self = Self(1 << 3);
    pub const COLOR: Self = Self(1 << 4);
    pub const BACKGROUND: Self = Self(1 << 5);
    pub const BORDER_VISUAL: Self = Self(1 << 6);
    pub const OUTLINE: Self = Self(1 << 7);
    pub const SHADOW: Self = Self(1 << 8);
    pub const VISIBILITY: Self = Self(1 << 9);
    pub const STACKING_CONTEXT: Self = Self(1 << 10);
    pub const BLEND_AND_MASK: Self = Self(1 << 11);
    pub const SVG_PAINT: Self = Self(1 << 12);
    pub const BOX_MODEL: Self = Self(1 << 13);
    pub const SIZING: Self = Self(1 << 14);
    pub const TYPOGRAPHY: Self = Self(1 << 15);
    pub const FLEX_LAYOUT: Self = Self(1 << 16);
    pub const GRID_LAYOUT: Self = Self(1 << 17);
    pub const POSITION_OFFSETS: Self = Self(1 << 18);
    pub const OVERFLOW: Self = Self(1 << 19);
    pub const FLOAT_CLEAR: Self = Self(1 << 20);
    pub const TABLE_LAYOUT: Self = Self(1 << 21);
    pub const DISPLAY_STRUCTURE: Self = Self(1 << 22);
    pub const POSITION_SCHEME: Self = Self(1 << 23);
    pub const GENERATED_CONTENT: Self = Self(1 << 24);
    pub const INHERITED_CHANGED: Self = Self(1 << 25);

    /// True when no difference flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// True when all bits in `other` are set.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when any bit in `other` is set.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Sets all bits from `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Raw bitmask representation.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Detailed diff report between an element's previous and new [`ComputedValues`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StyleDiffReport {
    /// Coarse pipeline invalidation level.
    pub diff: StyleDiff,
    /// Granular category bitflags.
    pub flags: StyleDiffFlags,
    /// True when any CSS-inherited property changed (so children must be visited).
    pub inherited_changed: bool,
    /// True when `creates_stacking_context()` transitioned between `false` and `true`.
    pub stacking_context_changed: bool,
}

#[inline]
fn f32_ne(a: f32, b: f32) -> bool {
    if a.is_nan() && b.is_nan() {
        false
    } else {
        (a - b).abs() > 1e-5
    }
}

#[inline]
fn opt_f32_ne(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(x), Some(y)) => f32_ne(x, y),
        _ => true,
    }
}

#[inline]
fn opt_shadow_ne(
    a: Option<(f32, f32, f32, Rgba)>,
    b: Option<(f32, f32, f32, Rgba)>,
) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some((ax, ay, ab, ac)), Some((bx, by, bb, bc))) => {
            f32_ne(ax, bx) || f32_ne(ay, by) || f32_ne(ab, bb) || ac != bc
        }
        _ => true,
    }
}

#[inline]
fn transform2d_ne(a: &Transform2d, b: &Transform2d) -> bool {
    f32_ne(a.tx, b.tx)
        || f32_ne(a.ty, b.ty)
        || f32_ne(a.scale_x, b.scale_x)
        || f32_ne(a.scale_y, b.scale_y)
}

/// Returns true if any CSS-inherited property differs between `old` and `new`.
///
/// When `inherited_properties_changed(old, new) == false` and no descendant invalidation
/// set is queued on an element, the incremental restyle scheduler can safely prune the
/// element's entire clean subtree.
pub fn inherited_properties_changed(old: &ComputedValues, new: &ComputedValues) -> bool {
    old.color != new.color
        || f32_ne(old.font_size, new.font_size)
        || old.font_weight != new.font_weight
        || old.font_style_italic != new.font_style_italic
        || old.font_family != new.font_family
        || f32_ne(old.letter_spacing, new.letter_spacing)
        || f32_ne(old.word_spacing, new.word_spacing)
        || old.white_space != new.white_space
        || old.text_transform != new.text_transform
        || old.text_align != new.text_align
        || f32_ne(old.line_height, new.line_height)
        || opt_f32_ne(old.line_height_factor, new.line_height_factor)
        || old.visibility_hidden != new.visibility_hidden
        || old.pointer_events_none != new.pointer_events_none
        || old.list_style_none != new.list_style_none
        || old.overflow_wrap != new.overflow_wrap
        || old.word_break != new.word_break
        || old.direction != new.direction
        || old.text_indent != new.text_indent
        || opt_shadow_ne(old.text_shadow, new.text_shadow)
        || old.color_scheme_dark != new.color_scheme_dark
        || old.accent_color != new.accent_color
        || old.text_fill_color != new.text_fill_color
        || old.vertical_writing_mode != new.vertical_writing_mode
        || f32_ne(old.border_spacing_h, new.border_spacing_h)
        || f32_ne(old.border_spacing_v, new.border_spacing_v)
        || old.border_collapse != new.border_collapse
        || f32_ne(old.perspective, new.perspective)
        || old.svg_fill != new.svg_fill
        || old.svg_stroke != new.svg_stroke
        || old.svg_stop_color != new.svg_stop_color
}

/// Computes the coarse [`StyleDiff`] between two [`ComputedValues`] instances.
pub fn compute_style_diff(old: &ComputedValues, new: &ComputedValues) -> StyleDiff {
    compute_style_diff_detailed(old, new).diff
}

/// Computes a detailed [`StyleDiffReport`] classifying every changed property category
/// between `old` and `new`.
pub fn compute_style_diff_detailed(old: &ComputedValues, new: &ComputedValues) -> StyleDiffReport {
    let mut flags = StyleDiffFlags::NONE;
    let mut diff = StyleDiff::None;

    let inherited_changed = inherited_properties_changed(old, new);
    if inherited_changed {
        flags.insert(StyleDiffFlags::INHERITED_CHANGED);
    }

    let stacking_context_changed = old.creates_stacking_context() != new.creates_stacking_context();
    if stacking_context_changed {
        flags.insert(StyleDiffFlags::STACKING_CONTEXT);
    }

    // 1. Reattach-level structural properties (box tree creation / removal / type change)
    if old.display != new.display
        || old.is_grid != new.is_grid
        || old.flow_root != new.flow_root
        || old.inline_table != new.inline_table
        || old.table_group != new.table_group
        || old.webkit_box != new.webkit_box
        || old.svg_inner != new.svg_inner
    {
        flags.insert(StyleDiffFlags::DISPLAY_STRUCTURE);
        diff = diff.combine(StyleDiff::ReattachRequired);
    }

    if old.position != new.position {
        flags.insert(StyleDiffFlags::POSITION_SCHEME);
        let structural_pos_change = matches!(
            (old.position, new.position),
            (Position::Static | Position::Relative, Position::Absolute | Position::Fixed | Position::Sticky)
                | (Position::Absolute | Position::Fixed | Position::Sticky, Position::Static | Position::Relative)
                | (Position::Absolute, Position::Fixed)
                | (Position::Fixed, Position::Absolute)
        );
        if structural_pos_change {
            diff = diff.combine(StyleDiff::ReattachRequired);
        } else {
            diff = diff.combine(StyleDiff::RelayoutRequired);
        }
    }

    if old.content != new.content {
        flags.insert(StyleDiffFlags::GENERATED_CONTENT);
        diff = diff.combine(StyleDiff::ReattachRequired);
    }

    // 2. Layout-affecting properties (box model, sizing, typography, flex, grid, offsets, overflow)
    if old.margin_top != new.margin_top
        || old.margin_right != new.margin_right
        || old.margin_bottom != new.margin_bottom
        || old.margin_left != new.margin_left
        || old.padding_top != new.padding_top
        || old.padding_right != new.padding_right
        || old.padding_bottom != new.padding_bottom
        || old.padding_left != new.padding_left
        || f32_ne(old.border_top_width, new.border_top_width)
        || f32_ne(old.border_right_width, new.border_right_width)
        || f32_ne(old.border_bottom_width, new.border_bottom_width)
        || f32_ne(old.border_left_width, new.border_left_width)
        || old.border_styles != new.border_styles
        || old.box_sizing_border_box != new.box_sizing_border_box
    {
        flags.insert(StyleDiffFlags::BOX_MODEL);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.width != new.width
        || old.height != new.height
        || old.min_width != new.min_width
        || old.max_width != new.max_width
        || old.min_height != new.min_height
        || old.max_height != new.max_height
        || f32_ne(old.aspect_ratio, new.aspect_ratio)
        || old.min_width_fit_content != new.min_width_fit_content
        || old.width_fit_content != new.width_fit_content
        || old.min_height_content != new.min_height_content
        || old.max_height_content != new.max_height_content
        || old.object_fit != new.object_fit
        || old.object_position != new.object_position
    {
        flags.insert(StyleDiffFlags::SIZING);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if f32_ne(old.font_size, new.font_size)
        || old.font_weight != new.font_weight
        || old.font_style_italic != new.font_style_italic
        || old.font_family != new.font_family
        || f32_ne(old.letter_spacing, new.letter_spacing)
        || f32_ne(old.word_spacing, new.word_spacing)
        || old.white_space != new.white_space
        || old.text_transform != new.text_transform
        || old.text_align != new.text_align
        || f32_ne(old.line_height, new.line_height)
        || opt_f32_ne(old.line_height_factor, new.line_height_factor)
        || old.vertical_align != new.vertical_align
        || old.text_overflow != new.text_overflow
        || old.line_clamp != new.line_clamp
        || old.line_clamp_auto != new.line_clamp_auto
        || old.overflow_wrap != new.overflow_wrap
        || old.word_break != new.word_break
        || old.direction != new.direction
        || old.text_indent != new.text_indent
        || old.vertical_writing_mode != new.vertical_writing_mode
    {
        flags.insert(StyleDiffFlags::TYPOGRAPHY);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.flex_direction_column != new.flex_direction_column
        || old.flex_reverse != new.flex_reverse
        || old.flex_wrap != new.flex_wrap
        || old.flex_wrap_balance != new.flex_wrap_balance
        || old.flex_wrap_reverse != new.flex_wrap_reverse
        || f32_ne(old.flex_grow, new.flex_grow)
        || f32_ne(old.flex_shrink, new.flex_shrink)
        || old.flex_shrink_zero != new.flex_shrink_zero
        || old.flex_basis != new.flex_basis
        || old.flex_order != new.flex_order
        || old.justify_center != new.justify_center
        || old.justify_space_between != new.justify_space_between
        || old.justify_space_around != new.justify_space_around
        || old.justify_space_evenly != new.justify_space_evenly
        || old.justify_end != new.justify_end
        || old.align_center != new.align_center
        || old.align_end != new.align_end
        || old.align_start != new.align_start
        || old.align_items_baseline != new.align_items_baseline
        || old.align_content_center != new.align_content_center
        || old.align_content_end != new.align_content_end
        || old.align_content_start != new.align_content_start
        || old.align_content_space_between != new.align_content_space_between
        || old.align_content_space_around != new.align_content_space_around
        || old.align_self != new.align_self
        || old.justify_self != new.justify_self
        || f32_ne(old.gap, new.gap)
        || f32_ne(old.row_gap, new.row_gap)
        || f32_ne(old.column_gap, new.column_gap)
        || opt_f32_ne(old.row_gap_pct, new.row_gap_pct)
        || opt_f32_ne(old.column_gap_pct, new.column_gap_pct)
    {
        flags.insert(StyleDiffFlags::FLEX_LAYOUT);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.grid_auto_flow_column != new.grid_auto_flow_column
        || old.grid_auto_flow_dense != new.grid_auto_flow_dense
        || old.grid_cols != new.grid_cols
        || old.grid_tracks != new.grid_tracks
        || old.grid_rows != new.grid_rows
        || old.grid_auto_columns != new.grid_auto_columns
        || old.grid_template_areas != new.grid_template_areas
        || old.grid_area != new.grid_area
        || f32_ne(old.grid_auto_fit_min, new.grid_auto_fit_min)
        || old.grid_col_span != new.grid_col_span
        || old.grid_col_start != new.grid_col_start
        || old.grid_col_end != new.grid_col_end
        || old.grid_row_span != new.grid_row_span
        || old.grid_row_start != new.grid_row_start
        || old.grid_row_end != new.grid_row_end
        || old.justify_items_center != new.justify_items_center
        || old.justify_items_end != new.justify_items_end
    {
        flags.insert(StyleDiffFlags::GRID_LAYOUT);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.top != new.top
        || old.right != new.right
        || old.bottom != new.bottom
        || old.left != new.left
    {
        flags.insert(StyleDiffFlags::POSITION_OFFSETS);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.overflow_hidden != new.overflow_hidden
        || old.overflow_x_scroll != new.overflow_x_scroll
        || old.overflow_x != new.overflow_x
        || old.overflow_y != new.overflow_y
        || old.overflow_visible_declared != new.overflow_visible_declared
    {
        flags.insert(StyleDiffFlags::OVERFLOW);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if old.float_active != new.float_active
        || old.float_mode != new.float_mode
        || old.clear != new.clear
    {
        flags.insert(StyleDiffFlags::FLOAT_CLEAR);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    if f32_ne(old.border_spacing_h, new.border_spacing_h)
        || f32_ne(old.border_spacing_v, new.border_spacing_v)
        || old.border_collapse != new.border_collapse
        || old.table_layout_fixed != new.table_layout_fixed
        || old.list_style_none != new.list_style_none
    {
        flags.insert(StyleDiffFlags::TABLE_LAYOUT);
        diff = diff.combine(StyleDiff::RelayoutRequired);
    }

    // 3. Paint-only visual properties (skips layout!)
    if old.color != new.color
        || old.text_fill_color != new.text_fill_color
        || old.text_decoration_underline != new.text_decoration_underline
        || old.accent_color != new.accent_color
        || old.caret_color != new.caret_color
        || old.color_scheme_dark != new.color_scheme_dark
    {
        flags.insert(StyleDiffFlags::COLOR);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if old.background_color != new.background_color
        || old.background_size != new.background_size
        || old.background_position != new.background_position
        || old.background_repeat != new.background_repeat
        || old.background_image != new.background_image
        || old.background_image_url != new.background_image_url
        || old.bg != new.bg
        || old.background_clip_text != new.background_clip_text
        || old.contain_paint != new.contain_paint
        || old.contain_style != new.contain_style
        || old.contain_layout != new.contain_layout
    {
        flags.insert(StyleDiffFlags::BACKGROUND);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if old.border_colors != new.border_colors
        || f32_ne(old.border_radius, new.border_radius)
        || f32_ne(old.border_radius_pct, new.border_radius_pct)
        || old.corner_radii != new.corner_radii
    {
        flags.insert(StyleDiffFlags::BORDER_VISUAL);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if f32_ne(old.outline_width, new.outline_width)
        || old.outline_style != new.outline_style
        || old.outline_auto != new.outline_auto
        || old.outline_color_auto != new.outline_color_auto
        || old.outline_offset_inset != new.outline_offset_inset
        || old.outline_color != new.outline_color
        || f32_ne(old.outline_offset, new.outline_offset)
    {
        flags.insert(StyleDiffFlags::OUTLINE);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if opt_shadow_ne(old.box_shadow, new.box_shadow)
        || old.box_shadows != new.box_shadows
        || opt_shadow_ne(old.text_shadow, new.text_shadow)
    {
        flags.insert(StyleDiffFlags::SHADOW);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if old.visibility_hidden != new.visibility_hidden
        || old.offscreen_hidden != new.offscreen_hidden
        || old.z_index != new.z_index
        || old.isolation_isolate != new.isolation_isolate
        || old.will_change_stacking != new.will_change_stacking
        || old.will_change_backdrop_root != new.will_change_backdrop_root
        || old.pointer_events_none != new.pointer_events_none
        || old.appearance_none != new.appearance_none
    {
        flags.insert(StyleDiffFlags::VISIBILITY);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if old.mix_blend_mode != new.mix_blend_mode
        || old.mask_image_url != new.mask_image_url
        || old.mask != new.mask
        || old.mask_size != new.mask_size
        || old.mask_position != new.mask_position
        || old.mask_repeat != new.mask_repeat
    {
        flags.insert(StyleDiffFlags::BLEND_AND_MASK);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    if old.svg_fill != new.svg_fill
        || old.svg_stroke != new.svg_stroke
        || old.svg_stop_color != new.svg_stop_color
        || old.svg_decls != new.svg_decls
    {
        flags.insert(StyleDiffFlags::SVG_PAINT);
        diff = diff.combine(StyleDiff::RepaintOnly);
    }

    // 4. Compositor-only GPU properties (skips BOTH layout AND main-thread repaint!)
    if f32_ne(old.opacity, new.opacity) {
        flags.insert(StyleDiffFlags::OPACITY);
        diff = diff.combine(StyleDiff::CompositorOnly);
    }

    if transform2d_ne(&old.transform, &new.transform)
        || old.transform_ops != new.transform_ops
        || old.transform_origin != new.transform_origin
        || old.transform_origin_set != new.transform_origin_set
        || old.transform_box != new.transform_box
        || old.indiv_translate != new.indiv_translate
        || old.indiv_rotate != new.indiv_rotate
        || old.indiv_scale != new.indiv_scale
        || f32_ne(old.perspective, new.perspective)
        || f32_ne(old.parent_perspective, new.parent_perspective)
        || old.backface_hidden != new.backface_hidden
        || old.transform_offscreen != new.transform_offscreen
    {
        flags.insert(StyleDiffFlags::TRANSFORM);
        diff = diff.combine(StyleDiff::CompositorOnly);
    }

    if f32_ne(old.blur_radius, new.blur_radius)
        || old.filters != new.filters
        || f32_ne(old.backdrop_blur_radius, new.backdrop_blur_radius)
        || old.backdrop_filters != new.backdrop_filters
    {
        flags.insert(StyleDiffFlags::FILTER);
        diff = diff.combine(StyleDiff::CompositorOnly);
    }

    if old.clip_path != new.clip_path {
        flags.insert(StyleDiffFlags::CLIP_PATH);
        diff = diff.combine(StyleDiff::CompositorOnly);
    }

    StyleDiffReport {
        diff,
        flags,
        inherited_changed,
        stacking_context_changed,
    }
}

// ============================================================================
// Section 5: Sound LRU Style-Sharing Candidate Cache
// ============================================================================

/// Reason an element is or is not eligible for sibling style sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StyleSharingEligibility {
    /// Element can safely look up and insert into the style-sharing cache.
    Eligible,
    /// Element is not a DOM Element node.
    NotAnElement,
    /// Element has a non-empty inline `style="..."` attribute.
    HasInlineStyle,
    /// Element has an `id` that is targeted by a CSS `#id` rule.
    HasReferencedId,
    /// Element is a shadow host or shadow node.
    ShadowBoundary,
    /// Active stylesheets contain positional (`:nth-child`, `:first-child`) or sibling
    /// (`+`, `~`) rules that make sibling sharing unsound for this element.
    UnsafeStructuralRules,
    /// Active stylesheets contain `:has(...)` relational selectors.
    UnsafeRelationalHas,
}

impl StyleSharingEligibility {
    /// True when style sharing is sound for this element.
    #[inline]
    pub const fn is_eligible(self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// Canonical lookup key for [`StyleSharingCache`].
///
/// Two elements with identical [`StyleSharingKey`] under the same stylesheet epoch and
/// parent `Arc<ComputedValues>` pointer are guaranteed to match the exact same CSS rules
/// and inherit the exact same parent values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleSharingKey {
    /// Lowercased element tag name.
    pub tag_name: String,
    /// Element XML/HTML namespace.
    pub namespace: Namespace,
    /// Exact pointer identity (`Arc::as_ptr(...) as usize`) of the parent's `ComputedValues`,
    /// or `0` for the document root element.
    pub parent_style_ptr: usize,
    /// 256-bit ancestor bloom mask so style sharing never crosses changed ancestor selectors.
    pub ancestor_bloom_mask: [u64; 4],
    /// Sorted, deduplicated CSS class tokens.
    pub classes: Vec<String>,
    /// Sorted `(lowercased_attr_name, attr_value)` pairs for attributes referenced by CSS rules
    /// (excluding `class`, `id`, and `style`).
    pub relevant_attributes: Vec<(String, String)>,
    /// Active dynamic pseudo-class bitflags on this element.
    pub pseudo_state: PseudoStateFlags,
    /// Whether this element is empty (no child nodes), recorded when `:empty` rules exist.
    pub is_empty_node: bool,
    /// Precomputed 64-bit fingerprint for `O(1)` bucket lookup.
    pub fingerprint: u64,
}

impl StyleSharingKey {
    /// Constructs a [`StyleSharingKey`] for a DOM element if it is eligible for sharing.
    pub fn from_element(
        dom: &DomTree,
        node: NodeId,
        parent_style_ptr: usize,
        pseudo_state: PseudoStateFlags,
        safety: &RuleSharingSafety,
    ) -> Result<Self, StyleSharingEligibility> {
        Self::from_element_with_bloom(dom, node, parent_style_ptr, [0; 4], pseudo_state, safety)
    }

    /// Constructs a [`StyleSharingKey`] including the 256-bit ancestor bloom mask.
    pub fn from_element_with_bloom(
        dom: &DomTree,
        node: NodeId,
        parent_style_ptr: usize,
        ancestor_bloom_mask: [u64; 4],
        pseudo_state: PseudoStateFlags,
        safety: &RuleSharingSafety,
    ) -> Result<Self, StyleSharingEligibility> {
        if safety.has_relational_has {
            return Err(StyleSharingEligibility::UnsafeRelationalHas);
        }
        if safety.has_positional_pseudos || safety.has_sibling_combinators {
            return Err(StyleSharingEligibility::UnsafeStructuralRules);
        }
        if dom.is_shadow_host(node) || dom.is_shadow_node(node) {
            return Err(StyleSharingEligibility::ShadowBoundary);
        }

        let Some(node_ref) = dom.get_node(node) else {
            return Err(StyleSharingEligibility::NotAnElement);
        };
        let NodeData::Element(ref elem) = node_ref.data else {
            return Err(StyleSharingEligibility::NotAnElement);
        };

        let mut classes = Vec::new();
        let mut relevant_attributes = Vec::new();

        for (name, value) in &elem.attributes {
            if name.eq_ignore_ascii_case("style") {
                if !value.trim().is_empty() {
                    return Err(StyleSharingEligibility::HasInlineStyle);
                }
            } else if name.eq_ignore_ascii_case("id") {
                if !value.is_empty() && safety.is_id_referenced(value) {
                    return Err(StyleSharingEligibility::HasReferencedId);
                }
            } else if name.eq_ignore_ascii_case("class") {
                for tok in value.split_ascii_whitespace() {
                    classes.push(tok.to_string());
                }
            } else if safety.is_attribute_referenced(name) {
                relevant_attributes.push((name.to_ascii_lowercase(), value.clone()));
            }
        }

        classes.sort();
        classes.dedup();
        relevant_attributes.sort();

        let is_empty_node = safety.has_empty_pseudo && node_ref.first_child.is_none();
        let tag_name = elem.tag_name.to_ascii_lowercase();
        let namespace = elem.namespace;

        let fingerprint = compute_sharing_fingerprint(
            &tag_name,
            namespace,
            parent_style_ptr,
            ancestor_bloom_mask,
            &classes,
            &relevant_attributes,
            pseudo_state,
            is_empty_node,
        );

        Ok(Self {
            tag_name,
            namespace,
            parent_style_ptr,
            ancestor_bloom_mask,
            classes,
            relevant_attributes,
            pseudo_state,
            is_empty_node,
            fingerprint,
        })
    }

    /// Creates a key directly from explicit parts (useful for unit inspection and testing).
    pub fn from_parts(
        tag_name: impl Into<String>,
        namespace: Namespace,
        parent_style_ptr: usize,
        mut classes: Vec<String>,
        mut relevant_attributes: Vec<(String, String)>,
        pseudo_state: PseudoStateFlags,
        is_empty_node: bool,
    ) -> Self {
        let tag_name = tag_name.into().to_ascii_lowercase();
        classes.sort();
        classes.dedup();
        for (k, _) in &mut relevant_attributes {
            *k = k.to_ascii_lowercase();
        }
        relevant_attributes.sort();
        let ancestor_bloom_mask = [0u64; 4];
        let fingerprint = compute_sharing_fingerprint(
            &tag_name,
            namespace,
            parent_style_ptr,
            ancestor_bloom_mask,
            &classes,
            &relevant_attributes,
            pseudo_state,
            is_empty_node,
        );
        Self {
            tag_name,
            namespace,
            parent_style_ptr,
            ancestor_bloom_mask,
            classes,
            relevant_attributes,
            pseudo_state,
            is_empty_node,
            fingerprint,
        }
    }
}

fn compute_sharing_fingerprint(
    tag_name: &str,
    namespace: Namespace,
    parent_style_ptr: usize,
    ancestor_bloom_mask: [u64; 4],
    classes: &[String],
    relevant_attributes: &[(String, String)],
    pseudo_state: PseudoStateFlags,
    is_empty_node: bool,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, byte: u8| {
        *h ^= byte as u64;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    let mix_u64 = |h: &mut u64, v: u64| {
        for b in v.to_le_bytes() {
            mix(h, b);
        }
    };

    for b in tag_name.bytes() {
        mix(&mut h, b);
    }
    mix(&mut h, 0xff);
    mix(
        &mut h,
        match namespace {
            Namespace::Html => 1,
            Namespace::Svg => 2,
            Namespace::MathMl => 3,
        },
    );
    mix_u64(&mut h, parent_style_ptr as u64);
    for w in ancestor_bloom_mask {
        mix_u64(&mut h, w);
    }
    mix_u64(&mut h, pseudo_state.bits() as u64);
    mix(&mut h, u8::from(is_empty_node));

    mix_u64(&mut h, classes.len() as u64);
    for cls in classes {
        for b in cls.bytes() {
            mix(&mut h, b);
        }
        mix(&mut h, 0xfe);
    }

    mix_u64(&mut h, relevant_attributes.len() as u64);
    for (k, v) in relevant_attributes {
        for b in k.bytes() {
            mix(&mut h, b);
        }
        mix(&mut h, b'=');
        for b in v.bytes() {
            mix(&mut h, b);
        }
        mix(&mut h, 0xfd);
    }

    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// A single cached candidate entry inside [`StyleSharingCache`].
#[derive(Debug, Clone)]
pub struct StyleSharingCandidate {
    /// Original element whose computed style produced this cache entry.
    pub source_node: NodeId,
    /// Canonical matching key.
    pub key: StyleSharingKey,
    /// Shared immutable computed style.
    pub style: Arc<ComputedValues>,
    /// Stylesheet/restyle epoch when this entry was inserted.
    pub epoch: u64,
    /// Number of times this candidate satisfied a lookup.
    pub hit_count: u64,
    /// Monotonic LRU access tick.
    pub last_used_tick: u64,
}

/// Telemetry counters for [`StyleSharingCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StyleSharingCacheStats {
    pub lookups: u64,
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evictions: u64,
    pub invalidations: u64,
}

impl StyleSharingCacheStats {
    /// Ratio of hits to total lookups in `[0.0, 1.0]`.
    pub fn hit_rate(&self) -> f64 {
        if self.lookups == 0 {
            0.0
        } else {
            self.hits as f64 / self.lookups as f64
        }
    }
}

/// Sound LRU style-sharing candidate cache for `O(1)` reuse of computed styles across
/// identical siblings (e.g. list items, table rows, repeated cards).
#[derive(Debug, Clone)]
pub struct StyleSharingCache {
    capacity: usize,
    entries: Vec<Option<StyleSharingCandidate>>,
    free_slots: Vec<usize>,
    buckets: HashMap<u64, Vec<usize>>,
    node_to_slot: HashMap<NodeId, usize>,
    tick: u64,
    epoch: u64,
    live_count: usize,
    stats: StyleSharingCacheStats,
}

impl Default for StyleSharingCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_SHARING_CACHE_CAPACITY)
    }
}

impl StyleSharingCache {
    /// Creates a new style-sharing cache with the default capacity (`128`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new style-sharing cache with the specified LRU capacity (minimum `1`).
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: Vec::with_capacity(cap),
            free_slots: Vec::new(),
            buckets: HashMap::with_capacity(cap),
            node_to_slot: HashMap::with_capacity(cap),
            tick: 0,
            epoch: 1,
            live_count: 0,
            stats: StyleSharingCacheStats::default(),
        }
    }

    /// Maximum number of cached candidates before LRU eviction occurs.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of currently live cached candidates.
    #[inline]
    pub fn len(&self) -> usize {
        self.live_count
    }

    /// True when no candidates are cached.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    /// Current cache epoch (incremented on stylesheet/viewport invalidation).
    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns cache statistics.
    #[inline]
    pub fn stats(&self) -> StyleSharingCacheStats {
        self.stats
    }

    /// Ratio of cache hits to total lookups in `[0.0, 1.0]`.
    #[inline]
    pub fn hit_rate(&self) -> f64 {
        self.stats.hit_rate()
    }

    /// Resets telemetry counters without clearing cached entries.
    pub fn reset_stats(&mut self) {
        self.stats = StyleSharingCacheStats::default();
    }

    /// Clears all cached entries and advances the epoch.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.free_slots.clear();
        self.buckets.clear();
        self.node_to_slot.clear();
        self.live_count = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Advances the epoch and drops all stale entries (e.g. when stylesheets change).
    pub fn invalidate_all(&mut self) {
        self.stats.invalidations += self.live_count as u64;
        self.clear();
    }

    /// Removes any cached entry produced by `node`.
    pub fn invalidate_node(&mut self, node: NodeId) -> bool {
        let Some(slot) = self.node_to_slot.remove(&node) else {
            return false;
        };
        self.remove_slot(slot);
        self.stats.invalidations += 1;
        true
    }

    /// Removes all cached entries referencing a specific parent `Arc<ComputedValues>` pointer.
    pub fn invalidate_parent_ptr(&mut self, parent_style_ptr: usize) -> usize {
        let mut to_remove = Vec::new();
        for (idx, entry_opt) in self.entries.iter().enumerate() {
            if let Some(entry) = entry_opt
                && entry.key.parent_style_ptr == parent_style_ptr
            {
                to_remove.push(idx);
            }
        }
        let count = to_remove.len();
        for idx in to_remove {
            self.remove_slot(idx);
        }
        self.stats.invalidations += count as u64;
        count
    }

    /// Looks up a matching `Arc<ComputedValues>` for `key` in `O(1)` amortized time.
    ///
    /// On a hit, updates the candidate's LRU tick and hit count and returns a cloned `Arc`.
    pub fn lookup(&mut self, key: &StyleSharingKey) -> Option<Arc<ComputedValues>> {
        self.stats.lookups += 1;
        let bucket = self.buckets.get(&key.fingerprint)?;

        let mut matched_slot = None;
        for &slot in bucket {
            if let Some(ref cand) = self.entries[slot]
                && cand.epoch == self.epoch
                && cand.key == *key
            {
                matched_slot = Some(slot);
                break;
            }
        }

        if let Some(slot) = matched_slot {
            self.tick = self.tick.wrapping_add(1);
            let tick = self.tick;
            if let Some(ref mut cand) = self.entries[slot] {
                cand.last_used_tick = tick;
                cand.hit_count += 1;
                self.stats.hits += 1;
                return Some(cand.style.clone());
            }
        }

        self.stats.misses += 1;
        None
    }

    /// Inserts a newly computed style candidate into the LRU cache.
    ///
    /// If an identical key already exists, updates it in place. If the cache is full,
    /// evicts the least-recently-used candidate first.
    pub fn insert(
        &mut self,
        source_node: NodeId,
        key: StyleSharingKey,
        style: Arc<ComputedValues>,
    ) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;

        // If an entry with the exact same key already exists, refresh it in place.
        if let Some(bucket) = self.buckets.get(&key.fingerprint) {
            for &slot in bucket {
                if let Some(ref mut cand) = self.entries[slot]
                    && cand.epoch == self.epoch
                    && cand.key == key
                {
                    let old_node = cand.source_node;
                    if old_node != source_node {
                        self.node_to_slot.remove(&old_node);
                        self.node_to_slot.insert(source_node, slot);
                    }
                    cand.source_node = source_node;
                    cand.style = style;
                    cand.last_used_tick = tick;
                    self.stats.inserts += 1;
                    return;
                }
            }
        }

        // Remove any previous entry associated with the same `source_node`.
        if let Some(old_slot) = self.node_to_slot.remove(&source_node) {
            self.remove_slot(old_slot);
        }

        // Evict LRU entry if at capacity.
        if self.live_count >= self.capacity {
            self.evict_lru();
        }

        let fp = key.fingerprint;
        let candidate = StyleSharingCandidate {
            source_node,
            key,
            style,
            epoch: self.epoch,
            hit_count: 0,
            last_used_tick: tick,
        };

        let slot = if let Some(free) = self.free_slots.pop() {
            self.entries[free] = Some(candidate);
            free
        } else {
            let idx = self.entries.len();
            self.entries.push(Some(candidate));
            idx
        };

        self.buckets.entry(fp).or_default().push(slot);
        self.node_to_slot.insert(source_node, slot);
        self.live_count += 1;
        self.stats.inserts += 1;
    }

    /// Evicts the least-recently-used candidate from the cache.
    fn evict_lru(&mut self) {
        let mut oldest_slot = None;
        let mut oldest_tick = u64::MAX;

        for (idx, entry_opt) in self.entries.iter().enumerate() {
            if let Some(entry) = entry_opt
                && entry.last_used_tick < oldest_tick
            {
                oldest_tick = entry.last_used_tick;
                oldest_slot = Some(idx);
            }
        }

        if let Some(slot) = oldest_slot {
            self.remove_slot(slot);
            self.stats.evictions += 1;
        }
    }

    fn remove_slot(&mut self, slot: usize) {
        let Some(removed) = self.entries[slot].take() else {
            return;
        };
        let fp = removed.key.fingerprint;
        if let Some(bucket) = self.buckets.get_mut(&fp) {
            bucket.retain(|&s| s != slot);
            if bucket.is_empty() {
                self.buckets.remove(&fp);
            }
        }
        if self.node_to_slot.get(&removed.source_node) == Some(&slot) {
            self.node_to_slot.remove(&removed.source_node);
        }
        self.free_slots.push(slot);
        self.live_count = self.live_count.saturating_sub(1);
    }
}

// ============================================================================
// Section 6: Dirty-Subtree Restyle Scheduler, Telemetry & Incremental Cascade
// ============================================================================

/// Per-node dirty bitflags driving minimal-subtree incremental style recalculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RestyleDirtyBits(u16);

impl RestyleDirtyBits {
    pub const CLEAN: Self = Self(0);
    /// This node's own style must be recomputed.
    pub const NEEDS_STYLE_RECALC: Self = Self(1 << 0);
    /// At least one descendant of this node needs style recalculation.
    pub const CHILD_NEEDS_STYLE_RECALC: Self = Self(1 << 1);
    /// Following siblings of this node must be evaluated against pending sibling sets.
    pub const NEEDS_SIBLING_INVALIDATION: Self = Self(1 << 2);
    /// This node and its entire descendant subtree must be restyled unconditionally.
    pub const SUBTREE_RECALC: Self = Self(1 << 3);
    /// Only inherited CSS properties changed on an ancestor; propagate down.
    pub const INHERITED_ONLY_RECALC: Self = Self(1 << 4);
    /// Dynamic pseudo-class state changed on this node.
    pub const PSEUDO_STATE_DIRTY: Self = Self(1 << 5);
    /// One or more descendant [`InvalidationSet`]s are queued on this node.
    pub const DESCENDANT_INVALIDATION_PENDING: Self = Self(1 << 6);
    /// Box-tree reattachment is required for this node.
    pub const NEEDS_REATTACH: Self = Self(1 << 7);

    /// True when no dirty bits are set.
    #[inline]
    pub const fn is_clean(self) -> bool {
        self.0 == 0
    }

    /// True when all bits in `other` are set.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when any bit in `other` is set.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Sets all bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clears all bits in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Returns the union of two dirty bitmasks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Raw bitmask representation.
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }
}

/// Dirty state and queued invalidation sets tracked per DOM node.
#[derive(Debug, Clone, Default)]
pub struct NodeDirtyState {
    /// Active dirty bitflags on this node.
    pub bits: RestyleDirtyBits,
    /// Descendant invalidation sets queued to be pushed down into this node's subtree.
    pub pending_descendant_sets: Vec<InvalidationSet>,
    /// Sibling invalidation sets queued to scan following siblings of this node.
    pub pending_sibling_sets: Vec<InvalidationSet>,
    /// Most recent [`StyleDiff`] computed for this node.
    pub last_diff: StyleDiff,
    /// Generation counter of the last restyle pass that visited this node.
    pub last_restyled_generation: u64,
}

impl NodeDirtyState {
    /// True when this node has any pending dirty flags or invalidation sets.
    #[inline]
    pub fn is_dirty(&self) -> bool {
        !self.bits.is_clean()
            || !self.pending_descendant_sets.is_empty()
            || !self.pending_sibling_sets.is_empty()
    }

    /// True when this node itself must recompute its style.
    #[inline]
    pub fn needs_self_recalc(&self) -> bool {
        self.bits.intersects(
            RestyleDirtyBits::NEEDS_STYLE_RECALC
                .union(RestyleDirtyBits::SUBTREE_RECALC)
                .union(RestyleDirtyBits::INHERITED_ONLY_RECALC),
        )
    }

    /// True when traversal must descend into this node's children.
    #[inline]
    pub fn has_dirty_descendants(&self) -> bool {
        self.bits.intersects(
            RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC
                .union(RestyleDirtyBits::SUBTREE_RECALC)
                .union(RestyleDirtyBits::DESCENDANT_INVALIDATION_PENDING),
        ) || !self.pending_descendant_sets.is_empty()
    }

    /// True when following siblings of this node need sibling invalidation evaluation.
    #[inline]
    pub fn needs_sibling_invalidation(&self) -> bool {
        self.bits.contains(RestyleDirtyBits::NEEDS_SIBLING_INVALIDATION)
            || !self.pending_sibling_sets.is_empty()
    }

    /// Queues a descendant invalidation set, deduplicating identical sets.
    pub fn queue_descendant_set(&mut self, set: InvalidationSet) {
        if set.whole_subtree_invalid() {
            self.bits.insert(RestyleDirtyBits::SUBTREE_RECALC);
            self.pending_descendant_sets.clear();
            return;
        }
        if !self.pending_descendant_sets.iter().any(|s| s == &set) {
            self.pending_descendant_sets.push(set);
        }
        self.bits
            .insert(RestyleDirtyBits::DESCENDANT_INVALIDATION_PENDING);
        self.bits.insert(RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC);
    }

    /// Queues a sibling invalidation set, deduplicating identical sets.
    pub fn queue_sibling_set(&mut self, set: InvalidationSet) {
        if !self.pending_sibling_sets.iter().any(|s| s == &set) {
            self.pending_sibling_sets.push(set);
        }
        self.bits
            .insert(RestyleDirtyBits::NEEDS_SIBLING_INVALIDATION);
    }

    /// Clears all dirty flags and pending invalidation queues after restyling.
    pub fn clear_dirty(&mut self) {
        self.bits = RestyleDirtyBits::CLEAN;
        self.pending_descendant_sets.clear();
        self.pending_sibling_sets.clear();
    }
}

/// Minimal execution plan generated by [`StyleInvalidationEngine::plan_restyle`] prior
/// to executing an incremental restyle pass.
#[derive(Debug, Clone, Default)]
pub struct RestylePlan {
    /// Highest-level dirty element roots where incremental work begins.
    pub dirty_roots: Vec<NodeId>,
    /// Minimal ordered set of element nodes scheduled to be visited.
    pub nodes_to_visit: Vec<NodeId>,
    /// Nodes that require bounded/unbounded sibling scans `(origin_node, max_distance)`.
    pub sibling_scans: Vec<(NodeId, u32)>,
    /// True when the entire document must be restyled from scratch.
    pub full_restyle: bool,
    /// Total number of element nodes currently in the DOM.
    pub total_dom_elements: usize,
}

impl RestylePlan {
    /// Number of element nodes planned to be visited.
    #[inline]
    pub fn planned_visit_count(&self) -> usize {
        self.nodes_to_visit.len()
    }

    /// True when no nodes need restyling.
    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.full_restyle && self.nodes_to_visit.is_empty() && self.sibling_scans.is_empty()
    }

    /// Fraction of DOM elements skipped by this incremental plan in `[0.0, 1.0]`.
    pub fn estimated_savings_ratio(&self) -> f64 {
        if self.total_dom_elements == 0 {
            return 0.0;
        }
        if self.full_restyle {
            return 0.0;
        }
        let skipped = self
            .total_dom_elements
            .saturating_sub(self.nodes_to_visit.len());
        skipped as f64 / self.total_dom_elements as f64
    }

    /// True if `node` is scheduled in `nodes_to_visit`.
    pub fn contains(&self, node: NodeId) -> bool {
        self.nodes_to_visit.contains(&node)
    }
}

/// Comprehensive telemetry counters for incremental style invalidation and restyling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncrementalStyleStats {
    /// Total number of `restyle()` passes executed.
    pub total_restyles: u64,
    /// Number of full-document restyles executed.
    pub full_restyles: u64,
    /// Number of incremental (dirty-subtree) restyles executed.
    pub incremental_restyles: u64,
    /// Total element nodes visited during traversal.
    pub nodes_visited: u64,
    /// Element nodes whose style was recomputed via selector matching & cascade.
    pub nodes_recomputed: u64,
    /// Clean element nodes skipped without visiting or recomputing.
    pub nodes_skipped: u64,
    /// Clean subtrees pruned in `O(1)` because `ChildNeedsStyleRecalc` was unset
    /// or inherited properties did not change.
    pub subtrees_pruned: u64,
    /// Total ancestor bloom filter checks performed on descendant/child selectors.
    pub bloom_filter_checks: u64,
    /// Descendant/child selectors rejected in `O(1)` by the ancestor bloom filter.
    pub bloom_filter_rejections: u64,
    /// Style-sharing cache lookups attempted.
    pub style_sharing_lookups: u64,
    /// Style-sharing cache hits (reused `Arc<ComputedValues>` in `O(1)`).
    pub style_sharing_hits: u64,
    /// Style-sharing cache misses (fell back to full rule matching).
    pub style_sharing_misses: u64,
    /// Invalidation sets evaluated against candidate DOM nodes.
    pub invalidation_sets_evaluated: u64,
    /// Sibling elements marked dirty via `+`/`~` sibling invalidation sets.
    pub sibling_invalidations_propagated: u64,
    /// Descendant elements marked dirty via descendant invalidation sets.
    pub descendant_invalidations_propagated: u64,
    /// Count of restyled nodes classified as [`StyleDiff::None`].
    pub diff_none: u64,
    /// Count of restyled nodes classified as [`StyleDiff::CompositorOnly`].
    pub diff_compositor_only: u64,
    /// Count of restyled nodes classified as [`StyleDiff::RepaintOnly`].
    pub diff_repaint_only: u64,
    /// Count of restyled nodes classified as [`StyleDiff::RelayoutRequired`].
    pub diff_relayout_required: u64,
    /// Count of restyled nodes classified as [`StyleDiff::ReattachRequired`].
    pub diff_reattach_required: u64,
}

impl IncrementalStyleStats {
    /// Resets all counters to zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records a [`StyleDiff`] classification into the corresponding counter.
    #[inline]
    pub fn record_diff(&mut self, diff: StyleDiff) {
        match diff {
            StyleDiff::None => self.diff_none += 1,
            StyleDiff::CompositorOnly => self.diff_compositor_only += 1,
            StyleDiff::RepaintOnly => self.diff_repaint_only += 1,
            StyleDiff::RelayoutRequired => self.diff_relayout_required += 1,
            StyleDiff::ReattachRequired => self.diff_reattach_required += 1,
        }
    }

    /// Fraction of bloom filter checks that rejected a selector in `O(1)`.
    pub fn bloom_rejection_rate(&self) -> f64 {
        if self.bloom_filter_checks == 0 {
            0.0
        } else {
            self.bloom_filter_rejections as f64 / self.bloom_filter_checks as f64
        }
    }

    /// Fraction of style-sharing lookups that resulted in a cache hit.
    pub fn style_sharing_hit_rate(&self) -> f64 {
        if self.style_sharing_lookups == 0 {
            0.0
        } else {
            self.style_sharing_hits as f64 / self.style_sharing_lookups as f64
        }
    }

    /// Fraction of total DOM elements skipped vs visited.
    pub fn skip_rate(&self) -> f64 {
        let total = self.nodes_visited + self.nodes_skipped;
        if total == 0 {
            0.0
        } else {
            self.nodes_skipped as f64 / total as f64
        }
    }

    /// Number of restyled nodes whose diff avoided layout (`None` + `CompositorOnly` + `RepaintOnly`).
    #[inline]
    pub const fn layout_avoided_count(&self) -> u64 {
        self.diff_none + self.diff_compositor_only + self.diff_repaint_only
    }

    /// Accumulates all counters from `other` into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.total_restyles += other.total_restyles;
        self.full_restyles += other.full_restyles;
        self.incremental_restyles += other.incremental_restyles;
        self.nodes_visited += other.nodes_visited;
        self.nodes_recomputed += other.nodes_recomputed;
        self.nodes_skipped += other.nodes_skipped;
        self.subtrees_pruned += other.subtrees_pruned;
        self.bloom_filter_checks += other.bloom_filter_checks;
        self.bloom_filter_rejections += other.bloom_filter_rejections;
        self.style_sharing_lookups += other.style_sharing_lookups;
        self.style_sharing_hits += other.style_sharing_hits;
        self.style_sharing_misses += other.style_sharing_misses;
        self.invalidation_sets_evaluated += other.invalidation_sets_evaluated;
        self.sibling_invalidations_propagated += other.sibling_invalidations_propagated;
        self.descendant_invalidations_propagated += other.descendant_invalidations_propagated;
        self.diff_none += other.diff_none;
        self.diff_compositor_only += other.diff_compositor_only;
        self.diff_repaint_only += other.diff_repaint_only;
        self.diff_relayout_required += other.diff_relayout_required;
        self.diff_reattach_required += other.diff_reattach_required;
    }
}

/// Result returned by [`StyleInvalidationEngine::restyle`].
#[derive(Debug, Clone, Default)]
pub struct RestylePassResult {
    /// Nodes visited during this restyle pass.
    pub visited_nodes: Vec<NodeId>,
    /// Nodes whose styles were recomputed via selector matching.
    pub recomputed_nodes: Vec<NodeId>,
    /// Nodes satisfied directly from the [`StyleSharingCache`].
    pub shared_nodes: Vec<NodeId>,
    /// Per-node [`StyleDiff`] classification for every visited node.
    pub node_diffs: HashMap<NodeId, StyleDiff>,
    /// Worst-case (most severe) [`StyleDiff`] across the entire pass.
    pub max_diff: StyleDiff,
    /// Telemetry counters for this single pass.
    pub pass_stats: IncrementalStyleStats,
}

impl RestylePassResult {
    /// True if any restyled node requires layout recomputation.
    #[inline]
    pub fn requires_layout(&self) -> bool {
        self.max_diff.needs_layout()
    }

    /// True if any restyled node requires main-thread repaint.
    #[inline]
    pub fn requires_repaint(&self) -> bool {
        self.max_diff.needs_repaint()
    }

    /// True if any restyled node requires layout box reattachment.
    #[inline]
    pub fn requires_reattach(&self) -> bool {
        self.max_diff.needs_reattach()
    }

    /// True if every changed node in this pass is compositor-only.
    #[inline]
    pub fn is_compositor_only(&self) -> bool {
        self.max_diff.is_compositor_only()
    }

    /// Returns the [`StyleDiff`] recorded for `node`, or [`StyleDiff::None`] if untouched.
    #[inline]
    pub fn diff_for(&self, node: NodeId) -> StyleDiff {
        self.node_diffs.get(&node).copied().unwrap_or(StyleDiff::None)
    }
}

// ============================================================================
// Internal Compiled Rule Index & Incremental Cascade Evaluator
// ============================================================================

#[derive(Clone, Copy)]
struct CompiledSelector<'a> {
    origin: u8,
    layer_rank: u32,
    source_order: usize,
    specificity: Specificity,
    bloom_key: SelectorBloomKey,
    selector: &'a Selector,
    declarations: &'a [Declaration],
}

struct CompiledRuleIndex<'a> {
    by_id: HashMap<String, Vec<CompiledSelector<'a>>>,
    by_class: HashMap<String, Vec<CompiledSelector<'a>>>,
    by_tag: HashMap<String, Vec<CompiledSelector<'a>>>,
    universal: Vec<CompiledSelector<'a>>,
}

impl<'a> CompiledRuleIndex<'a> {
    fn build(ua_sheet: &'a StyleSheet, author_sheets: &[&'a StyleSheet]) -> Self {
        let mut index = Self {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            universal: Vec::new(),
        };

        let mut layer_ranks: HashMap<String, u32> = HashMap::new();
        let mut next_rank = 0u32;
        for sheet in author_sheets {
            for layer in &sheet.layer_order {
                if !layer_ranks.contains_key(layer) {
                    layer_ranks.insert(layer.clone(), next_rank);
                    next_rank += 1;
                }
            }
            for rule in &sheet.rules {
                if let Some(ref layer) = rule.layer
                    && !layer_ranks.contains_key(layer)
                {
                    layer_ranks.insert(layer.clone(), next_rank);
                    next_rank += 1;
                }
            }
        }

        let mut source_order = 0usize;
        index.insert_sheet(ua_sheet, 0, &layer_ranks, &mut source_order);
        for sheet in author_sheets {
            index.insert_sheet(sheet, 1, &layer_ranks, &mut source_order);
        }
        index
    }

    fn insert_sheet(
        &mut self,
        sheet: &'a StyleSheet,
        origin: u8,
        layer_ranks: &HashMap<String, u32>,
        source_order: &mut usize,
    ) {
        for rule in &sheet.rules {
            let layer_rank = match &rule.layer {
                Some(name) => layer_ranks.get(name).copied().unwrap_or(u32::MAX),
                None => u32::MAX,
            };
            for selector in &rule.selectors {
                // Skip pseudo-element rules (`::before`, `::after`, etc.) for element styling.
                if selector
                    .simple_selectors
                    .iter()
                    .any(|s| matches!(s, SimpleSelector::PseudoClass(p) if p.starts_with(':')))
                {
                    continue;
                }
                let entry = CompiledSelector {
                    origin,
                    layer_rank,
                    source_order: *source_order,
                    specificity: selector.specificity(),
                    bloom_key: SelectorBloomKey::from_selector(selector),
                    selector,
                    declarations: &rule.declarations,
                };
                *source_order += 1;

                // Index by most selective subject key: ID > Class > Tag > Universal.
                if let Some(id) = selector.simple_selectors.iter().find_map(|s| match s {
                    SimpleSelector::Id(id) => Some(id),
                    _ => None,
                }) {
                    self.by_id.entry(id.clone()).or_default().push(entry);
                } else if let Some(cls) = selector.simple_selectors.iter().find_map(|s| match s {
                    SimpleSelector::Class(c) => Some(c),
                    _ => None,
                }) {
                    self.by_class.entry(cls.clone()).or_default().push(entry);
                } else if let Some(tag) = selector.simple_selectors.iter().find_map(|s| match s {
                    SimpleSelector::Tag(t) if t != "*" => Some(t.to_ascii_lowercase()),
                    _ => None,
                }) {
                    self.by_tag.entry(tag).or_default().push(entry);
                } else {
                    self.universal.push(entry);
                }
            }
        }
    }

    fn collect_candidates<'r>(
        &'r self,
        dom: &DomTree,
        node: NodeId,
        out: &mut Vec<&'r CompiledSelector<'a>>,
    ) {
        out.clear();
        if let Some(id) = dom.get_attribute(node, "id")
            && let Some(bucket) = self.by_id.get(id)
        {
            out.extend(bucket.iter());
        }
        if let Some(class_attr) = dom.get_attribute(node, "class") {
            for cls in class_attr.split_ascii_whitespace() {
                if let Some(bucket) = self.by_class.get(cls) {
                    out.extend(bucket.iter());
                }
            }
        }
        if let Some(tag) = dom.tag_name(node)
            && let Some(bucket) = self.by_tag.get(&tag.to_ascii_lowercase())
        {
            out.extend(bucket.iter());
        }
        out.extend(self.universal.iter());
    }
}

struct CascadeDecl<'a> {
    important: bool,
    origin: u8,
    layer_rank: u32,
    specificity: Specificity,
    source_order: usize,
    decl: &'a Declaration,
}

#[inline]
fn compare_cascade_decl(a: &CascadeDecl<'_>, b: &CascadeDecl<'_>) -> Ordering {
    a.important
        .cmp(&b.important)
        .then_with(|| a.origin.cmp(&b.origin))
        .then_with(|| {
            let la = if a.important {
                u32::MAX - a.layer_rank
            } else {
                a.layer_rank
            };
            let lb = if b.important {
                u32::MAX - b.layer_rank
            } else {
                b.layer_rank
            };
            la.cmp(&lb)
        })
        .then_with(|| a.specificity.cmp(&b.specificity))
        .then_with(|| a.source_order.cmp(&b.source_order))
}

/// Evaluates a single CSS [`Declaration`] onto a mutable [`ComputedValues`].
fn apply_incremental_declaration(
    computed: &mut ComputedValues,
    parent: Option<&ComputedValues>,
    decl: &Declaration,
    viewport_w: f32,
    viewport_h: f32,
    root_font_size: f32,
) {
    let name = decl.name.to_ascii_lowercase();
    if let PropertyValue::Keyword(ref kw) = decl.value
        && apply_css_wide_keyword(computed, &name, kw, parent).is_some()
    {
        return;
    }

    let font_size = computed.font_size;
    let resolve_px = |val: &PropertyValue| -> Option<f32> {
        match val {
            PropertyValue::Px(v) => Some(*v),
            PropertyValue::Pt(v) => Some(*v * (4.0 / 3.0)),
            PropertyValue::Em(v) => Some(*v * font_size),
            PropertyValue::FontRel(n, unit) => Some(crate::font_units::font_rel_px(
                *n,
                *unit,
                &computed.font_family,
                computed.font_weight,
                computed.font_style_italic,
                font_size,
            )),
            PropertyValue::Rem(v) => Some(*v * root_font_size),
            PropertyValue::Lh(v) => {
                let lh = if computed.line_height > 0.0 {
                    computed.line_height
                } else {
                    font_size * 1.2
                };
                Some(*v * lh)
            }
            PropertyValue::Vw(v) => Some(*v * (viewport_w / 100.0)),
            PropertyValue::Vh(v) => Some(*v * (viewport_h / 100.0)),
            PropertyValue::Number(v) if *v == 0.0 => Some(0.0),
            _ => None,
        }
    };

    let resolve_length = |val: &PropertyValue| -> Option<Length> {
        match val {
            PropertyValue::Auto => Some(Length::Auto),
            PropertyValue::Percent(p) => Some(Length::Percent(*p)),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => Some(Length::Auto),
            other => resolve_px(other).map(Length::Px),
        }
    };

    match name.as_str() {
        "display" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.is_grid = false;
                computed.flow_root = false;
                computed.inline_table = false;
                let lk = k.to_ascii_lowercase();
                if lk != "none" && lk != "contents" {
                    computed.table_group = match lk.as_str() {
                        "table-header-group" => 1,
                        "table-footer-group" => 2,
                        "table-caption" => 3,
                        _ => 0,
                    };
                }
                computed.display = match lk.as_str() {
                    "none" => Display::None,
                    "block" => Display::Block,
                    "flow-root" => {
                        computed.flow_root = true;
                        Display::Block
                    }
                    "inline" => Display::Inline,
                    "inline-block" => Display::InlineBlock,
                    "flex" => Display::Flex,
                    "inline-flex" => Display::InlineFlex,
                    "grid" => {
                        computed.is_grid = true;
                        Display::Grid
                    }
                    "inline-grid" => {
                        computed.is_grid = true;
                        Display::InlineGrid
                    }
                    "table" => Display::Table,
                    "inline-table" => {
                        computed.inline_table = true;
                        Display::Table
                    }
                    "table-row-group" | "table-header-group" | "table-footer-group" => {
                        Display::TableRowGroup
                    }
                    "table-row" => Display::TableRow,
                    "table-cell" => Display::TableCell,
                    "table-caption" => Display::Block,
                    "table-column" | "table-column-group" => Display::Block,
                    "list-item" => Display::ListItem,
                    "contents" => Display::Contents,
                    _ => computed.display,
                };
            }
        }
        "position" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.position = match k.to_ascii_lowercase().as_str() {
                    "static" => Position::Static,
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    "fixed" => Position::Fixed,
                    "sticky" => Position::Sticky,
                    _ => computed.position,
                };
            }
        }
        "color" => {
            if let PropertyValue::Color(c) = decl.value {
                computed.color = c;
            }
        }
        "background-color" | "background" => match &decl.value {
            PropertyValue::Color(c) => computed.background_color = *c,
            PropertyValue::Gradient(g) => computed.background_image = Some(g.clone()),
            PropertyValue::ImageUrl(u) => computed.background_image_url = Some(u.clone()),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("transparent") => {
                computed.background_color = Rgba::new(0, 0, 0, 0);
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.background_image = None;
                computed.background_image_url = None;
            }
            _ => {}
        },
        "background-image" => match &decl.value {
            PropertyValue::Gradient(g) => computed.background_image = Some(g.clone()),
            PropertyValue::ImageUrl(u) => computed.background_image_url = Some(u.clone()),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.background_image = None;
                computed.background_image_url = None;
            }
            _ => {}
        },
        "opacity" => match decl.value {
            PropertyValue::Number(n) => computed.opacity = n.clamp(0.0, 1.0),
            PropertyValue::Percent(p) => computed.opacity = (p / 100.0).clamp(0.0, 1.0),
            _ => {}
        },
        "transform" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.transform = Transform2d::default();
                    computed.transform_ops.clear();
                } else {
                    let len_fn = |s: &str| parse_css_px_token(s, font_size, root_font_size, viewport_w, viewport_h);
                    let ops = parse_transform(k, &len_fn);
                    computed.transform_ops = ops;
                }
            }
        }
        "translate" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.indiv_translate.clear();
                } else {
                    let len_fn = |s: &str| parse_css_px_token(s, font_size, root_font_size, viewport_w, viewport_h);
                    if let Some(ops) = parse_translate_prop(k, &len_fn) {
                        computed.indiv_translate = ops;
                    }
                }
            }
        }
        "rotate" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.indiv_rotate.clear();
                } else if let Some(ops) = parse_rotate_prop(k) {
                    computed.indiv_rotate = ops;
                }
            }
        }
        "scale" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.indiv_scale.clear();
                } else if let Some(ops) = parse_scale_prop(k) {
                    computed.indiv_scale = ops;
                }
            }
        }
        "transform-origin" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                let len_fn = |s: &str| parse_css_px_token(s, font_size, root_font_size, viewport_w, viewport_h);
                computed.transform_origin = parse_origin(k, &len_fn);
                computed.transform_origin_set = true;
            }
        }
        "filter" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.filters.clear();
                    computed.blur_radius = 0.0;
                } else {
                    let len_fn = |s: &str| parse_css_px_token(s, font_size, root_font_size, viewport_w, viewport_h);
                    let color_fn = |_: &str| None;
                    computed.filters = parse_filter(k, &len_fn, &color_fn);
                }
            }
        }
        "clip-path" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("none") {
                    computed.clip_path = None;
                } else {
                    let len_fn = |s: &str| parse_css_px_token(s, font_size, root_font_size, viewport_w, viewport_h);
                    computed.clip_path = parse_clip_path(k, &len_fn);
                }
            }
        }
        "width" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.width = l;
            }
        }
        "height" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.height = l;
            }
        }
        "min-width" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.min_width = l;
            }
        }
        "max-width" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.max_width = l;
            }
        }
        "min-height" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.min_height = l;
            }
        }
        "max-height" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.max_height = l;
            }
        }
        "margin" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.margin_top = l;
                computed.margin_right = l;
                computed.margin_bottom = l;
                computed.margin_left = l;
            }
        }
        "margin-top" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.margin_top = l;
            }
        }
        "margin-right" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.margin_right = l;
            }
        }
        "margin-bottom" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.margin_bottom = l;
            }
        }
        "margin-left" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.margin_left = l;
            }
        }
        "padding" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.padding_top = l;
                computed.padding_right = l;
                computed.padding_bottom = l;
                computed.padding_left = l;
            }
        }
        "padding-top" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.padding_top = l;
            }
        }
        "padding-right" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.padding_right = l;
            }
        }
        "padding-bottom" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.padding_bottom = l;
            }
        }
        "padding-left" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.padding_left = l;
            }
        }
        "border-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.border_spec_widths = [px; 4];
            }
        }
        "border-top-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.border_spec_widths[0] = px;
            }
        }
        "border-right-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.border_spec_widths[1] = px;
            }
        }
        "border-bottom-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.border_spec_widths[2] = px;
            }
        }
        "border-left-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.border_spec_widths[3] = px;
            }
        }
        "border-style" => {
            if let PropertyValue::Keyword(ref k) = decl.value
                && let Some(st) = BorderStyle::parse(k)
            {
                computed.border_styles = [st; 4];
            }
        }
        "border-color" => {
            if let PropertyValue::Color(c) = decl.value {
                computed.border_colors = [Some(c); 4];
            }
        }
        name if nirvana_css::parser::is_radius_property(name) => {
            let fs = computed.font_size;
            crate::compute::apply_radius_decl(computed, name, &decl.value, fs);
        }
        "font-size" => {
            let parent_fs = parent.map_or(root_font_size, |p| p.font_size);
            match &decl.value {
                PropertyValue::Px(v) => {
                    computed.font_size = v.max(0.0);
                    computed.keyword_font_size = None;
                }
                PropertyValue::Pt(v) => {
                    computed.font_size = (*v * (4.0 / 3.0)).max(0.0);
                    computed.keyword_font_size = None;
                }
                PropertyValue::Em(v) => computed.font_size = (*v * parent_fs).max(0.0),
                PropertyValue::Rem(v) => computed.font_size = (*v * root_font_size).max(0.0),
                PropertyValue::Percent(p) => {
                    computed.font_size = (parent_fs * (*p / 100.0)).max(0.0)
                }
                _ => {}
            }
        }
        "font-weight" => match &decl.value {
            PropertyValue::Number(n) => computed.font_weight = (*n as u16).clamp(1, 1000),
            PropertyValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
                "normal" => computed.font_weight = 400,
                "bold" => computed.font_weight = 700,
                "bolder" => computed.font_weight = (computed.font_weight + 300).min(900),
                "lighter" => computed.font_weight = computed.font_weight.saturating_sub(300).max(100),
                _ => {}
            },
            _ => {}
        },
        "font-style" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.font_style_italic =
                    matches!(k.to_ascii_lowercase().as_str(), "italic" | "oblique");
            }
        }
        "font-family" => {
            if let PropertyValue::FontFamily(ref fams) = decl.value {
                computed.font_family = fams.as_slice().into();
            } else if let PropertyValue::Keyword(ref k) = decl.value {
                computed.font_family = std::sync::Arc::from([k.clone()]);
            }
        }
        "line-height" => match &decl.value {
            PropertyValue::Number(n) => {
                computed.line_height_factor = Some(*n);
                computed.line_height = (*n * computed.font_size).max(crate::values::LINE_HEIGHT_ZERO);
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("normal") => {
                computed.line_height = 0.0;
                computed.line_height_factor = None;
            }
            other => {
                if let Some(px) = resolve_px(other) {
                    computed.line_height = px.max(crate::values::LINE_HEIGHT_ZERO);
                    computed.line_height_factor = None;
                }
            }
        },
        "text-align" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.text_align = match k.to_ascii_lowercase().as_str() {
                    "center" => TextAlign::Center,
                    "right" | "end" => TextAlign::Right,
                    "left" | "start" => TextAlign::Left,
                    _ => computed.text_align,
                };
            }
        }
        "text-transform" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.text_transform = match k.to_ascii_lowercase().as_str() {
                    "uppercase" => TextTransform::Uppercase,
                    "lowercase" => TextTransform::Lowercase,
                    "capitalize" => TextTransform::Capitalize,
                    "none" => TextTransform::None,
                    _ => computed.text_transform,
                };
            }
        }
        "text-decoration" | "text-decoration-line" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                let lower = k.to_ascii_lowercase();
                computed.text_decoration_underline = lower.contains("underline");
            }
        }
        "white-space" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.white_space = match k.to_ascii_lowercase().as_str() {
                    "normal" => WhiteSpace::Normal,
                    "nowrap" => WhiteSpace::Nowrap,
                    "pre" => WhiteSpace::Pre,
                    "pre-wrap" => WhiteSpace::PreWrap,
                    "pre-line" => WhiteSpace::PreLine,
                    _ => computed.white_space,
                };
            }
        }
        "visibility" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.visibility_hidden =
                    matches!(k.to_ascii_lowercase().as_str(), "hidden" | "collapse");
            }
        }
        "z-index" => match &decl.value {
            PropertyValue::Number(n) => computed.z_index = Some(*n as i32),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => computed.z_index = None,
            _ => {}
        },
        "overflow" => {
            if let PropertyValue::Keyword(ref k) = decl.value
                && let Some(ov) = Overflow::parse(k)
            {
                computed.overflow_x = ov;
                computed.overflow_y = ov;
                computed.overflow_hidden = matches!(ov, Overflow::Hidden | Overflow::Clip);
            }
        }
        "overflow-x" => {
            if let PropertyValue::Keyword(ref k) = decl.value
                && let Some(ov) = Overflow::parse(k)
            {
                computed.overflow_x = ov;
                computed.overflow_x_scroll = ov.user_scrollable();
            }
        }
        "overflow-y" => {
            if let PropertyValue::Keyword(ref k) = decl.value
                && let Some(ov) = Overflow::parse(k)
            {
                computed.overflow_y = ov;
            }
        }
        "top" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.top = l;
            }
        }
        "right" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.right = l;
            }
        }
        "bottom" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.bottom = l;
            }
        }
        "left" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.left = l;
            }
        }
        "flex-direction" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "row" => {
                        computed.flex_direction_column = false;
                        computed.flex_reverse = false;
                    }
                    "row-reverse" => {
                        computed.flex_direction_column = false;
                        computed.flex_reverse = true;
                    }
                    "column" => {
                        computed.flex_direction_column = true;
                        computed.flex_reverse = false;
                    }
                    "column-reverse" => {
                        computed.flex_direction_column = true;
                        computed.flex_reverse = true;
                    }
                    _ => {}
                }
            }
        }
        "flex-grow" => {
            if let PropertyValue::Number(n) = decl.value {
                computed.flex_grow = n.max(0.0);
            }
        }
        "flex-shrink" => {
            if let PropertyValue::Number(n) = decl.value {
                computed.flex_shrink = n.max(0.0);
                computed.flex_shrink_zero = n == 0.0;
            }
        }
        "flex-basis" => {
            if let Some(l) = resolve_length(&decl.value) {
                computed.flex_basis = l;
            }
        }
        "gap" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.gap = px.max(0.0);
                computed.row_gap = px.max(0.0);
                computed.column_gap = px.max(0.0);
            }
        }
        "row-gap" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.row_gap = px.max(0.0);
            }
        }
        "column-gap" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.column_gap = px.max(0.0);
            }
        }
        "box-sizing" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.box_sizing_border_box = k.eq_ignore_ascii_case("border-box");
            }
        }
        "box-shadow" => match &decl.value {
            PropertyValue::Shadow { x, y, blur, color } => {
                computed.box_shadow = Some((*x, *y, *blur, *color));
                computed.box_shadows = Some(Arc::from([BoxShadowLayer {
                    offset_x: *x,
                    offset_y: *y,
                    blur: *blur,
                    spread: 0.0,
                    color: Some(*color),
                    inset: false,
                }]));
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.box_shadow = None;
                computed.box_shadows = None;
            }
            _ => {}
        },
        "outline-color" => {
            if let PropertyValue::Color(c) = decl.value {
                computed.outline_color = Some(c);
                computed.outline_color_auto = false;
            }
        }
        "outline-style" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                if k.eq_ignore_ascii_case("auto") {
                    computed.outline_style = BorderStyle::Solid;
                    computed.outline_auto = true;
                } else if let Some(st) = BorderStyle::parse(k) {
                    computed.outline_style = st;
                    computed.outline_auto = false;
                }
            }
        }
        "outline-width" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.outline_width = px.max(0.0);
            } else if let PropertyValue::Keyword(ref k) = decl.value {
                computed.outline_width = match k.to_ascii_lowercase().as_str() {
                    "thin" => 1.0,
                    "medium" => BORDER_MEDIUM_PX,
                    "thick" => 5.0,
                    _ => computed.outline_width,
                };
            }
        }
        "outline-offset" => {
            if let Some(px) = resolve_px(&decl.value) {
                computed.outline_offset = px;
            }
        }
        "float" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.float_mode = match k.to_ascii_lowercase().as_str() {
                    "left" => FloatMode::Left,
                    "right" => FloatMode::Right,
                    _ => FloatMode::None,
                };
                computed.float_active = computed.float_mode != FloatMode::None;
            }
        }
        "clear" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.clear = match k.to_ascii_lowercase().as_str() {
                    "left" => ClearMode::Left,
                    "right" => ClearMode::Right,
                    "both" => ClearMode::Both,
                    _ => ClearMode::None,
                };
            }
        }
        "pointer-events" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.pointer_events_none = k.eq_ignore_ascii_case("none");
            }
        }
        "isolation" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.isolation_isolate = k.eq_ignore_ascii_case("isolate");
            }
        }
        "mix-blend-mode" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.mix_blend_mode = match k.to_ascii_lowercase().as_str() {
                    "multiply" => MixBlendMode::Multiply,
                    "screen" => MixBlendMode::Screen,
                    "overlay" => MixBlendMode::Overlay,
                    "darken" => MixBlendMode::Darken,
                    "lighten" => MixBlendMode::Lighten,
                    "difference" => MixBlendMode::Difference,
                    "exclusion" => MixBlendMode::Exclusion,
                    _ => MixBlendMode::Normal,
                };
            }
        }
        "direction" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.direction = if k.eq_ignore_ascii_case("rtl") {
                    Direction::Rtl
                } else {
                    Direction::Ltr
                };
            }
        }
        "align-self" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.align_self = match k.to_ascii_lowercase().as_str() {
                    "flex-start" | "start" | "baseline" => AlignSelf::Start,
                    "flex-end" | "end" => AlignSelf::End,
                    "center" => AlignSelf::Center,
                    "stretch" => AlignSelf::Stretch,
                    _ => AlignSelf::Auto,
                };
            }
        }
        "vertical-align" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.vertical_align = match k.to_ascii_lowercase().as_str() {
                    "top" => VerticalAlign::Top,
                    "middle" => VerticalAlign::Middle,
                    "bottom" => VerticalAlign::Bottom,
                    "text-top" => VerticalAlign::TextTop,
                    "text-bottom" => VerticalAlign::TextBottom,
                    "sub" => VerticalAlign::Sub,
                    "super" => VerticalAlign::Super,
                    "center" => VerticalAlign::Center,
                    _ => VerticalAlign::Baseline,
                };
            } else if let Some(px) = resolve_px(&decl.value) {
                computed.vertical_align = VerticalAlign::Px(px);
            }
        }
        "text-overflow" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.text_overflow = if k.eq_ignore_ascii_case("ellipsis") {
                    TextOverflow::Ellipsis
                } else {
                    TextOverflow::Clip
                };
            }
        }
        "overflow-wrap" | "word-wrap" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.overflow_wrap = match k.to_ascii_lowercase().as_str() {
                    "break-word" => OverflowWrap::BreakWord,
                    "anywhere" => OverflowWrap::Anywhere,
                    _ => OverflowWrap::Normal,
                };
            }
        }
        "word-break" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.word_break = match k.to_ascii_lowercase().as_str() {
                    "break-all" => WordBreak::BreakAll,
                    "keep-all" => WordBreak::KeepAll,
                    _ => WordBreak::Normal,
                };
            }
        }
        "object-fit" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.object_fit = match k.to_ascii_lowercase().as_str() {
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => ObjectFit::Fill,
                };
            }
        }
        "content" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                crate::lists::apply_list_property(computed, "content", k);
            }
        }
        "image-orientation" => {
            // `from-image` (the initial value) or `none`; the CSS 3 angle forms are
            // treated as `from-image`, as browsers do.
            if let PropertyValue::Keyword(ref k) = decl.value {
                computed.image_orientation_none = k.trim().eq_ignore_ascii_case("none");
            }
        }
        "list-style" | "list-style-type" | "list-style-position" | "list-style-image" | "counter-reset"
        | "counter-increment" | "counter-set" | "quotes" => {
            if let PropertyValue::Keyword(ref k) = decl.value {
                crate::lists::apply_list_property(computed, decl.name.as_str(), k);
            }
        }
        "grid-template-columns" => {
            if let PropertyValue::GridTracks(ref tracks) = decl.value {
                computed.grid_tracks = tracks.iter().map(convert_grid_track).collect();
                computed.grid_cols = computed.grid_tracks.len().max(1);
            }
        }
        "grid-template-rows" => {
            if let PropertyValue::GridTracks(ref tracks) = decl.value {
                computed.grid_rows = tracks.iter().map(convert_grid_track).collect();
            }
        }
        _ => {}
    }
}

fn convert_grid_track(def: &GridTrackDef) -> GridTrack {
    match def {
        GridTrackDef::Px(v) => GridTrack::Px(*v),
        GridTrackDef::Fr(v) => GridTrack::Fr(*v),
        GridTrackDef::Percent(v) => GridTrack::Percent(*v),
        GridTrackDef::Auto => GridTrack::Auto,
        GridTrackDef::MinContent => GridTrack::MinContent,
        GridTrackDef::MaxContent => GridTrack::MaxContent,
        GridTrackDef::MinMax(lo, hi) => GridTrack::MinMax(*lo, *hi),
        GridTrackDef::MinMaxPx(lo, hi) => GridTrack::MinMaxPx(*lo, *hi),
    }
}

fn parse_css_px_token(
    raw: &str,
    font_size: f32,
    root_font_size: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> Option<f32> {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix("px") {
        num.trim().parse::<f32>().ok()
    } else if let Some(num) = s.strip_suffix("rem") {
        num.trim().parse::<f32>().ok().map(|v| v * root_font_size)
    } else if let Some(num) = s.strip_suffix("em") {
        num.trim().parse::<f32>().ok().map(|v| v * font_size)
    } else if let Some(num) = s.strip_suffix("vw") {
        num.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * (viewport_w / 100.0))
    } else if let Some(num) = s.strip_suffix("vh") {
        num.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * (viewport_h / 100.0))
    } else if s == "0" {
        Some(0.0)
    } else {
        None
    }
}

// ============================================================================
// Section 7: StyleInvalidationEngine (Dirty-Subtree Restyle Orchestrator)
// ============================================================================

/// Incremental style invalidation and dirty-subtree restyle engine.
///
/// Combines rule-derived [`InvalidationSetMap`], counting [`AncestorBloomFilter`],
/// sound LRU [`StyleSharingCache`], and [`StyleDiff`] classification so DOM mutations
/// restyle only the minimal affected subtree and skip layout on compositor/repaint-only
/// style changes.
#[derive(Debug, Clone)]
pub struct StyleInvalidationEngine {
    invalidation_map: InvalidationSetMap,
    rule_safety: RuleSharingSafety,
    dirty_states: HashMap<NodeId, NodeDirtyState>,
    pseudo_states: HashMap<NodeId, PseudoStateFlags>,
    style_tree: StyleTree,
    style_arcs: HashMap<NodeId, Arc<ComputedValues>>,
    sharing_cache: StyleSharingCache,
    stats: IncrementalStyleStats,
    last_pass_stats: IncrementalStyleStats,
    generation: u64,
    viewport_w: f32,
    viewport_h: f32,
    root_font_size: f32,
    full_restyle_needed: bool,
    stylesheets_indexed: bool,
}

impl Default for StyleInvalidationEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl StyleInvalidationEngine {
    /// Creates a new incremental style invalidation engine with default viewport and cache size.
    pub fn new() -> Self {
        Self::with_config(
            DEFAULT_VIEWPORT_W,
            DEFAULT_VIEWPORT_H,
            DEFAULT_SHARING_CACHE_CAPACITY,
        )
    }

    /// Creates a new engine with custom viewport dimensions and default sharing cache capacity.
    pub fn with_viewport(viewport_w: f32, viewport_h: f32) -> Self {
        Self::with_config(viewport_w, viewport_h, DEFAULT_SHARING_CACHE_CAPACITY)
    }

    /// Creates a new engine with explicit viewport dimensions and style-sharing cache capacity.
    pub fn with_config(
        viewport_w: f32,
        viewport_h: f32,
        sharing_cache_capacity: usize,
    ) -> Self {
        Self {
            invalidation_map: InvalidationSetMap::new(),
            rule_safety: RuleSharingSafety::default(),
            dirty_states: HashMap::new(),
            pseudo_states: HashMap::new(),
            style_tree: StyleTree::default(),
            style_arcs: HashMap::new(),
            sharing_cache: StyleSharingCache::with_capacity(sharing_cache_capacity),
            stats: IncrementalStyleStats::default(),
            last_pass_stats: IncrementalStyleStats::default(),
            generation: 0,
            viewport_w: viewport_w.max(1.0),
            viewport_h: viewport_h.max(1.0),
            root_font_size: DEFAULT_ROOT_FONT_SIZE_PX,
            full_restyle_needed: true,
            stylesheets_indexed: false,
        }
    }

    /// Compiles rule-derived invalidation sets and style-sharing safety metadata from
    /// the given stylesheets (plus the built-in User-Agent stylesheet).
    pub fn rebuild_invalidation_sets(
        &mut self,
        stylesheets: &[&StyleSheet],
    ) -> InvalidationCollectorStats {
        let mut collector = InvalidationRuleCollector::new();
        collector.collect_stylesheet(user_agent_stylesheet());
        collector.collect_stylesheets(stylesheets);
        let stats = collector.stats();
        let (map, safety) = collector.finish();
        self.invalidation_map = map;
        self.rule_safety = safety;
        self.stylesheets_indexed = true;
        self.sharing_cache.invalidate_all();
        stats
    }

    /// Returns a reference to the compiled [`InvalidationSetMap`].
    #[inline]
    pub fn invalidation_map(&self) -> &InvalidationSetMap {
        &self.invalidation_map
    }

    /// Returns a reference to the derived [`RuleSharingSafety`] metadata.
    #[inline]
    pub fn rule_safety(&self) -> &RuleSharingSafety {
        &self.rule_safety
    }

    /// Returns the current [`StyleTree`].
    #[inline]
    pub fn style_tree(&self) -> &StyleTree {
        &self.style_tree
    }

    /// Returns the computed style for `node`, if present.
    #[inline]
    pub fn get_style(&self, node: NodeId) -> Option<&ComputedValues> {
        self.style_arcs
            .get(&node)
            .map(Arc::as_ref)
            .or_else(|| self.style_tree.get_style(node))
    }

    /// Returns the shared `Arc<ComputedValues>` for `node`, if present.
    #[inline]
    pub fn get_style_arc(&self, node: NodeId) -> Option<Arc<ComputedValues>> {
        self.style_arcs.get(&node).cloned()
    }

    /// Returns the dirty state record for `node`, if any.
    #[inline]
    pub fn dirty_state(&self, node: NodeId) -> Option<&NodeDirtyState> {
        self.dirty_states.get(&node)
    }

    /// True if any node is dirty or a full restyle is pending.
    pub fn is_dirty(&self) -> bool {
        self.full_restyle_needed || self.dirty_states.values().any(NodeDirtyState::is_dirty)
    }

    /// Number of nodes currently carrying dirty flags or pending invalidation sets.
    pub fn dirty_node_count(&self) -> usize {
        self.dirty_states
            .values()
            .filter(|st| st.is_dirty())
            .count()
    }

    /// Cumulative telemetry counters across all restyle passes.
    #[inline]
    pub fn stats(&self) -> &IncrementalStyleStats {
        &self.stats
    }

    /// Telemetry counters from the most recent restyle pass.
    #[inline]
    pub fn last_pass_stats(&self) -> &IncrementalStyleStats {
        &self.last_pass_stats
    }

    /// Returns a reference to the internal [`StyleSharingCache`].
    #[inline]
    pub fn sharing_cache(&self) -> &StyleSharingCache {
        &self.sharing_cache
    }

    /// Resets cumulative and per-pass telemetry counters.
    pub fn reset_stats(&mut self) {
        self.stats.reset();
        self.last_pass_stats.reset();
        self.sharing_cache.reset_stats();
    }

    /// Seeds the engine with an already-computed [`StyleTree`] so subsequent DOM mutations
    /// can immediately use incremental restyling without an initial full pass.
    pub fn seed_from_style_tree(&mut self, dom: &DomTree, style_tree: StyleTree) {
        self.style_arcs.clear();
        for node in dom.nodes() {
            if let Some(cv) = style_tree.get_style(node) {
                self.style_arcs.insert(node, Arc::new(cv.clone()));
            }
        }
        self.style_tree = style_tree;
        self.dirty_states.clear();
        self.full_restyle_needed = false;
        self.sharing_cache.invalidate_all();
    }

    /// Marks the entire document for a full restyle on the next `restyle()` call.
    pub fn mark_full_restyle(&mut self) {
        self.full_restyle_needed = true;
        self.sharing_cache.invalidate_all();
    }

    /// Marks a specific node with `bits` and propagates `CHILD_NEEDS_STYLE_RECALC` up its
    /// ancestor chain so top-down traversal reaches it.
    pub fn mark_node_dirty(&mut self, dom: &DomTree, node: NodeId, bits: RestyleDirtyBits) {
        if bits.is_clean() {
            return;
        }
        self.dirty_states.entry(node).or_default().bits.insert(bits);
        self.sharing_cache.invalidate_node(node);
        self.propagate_child_dirty_bits(dom, node);
    }

    /// Propagates `CHILD_NEEDS_STYLE_RECALC` from `node`'s parent all the way to the root,
    /// stopping early if an ancestor already carries the flag.
    pub fn propagate_child_dirty_bits(&mut self, dom: &DomTree, node: NodeId) {
        let mut cur = dom.parent(node);
        while let Some(anc) = cur {
            let entry = self.dirty_states.entry(anc).or_default();
            if entry
                .bits
                .contains(RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC)
            {
                break;
            }
            entry.bits.insert(RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC);
            cur = dom.parent(anc);
        }
    }

    /// Processes a high-level [`DomMutation`] event and schedules minimal invalidation.
    pub fn notify_mutation(&mut self, dom: &DomTree, mutation: &DomMutation) {
        match mutation {
            DomMutation::ClassAdded { node, class } => {
                self.apply_feature_invalidation(
                    dom,
                    *node,
                    &InvalidationFeatureKey::Class(class.clone()),
                );
            }
            DomMutation::ClassRemoved { node, class } => {
                self.apply_feature_invalidation(
                    dom,
                    *node,
                    &InvalidationFeatureKey::Class(class.clone()),
                );
            }
            DomMutation::ClassListReplaced {
                node,
                old_classes,
                new_classes,
            } => {
                let old_refs: Vec<&str> = old_classes.iter().map(String::as_str).collect();
                let new_refs: Vec<&str> = new_classes.iter().map(String::as_str).collect();
                self.notify_class_change(dom, *node, &old_refs, &new_refs);
            }
            DomMutation::IdChanged {
                node,
                old_id,
                new_id,
            } => {
                self.notify_id_change(dom, *node, old_id.as_deref(), new_id.as_deref());
            }
            DomMutation::AttributeChanged {
                node,
                name,
                old_value,
                new_value,
            } => {
                self.notify_attribute_change(
                    dom,
                    *node,
                    name,
                    old_value.as_deref(),
                    new_value.as_deref(),
                );
            }
            DomMutation::PseudoStateChanged {
                node,
                old_state,
                new_state,
            } => {
                self.notify_pseudo_state_change(dom, *node, *old_state, *new_state);
            }
            DomMutation::InlineStyleChanged { node } => {
                self.notify_inline_style_change(dom, *node);
            }
            DomMutation::NodeInserted {
                parent,
                node,
                next_sibling,
            } => {
                self.notify_node_inserted(dom, *parent, *node, *next_sibling);
            }
            DomMutation::NodeRemoved {
                parent,
                next_sibling,
            } => {
                self.notify_node_removed(dom, *parent, *next_sibling);
            }
            DomMutation::TextChanged { parent } => {
                if self.rule_safety.has_empty_pseudo {
                    self.mark_node_dirty(dom, *parent, RestyleDirtyBits::NEEDS_STYLE_RECALC);
                }
            }
            DomMutation::StylesheetsChanged => {
                self.mark_full_restyle();
            }
            DomMutation::ViewportResized { width, height } => {
                if f32_ne(self.viewport_w, *width) || f32_ne(self.viewport_h, *height) {
                    self.viewport_w = width.max(1.0);
                    self.viewport_h = height.max(1.0);
                    self.mark_full_restyle();
                }
            }
        }
    }

    /// Invalidates styles affected by adding/removing classes on `node`.
    ///
    /// Computes the symmetric difference between `old_classes` and `new_classes` so
    /// unchanged classes do not trigger redundant invalidation work.
    pub fn notify_class_change(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        old_classes: &[&str],
        new_classes: &[&str],
    ) {
        let old_set: HashSet<&str> = old_classes.iter().copied().collect();
        let new_set: HashSet<&str> = new_classes.iter().copied().collect();

        for cls in old_set.symmetric_difference(&new_set) {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::Class((*cls).to_string()),
            );
        }
    }

    /// Invalidates styles affected by changing an element's `id` attribute.
    pub fn notify_id_change(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        old_id: Option<&str>,
        new_id: Option<&str>,
    ) {
        if old_id == new_id {
            return;
        }
        if let Some(old) = old_id
            && !old.is_empty()
        {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::Id(old.to_string()),
            );
        }
        if let Some(new) = new_id
            && !new.is_empty()
        {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::Id(new.to_string()),
            );
        }
    }

    /// Invalidates styles affected by adding, modifying, or removing an attribute on `node`.
    pub fn notify_attribute_change(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        attr_name: &str,
        old_val: Option<&str>,
        new_val: Option<&str>,
    ) {
        if old_val == new_val {
            return;
        }
        let lower = attr_name.to_ascii_lowercase();
        if lower == "style" {
            self.notify_inline_style_change(dom, node);
            return;
        }
        if lower == "id" {
            self.notify_id_change(dom, node, old_val, new_val);
            return;
        }
        if lower == "class" {
            let old_cls: Vec<&str> = old_val
                .map(|s| s.split_ascii_whitespace().collect())
                .unwrap_or_default();
            let new_cls: Vec<&str> = new_val
                .map(|s| s.split_ascii_whitespace().collect())
                .unwrap_or_default();
            self.notify_class_change(dom, node, &old_cls, &new_cls);
            return;
        }

        // Form-control attributes that drive pseudo-classes (`checked`, `disabled`, `open`, `required`).
        if lower == "checked" || lower == "selected" {
            let was = old_val.is_some();
            let now = new_val.is_some();
            if was != now {
                self.apply_feature_invalidation(
                    dom,
                    node,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::CHECKED),
                );
            }
        } else if lower == "disabled" {
            let was = old_val.is_some();
            let now = new_val.is_some();
            if was != now {
                self.apply_feature_invalidation(
                    dom,
                    node,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::DISABLED),
                );
                self.apply_feature_invalidation(
                    dom,
                    node,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::ENABLED),
                );
            }
        } else if lower == "open" {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::OPEN),
            );
        } else if lower == "required" {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::REQUIRED),
            );
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::OPTIONAL),
            );
        }

        self.apply_feature_invalidation(dom, node, &InvalidationFeatureKey::Attribute(lower));
    }

    /// Invalidates styles affected by dynamic pseudo-class changes on `node`
    /// (`:hover`, `:focus`, `:active`, `:checked`, `:disabled`, `:focus-within`, `:target`).
    pub fn notify_pseudo_state_change(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        old_state: PseudoStateFlags,
        new_state: PseudoStateFlags,
    ) {
        let diff = old_state.symmetric_difference(new_state);
        if diff.is_empty() {
            return;
        }
        self.pseudo_states.insert(node, new_state);
        for flag in diff.iter_single_flags() {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::PseudoClass(flag),
            );
            if flag.propagates_to_ancestors() {
                let mut anc = dom.parent(node);
                while let Some(parent_id) = anc {
                    if dom.node_type(parent_id) == Some(NodeType::Element) {
                        self.apply_feature_invalidation(
                            dom,
                            parent_id,
                            &InvalidationFeatureKey::PseudoClass(flag),
                        );
                    }
                    anc = dom.parent(parent_id);
                }
            }
        }
    }

    /// Invalidates styles affected by a transition in [`nirvana_dom::ElementState`]
    /// (`focused`, `hovered`, `active`, `target`), accurately diffing inclusive ancestor
    /// chains for `:hover`, `:active`, and `:focus-within`.
    pub fn notify_element_state_change(
        &mut self,
        dom: &DomTree,
        old_state: ElementState,
        new_state: ElementState,
    ) {
        if old_state == new_state {
            return;
        }
        self.sharing_cache.invalidate_all();

        // `:focus` and `:focus-visible` apply only to the exact focused node,
        // while `:focus-within` applies to the inclusive ancestor chain.
        if old_state.focused != new_state.focused {
            if let Some(old_f) = old_state.focused {
                self.apply_feature_invalidation(
                    dom,
                    old_f,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::FOCUS),
                );
                self.apply_feature_invalidation(
                    dom,
                    old_f,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::FOCUS_VISIBLE),
                );
            }
            if let Some(new_f) = new_state.focused {
                self.apply_feature_invalidation(
                    dom,
                    new_f,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::FOCUS),
                );
                self.apply_feature_invalidation(
                    dom,
                    new_f,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::FOCUS_VISIBLE),
                );
            }
            self.invalidate_ancestor_chain_diff(
                dom,
                old_state.focused,
                new_state.focused,
                PseudoStateFlags::FOCUS_WITHIN,
            );
        }

        if old_state.hovered != new_state.hovered {
            self.invalidate_ancestor_chain_diff(
                dom,
                old_state.hovered,
                new_state.hovered,
                PseudoStateFlags::HOVER,
            );
        }

        if old_state.active != new_state.active {
            self.invalidate_ancestor_chain_diff(
                dom,
                old_state.active,
                new_state.active,
                PseudoStateFlags::ACTIVE,
            );
        }

        if old_state.target != new_state.target {
            if let Some(old_t) = old_state.target {
                self.apply_feature_invalidation(
                    dom,
                    old_t,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::TARGET),
                );
            }
            if let Some(new_t) = new_state.target {
                self.apply_feature_invalidation(
                    dom,
                    new_t,
                    &InvalidationFeatureKey::PseudoClass(PseudoStateFlags::TARGET),
                );
            }
        }
    }

    /// Invalidates `node` when its inline `style="..."` attribute changes.
    pub fn notify_inline_style_change(&mut self, dom: &DomTree, node: NodeId) {
        self.mark_node_dirty(dom, node, RestyleDirtyBits::NEEDS_STYLE_RECALC);
    }

    /// Handles insertion of `node` under `parent`, scheduling subtree recalc for the new
    /// node and invalidating affected siblings when positional/sibling rules exist.
    pub fn notify_node_inserted(
        &mut self,
        dom: &DomTree,
        parent: NodeId,
        node: NodeId,
        next_sibling: Option<NodeId>,
    ) {
        self.mark_node_dirty(dom, node, RestyleDirtyBits::SUBTREE_RECALC);

        if self.rule_safety.has_empty_pseudo {
            self.mark_node_dirty(dom, parent, RestyleDirtyBits::NEEDS_STYLE_RECALC);
        }

        if self.invalidation_map.has_nth_sibling_rules() || self.rule_safety.has_sibling_combinators
        {
            let mut sib = next_sibling;
            while let Some(s) = sib {
                if dom.node_type(s) == Some(NodeType::Element) {
                    self.mark_node_dirty(dom, s, RestyleDirtyBits::NEEDS_STYLE_RECALC);
                }
                sib = dom.get_node(s).and_then(|n| n.next_sibling);
            }
        }
    }

    /// Handles removal of a child under `parent`, invalidating `:empty` on `parent` and
    /// affected following siblings when structural/sibling rules exist.
    pub fn notify_node_removed(
        &mut self,
        dom: &DomTree,
        parent: NodeId,
        next_sibling: Option<NodeId>,
    ) {
        if self.rule_safety.has_empty_pseudo {
            self.mark_node_dirty(dom, parent, RestyleDirtyBits::NEEDS_STYLE_RECALC);
        }
        if self.invalidation_map.has_nth_sibling_rules() || self.rule_safety.has_sibling_combinators
        {
            let mut sib = next_sibling;
            while let Some(s) = sib {
                if dom.node_type(s) == Some(NodeType::Element) {
                    self.mark_node_dirty(dom, s, RestyleDirtyBits::NEEDS_STYLE_RECALC);
                }
                sib = dom.get_node(s).and_then(|n| n.next_sibling);
            }
        }
    }

    /// Computes a minimal [`RestylePlan`] describing exactly which nodes would be visited
    /// on the next `restyle()` call without mutating engine state.
    pub fn plan_restyle(&self, dom: &DomTree) -> RestylePlan {
        let total_dom_elements = dom
            .nodes()
            .filter(|&id| dom.node_type(id) == Some(NodeType::Element))
            .count();

        if self.full_restyle_needed {
            let all_elements: Vec<NodeId> = dom
                .nodes()
                .filter(|&id| dom.node_type(id) == Some(NodeType::Element))
                .collect();
            return RestylePlan {
                dirty_roots: vec![dom.root_id()],
                nodes_to_visit: all_elements,
                sibling_scans: Vec::new(),
                full_restyle: true,
                total_dom_elements,
            };
        }

        let mut plan = RestylePlan {
            dirty_roots: Vec::new(),
            nodes_to_visit: Vec::new(),
            sibling_scans: Vec::new(),
            full_restyle: false,
            total_dom_elements,
        };

        // Collect sibling scans.
        let mut sibling_targets: HashSet<NodeId> = HashSet::new();
        for (&node, state) in &self.dirty_states {
            if state.needs_sibling_invalidation() {
                let max_dist = state
                    .pending_sibling_sets
                    .iter()
                    .map(InvalidationSet::max_direct_adjacent_selectors)
                    .max()
                    .unwrap_or(1);
                plan.sibling_scans.push((node, max_dist));

                let mut sib = next_element_sibling(dom, node);
                let mut dist = 1u32;
                while let Some(s) = sib {
                    if dist > max_dist {
                        break;
                    }
                    let pseudo = self.effective_pseudo_state(dom, s);
                    if state
                        .pending_sibling_sets
                        .iter()
                        .any(|set| set.matches_element(dom, s, pseudo))
                    {
                        sibling_targets.insert(s);
                    }
                    if dist == u32::MAX {
                        break;
                    }
                    dist += 1;
                    sib = next_element_sibling(dom, s);
                }
            }
        }

        // Walk dirty branches from root to collect minimal dirty roots and visit set.
        let mut visited_set = HashSet::new();
        self.plan_walk(
            dom,
            dom.root_id(),
            false,
            &[],
            &sibling_targets,
            &mut visited_set,
            &mut plan,
        );

        plan
    }

    /// Executes a minimal incremental (or initial full) restyle pass over `dom` using
    /// `stylesheets`, updating the internal [`StyleTree`] and returning [`RestylePassResult`].
    pub fn restyle(&mut self, dom: &DomTree, stylesheets: &[&StyleSheet]) -> RestylePassResult {
        if !self.stylesheets_indexed {
            self.rebuild_invalidation_sets(stylesheets);
        }

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        let mut result = RestylePassResult::default();
        result.pass_stats.total_restyles = 1;

        let total_elements = dom
            .nodes()
            .filter(|&id| dom.node_type(id) == Some(NodeType::Element))
            .count() as u64;

        // If nothing is dirty and no full restyle is pending, return immediately in O(1)!
        if !self.full_restyle_needed && !self.is_dirty() {
            result.pass_stats.incremental_restyles = 1;
            result.pass_stats.nodes_skipped = total_elements;
            self.last_pass_stats = result.pass_stats;
            self.stats.merge(&result.pass_stats);
            return result;
        }

        // Phase 1: Resolve all pending sibling invalidation sets before top-down traversal.
        if !self.full_restyle_needed {
            self.flush_sibling_invalidations(dom, &mut result.pass_stats);
        }

        // Phase 2: Build compiled rule index for single-element matching.
        let ua_sheet = user_agent_stylesheet();
        let index = CompiledRuleIndex::build(ua_sheet, stylesheets);

        // Phase 3: Top-down traversal with counting AncestorBloomStack & StyleSharingCache.
        let is_full = self.full_restyle_needed;
        if is_full {
            result.pass_stats.full_restyles = 1;
            self.sharing_cache.invalidate_all();
        } else {
            result.pass_stats.incremental_restyles = 1;
        }

        let mut bloom_stack = AncestorBloomStack::new();
        let mut candidates = Vec::with_capacity(64);
        let mut matched_buf = Vec::with_capacity(64);

        let root = dom.root_id();
        self.restyle_subtree(
            dom,
            root,
            None,
            is_full,
            false,
            &[],
            &index,
            &mut bloom_stack,
            &mut candidates,
            &mut matched_buf,
            generation,
            &mut result,
        );

        self.full_restyle_needed = false;
        self.dirty_states.retain(|_, st| st.is_dirty());

        // Compute skipped elements for accurate telemetry.
        result.pass_stats.nodes_skipped =
            total_elements.saturating_sub(result.pass_stats.nodes_visited);

        self.last_pass_stats = result.pass_stats;
        self.stats.merge(&result.pass_stats);
        result
    }

    // ------------------------------------------------------------------------
    // Internal Invalidation Helpers
    // ------------------------------------------------------------------------

    fn apply_feature_invalidation(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        key: &InvalidationFeatureKey,
    ) {
        let Some(pair) = self.invalidation_map.get_feature(key).cloned() else {
            return;
        };
        if pair.is_empty() {
            return;
        }

        let mut touched = false;
        if pair.invalidates_self {
            self.dirty_states
                .entry(node)
                .or_default()
                .bits
                .insert(RestyleDirtyBits::NEEDS_STYLE_RECALC);
            touched = true;
        }
        if let Some(desc_set) = pair.descendant
            && !desc_set.is_empty()
        {
            self.dirty_states
                .entry(node)
                .or_default()
                .queue_descendant_set(desc_set);
            touched = true;
        }
        if let Some(sib_set) = pair.sibling
            && !sib_set.is_empty()
        {
            self.dirty_states
                .entry(node)
                .or_default()
                .queue_sibling_set(sib_set);
            touched = true;
        }

        if touched {
            self.sharing_cache.invalidate_node(node);
            self.propagate_child_dirty_bits(dom, node);
        }
    }

    fn invalidate_ancestor_chain_diff(
        &mut self,
        dom: &DomTree,
        old_target: Option<NodeId>,
        new_target: Option<NodeId>,
        flag: PseudoStateFlags,
    ) {
        let old_ancs = collect_inclusive_element_ancestors(dom, old_target);
        let new_ancs = collect_inclusive_element_ancestors(dom, new_target);
        let old_set: HashSet<NodeId> = old_ancs.iter().copied().collect();
        let new_set: HashSet<NodeId> = new_ancs.iter().copied().collect();

        for &node in old_set.symmetric_difference(&new_set) {
            self.apply_feature_invalidation(
                dom,
                node,
                &InvalidationFeatureKey::PseudoClass(flag),
            );
        }
    }

    fn flush_sibling_invalidations(
        &mut self,
        dom: &DomTree,
        pass_stats: &mut IncrementalStyleStats,
    ) {
        let pending_origins: Vec<(NodeId, Vec<InvalidationSet>)> = self
            .dirty_states
            .iter_mut()
            .filter_map(|(&node, st)| {
                if st.pending_sibling_sets.is_empty() {
                    return None;
                }
                st.bits.remove(RestyleDirtyBits::NEEDS_SIBLING_INVALIDATION);
                let sets = std::mem::take(&mut st.pending_sibling_sets);
                Some((node, sets))
            })
            .collect();

        for (origin, sets) in pending_origins {
            let max_dist = sets
                .iter()
                .map(InvalidationSet::max_direct_adjacent_selectors)
                .max()
                .unwrap_or(0);
            if max_dist == 0 {
                continue;
            }

            let mut sib = next_element_sibling(dom, origin);
            let mut dist = 1u32;
            while let Some(sib_id) = sib {
                if dist > max_dist {
                    break;
                }
                let sib_pseudo = self.effective_pseudo_state(dom, sib_id);
                for set in &sets {
                    if dist > set.max_direct_adjacent_selectors() {
                        continue;
                    }
                    pass_stats.invalidation_sets_evaluated += 1;
                    if set.matches_element(dom, sib_id, sib_pseudo) {
                        pass_stats.sibling_invalidations_propagated += 1;
                        self.mark_node_dirty(dom, sib_id, RestyleDirtyBits::NEEDS_STYLE_RECALC);
                        if let Some(nested_desc) = set.descendant_set() {
                            self.dirty_states
                                .entry(sib_id)
                                .or_default()
                                .queue_descendant_set(nested_desc.clone());
                            self.propagate_child_dirty_bits(dom, sib_id);
                        }
                    }
                }
                if dist == u32::MAX {
                    break;
                }
                dist += 1;
                sib = next_element_sibling(dom, sib_id);
            }
        }
    }

    fn effective_pseudo_state(&self, dom: &DomTree, node: NodeId) -> PseudoStateFlags {
        let dom_flags = PseudoStateFlags::from_dom_node(dom, node);
        match self.pseudo_states.get(&node) {
            Some(&explicit) => dom_flags.union(explicit),
            None => dom_flags,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_walk(
        &self,
        dom: &DomTree,
        node: NodeId,
        force_subtree: bool,
        inherited_desc_sets: &[InvalidationSet],
        sibling_targets: &HashSet<NodeId>,
        visited_set: &mut HashSet<NodeId>,
        plan: &mut RestylePlan,
    ) {
        let is_elem = dom.node_type(node) == Some(NodeType::Element);
        let state = self.dirty_states.get(&node);

        let self_dirty = force_subtree
            || sibling_targets.contains(&node)
            || state.is_some_and(NodeDirtyState::needs_self_recalc)
            || (is_elem
                && !inherited_desc_sets.is_empty()
                && {
                    let pseudo = self.effective_pseudo_state(dom, node);
                    inherited_desc_sets
                        .iter()
                        .any(|s| s.matches_element(dom, node, pseudo))
                });

        let next_force = force_subtree
            || state.is_some_and(|s| s.bits.contains(RestyleDirtyBits::SUBTREE_RECALC));

        let mut next_desc_sets: Vec<InvalidationSet> = inherited_desc_sets.to_vec();
        if let Some(st) = state {
            for ds in &st.pending_descendant_sets {
                if !next_desc_sets.iter().any(|e| e == ds) {
                    next_desc_sets.push(ds.clone());
                }
            }
        }

        let must_descend = next_force
            || !next_desc_sets.is_empty()
            || state.is_some_and(NodeDirtyState::has_dirty_descendants);

        if is_elem && self_dirty && visited_set.insert(node) {
            if !force_subtree && inherited_desc_sets.is_empty() {
                plan.dirty_roots.push(node);
            }
            plan.nodes_to_visit.push(node);
        }

        if !must_descend && !self_dirty && node != dom.root_id() {
            return;
        }

        // If `self_dirty` without `must_descend`, we stop here (unless forced) — children
        // are only visited if dirty or if inherited properties change at execution time.
        if !must_descend && node != dom.root_id() {
            return;
        }

        let mut child = dom.get_node(node).and_then(|n| n.first_child);
        while let Some(c) = child {
            self.plan_walk(
                dom,
                c,
                next_force,
                &next_desc_sets,
                sibling_targets,
                visited_set,
                plan,
            );
            child = dom.get_node(c).and_then(|n| n.next_sibling);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn restyle_subtree<'r, 'a>(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        parent_arc: Option<Arc<ComputedValues>>,
        force_subtree: bool,
        parent_inherited_changed: bool,
        active_desc_sets: &[InvalidationSet],
        index: &'r CompiledRuleIndex<'a>,
        bloom_stack: &mut AncestorBloomStack,
        candidates: &mut Vec<&'r CompiledSelector<'a>>,
        matched_buf: &mut Vec<CascadeDecl<'a>>,
        generation: u64,
        result: &mut RestylePassResult,
    ) {
        let is_elem = dom.node_type(node) == Some(NodeType::Element);

        // Extract and clear this node's dirty state before descending.
        let (node_bits, own_desc_sets) = if let Some(st) = self.dirty_states.get_mut(&node) {
            let bits = st.bits;
            let dsets = std::mem::take(&mut st.pending_descendant_sets);
            st.bits = RestyleDirtyBits::CLEAN;
            (bits, dsets)
        } else {
            (RestyleDirtyBits::CLEAN, Vec::new())
        };

        let next_force = force_subtree || node_bits.contains(RestyleDirtyBits::SUBTREE_RECALC);

        // Check if any active descendant invalidation set matches this element.
        let mut matched_desc_invalidation = false;
        if is_elem && !active_desc_sets.is_empty() {
            let pseudo = self.effective_pseudo_state(dom, node);
            for set in active_desc_sets {
                result.pass_stats.invalidation_sets_evaluated += 1;
                if set.matches_element(dom, node, pseudo) {
                    matched_desc_invalidation = true;
                    result.pass_stats.descendant_invalidations_propagated += 1;
                    break;
                }
            }
        }

        let needs_recalc = is_elem
            && (next_force
                || parent_inherited_changed
                || matched_desc_invalidation
                || node_bits.intersects(
                    RestyleDirtyBits::NEEDS_STYLE_RECALC
                        .union(RestyleDirtyBits::INHERITED_ONLY_RECALC),
                )
                || !self.style_arcs.contains_key(&node));

        let mut next_parent_arc = parent_arc.clone();
        let mut child_inherited_changed = false;

        if is_elem {
            if needs_recalc {
                result.pass_stats.nodes_visited += 1;
                result.visited_nodes.push(node);

                let old_style = self.style_arcs.get(&node).cloned();
                let new_arc = self.compute_or_share_element_style(
                    dom,
                    node,
                    parent_arc.as_ref(),
                    index,
                    bloom_stack.filter(),
                    candidates,
                    matched_buf,
                    result,
                );

                // Root element font-size defines `rem` for the document.
                if parent_arc.is_none() {
                    self.root_font_size = new_arc.font_size.max(1.0);
                }

                // Compute StyleDiff against previous style.
                let diff_report = match &old_style {
                    Some(old) => compute_style_diff_detailed(old, &new_arc),
                    None => StyleDiffReport {
                        diff: StyleDiff::ReattachRequired,
                        flags: StyleDiffFlags::DISPLAY_STRUCTURE,
                        inherited_changed: true,
                        stacking_context_changed: new_arc.creates_stacking_context(),
                    },
                };

                result.pass_stats.record_diff(diff_report.diff);
                result.node_diffs.insert(node, diff_report.diff);
                result.max_diff = result.max_diff.combine(diff_report.diff);
                child_inherited_changed = diff_report.inherited_changed;

                // If the parent style pointer changed, invalidate cached children that
                // pointed to the old Arc pointer.
                if let Some(ref old) = old_style {
                    let old_ptr = Arc::as_ptr(old) as usize;
                    let new_ptr = Arc::as_ptr(&new_arc) as usize;
                    if old_ptr != new_ptr {
                        self.sharing_cache.invalidate_parent_ptr(old_ptr);
                    }
                }

                self.style_tree.insert(node, (*new_arc).clone());
                self.style_arcs.insert(node, new_arc.clone());
                if let Some(st) = self.dirty_states.get_mut(&node) {
                    st.last_diff = diff_report.diff;
                    st.last_restyled_generation = generation;
                }
                next_parent_arc = Some(new_arc);
            } else if let Some(existing) = self.style_arcs.get(&node) {
                next_parent_arc = Some(existing.clone());
            }
        }

        // Combine inherited descendant invalidation sets with any newly queued sets on this node.
        let combined_desc_sets: Vec<InvalidationSet> = if own_desc_sets.is_empty() {
            active_desc_sets.to_vec()
        } else {
            let mut merged = active_desc_sets.to_vec();
            for ds in own_desc_sets {
                if !merged.iter().any(|e| e == &ds) {
                    merged.push(ds);
                }
            }
            merged
        };

        let has_dirty_child = node_bits.contains(RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC)
            || node_bits.contains(RestyleDirtyBits::DESCENDANT_INVALIDATION_PENDING);

        let should_descend = node == dom.root_id()
            || next_force
            || child_inherited_changed
            || has_dirty_child
            || !combined_desc_sets.is_empty();

        if !should_descend {
            // Prune clean subtree in O(1)!
            if dom.get_node(node).and_then(|n| n.first_child).is_some() {
                result.pass_stats.subtrees_pruned += 1;
            }
            return;
        }

        // Skip non-rendered metadata containers (`script`, `style`, `noscript`).
        if is_elem
            && let Some(tag) = dom.tag_name(node)
            && matches!(tag, "script" | "style" | "noscript")
        {
            return;
        }

        let depth_before = bloom_stack.depth();
        if is_elem {
            bloom_stack.push(dom, node);
        }

        let mut child = dom.get_node(node).and_then(|n| n.first_child);
        while let Some(c) = child {
            self.restyle_subtree(
                dom,
                c,
                next_parent_arc.clone(),
                next_force,
                child_inherited_changed,
                &combined_desc_sets,
                index,
                bloom_stack,
                candidates,
                matched_buf,
                generation,
                result,
            );
            child = dom.get_node(c).and_then(|n| n.next_sibling);
        }

        bloom_stack.truncate(dom, depth_before);
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_or_share_element_style<'r, 'a>(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        parent_arc: Option<&Arc<ComputedValues>>,
        index: &'r CompiledRuleIndex<'a>,
        ancestor_bloom: &AncestorBloomFilter,
        candidates: &mut Vec<&'r CompiledSelector<'a>>,
        matched_buf: &mut Vec<CascadeDecl<'a>>,
        result: &mut RestylePassResult,
    ) -> Arc<ComputedValues> {
        let parent_ptr = parent_arc.map_or(0usize, |arc| Arc::as_ptr(arc) as usize);
        let pseudo_state = self.effective_pseudo_state(dom, node);

        // 1. Try O(1) StyleSharingCache lookup if eligible.
        let sharing_key = StyleSharingKey::from_element_with_bloom(
            dom,
            node,
            parent_ptr,
            ancestor_bloom.mask256(),
            pseudo_state,
            &self.rule_safety,
        )
        .ok();

        if let Some(ref key) = sharing_key {
            result.pass_stats.style_sharing_lookups += 1;
            if let Some(shared_arc) = self.sharing_cache.lookup(key) {
                result.pass_stats.style_sharing_hits += 1;
                result.shared_nodes.push(node);
                return shared_arc;
            }
            result.pass_stats.style_sharing_misses += 1;
        }

        // 2. Cache miss or ineligible: run full selector matching with AncestorBloomFilter!
        result.pass_stats.nodes_recomputed += 1;
        result.recomputed_nodes.push(node);

        index.collect_candidates(dom, node, candidates);
        matched_buf.clear();

        for &sel in candidates.iter() {
            if !sel.bloom_key.is_empty() {
                result.pass_stats.bloom_filter_checks += 1;
                if !ancestor_bloom.might_match(&sel.bloom_key) {
                    result.pass_stats.bloom_filter_rejections += 1;
                    continue;
                }
            }
            if matches_selector(node, sel.selector, dom) {
                for decl in sel.declarations {
                    matched_buf.push(CascadeDecl {
                        important: decl.important,
                        origin: sel.origin,
                        layer_rank: sel.layer_rank,
                        specificity: sel.specificity,
                        source_order: sel.source_order,
                        decl,
                    });
                }
            }
        }

        // Parse inline `style="..."` attribute if present.
        let inline_decls: Vec<Declaration> = dom
            .get_attribute(node, "style")
            .filter(|s| !s.trim().is_empty())
            .map(parse_inline_declarations)
            .unwrap_or_default();

        matched_buf.sort_by(compare_cascade_decl);

        let mut computed = ComputedValues::default();
        if let Some(parent) = parent_arc {
            inherit_from_parent(&mut computed, parent);
        }

        let parent_ref = parent_arc.map(Arc::as_ref);
        // Apply non-important rule declarations first, then non-important inline declarations,
        // then `!important` rule declarations, then `!important` inline declarations.
        for item in matched_buf.iter().filter(|d| !d.important) {
            apply_incremental_declaration(
                &mut computed,
                parent_ref,
                item.decl,
                self.viewport_w,
                self.viewport_h,
                self.root_font_size,
            );
        }
        for decl in inline_decls.iter().filter(|d| !d.important) {
            apply_incremental_declaration(
                &mut computed,
                parent_ref,
                decl,
                self.viewport_w,
                self.viewport_h,
                self.root_font_size,
            );
        }
        for item in matched_buf.iter().filter(|d| d.important) {
            apply_incremental_declaration(
                &mut computed,
                parent_ref,
                item.decl,
                self.viewport_w,
                self.viewport_h,
                self.root_font_size,
            );
        }
        for decl in inline_decls.iter().filter(|d| d.important) {
            apply_incremental_declaration(
                &mut computed,
                parent_ref,
                decl,
                self.viewport_w,
                self.viewport_h,
                self.root_font_size,
            );
        }

        computed.finalize_borders();
        computed.refresh_font();

        let arc = Arc::new(computed);
        if let Some(key) = sharing_key {
            self.sharing_cache.insert(node, key, arc.clone());
        }
        arc
    }
}

/// Returns the next element sibling of `node` (skipping text and comment nodes).
#[inline]
fn next_element_sibling(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = dom.get_node(node)?.next_sibling;
    while let Some(sib) = cur {
        if dom.node_type(sib) == Some(NodeType::Element) {
            return Some(sib);
        }
        cur = dom.get_node(sib)?.next_sibling;
    }
    None
}

/// Collects `target` and all its element ancestors up to the root.
fn collect_inclusive_element_ancestors(dom: &DomTree, target: Option<NodeId>) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = target;
    while let Some(id) = cur {
        if dom.node_type(id) == Some(NodeType::Element) {
            out.push(id);
        }
        cur = dom.parent(id);
    }
    out
}

/// Builds a compact diagnostic summary map of dirty nodes by their [`RestyleDirtyBits`].
pub fn summarize_dirty_nodes(engine: &StyleInvalidationEngine) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    let mut needs_self = 0usize;
    let mut child_dirty = 0usize;
    let mut sibling = 0usize;
    let mut subtree = 0usize;

    for state in engine.dirty_states.values() {
        if state.bits.contains(RestyleDirtyBits::NEEDS_STYLE_RECALC) {
            needs_self += 1;
        }
        if state
            .bits
            .contains(RestyleDirtyBits::CHILD_NEEDS_STYLE_RECALC)
        {
            child_dirty += 1;
        }
        if state.needs_sibling_invalidation() {
            sibling += 1;
        }
        if state.bits.contains(RestyleDirtyBits::SUBTREE_RECALC) {
            subtree += 1;
        }
    }

    counts.insert("needs_style_recalc", needs_self);
    counts.insert("child_needs_style_recalc", child_dirty);
    counts.insert("needs_sibling_invalidation", sibling);
    counts.insert("subtree_recalc", subtree);
    counts
}
