//! W3C CSS Cascading and Inheritance Level 5 & Level 6 Engine (`@layer`, `revert-layer`, `@scope`).
//!
//! Implements:
//! - `@layer` statement ordering (`@layer reset, base, components, utilities;`)
//! - Block `@layer name { ... }`, anonymous `@layer { ... }`, nested `@layer` blocks,
//!   and dot-separated nested sub-layers (`@layer framework.theme`)
//! - Exact W3C Cascade Level 5 §6.1 & §6.4.2 priority sorting:
//!   - Normal declarations: unlayered > later layers > earlier layers (and parent layer > its sub-layers)
//!   - `!important` declarations: **REVERSED** layer order (earlier layers > later layers > unlayered,
//!     and sub-layers > their parent layer!)
//! - Full cascade-wide keywords: `initial`, `inherit`, `unset`, `revert`, and `revert-layer`
//!   (falling back cleanly to the previous cascade layer, previous origin, or inherited/initial value)
//! - W3C CSS Cascade Level 6 `@scope (<root>) [to (<limit>)]` donut-scope matching,
//!   nested `@scope` intersection, `:scope` / `&` binding, and proximity-based tie-breaking
//!   (smaller generational distance from subject to scope root wins at equal specificity!)
//! - `ElementView` adapter over `nirvana_dom::DomTree` so Selectors Level 4 works directly on real DOMs
//! - Full `CascadeTrace` audit trail for DevTools inspection.
#![forbid(unsafe_code)]

use nirvana_core::arena::Id;
use nirvana_css::ast::Specificity;
use nirvana_css::selectors_v4::{
    matches_selector_list_v4, matching_specificity_v4, parse_selector_list_v4, ElementState,
    ElementView, EvalContext, SelectorListV4, TextDirection,
};
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

// ============================================================================
// 1. DomTree -> Selectors Level 4 ElementView Adapter
// ============================================================================

/// Zero-overhead adapter exposing `nirvana_dom::DomTree` to `nirvana_css::selectors_v4`.
#[derive(Clone, Copy)]
pub struct DomElementView<'a> {
    pub dom: &'a DomTree,
}

impl<'a> DomElementView<'a> {
    #[inline]
    pub const fn new(dom: &'a DomTree) -> Self {
        Self { dom }
    }
}

impl ElementView for DomElementView<'_> {
    type Id = Id<Node>;

    fn tag_name(&self, id: Id<Node>) -> Option<&str> {
        self.dom.tag_name(id)
    }

    fn id_attr(&self, id: Id<Node>) -> Option<&str> {
        self.dom.get_attribute(id, "id")
    }

    fn has_class(&self, id: Id<Node>, class_name: &str) -> bool {
        self.dom.get_attribute(id, "class").is_some_and(|cls| {
            cls.split_ascii_whitespace().any(|c| c == class_name)
        })
    }

    fn attr(&self, id: Id<Node>, name: &str) -> Option<&str> {
        self.dom.get_attribute(id, name)
    }

    fn parent_element(&self, id: Id<Node>) -> Option<Id<Node>> {
        let p = self.dom.parent(id)?;
        if self.dom.node_type(p) == Some(NodeType::Element) {
            Some(p)
        } else {
            None
        }
    }

    fn prev_element_sibling(&self, id: Id<Node>) -> Option<Id<Node>> {
        let mut cur = self.dom.get_node(id)?.prev_sibling;
        while let Some(sib) = cur {
            if self.dom.node_type(sib) == Some(NodeType::Element) {
                return Some(sib);
            }
            cur = self.dom.get_node(sib)?.prev_sibling;
        }
        None
    }

    fn next_element_sibling(&self, id: Id<Node>) -> Option<Id<Node>> {
        let mut cur = self.dom.get_node(id)?.next_sibling;
        while let Some(sib) = cur {
            if self.dom.node_type(sib) == Some(NodeType::Element) {
                return Some(sib);
            }
            cur = self.dom.get_node(sib)?.next_sibling;
        }
        None
    }

    fn element_children(&self, id: Id<Node>) -> Vec<Id<Node>> {
        let mut out = Vec::new();
        let mut cur = self.dom.get_node(id).and_then(|n| n.first_child);
        while let Some(cid) = cur {
            if self.dom.node_type(cid) == Some(NodeType::Element) {
                out.push(cid);
            }
            cur = self.dom.get_node(cid).and_then(|n| n.next_sibling);
        }
        out
    }

    fn is_empty_node(&self, id: Id<Node>) -> bool {
        let mut cur = self.dom.get_node(id).and_then(|n| n.first_child);
        while let Some(cid) = cur {
            if matches!(
                self.dom.node_type(cid),
                Some(NodeType::Element | NodeType::Text)
            ) {
                return false;
            }
            cur = self.dom.get_node(cid).and_then(|n| n.next_sibling);
        }
        true
    }

    fn state(&self, id: Id<Node>) -> ElementState {
        let mut st = ElementState::NONE.with(ElementState::DEFINED);
        let es = self.dom.element_state();
        if es.hovered.is_some_and(|h| self.dom.is_inclusive_ancestor(id, h)) {
            st = st.with(ElementState::HOVER);
        }
        if es.active.is_some_and(|a| self.dom.is_inclusive_ancestor(id, a)) {
            st = st.with(ElementState::ACTIVE);
        }
        if es.focused == Some(id) {
            st = st.with(ElementState::FOCUS).with(ElementState::FOCUS_VISIBLE);
        }
        if es.focused.is_some_and(|f| self.dom.is_inclusive_ancestor(id, f)) {
            st = st.with(ElementState::FOCUS_WITHIN);
        }
        if es.target == Some(id) {
            st = st.with(ElementState::TARGET);
        }
        if self.dom.get_attribute(id, "disabled").is_some() {
            st = st.with(ElementState::DISABLED);
        }
        if self.dom.get_attribute(id, "checked").is_some() {
            st = st.with(ElementState::CHECKED);
        }
        if self.dom.get_attribute(id, "required").is_some() {
            st = st.with(ElementState::REQUIRED);
        }
        if self.dom.get_attribute(id, "readonly").is_some() {
            st = st.with(ElementState::READ_ONLY);
        }
        st
    }

    fn direction(&self, id: Id<Node>) -> TextDirection {
        let mut cur = Some(id);
        while let Some(el) = cur {
            if let Some(dir) = self.dom.get_attribute(el, "dir") {
                if dir.eq_ignore_ascii_case("rtl") {
                    return TextDirection::Rtl;
                }
                if dir.eq_ignore_ascii_case("ltr") {
                    return TextDirection::Ltr;
                }
            }
            cur = self.parent_element(el);
        }
        TextDirection::Ltr
    }
}

// ============================================================================
// 2. Cascade Origins, Layer Tree & Ordering (CSS Cascade Level 5 §6.1, §6.4)
// ============================================================================

/// CSS Cascade origins per W3C CSS Cascading and Inheritance Level 5 §6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CascadeOrigin {
    UserAgent,
    User,
    Author,
    Animation,
    Transition,
}

impl CascadeOrigin {
    /// Returns the numeric origin+importance tier per CSS Cascade Level 5 §6.1
    /// (higher value = higher precedence):
    /// 0. Normal User Agent
    /// 1. Normal User
    /// 2. Normal Author
    /// 3. Animations
    /// 4. Important Author
    /// 5. Important User
    /// 6. Important User Agent
    /// 7. Transitions
    #[inline]
    pub const fn cascade_tier(self, important: bool) -> u8 {
        match (self, important) {
            (Self::UserAgent, false) => 0,
            (Self::User, false) => 1,
            (Self::Author, false) => 2,
            (Self::Animation, _) => 3,
            (Self::Author, true) => 4,
            (Self::User, true) => 5,
            (Self::UserAgent, true) => 6,
            (Self::Transition, _) => 7,
        }
    }

    /// Returns true if layer order is reversed for this `(origin, important)` pair.
    ///
    /// Per W3C CSS Cascade Level 5 §6.4.3:
    /// For `!important` declarations in UA, User, and Author origins,
    /// earlier cascade layers have HIGHER priority than later layers and unlayered styles!
    #[inline]
    pub const fn reverses_layer_order(self, important: bool) -> bool {
        important && matches!(self, Self::Author | Self::User | Self::UserAgent)
    }
}

/// Unique identifier for a cascade layer inside a `LayerRegistry`.
/// `LayerId::UNLAYERED` represents the implicit top-level unlayered bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u32);

impl LayerId {
    /// Implicit unlayered bucket (highest priority for normal declarations,
    /// lowest priority for `!important` declarations).
    pub const UNLAYERED: Self = Self(0);
}

/// Resolved monotonic sort rank assigned by `LayerRegistry::compute_layer_order()`.
///
/// Higher `LayerOrder` means later in normal cascade order:
/// - Normal declarations compare `a.layer_order.cmp(&b.layer_order)` (unlayered = `u32::MAX` wins).
/// - `!important` declarations compare `b.layer_order.cmp(&a.layer_order)` (earliest layer = `0` wins!).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerOrder(pub u32);

impl LayerOrder {
    pub const UNLAYERED: Self = Self(u32::MAX);
}

#[derive(Debug, Clone)]
struct LayerNode {
    id: LayerId,
    segment_name: Option<String>,
    full_name: String,
    parent: LayerId,
    /// Child sub-layers in first-seen declaration order.
    children: Vec<LayerId>,
    /// Named child lookup (`segment_name -> LayerId`).
    named_children: HashMap<String, LayerId>,
}

/// Hierarchical cascade layer tree implementing W3C CSS Cascade Level 5 §6.4.
///
/// Supports:
/// - `@layer reset, base, components, utilities;` statement pre-declarations
/// - `@layer base { ... }` block declarations (re-opening existing layer at its original order)
/// - Anonymous `@layer { ... }` (unique, non-reopenable layer at point of appearance)
/// - Dot-separated nested sub-layers (`@layer framework.theme`, `@layer a.b.c`)
/// - Arbitrarily nested `@layer` blocks (`@layer a { @layer b { ... } }`)
#[derive(Debug, Clone)]
pub struct LayerRegistry {
    nodes: Vec<LayerNode>,
    anon_counter: u32,
}

impl Default for LayerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LayerRegistry {
    pub fn new() -> Self {
        let root = LayerNode {
            id: LayerId::UNLAYERED,
            segment_name: None,
            full_name: String::new(),
            parent: LayerId::UNLAYERED,
            children: Vec::new(),
            named_children: HashMap::new(),
        };
        Self {
            nodes: vec![root],
            anon_counter: 0,
        }
    }

    /// Declares a named layer path (supporting dot-separated sub-layers like `"framework.theme"`)
    /// relative to `parent_layer`. If the layer already exists, returns its existing `LayerId`
    /// without changing its established order!
    pub fn declare_named_layer(&mut self, parent_layer: LayerId, dotted_name: &str) -> LayerId {
        let mut current = parent_layer;
        for seg in dotted_name.split('.').map(str::trim).filter(|s| !s.is_empty()) {
            let existing = self.nodes[current.0 as usize]
                .named_children
                .get(seg)
                .copied();
            if let Some(id) = existing {
                current = id;
            } else {
                let new_id = LayerId(self.nodes.len() as u32);
                let parent_full = &self.nodes[current.0 as usize].full_name;
                let full_name = if parent_full.is_empty() {
                    seg.to_string()
                } else {
                    format!("{parent_full}.{seg}")
                };
                self.nodes.push(LayerNode {
                    id: new_id,
                    segment_name: Some(seg.to_string()),
                    full_name,
                    parent: current,
                    children: Vec::new(),
                    named_children: HashMap::new(),
                });
                let parent_node = &mut self.nodes[current.0 as usize];
                parent_node.children.push(new_id);
                parent_node.named_children.insert(seg.to_string(), new_id);
                current = new_id;
            }
        }
        current
    }

    /// Declares a comma-separated `@layer a, b, c.d;` statement relative to `parent_layer`.
    pub fn declare_layer_statement(&mut self, parent_layer: LayerId, names: &[&str]) -> Vec<LayerId> {
        names
            .iter()
            .map(|name| self.declare_named_layer(parent_layer, name))
            .collect()
    }

    /// Declares a fresh anonymous `@layer { ... }` relative to `parent_layer`.
    /// Each anonymous layer gets a unique ID and can never be reopened.
    pub fn declare_anonymous_layer(&mut self, parent_layer: LayerId) -> LayerId {
        self.anon_counter += 1;
        let anon_tag = format!("<anonymous#{}>", self.anon_counter);
        let new_id = LayerId(self.nodes.len() as u32);
        let parent_full = &self.nodes[parent_layer.0 as usize].full_name;
        let full_name = if parent_full.is_empty() {
            anon_tag
        } else {
            format!("{parent_full}.{anon_tag}")
        };
        self.nodes.push(LayerNode {
            id: new_id,
            segment_name: None,
            full_name,
            parent: parent_layer,
            children: Vec::new(),
            named_children: HashMap::new(),
        });
        self.nodes[parent_layer.0 as usize].children.push(new_id);
        new_id
    }

    /// Returns the canonical dot-separated name of a layer (empty string for unlayered).
    pub fn layer_name(&self, id: LayerId) -> &str {
        self.nodes
            .get(id.0 as usize)
            .map(|n| n.full_name.as_str())
            .unwrap_or("")
    }

    /// Returns the local segment name of a layer (`None` for unlayered or anonymous layers).
    pub fn segment_name(&self, id: LayerId) -> Option<&str> {
        self.nodes
            .get(id.0 as usize)
            .and_then(|n| n.segment_name.as_deref())
    }

    /// Returns the parent `LayerId` of `id`.
    pub fn parent_of(&self, id: LayerId) -> LayerId {
        self.nodes
            .get(id.0 as usize)
            .map(|n| n.parent)
            .unwrap_or(LayerId::UNLAYERED)
    }

    /// Looks up a named layer by full dot-separated path (e.g. `"framework.theme"`).
    pub fn lookup(&self, dotted_name: &str) -> Option<LayerId> {
        let mut current = LayerId::UNLAYERED;
        for seg in dotted_name.split('.').map(str::trim).filter(|s| !s.is_empty()) {
            current = *self.nodes[current.0 as usize].named_children.get(seg)?;
        }
        Some(current)
    }

    /// Computes the exact W3C CSS Cascade Level 5 §6.4.2 ordering map (`LayerId -> LayerOrder`).
    ///
    /// Post-order DFS traversal ensures:
    /// - Earlier sibling layers get smaller `LayerOrder` than later sibling layers.
    /// - Sub-layers `A.x`, `A.y` get smaller `LayerOrder` than direct declarations in parent `A`
    ///   (because unlayered declarations within `A` have higher normal priority than `A`'s sub-layers,
    ///   and lower `!important` priority than `A`'s sub-layers!).
    /// - Root `LayerId::UNLAYERED` always receives `LayerOrder::UNLAYERED` (`u32::MAX`).
    pub fn compute_layer_order(&self) -> HashMap<LayerId, LayerOrder> {
        let mut map = HashMap::with_capacity(self.nodes.len());
        let mut rank = 0u32;
        for &child in &self.nodes[0].children {
            self.assign_post_order(child, &mut rank, &mut map);
        }
        map.insert(LayerId::UNLAYERED, LayerOrder::UNLAYERED);
        map
    }

    fn assign_post_order(
        &self,
        id: LayerId,
        rank: &mut u32,
        out: &mut HashMap<LayerId, LayerOrder>,
    ) {
        for &child in &self.nodes[id.0 as usize].children {
            self.assign_post_order(child, rank, out);
        }
        out.insert(id, LayerOrder(*rank));
        *rank += 1;
    }

    /// Returns all registered layers in ascending normal cascade priority order
    /// (earliest/lowest-priority first, `UNLAYERED` last).
    pub fn ordered_layer_names(&self) -> Vec<(LayerId, String, LayerOrder)> {
        let order = self.compute_layer_order();
        let mut list: Vec<(LayerId, String, LayerOrder)> = self
            .nodes
            .iter()
            .map(|n| {
                let ord = order.get(&n.id).copied().unwrap_or(LayerOrder::UNLAYERED);
                (n.id, n.full_name.clone(), ord)
            })
            .collect();
        list.sort_by_key(|&(_, _, ord)| ord);
        list
    }

    pub fn layer_count(&self) -> usize {
        self.nodes.len()
    }
}

// ============================================================================
// 3. `@scope (<root>) [to (<limit>)]` Donut-Scope Engine (CSS Cascade 6 §2.5)
// ============================================================================

/// Scoping proximity between a matched element and its `@scope` root.
///
/// Smaller `hops` means closer to the scope root and WINS when two rules have equal
/// origin, layer, and specificity (CSS Cascade Level 6 §6.1).
/// Unscoped rules have `ScopeProximity::Unscoped` (infinite hops), so a scoped rule
/// beats an unscoped rule of equal specificity!
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeProximity {
    Bounded(usize),
    Unscoped,
}

impl ScopeProximity {
    #[inline]
    pub fn hops(self) -> usize {
        match self {
            Self::Bounded(d) => d,
            Self::Unscoped => usize::MAX,
        }
    }

    /// Combines nested `@scope` proximities (takes the tighter/innermost proximity).
    #[inline]
    pub fn combine_nested(outer: Self, inner: Self) -> Self {
        match (outer, inner) {
            (Self::Unscoped, x) | (x, Self::Unscoped) => x,
            (Self::Bounded(a), Self::Bounded(b)) => Self::Bounded(a.min(b)),
        }
    }
}

/// Parsed `@scope (<root>) [to (<limit>)]` condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeCondition {
    /// Optional `<scope-start>` selector list. When `None`, the implicit scope root
    /// (parent element of the `<style>` element, if provided) is used.
    pub root: Option<SelectorListV4>,
    /// Optional `<scope-end>` limit selector list (donut hole).
    /// Elements matching `limit` and their descendants are excluded from the scope.
    pub limit: Option<SelectorListV4>,
}

impl ScopeCondition {
    /// Parses a `@scope` prelude such as:
    /// - `(.card)`
    /// - `(.card) to (.nested-card)`
    /// - `(.card, .panel) to (:scope > .footer, .isolated)`
    /// - `to (.footer)`
    /// - `` (empty -> implicit scope root)
    pub fn parse(prelude: &str) -> Result<Self, CascadeParseError> {
        let trimmed = prelude.trim();
        if trimmed.is_empty() {
            return Ok(Self {
                root: None,
                limit: None,
            });
        }

        let mut pos = 0usize;
        let mut root = None;
        let mut limit = None;

        // Optional leading `(<root>)`
        if trimmed[pos..].starts_with('(') {
            let (inner, next_pos) = extract_parens(trimmed, pos)?;
            pos = next_pos;
            let inner_t = inner.trim();
            if !inner_t.is_empty() {
                let parsed = parse_selector_list_v4(inner_t).map_err(|e| {
                    CascadeParseError::new(format!("invalid @scope root selector `{inner_t}`: {e}"))
                })?;
                root = Some(parsed);
            }
        }

        // Skip whitespace
        while pos < trimmed.len() && trimmed.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }

        // Optional `to (<limit>)`
        if pos < trimmed.len() {
            let rest = &trimmed[pos..];
            if rest.len() >= 2
                && rest[..2].eq_ignore_ascii_case("to")
                && rest[2..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_whitespace() || c == '(')
            {
                pos += 2;
                while pos < trimmed.len() && trimmed.as_bytes()[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if !trimmed[pos..].starts_with('(') {
                    return Err(CascadeParseError::new(
                        "expected '(' after 'to' in @scope prelude",
                    ));
                }
                let (inner, next_pos) = extract_parens(trimmed, pos)?;
                pos = next_pos;
                let inner_t = inner.trim();
                if !inner_t.is_empty() {
                    let parsed = parse_selector_list_v4(inner_t).map_err(|e| {
                        CascadeParseError::new(format!(
                            "invalid @scope limit selector `{inner_t}`: {e}"
                        ))
                    })?;
                    limit = Some(parsed);
                }
            } else {
                return Err(CascadeParseError::new(format!(
                    "unexpected trailing tokens in @scope prelude: `{rest}`"
                )));
            }
        }

        while pos < trimmed.len() && trimmed.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < trimmed.len() {
            return Err(CascadeParseError::new(format!(
                "unexpected trailing tokens in @scope prelude: `{}`",
                &trimmed[pos..]
            )));
        }

        Ok(Self { root, limit })
    }

    /// Evaluates whether `element` is in scope for this `@scope` condition, returning
    /// the matched scoping root and minimum generational hop distance `(root_id, hops)`.
    ///
    /// Implements exact W3C CSS Cascade Level 6 §2.5.4 donut-scope semantics:
    /// 1. Walk ancestors from `element` upward (`hops = 0` for `element` itself, `1` for parent, ...).
    /// 2. For each candidate scoping root `R` matching `self.root` (or `implicit_root`):
    ///    - Check every node `X` on the path from `element` up to (but NOT including) `R`
    ///      (note: per spec, if `hops == 0` and `R == element`, `R` is the scoping root and is
    ///      NOT excluded by `limit` unless `limit` matches `R` itself when `R` is evaluated as
    ///      a limit — specifically in CSS Cascade 6 §2.5.4: the scoping limit is evaluated
    ///      with `:scope` set to `R`; if `element` or any ancestor strictly below `R` matches
    ///      `limit`, then `element` is NOT in scope of `R`!).
    /// 3. Return the first (closest / minimum-hop) valid scoping root `R`!
    pub fn match_element<V: ElementView>(
        &self,
        view: &V,
        element: V::Id,
        implicit_root: Option<V::Id>,
    ) -> Option<(V::Id, usize)> {
        // Collect path from `element` upward: path[0] = element, path[1] = parent, ...
        let mut path = Vec::new();
        let mut cur = Some(element);
        while let Some(node) = cur {
            path.push(node);
            cur = view.parent_element(node);
        }

        let default_ctx = EvalContext::default();

        for (hops, &candidate_root) in path.iter().enumerate() {
            let is_root = match &self.root {
                Some(root_sel) => {
                    matches_selector_list_v4(view, candidate_root, root_sel, default_ctx)
                }
                None => implicit_root.is_some_and(|ir| ir == candidate_root),
            };

            if !is_root {
                continue;
            }

            // Check donut limit: no node in `path[0..hops]` (i.e. `element` and ancestors
            // strictly below `candidate_root`) may match `self.limit` (with `:scope` = `candidate_root`).
            let blocked_by_limit = if let Some(limit_sel) = &self.limit {
                let limit_ctx = EvalContext {
                    scope_root: Some(candidate_root),
                    ignore_pseudo_elements: false,
                };
                path[..hops]
                    .iter()
                    .any(|&node| matches_selector_list_v4(view, node, limit_sel, limit_ctx))
            } else {
                false
            };

            if !blocked_by_limit {
                // Since we walk upward from `element`, the first valid root has minimal `hops`!
                return Some((candidate_root, hops));
            }
        }

        None
    }
}

/// Evaluates a stack of nested `@scope` conditions (outermost to innermost) for `element`.
/// Returns `Some((innermost_scope_root, proximity))` if `element` satisfies ALL enclosing scopes.
pub fn match_scope_stack<V: ElementView>(
    view: &V,
    element: V::Id,
    scopes: &[ScopeCondition],
    implicit_root: Option<V::Id>,
) -> Option<(Option<V::Id>, ScopeProximity)> {
    if scopes.is_empty() {
        return Some((None, ScopeProximity::Unscoped));
    }

    let mut active_root = implicit_root;
    let mut best_proximity = ScopeProximity::Unscoped;

    for scope in scopes {
        let (matched_root, hops) = scope.match_element(view, element, active_root)?;
        active_root = Some(matched_root);
        best_proximity = ScopeProximity::combine_nested(best_proximity, ScopeProximity::Bounded(hops));
    }

    Some((active_root, best_proximity))
}

// ============================================================================
// 4. Cascade-Wide Keywords & Property Metadata
// ============================================================================

/// CSS-wide cascade keywords (CSS Cascade Level 5 §7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CascadeKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

impl CascadeKeyword {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "initial" => Some(Self::Initial),
            "inherit" => Some(Self::Inherit),
            "unset" => Some(Self::Unset),
            "revert" => Some(Self::Revert),
            "revert-layer" => Some(Self::RevertLayer),
            _ => None,
        }
    }
}

/// Property value either as a concrete specified value or a CSS-wide cascade keyword.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredValue {
    Keyword(CascadeKeyword),
    Value(String),
}

impl DeclaredValue {
    pub fn parse(raw: &str) -> Self {
        if let Some(kw) = CascadeKeyword::parse(raw) {
            Self::Keyword(kw)
        } else {
            Self::Value(raw.trim().to_string())
        }
    }
}

/// Metadata describing whether a CSS property is inherited by default and its initial value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyInfo {
    pub inherited: bool,
    pub initial_value: String,
}

/// Registry of standard CSS properties (inheritance & initial values) for resolving
/// `initial`, `inherit`, `unset`, `revert`, and `revert-layer`.
#[derive(Debug, Clone)]
pub struct PropertyMetadataRegistry {
    props: HashMap<String, PropertyInfo>,
}

impl Default for PropertyMetadataRegistry {
    fn default() -> Self {
        let mut props = HashMap::new();
        let entries: &[(&str, bool, &str)] = &[
            ("color", true, "canvastext"),
            ("font-size", true, "16px"),
            ("font-family", true, "serif"),
            ("font-weight", true, "400"),
            ("font-style", true, "normal"),
            ("line-height", true, "normal"),
            ("text-align", true, "start"),
            ("text-transform", true, "none"),
            ("letter-spacing", true, "normal"),
            ("word-spacing", true, "normal"),
            ("white-space", true, "normal"),
            ("visibility", true, "visible"),
            ("cursor", true, "auto"),
            ("direction", true, "ltr"),
            ("orphans", true, "2"),
            ("widows", true, "2"),
            ("background-color", false, "transparent"),
            ("background", false, "none"),
            ("display", false, "inline"),
            ("position", false, "static"),
            ("width", false, "auto"),
            ("height", false, "auto"),
            ("margin-top", false, "0px"),
            ("margin-right", false, "0px"),
            ("margin-bottom", false, "0px"),
            ("margin-left", false, "0px"),
            ("padding-top", false, "0px"),
            ("padding-right", false, "0px"),
            ("padding-bottom", false, "0px"),
            ("padding-left", false, "0px"),
            ("border-width", false, "medium"),
            ("border-style", false, "none"),
            ("border-color", false, "currentcolor"),
            ("border-radius", false, "0px"),
            ("opacity", false, "1"),
            ("z-index", false, "auto"),
            ("overflow", false, "visible"),
            ("box-sizing", false, "content-box"),
            ("box-decoration-break", false, "slice"),
            ("break-before", false, "auto"),
            ("break-after", false, "auto"),
            ("break-inside", false, "auto"),
            ("gap", false, "normal"),
            ("flex-direction", false, "row"),
            ("justify-content", false, "normal"),
            ("align-items", false, "normal"),
        ];
        for &(name, inherited, initial) in entries {
            props.insert(
                name.to_string(),
                PropertyInfo {
                    inherited,
                    initial_value: initial.to_string(),
                },
            );
        }
        Self { props }
    }
}

impl PropertyMetadataRegistry {
    pub fn register(&mut self, name: impl Into<String>, inherited: bool, initial: impl Into<String>) {
        self.props.insert(
            name.into().to_ascii_lowercase(),
            PropertyInfo {
                inherited,
                initial_value: initial.into(),
            },
        );
    }

    pub fn is_inherited(&self, property: &str) -> bool {
        if property.starts_with("--") {
            return true; // CSS custom properties always inherit by default
        }
        self.props
            .get(&property.to_ascii_lowercase())
            .is_some_and(|p| p.inherited)
    }

    pub fn initial_value(&self, property: &str) -> &str {
        if property.starts_with("--") {
            return "";
        }
        self.props
            .get(&property.to_ascii_lowercase())
            .map(|p| p.initial_value.as_str())
            .unwrap_or("initial")
    }
}

// ============================================================================
// 5. Cascade Declarations, Rules & Exact Priority Key (CSS Cascade 5/6 §6.1)
// ============================================================================

/// A single CSS declaration inside a rule or inline style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeDeclaration {
    pub property: String,
    pub value: DeclaredValue,
    pub important: bool,
}

impl CascadeDeclaration {
    pub fn new(property: impl Into<String>, raw_value: &str, important: bool) -> Self {
        Self {
            property: property.into().to_ascii_lowercase(),
            value: DeclaredValue::parse(raw_value),
            important,
        }
    }
}

/// A style rule tagged with its cascade origin, cascade layer, `@scope` stack, and source order.
#[derive(Debug, Clone)]
pub struct CascadeRule {
    pub selectors: SelectorListV4,
    pub declarations: Vec<CascadeDeclaration>,
    pub origin: CascadeOrigin,
    pub layer_id: LayerId,
    pub scopes: Vec<ScopeCondition>,
    pub source_order: u32,
}

/// Exact W3C CSS Cascade Level 5 & Level 6 priority sort key for a matched declaration.
///
/// `Ord` compares lower-priority < higher-priority, so sorting descending puts the
/// winning declaration first!
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CascadeKey {
    pub origin: CascadeOrigin,
    pub important: bool,
    /// Encapsulation context depth (0 = outer/document, higher = inner shadow tree).
    pub encapsulation_depth: u16,
    /// True if this declaration came from an inline `style="..."` attribute.
    pub is_inline_style: bool,
    /// Resolved layer order from `LayerRegistry::compute_layer_order()`.
    pub layer_order: LayerOrder,
    /// Unique layer ID (used by `revert-layer` to skip declarations in the same layer).
    pub layer_id: LayerId,
    /// Specificity of the matching selector (inline styles bypass specificity).
    pub specificity: Specificity,
    /// Scoping proximity from `@scope` (smaller hops = higher priority at equal specificity).
    pub scope_proximity: ScopeProximity,
    /// Monotonic source order (later wins).
    pub source_order: u32,
    /// Declaration index within the rule (later wins).
    pub declaration_order: u32,
}

impl Ord for CascadeKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // 1. Origin & Importance (CSS Cascade Level 5 §6.1)
        let tier_cmp = self
            .origin
            .cascade_tier(self.important)
            .cmp(&other.origin.cascade_tier(other.important));
        if tier_cmp != Ordering::Equal {
            return tier_cmp;
        }

        // 2. Context / Encapsulation (normal: inner beats outer; important: outer beats inner)
        let enc_cmp = if self.important {
            other.encapsulation_depth.cmp(&self.encapsulation_depth)
        } else {
            self.encapsulation_depth.cmp(&other.encapsulation_depth)
        };
        if enc_cmp != Ordering::Equal {
            return enc_cmp;
        }

        // 3. Element-Attached Inline Styles (`style=""`)
        // Per CSS Cascade Level 5 §6.1: inline styles beat all stylesheet declarations
        // (normal inline beats normal layered/unlayered; important inline beats important layered/unlayered!)
        let inline_cmp = self.is_inline_style.cmp(&other.is_inline_style);
        if inline_cmp != Ordering::Equal {
            return inline_cmp;
        }

        // 4. Cascade Layers (CSS Cascade Level 5 §6.4.3)
        // Normal: higher LayerOrder wins (unlayered > later > earlier).
        // !important: LOWER LayerOrder wins (earlier > later > unlayered)!
        let layer_cmp = if self.origin.reverses_layer_order(self.important) {
            other.layer_order.cmp(&self.layer_order)
        } else {
            self.layer_order.cmp(&other.layer_order)
        };
        if layer_cmp != Ordering::Equal {
            return layer_cmp;
        }

        // 5. Selector Specificity (higher wins)
        let spec_cmp = self.specificity.cmp(&other.specificity);
        if spec_cmp != Ordering::Equal {
            return spec_cmp;
        }

        // 6. `@scope` Proximity (CSS Cascade Level 6 §6.1): SMALLER hop count wins!
        let prox_cmp = other.scope_proximity.hops().cmp(&self.scope_proximity.hops());
        if prox_cmp != Ordering::Equal {
            return prox_cmp;
        }

        // 7. Source Order & Declaration Order (later wins)
        self.source_order
            .cmp(&other.source_order)
            .then_with(|| self.declaration_order.cmp(&other.declaration_order))
    }
}

impl PartialOrd for CascadeKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// One candidate declaration matched for a property on an element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeCandidate {
    pub key: CascadeKey,
    pub value: DeclaredValue,
    pub layer_name: String,
}

/// Resolution outcome for a single CSS property after running the cascade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProperty {
    pub property: String,
    pub value: String,
    pub source: ResolutionSource,
    /// Number of `revert-layer` or `revert` rollbacks executed before settling.
    pub revert_hops: usize,
}

/// Explains where a resolved property value came from (useful for DevTools & tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionSource {
    Declared {
        origin: CascadeOrigin,
        layer_id: LayerId,
        layer_name: String,
        important: bool,
        is_inline: bool,
        specificity: Specificity,
        scope_proximity: ScopeProximity,
    },
    Inherited,
    Initial,
}

/// Detailed audit trace of all candidates considered for a property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyCascadeTrace {
    pub property: String,
    /// All candidates sorted from highest priority to lowest priority.
    pub candidates_desc: Vec<CascadeCandidate>,
    pub resolved: ResolvedProperty,
}

// ============================================================================
// 6. Cascade Stylesheet Parser (`@layer`, `@scope`, Rules, Declarations)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeParseError {
    pub message: String,
}

impl CascadeParseError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CascadeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CascadeParseError: {}", self.message)
    }
}

impl std::error::Error for CascadeParseError {}

/// A parsed stylesheet with its origin, layer tree, and extracted rules.
#[derive(Debug, Clone)]
pub struct CascadeStylesheet {
    pub origin: CascadeOrigin,
    pub layers: LayerRegistry,
    pub rules: Vec<CascadeRule>,
    pub implicit_scope_root_selector: Option<String>,
}

/// Parses a CSS stylesheet containing `@layer` statements/blocks (named, anonymous,
/// dot-separated, nested), `@scope (<root>) [to (<limit>)]` blocks, and style rules.
pub fn parse_cascade_stylesheet(
    css: &str,
    origin: CascadeOrigin,
) -> Result<CascadeStylesheet, CascadeParseError> {
    let mut layers = LayerRegistry::new();
    let mut rules = Vec::new();
    let mut source_order = 0u32;

    parse_block_into(
        css,
        origin,
        LayerId::UNLAYERED,
        &[],
        &mut layers,
        &mut rules,
        &mut source_order,
    )?;

    Ok(CascadeStylesheet {
        origin,
        layers,
        rules,
        implicit_scope_root_selector: None,
    })
}

/// Parses an inline `style="..."` attribute string into `CascadeDeclaration`s.
pub fn parse_inline_style_declarations(inline_css: &str) -> Vec<CascadeDeclaration> {
    parse_declarations_block(inline_css)
}

fn parse_block_into(
    input: &str,
    origin: CascadeOrigin,
    current_layer: LayerId,
    scope_stack: &[ScopeCondition],
    layers: &mut LayerRegistry,
    rules: &mut Vec<CascadeRule>,
    source_order: &mut u32,
) -> Result<(), CascadeParseError> {
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        i = skip_ws_and_comments(input, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b';' {
            i += 1;
            continue;
        }

        let stmt_start = i;
        let mut depth_paren = 0usize;
        let mut depth_bracket = 0usize;
        let mut quote: Option<u8> = None;
        let mut delim = None;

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
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth_paren += 1,
                b')' => depth_paren = depth_paren.saturating_sub(1),
                b'[' => depth_bracket += 1,
                b']' => depth_bracket = depth_bracket.saturating_sub(1),
                b';' if depth_paren == 0 && depth_bracket == 0 => {
                    delim = Some(b';');
                    break;
                }
                b'{' if depth_paren == 0 && depth_bracket == 0 => {
                    delim = Some(b'{');
                    break;
                }
                _ => {}
            }
            i += 1;
        }

        let header = strip_comments(&input[stmt_start..i]).trim().to_string();

        match delim {
            Some(b';') => {
                i += 1;
                // `@layer a, b, c.d;` statement
                if let Some(rest) = strip_at_keyword(&header, "layer") {
                    let names: Vec<&str> = rest
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !names.is_empty() {
                        layers.declare_layer_statement(current_layer, &names);
                    }
                }
            }
            Some(b'{') => {
                let body_start = i + 1;
                let body_end = find_matching_brace(input, i)?;
                let body = &input[body_start..body_end];
                i = body_end + 1;

                if let Some(rest) = strip_at_keyword(&header, "layer") {
                    let name = rest.trim();
                    let next_layer = if name.is_empty() {
                        layers.declare_anonymous_layer(current_layer)
                    } else {
                        layers.declare_named_layer(current_layer, name)
                    };
                    parse_block_into(
                        body,
                        origin,
                        next_layer,
                        scope_stack,
                        layers,
                        rules,
                        source_order,
                    )?;
                } else if let Some(rest) = strip_at_keyword(&header, "scope") {
                    let cond = ScopeCondition::parse(rest)?;
                    let mut next_scopes = scope_stack.to_vec();
                    next_scopes.push(cond);
                    parse_block_into(
                        body,
                        origin,
                        current_layer,
                        &next_scopes,
                        layers,
                        rules,
                        source_order,
                    )?;
                } else if header.starts_with('@') {
                    // Other at-rules (e.g., `@media all`, `@supports ...`) — recurse body transparently
                    // if it contains nested rules.
                    parse_block_into(
                        body,
                        origin,
                        current_layer,
                        scope_stack,
                        layers,
                        rules,
                        source_order,
                    )?;
                } else if !header.is_empty() {
                    // Standard style rule
                    if let Ok(selectors) = parse_selector_list_v4(&header) {
                        let declarations = parse_declarations_block(body);
                        if !declarations.is_empty() {
                            *source_order += 1;
                            rules.push(CascadeRule {
                                selectors,
                                declarations,
                                origin,
                                layer_id: current_layer,
                                scopes: scope_stack.to_vec(),
                                source_order: *source_order,
                            });
                        }
                    }
                }
            }
            None => break,
            _ => unreachable!(),
        }
    }

    Ok(())
}

fn parse_declarations_block(body: &str) -> Vec<CascadeDeclaration> {
    let mut out = Vec::new();
    let cleaned = strip_comments(body);

    for raw_stmt in split_top_level_semicolons(&cleaned) {
        let stmt = raw_stmt.trim();
        if stmt.is_empty() {
            continue;
        }
        let Some(colon) = find_top_level_colon(stmt) else {
            continue;
        };
        let prop = stmt[..colon].trim().to_ascii_lowercase();
        if prop.is_empty() {
            continue;
        }
        let raw_val = stmt[colon + 1..].trim();
        let (val, important) = split_important(raw_val);
        if val.is_empty() {
            continue;
        }

        // Expand common box shorthands when not a CSS-wide keyword, or keep longhand directly
        if CascadeKeyword::parse(val).is_none() {
            match prop.as_str() {
                "margin" => {
                    if let Some([t, r, b, l]) = expand_four_sides(val) {
                        out.push(CascadeDeclaration::new("margin-top", t, important));
                        out.push(CascadeDeclaration::new("margin-right", r, important));
                        out.push(CascadeDeclaration::new("margin-bottom", b, important));
                        out.push(CascadeDeclaration::new("margin-left", l, important));
                        continue;
                    }
                }
                "padding" => {
                    if let Some([t, r, b, l]) = expand_four_sides(val) {
                        out.push(CascadeDeclaration::new("padding-top", t, important));
                        out.push(CascadeDeclaration::new("padding-right", r, important));
                        out.push(CascadeDeclaration::new("padding-bottom", b, important));
                        out.push(CascadeDeclaration::new("padding-left", l, important));
                        continue;
                    }
                }
                _ => {}
            }
        } else if prop == "margin" {
            for side in ["margin-top", "margin-right", "margin-bottom", "margin-left"] {
                out.push(CascadeDeclaration::new(side, val, important));
            }
            continue;
        } else if prop == "padding" {
            for side in ["padding-top", "padding-right", "padding-bottom", "padding-left"] {
                out.push(CascadeDeclaration::new(side, val, important));
            }
            continue;
        }

        out.push(CascadeDeclaration::new(prop, val, important));
    }

    out
}

fn expand_four_sides(val: &str) -> Option<[&str; 4]> {
    let parts: Vec<&str> = val.split_ascii_whitespace().collect();
    match parts.as_slice() {
        [a] => Some([a, a, a, a]),
        [v, h] => Some([v, h, v, h]),
        [t, h, b] => Some([t, h, b, h]),
        [t, r, b, l] => Some([t, r, b, l]),
        _ => None,
    }
}

fn split_important(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if let Some(idx) = trimmed.rfind('!')
        && trimmed[idx + 1..].trim().eq_ignore_ascii_case("important") {
            return (trimmed[..idx].trim_end(), true);
        }
    (trimmed, false)
}

fn strip_at_keyword<'a>(header: &'a str, kw: &str) -> Option<&'a str> {
    let rest = header.strip_prefix('@')?;
    if rest.len() >= kw.len() && rest[..kw.len()].eq_ignore_ascii_case(kw) {
        let after = &rest[kw.len()..];
        if after.is_empty()
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_whitespace() || c == '(')
        {
            return Some(after.trim());
        }
    }
    None
}

// ============================================================================
// 7. Full Cascade Engine (`@layer`, `@scope`, `revert-layer`, Multi-Origin)
// ============================================================================

/// Multi-origin W3C CSS Cascade Level 5 & Level 6 resolution engine.
///
/// Holds UA, User, and Author stylesheets (each with its own independent `LayerRegistry`
/// per CSS Cascade Level 5 §6.4.1 — layers are scoped per origin!), plus property metadata.
#[derive(Debug, Clone, Default)]
pub struct CascadeEngine {
    pub metadata: PropertyMetadataRegistry,
    ua_sheets: Vec<CascadeStylesheet>,
    user_sheets: Vec<CascadeStylesheet>,
    author_sheets: Vec<CascadeStylesheet>,
    /// Merged layer registries per origin so `@layer` ordering spans multiple `<style>` tags
    /// in the same origin (CSS Cascade Level 5 §6.4.1).
    author_layers: LayerRegistry,
    user_layers: LayerRegistry,
    ua_layers: LayerRegistry,
    next_global_source_order: u32,
}

impl CascadeEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and adds a stylesheet to this engine, merging its `@layer` declarations into
    /// the origin's unified `LayerRegistry` so layer order spans across multiple stylesheets.
    pub fn add_stylesheet(
        &mut self,
        css: &str,
        origin: CascadeOrigin,
    ) -> Result<(), CascadeParseError> {
        let mut rules = Vec::new();
        let layers = match origin {
            CascadeOrigin::UserAgent => &mut self.ua_layers,
            CascadeOrigin::User => &mut self.user_layers,
            CascadeOrigin::Author | CascadeOrigin::Animation | CascadeOrigin::Transition => {
                &mut self.author_layers
            }
        };

        parse_block_into(
            css,
            origin,
            LayerId::UNLAYERED,
            &[],
            layers,
            &mut rules,
            &mut self.next_global_source_order,
        )?;

        let sheet = CascadeStylesheet {
            origin,
            layers: layers.clone(),
            rules,
            implicit_scope_root_selector: None,
        };

        match origin {
            CascadeOrigin::UserAgent => self.ua_sheets.push(sheet),
            CascadeOrigin::User => self.user_sheets.push(sheet),
            CascadeOrigin::Author | CascadeOrigin::Animation | CascadeOrigin::Transition => {
                self.author_sheets.push(sheet);
            }
        }
        Ok(())
    }

    /// Returns the unified `LayerRegistry` for an origin.
    pub fn layer_registry(&self, origin: CascadeOrigin) -> &LayerRegistry {
        match origin {
            CascadeOrigin::UserAgent => &self.ua_layers,
            CascadeOrigin::User => &self.user_layers,
            CascadeOrigin::Author | CascadeOrigin::Animation | CascadeOrigin::Transition => {
                &self.author_layers
            }
        }
    }

    /// Computes all cascaded property values for `element` in `view`, given optional
    /// inline declarations, parent computed values (for inheritance), and implicit scope root.
    pub fn cascade_element<V: ElementView>(
        &self,
        view: &V,
        element: V::Id,
        inline_style: Option<&str>,
        parent_values: &HashMap<String, String>,
        implicit_scope_root: Option<V::Id>,
    ) -> BTreeMap<String, ResolvedProperty> {
        let traces = self.cascade_element_with_trace(
            view,
            element,
            inline_style,
            parent_values,
            implicit_scope_root,
        );
        traces
            .into_iter()
            .map(|(k, v)| (k, v.resolved))
            .collect()
    }

    /// Runs the full cascade for `element` and returns detailed per-property `PropertyCascadeTrace`s
    /// (every candidate in priority order + final winning value + revert hop count).
    pub fn cascade_element_with_trace<V: ElementView>(
        &self,
        view: &V,
        element: V::Id,
        inline_style: Option<&str>,
        parent_values: &HashMap<String, String>,
        implicit_scope_root: Option<V::Id>,
    ) -> BTreeMap<String, PropertyCascadeTrace> {
        let ua_order = self.ua_layers.compute_layer_order();
        let user_order = self.user_layers.compute_layer_order();
        let author_order = self.author_layers.compute_layer_order();

        let mut by_property: BTreeMap<String, Vec<CascadeCandidate>> = BTreeMap::new();

        // Collect candidates from UA, User, and Author stylesheets
        for (sheets, order_map, registry) in [
            (&self.ua_sheets, &ua_order, &self.ua_layers),
            (&self.user_sheets, &user_order, &self.user_layers),
            (&self.author_sheets, &author_order, &self.author_layers),
        ] {
            for sheet in sheets {
                for rule in &sheet.rules {
                    // 1. Check `@scope` donut stack first (fast reject if out of scope)
                    let Some((scope_root, scope_proximity)) =
                        match_scope_stack(view, element, &rule.scopes, implicit_scope_root)
                    else {
                        continue;
                    };

                    // 2. Match rule's Selectors Level 4 list with `:scope` bound to `scope_root`
                    let ctx = EvalContext {
                        scope_root,
                        ignore_pseudo_elements: false,
                    };
                    let Some(spec) = matching_specificity_v4(view, element, &rule.selectors, ctx)
                    else {
                        continue;
                    };

                    let layer_order = order_map
                        .get(&rule.layer_id)
                        .copied()
                        .unwrap_or(LayerOrder::UNLAYERED);
                    let layer_name = registry.layer_name(rule.layer_id).to_string();

                    for (decl_idx, decl) in rule.declarations.iter().enumerate() {
                        let key = CascadeKey {
                            origin: rule.origin,
                            important: decl.important,
                            encapsulation_depth: 0,
                            is_inline_style: false,
                            layer_order,
                            layer_id: rule.layer_id,
                            specificity: spec,
                            scope_proximity,
                            source_order: rule.source_order,
                            declaration_order: decl_idx as u32,
                        };
                        by_property
                            .entry(decl.property.clone())
                            .or_default()
                            .push(CascadeCandidate {
                                key,
                                value: decl.value.clone(),
                                layer_name: layer_name.clone(),
                            });
                    }
                }
            }
        }

        // Collect inline `style="..."` declarations
        if let Some(inline_css) = inline_style {
            let inline_decls = parse_inline_style_declarations(inline_css);
            for (decl_idx, decl) in inline_decls.into_iter().enumerate() {
                let key = CascadeKey {
                    origin: CascadeOrigin::Author,
                    important: decl.important,
                    encapsulation_depth: 0,
                    is_inline_style: true,
                    layer_order: LayerOrder::UNLAYERED,
                    layer_id: LayerId::UNLAYERED,
                    specificity: Specificity::new(0, 0, 0),
                    scope_proximity: ScopeProximity::Unscoped,
                    source_order: u32::MAX,
                    declaration_order: decl_idx as u32,
                };
                by_property
                    .entry(decl.property.clone())
                    .or_default()
                    .push(CascadeCandidate {
                        key,
                        value: decl.value,
                        layer_name: "<inline>".to_string(),
                    });
            }
        }

        // Sort each property's candidates descending and resolve cascade keywords
        let mut traces = BTreeMap::new();
        for (prop, mut candidates) in by_property {
            candidates.sort_by_key(|b| std::cmp::Reverse(b.key));
            let resolved = self.resolve_property_candidates(&prop, &candidates, parent_values);
            traces.insert(
                prop.clone(),
                PropertyCascadeTrace {
                    property: prop,
                    candidates_desc: candidates,
                    resolved,
                },
            );
        }

        traces
    }

    /// Resolves a sorted (highest-priority-first) list of candidates for `property`,
    /// executing exact W3C CSS Cascade Level 5 `revert-layer`, `revert`, `unset`, `inherit`,
    /// and `initial` semantics!
    pub fn resolve_property_candidates(
        &self,
        property: &str,
        candidates_desc: &[CascadeCandidate],
        parent_values: &HashMap<String, String>,
    ) -> ResolvedProperty {
        let mut idx = 0usize;
        let mut revert_hops = 0usize;

        while idx < candidates_desc.len() {
            let cand = &candidates_desc[idx];
            match &cand.value {
                DeclaredValue::Value(val) => {
                    return ResolvedProperty {
                        property: property.to_string(),
                        value: val.clone(),
                        source: ResolutionSource::Declared {
                            origin: cand.key.origin,
                            layer_id: cand.key.layer_id,
                            layer_name: cand.layer_name.clone(),
                            important: cand.key.important,
                            is_inline: cand.key.is_inline_style,
                            specificity: cand.key.specificity,
                            scope_proximity: cand.key.scope_proximity,
                        },
                        revert_hops,
                    };
                }
                DeclaredValue::Keyword(CascadeKeyword::Initial) => {
                    return ResolvedProperty {
                        property: property.to_string(),
                        value: self.metadata.initial_value(property).to_string(),
                        source: ResolutionSource::Initial,
                        revert_hops,
                    };
                }
                DeclaredValue::Keyword(CascadeKeyword::Inherit) => {
                    return self.resolve_inherit(property, parent_values, revert_hops);
                }
                DeclaredValue::Keyword(CascadeKeyword::Unset) => {
                    return self.resolve_unset(property, parent_values, revert_hops);
                }
                DeclaredValue::Keyword(CascadeKeyword::RevertLayer) => {
                    // Per W3C CSS Cascade Level 5 §7.3.5:
                    // Roll back the cascade to the previous cascade layer in the same origin
                    // (or to the previous origin if no lower layer exists).
                    // Note: inline style is treated as its own highest "layer" above unlayered
                    // author styles, so `revert-layer` on inline style skips inline declarations
                    // and falls back to author stylesheet rules!
                    revert_hops += 1;
                    let cur_origin = cand.key.origin;
                    let cur_layer = cand.key.layer_id;
                    let cur_inline = cand.key.is_inline_style;
                    let cur_important = cand.key.important;

                    idx += 1;
                    while idx < candidates_desc.len() {
                        let next = &candidates_desc[idx];
                        let same_bucket = next.key.origin == cur_origin
                            && next.key.important == cur_important
                            && next.key.is_inline_style == cur_inline
                            && next.key.layer_id == cur_layer;
                        if !same_bucket {
                            break;
                        }
                        idx += 1;
                    }
                }
                DeclaredValue::Keyword(CascadeKeyword::Revert) => {
                    // Per W3C CSS Cascade Level 5 §7.3.4:
                    // Roll back the cascade to the previous origin (e.g. Author -> User -> UA).
                    revert_hops += 1;
                    let cur_origin = cand.key.origin;
                    idx += 1;
                    while idx < candidates_desc.len() && candidates_desc[idx].key.origin == cur_origin
                    {
                        idx += 1;
                    }
                }
            }
        }

        // Exhausted all candidates (e.g. `revert-layer` from earliest layer with no lower origin):
        // behaves as `unset` per CSS Cascade Level 5 §7.3.5!
        self.resolve_unset(property, parent_values, revert_hops)
    }

    fn resolve_inherit(
        &self,
        property: &str,
        parent_values: &HashMap<String, String>,
        revert_hops: usize,
    ) -> ResolvedProperty {
        if let Some(inherited) = parent_values.get(property) {
            ResolvedProperty {
                property: property.to_string(),
                value: inherited.clone(),
                source: ResolutionSource::Inherited,
                revert_hops,
            }
        } else {
            ResolvedProperty {
                property: property.to_string(),
                value: self.metadata.initial_value(property).to_string(),
                source: ResolutionSource::Initial,
                revert_hops,
            }
        }
    }

    fn resolve_unset(
        &self,
        property: &str,
        parent_values: &HashMap<String, String>,
        revert_hops: usize,
    ) -> ResolvedProperty {
        if self.metadata.is_inherited(property) {
            self.resolve_inherit(property, parent_values, revert_hops)
        } else {
            ResolvedProperty {
                property: property.to_string(),
                value: self.metadata.initial_value(property).to_string(),
                source: ResolutionSource::Initial,
                revert_hops,
            }
        }
    }

    /// Cascades an entire `nirvana_dom::DomTree` subtree in top-down pre-order, propagating
    /// inherited properties from parent to child and reading each element's `style` attribute.
    pub fn cascade_dom_tree(
        &self,
        dom: &DomTree,
        root: Id<Node>,
    ) -> HashMap<Id<Node>, BTreeMap<String, ResolvedProperty>> {
        let view = DomElementView::new(dom);
        let mut results: HashMap<Id<Node>, BTreeMap<String, ResolvedProperty>> = HashMap::new();
        let empty_parent = HashMap::new();
        self.cascade_dom_recursive(&view, dom, root, &empty_parent, &mut results);
        results
    }

    fn cascade_dom_recursive(
        &self,
        view: &DomElementView<'_>,
        dom: &DomTree,
        node: Id<Node>,
        parent_computed: &HashMap<String, String>,
        out: &mut HashMap<Id<Node>, BTreeMap<String, ResolvedProperty>>,
    ) {
        if dom.node_type(node) == Some(NodeType::Element) {
            let inline = dom.get_attribute(node, "style");
            let resolved = self.cascade_element(view, node, inline, parent_computed, None);

            // Build child's inherited map = parent_computed + this element's inherited properties
            let mut next_parent = parent_computed.clone();
            for (prop, res) in &resolved {
                if self.metadata.is_inherited(prop) {
                    next_parent.insert(prop.clone(), res.value.clone());
                }
            }

            out.insert(node, resolved);

            for child in view.element_children(node) {
                self.cascade_dom_recursive(view, dom, child, &next_parent, out);
            }
        } else {
            let mut cur = dom.get_node(node).and_then(|n| n.first_child);
            while let Some(cid) = cur {
                self.cascade_dom_recursive(view, dom, cid, parent_computed, out);
                cur = dom.get_node(cid).and_then(|n| n.next_sibling);
            }
        }
    }
}

// ============================================================================
// 8. Low-Level CSS Lexing Utilities for `@layer` & `@scope`
// ============================================================================

fn skip_ws_and_comments(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn find_matching_brace(s: &str, open_idx: usize) -> Result<usize, CascadeParseError> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;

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
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }

    Err(CascadeParseError::new(format!(
        "unclosed '{{' starting at byte {open_idx}"
    )))
}

fn extract_parens(s: &str, open_idx: usize) -> Result<(&str, usize), CascadeParseError> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;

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
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((&s[open_idx + 1..i], i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }

    Err(CascadeParseError::new(format!(
        "unclosed '(' starting at byte {open_idx}"
    )))
}

fn split_top_level_semicolons(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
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
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn find_top_level_colon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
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
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b':' if depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

// ============================================================================
// 9. `@import ... layer(...)` Descriptor Support & Cascade Diagnostics
// ============================================================================

/// Parsed `@import` rule with optional CSS Cascade Level 5 `layer` / `layer(name)`
/// and `supports(...)` / media query clauses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportLayerRule {
    pub url: String,
    /// `None` = unlayered import, `Some(None)` = anonymous `layer`, `Some(Some(name))` = `layer(name)`.
    pub layer: Option<Option<String>>,
    pub supports: Option<String>,
    pub media: Option<String>,
}

/// Parses an `@import` statement prelude (without the leading `@import` and trailing `;`).
///
/// Examples:
/// - `"reset.css" layer(reset);`
/// - `url("theme.css") layer(framework.theme) screen;`
/// - `"anon.css" layer;`
pub fn parse_import_layer_rule(prelude: &str) -> Result<ImportLayerRule, CascadeParseError> {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return Err(CascadeParseError::new("empty @import rule"));
    }

    let (url, mut rest) = if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote = trimmed.as_bytes()[0] as char;
        let end = trimmed[1..].find(quote).ok_or_else(|| {
            CascadeParseError::new("unterminated string URL in @import")
        })?;
        (trimmed[1..1 + end].to_string(), trimmed[2 + end..].trim())
    } else if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("url(") {
        let (inner, next_pos) = extract_parens(trimmed, 3)?;
        let cleaned = inner.trim().trim_matches('"').trim_matches('\'').to_string();
        (cleaned, trimmed[next_pos..].trim())
    } else {
        return Err(CascadeParseError::new(format!(
            "expected URL or string in @import: `{trimmed}`"
        )));
    };

    let mut layer = None;
    let mut supports = None;

    // Optional `layer` or `layer(name)`
    if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case("layer") {
        let after = &rest[5..];
        if after.starts_with('(') {
            let (inner, next_pos) = extract_parens(after, 0)?;
            let name = inner.trim();
            layer = Some(if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            });
            rest = after[next_pos..].trim();
        } else if after.is_empty() || after.starts_with(char::is_whitespace) {
            layer = Some(None);
            rest = after.trim();
        }
    }

    // Optional `supports(...)`
    if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("supports(") {
        let (inner, next_pos) = extract_parens(rest, 8)?;
        supports = Some(inner.trim().to_string());
        rest = rest[next_pos..].trim();
    }

    let media = if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    };

    Ok(ImportLayerRule {
        url,
        layer,
        supports,
        media,
    })
}

/// Formats a `PropertyCascadeTrace` into a human-readable DevTools explanation table.
pub fn format_cascade_trace(trace: &PropertyCascadeTrace) -> String {
    let mut out = format!(
        "Property `{}` -> `{}` (source: {:?}, revert_hops: {})\n",
        trace.property, trace.resolved.value, trace.resolved.source, trace.resolved.revert_hops
    );
    for (i, c) in trace.candidates_desc.iter().enumerate() {
        let layer_display = if c.layer_name.is_empty() {
            "<unlayered>"
        } else {
            &c.layer_name
        };
        let val_display = match &c.value {
            DeclaredValue::Value(v) => v.clone(),
            DeclaredValue::Keyword(kw) => format!("{kw:?}"),
        };
        out.push_str(&format!(
            "  #{i}: origin={:?} important={} inline={} layer={} (order={}) spec=({},{},{}) scope={:?} => {}\n",
            c.key.origin,
            c.key.important,
            c.key.is_inline_style,
            layer_display,
            c.key.layer_order.0,
            c.key.specificity.ids,
            c.key.specificity.classes,
            c.key.specificity.tags,
            c.key.scope_proximity,
            val_display
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_tree_sublayer_post_order() {
        let mut reg = LayerRegistry::new();
        reg.declare_layer_statement(LayerId::UNLAYERED, &["reset", "framework", "utilities"]);
        let theme = reg.declare_named_layer(LayerId::UNLAYERED, "framework.theme");
        let comp = reg.declare_named_layer(LayerId::UNLAYERED, "framework.components");
        let framework = reg.lookup("framework").unwrap();
        let reset = reg.lookup("reset").unwrap();
        let utilities = reg.lookup("utilities").unwrap();

        let order = reg.compute_layer_order();
        // reset < framework.theme < framework.components < framework (unlayered in framework) < utilities < UNLAYERED
        assert!(order[&reset] < order[&theme]);
        assert!(order[&theme] < order[&comp]);
        assert!(order[&comp] < order[&framework]);
        assert!(order[&framework] < order[&utilities]);
        assert!(order[&utilities] < order[&LayerId::UNLAYERED]);
    }

    #[test]
    fn import_layer_parser() {
        let r1 = parse_import_layer_rule(r#""reset.css" layer(reset)"#).unwrap();
        assert_eq!(r1.url, "reset.css");
        assert_eq!(r1.layer, Some(Some("reset".to_string())));

        let r2 = parse_import_layer_rule(r#"url("a.css") layer screen"#).unwrap();
        assert_eq!(r2.url, "a.css");
        assert_eq!(r2.layer, Some(None));
        assert_eq!(r2.media.as_deref(), Some("screen"));
    }
}
