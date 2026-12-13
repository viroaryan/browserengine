//! Accessibility Tree (`AxTree`) Builder, Sequential Focus Navigation (Tab Order),
//! Explore-by-Touch Hit Testing, Tree Diffing, and Android TalkBack `AccessibilityNodeInfo` Export.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};

use nirvana_core::geometry::Rect;
use nirvana_dom::node::{NodeData, NodeId};
use nirvana_dom::tree::DomTree;

use crate::aria::{
    AriaRole, AriaStates, LivePoliteness, NameSource, TriState, collapse_whitespace,
    compute_accname_full, compute_role, extract_aria_states, find_element_by_id,
    is_dom_node_focusable, is_node_hidden_for_a11y,
};

// ============================================================================
// Core Geometry & Node Identifiers
// ============================================================================

/// Strongly-typed identifier for a node inside an [`AxTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct AxNodeId(pub u32);

impl AxNodeId {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for AxNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ax#{}", self.0)
    }
}

/// Axis-aligned bounding rectangle in CSS pixels (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AxRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl AxRect {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    #[inline]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub fn from_core_rect(rect: Rect) -> Self {
        Self {
            x: rect.x(),
            y: rect.y(),
            width: rect.width(),
            height: rect.height(),
        }
    }

    #[inline]
    pub fn to_core_rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    #[inline]
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    #[inline]
    pub fn center(self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    #[inline]
    pub fn contains(self, x: f32, y: f32) -> bool {
        !self.is_empty() && x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }

    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }
}

// ============================================================================
// AxNode & AxTreeOptions
// ============================================================================

/// A single semantic node in the accessibility tree.
#[derive(Debug, Clone, PartialEq)]
pub struct AxNode {
    pub id: AxNodeId,
    pub dom_node: Option<NodeId>,
    pub parent: Option<AxNodeId>,
    pub children: Vec<AxNodeId>,
    pub role: AriaRole,
    pub name: String,
    pub name_source: NameSource,
    pub description: String,
    pub value: Option<String>,
    pub tag_name: Option<String>,
    pub dom_id: Option<String>,
    pub states: AriaStates,
    pub bounds: Option<AxRect>,
    pub focusable: bool,
    pub tab_index: Option<i32>,
    pub focused: bool,
    pub clickable: bool,
    pub editable: bool,
    pub scrollable: bool,
    pub live_politeness: LivePoliteness,
}

impl AxNode {
    /// True if this node is a heading (`h1`..`h6` or `role="heading"`).
    #[inline]
    pub fn is_heading(&self) -> bool {
        self.role == AriaRole::Heading
    }

    /// True if this node is a landmark region.
    #[inline]
    pub fn is_landmark(&self) -> bool {
        self.role.is_landmark()
    }

    /// True if this node is an interactive widget or clickable control.
    #[inline]
    pub fn is_interactive(&self) -> bool {
        self.role.is_interactive() || self.clickable || self.editable
    }

    /// True if this node supports checkable state (checkbox, radio, switch, etc.).
    #[inline]
    pub fn is_checkable(&self) -> bool {
        self.role.supports_checked() || self.states.checked.is_defined()
    }

    /// True if this node is currently checked.
    #[inline]
    pub fn is_checked(&self) -> bool {
        self.states.checked == TriState::True
    }

    /// True if this node participates in sequential keyboard Tab navigation.
    pub fn is_in_tab_order(&self) -> bool {
        if !self.focusable || self.states.disabled || self.states.hidden {
            return false;
        }
        match self.tab_index {
            Some(ti) => ti >= 0,
            None => true,
        }
    }

    /// True if this node is visible to assistive technologies (not hidden and within viewport if known).
    pub fn is_visible(&self, viewport: Option<AxRect>) -> bool {
        if self.states.hidden {
            return false;
        }
        match (self.bounds, viewport) {
            (Some(b), Some(vp)) => !b.is_empty() && b.intersects(vp),
            (Some(b), None) => !b.is_empty(),
            (None, _) => true,
        }
    }
}

/// Configuration options for [`AxTree::from_dom_with_options`].
#[derive(Debug, Clone)]
pub struct AxTreeOptions {
    /// Collapse generic nameless/stateless/non-focusable wrapper elements (`<div>`, `<span>`).
    pub prune_generic_wrappers: bool,
    /// Optional currently focused DOM node (overrides `dom.element_state().focused` if set).
    pub focused_dom_node: Option<NodeId>,
    /// Optional viewport bounds for TalkBack `visibleToUser` calculations.
    pub viewport: Option<AxRect>,
    /// Default Android package name for TalkBack export.
    pub package_name: String,
}

impl Default for AxTreeOptions {
    fn default() -> Self {
        Self {
            prune_generic_wrappers: true,
            focused_dom_node: None,
            viewport: None,
            package_name: "com.nirvana.browser".to_string(),
        }
    }
}

// ============================================================================
// AxTree
// ============================================================================

/// The complete accessibility tree derived from a [`DomTree`] and optional layout rects.
#[derive(Debug, Clone)]
pub struct AxTree {
    nodes: Vec<AxNode>,
    root: AxNodeId,
    dom_to_ax: HashMap<NodeId, AxNodeId>,
    focused: Option<AxNodeId>,
    viewport: Option<AxRect>,
}

impl AxTree {
    /// Builds an [`AxTree`] from a [`DomTree`] and optional DOM-node bounding rectangles.
    pub fn from_dom(dom: &DomTree, rects: Option<&HashMap<NodeId, AxRect>>) -> Self {
        Self::from_dom_with_options(dom, rects, &AxTreeOptions::default())
    }

    /// Builds an [`AxTree`] from a [`DomTree`] with explicit [`AxTreeOptions`].
    pub fn from_dom_with_options(
        dom: &DomTree,
        rects: Option<&HashMap<NodeId, AxRect>>,
        options: &AxTreeOptions,
    ) -> Self {
        let focused_dom = options
            .focused_dom_node
            .or_else(|| dom.element_state().focused);

        let mut builder = AxTreeBuilder {
            dom,
            rects,
            options,
            focused_dom,
            nodes: Vec::new(),
            dom_to_ax: HashMap::new(),
            visited_dom: HashSet::new(),
            focused_ax: None,
        };

        let root_dom = dom.root_id();
        let root_id = builder.alloc_node(AxNode {
            id: AxNodeId(0),
            dom_node: Some(root_dom),
            parent: None,
            children: Vec::new(),
            role: AriaRole::RootWebArea,
            name: extract_document_title(dom),
            name_source: NameSource::NativeCaption,
            description: String::new(),
            value: None,
            tag_name: None,
            dom_id: None,
            states: AriaStates::default(),
            bounds: rects.and_then(|m| m.get(&root_dom).copied()),
            focusable: false,
            tab_index: None,
            focused: false,
            clickable: false,
            editable: false,
            scrollable: true,
            live_politeness: LivePoliteness::Off,
        });
        builder.dom_to_ax.insert(root_dom, root_id);
        builder.visited_dom.insert(root_dom);

        for child in dom.composed_children(root_dom) {
            builder.build_subtree(child, root_id, false);
        }

        // Resolve `aria-owns` virtual parent-child relationships safely.
        builder.resolve_aria_owns();

        // Populate implicit list/set indices and table/grid coordinates.
        builder.compute_implicit_collection_metadata();

        // Propagate union bounding boxes upward to containers lacking explicit rects.
        builder.propagate_container_bounds(root_id);

        Self {
            nodes: builder.nodes,
            root: root_id,
            dom_to_ax: builder.dom_to_ax,
            focused: builder.focused_ax,
            viewport: options.viewport,
        }
    }

    #[inline]
    pub fn root_id(&self) -> AxNodeId {
        self.root
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[inline]
    pub fn get(&self, id: AxNodeId) -> Option<&AxNode> {
        self.nodes.get(id.index())
    }

    #[inline]
    pub fn nodes(&self) -> &[AxNode] {
        &self.nodes
    }

    #[inline]
    pub fn focused_node(&self) -> Option<AxNodeId> {
        self.focused
    }

    #[inline]
    pub fn ax_for_dom(&self, dom_id: NodeId) -> Option<AxNodeId> {
        self.dom_to_ax.get(&dom_id).copied()
    }

    /// Returns ancestors of `id` from immediate parent up to the root.
    pub fn ancestors(&self, id: AxNodeId) -> Vec<AxNodeId> {
        let mut out = Vec::new();
        let mut cur = self.get(id).and_then(|n| n.parent);
        let mut guard = 0usize;
        while let Some(pid) = cur {
            out.push(pid);
            guard += 1;
            if guard > self.nodes.len() {
                break;
            }
            cur = self.get(pid).and_then(|n| n.parent);
        }
        out
    }

    /// Pre-order traversal of all nodes reachable from `start`.
    pub fn subtree_preorder(&self, start: AxNodeId) -> Vec<AxNodeId> {
        let mut out = Vec::new();
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            out.push(id);
            if let Some(node) = self.get(id) {
                for &c in node.children.iter().rev() {
                    stack.push(c);
                }
            }
        }
        out
    }

    /// Returns all landmark nodes in document order.
    pub fn landmarks(&self) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| self.get(id).is_some_and(AxNode::is_landmark))
            .collect()
    }

    /// Returns all heading nodes in document order.
    pub fn headings(&self) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| self.get(id).is_some_and(AxNode::is_heading))
            .collect()
    }

    /// Returns all active live region nodes (`aria-live != off`).
    pub fn live_regions(&self) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| {
                self.get(id)
                    .is_some_and(|n| n.live_politeness != LivePoliteness::Off)
            })
            .collect()
    }

    /// Finds all nodes with the given [`AriaRole`] in document order.
    pub fn find_by_role(&self, role: AriaRole) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| self.get(id).is_some_and(|n| n.role == role))
            .collect()
    }

    /// Finds all nodes whose accessible name contains `needle` (case-insensitive).
    pub fn find_by_name(&self, needle: &str) -> Vec<AxNodeId> {
        let needle_low = needle.to_ascii_lowercase();
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| {
                self.get(id)
                    .is_some_and(|n| n.name.to_ascii_lowercase().contains(&needle_low))
            })
            .collect()
    }

    /// Returns all programmatically focusable nodes (including `tabindex="-1"`) in tree order.
    pub fn focusable_nodes(&self) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| {
                self.get(id)
                    .is_some_and(|n| n.focusable && !n.states.disabled && !n.states.hidden)
            })
            .collect()
    }

    /// Builds the HTML sequential focus navigation (Tab) order:
    /// 1. Positive `tabindex` values (`1, 2, 3, ...`) sorted ascending, preserving document order on ties.
    /// 2. `tabindex == 0` and naturally focusable elements (`tab_index == None`) in document order.
    ///
    /// Elements with negative `tabindex` (e.g. `-1`) are excluded from Tab order.
    pub fn build_tab_order(&self) -> Vec<AxNodeId> {
        let mut positive: Vec<(i32, usize, AxNodeId)> = Vec::new();
        let mut natural: Vec<AxNodeId> = Vec::new();

        for (doc_idx, id) in self.subtree_preorder(self.root).into_iter().enumerate() {
            let Some(node) = self.get(id) else {
                continue;
            };
            if !node.is_in_tab_order() {
                continue;
            }
            match node.tab_index {
                Some(ti) if ti > 0 => positive.push((ti, doc_idx, id)),
                _ => natural.push(id),
            }
        }

        positive.sort_by_key(|&(ti, doc_idx, _)| (ti, doc_idx));
        let mut order: Vec<AxNodeId> = positive.into_iter().map(|(_, _, id)| id).collect();
        order.extend(natural);
        order
    }

    /// Returns the next node in Tab order after `current` (wraps around to first).
    pub fn next_focusable(&self, current: Option<AxNodeId>) -> Option<AxNodeId> {
        let order = self.build_tab_order();
        if order.is_empty() {
            return None;
        }
        let Some(cur) = current else {
            return Some(order[0]);
        };
        match order.iter().position(|&id| id == cur) {
            Some(idx) => Some(order[(idx + 1) % order.len()]),
            None => Some(order[0]),
        }
    }

    /// Returns the previous node in Tab order before `current` (wraps around to last).
    pub fn prev_focusable(&self, current: Option<AxNodeId>) -> Option<AxNodeId> {
        let order = self.build_tab_order();
        if order.is_empty() {
            return None;
        }
        let Some(cur) = current else {
            return order.last().copied();
        };
        match order.iter().position(|&id| id == cur) {
            Some(0) => order.last().copied(),
            Some(idx) => Some(order[idx - 1]),
            None => order.last().copied(),
        }
    }

    /// Returns the next meaningful node in linear screen-reader reading order.
    pub fn next_in_reading_order(&self, current: Option<AxNodeId>) -> Option<AxNodeId> {
        let list = self.reading_order();
        if list.is_empty() {
            return None;
        }
        let Some(cur) = current else {
            return Some(list[0]);
        };
        let pos = list.iter().position(|&id| id == cur)?;
        list.get(pos + 1).copied()
    }

    /// Returns the previous meaningful node in linear screen-reader reading order.
    pub fn prev_in_reading_order(&self, current: Option<AxNodeId>) -> Option<AxNodeId> {
        let list = self.reading_order();
        if list.is_empty() {
            return None;
        }
        let Some(cur) = current else {
            return list.last().copied();
        };
        let pos = list.iter().position(|&id| id == cur)?;
        if pos == 0 {
            None
        } else {
            list.get(pos - 1).copied()
        }
    }

    fn reading_order(&self) -> Vec<AxNodeId> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter(|&id| {
                self.get(id).is_some_and(|n| {
                    n.role != AriaRole::RootWebArea
                        && !n.states.hidden
                        && (n.is_interactive()
                            || n.is_heading()
                            || !n.name.is_empty()
                            || n.role == AriaRole::StaticText)
                })
            })
            .collect()
    }

    /// Performs **Explore-by-Touch** hit-testing at `(x, y)` in CSS pixels.
    ///
    /// Returns the deepest visible accessibility node whose bounding box contains `(x, y)`.
    /// When multiple sibling/overlapping nodes match at the same depth, prefers interactive
    /// nodes and smaller bounding areas (more specific targets).
    pub fn hit_test(&self, x: f32, y: f32) -> Option<AxNodeId> {
        self.hit_test_all(x, y).into_iter().next()
    }

    /// Returns all visible accessibility nodes containing `(x, y)`, ordered from most specific
    /// (deepest / smallest area / interactive) to least specific (root).
    pub fn hit_test_all(&self, x: f32, y: f32) -> Vec<AxNodeId> {
        let mut hits: Vec<(usize, bool, f32, usize, AxNodeId)> = Vec::new();
        let mut doc_order = 0usize;
        self.collect_hits(self.root, 0, x, y, &mut doc_order, &mut hits);

        // Sort: deepest first, then non-root over root, then interactive, then smallest area, then later paint order
        hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| b.3.cmp(&a.3))
        });

        hits.into_iter().map(|(_, _, _, _, id)| id).collect()
    }

    fn collect_hits(
        &self,
        id: AxNodeId,
        depth: usize,
        x: f32,
        y: f32,
        doc_order: &mut usize,
        hits: &mut Vec<(usize, bool, f32, usize, AxNodeId)>,
    ) {
        let Some(node) = self.get(id) else {
            return;
        };
        if node.states.hidden {
            return;
        }
        let my_order = *doc_order;
        *doc_order += 1;

        if let Some(bounds) = node.bounds
            && bounds.contains(x, y)
        {
            hits.push((depth, node.is_interactive(), bounds.area(), my_order, id));
        }

        // Recurse into children even if parent has no explicit bounds or overflows.
        for &child in &node.children {
            self.collect_hits(child, depth + 1, x, y, doc_order, hits);
        }
    }

    /// Exports a single node as an Android TalkBack [`AndroidAccessibilityNodeInfo`].
    pub fn to_android_node_info(
        &self,
        id: AxNodeId,
        package_name: &str,
    ) -> Option<AndroidAccessibilityNodeInfo> {
        let node = self.get(id)?;
        let class_name = android_class_name_for_node(node).to_string();
        let bounds_in_screen = node
            .bounds
            .map(AndroidRect::from_ax_rect)
            .unwrap_or_default();

        let actions = compute_android_actions(node);
        let collection_info = compute_android_collection_info(self, node);
        let collection_item_info = compute_android_collection_item_info(node);
        let range_info = compute_android_range_info(node);

        let (text, content_description) = match node.role {
            AriaRole::Img | AriaRole::GraphicsDocument | AriaRole::GraphicsSymbol => {
                (None, non_empty_opt(&node.name))
            }
            AriaRole::Textbox | AriaRole::Searchbox => {
                let text_val = node.value.clone().filter(|s| !s.is_empty());
                let desc = non_empty_opt(&node.name);
                (text_val, desc)
            }
            _ => {
                if !node.name.is_empty() {
                    (Some(node.name.clone()), non_empty_opt(&node.description))
                } else {
                    (None, non_empty_opt(&node.description))
                }
            }
        };

        let state_description = build_android_state_description(node);
        let error = if node.states.invalid.is_invalid() {
            Some(if !node.description.is_empty() {
                node.description.clone()
            } else {
                "Invalid entry".to_string()
            })
        } else {
            None
        };

        let live_region = match node.live_politeness {
            LivePoliteness::Off => 0,       // ACCESSIBILITY_LIVE_REGION_NONE
            LivePoliteness::Polite => 1,    // ACCESSIBILITY_LIVE_REGION_POLITE
            LivePoliteness::Assertive => 2, // ACCESSIBILITY_LIVE_REGION_ASSERTIVE
        };

        let pane_title = if matches!(node.role, AriaRole::Dialog | AriaRole::AlertDialog)
            && !node.name.is_empty()
        {
            Some(node.name.clone())
        } else {
            None
        };

        Some(AndroidAccessibilityNodeInfo {
            id: node.id.0,
            parent_id: node.parent.map(|p| p.0),
            child_ids: node.children.iter().map(|c| c.0).collect(),
            role: node.role.as_str().to_string(),
            class_name,
            package_name: package_name.to_string(),
            text,
            content_description,
            hint_text: node.states.placeholder.clone(),
            state_description,
            role_description: node.states.role_description.clone(),
            error,
            bounds_in_screen,
            checkable: node.is_checkable(),
            checked: node.is_checked(),
            clickable: node.clickable,
            enabled: !node.states.disabled,
            focusable: node.focusable,
            focused: node.focused,
            scrollable: node.scrollable,
            long_clickable: node.clickable || node.editable,
            password: node.states.is_password,
            selected: node.states.selected.unwrap_or(false),
            visible_to_user: node.is_visible(self.viewport),
            heading: node.is_heading(),
            editable: node.editable,
            multiline: node.states.multiline,
            dismissable: matches!(node.role, AriaRole::Dialog | AriaRole::AlertDialog),
            live_region,
            pane_title,
            actions,
            collection_info,
            collection_item_info,
            range_info,
        })
    }

    /// Exports the entire accessibility tree as a flat list of Android TalkBack
    /// [`AndroidAccessibilityNodeInfo`] structs in pre-order.
    pub fn export_talkback_tree(&self, package_name: &str) -> Vec<AndroidAccessibilityNodeInfo> {
        self.subtree_preorder(self.root)
            .into_iter()
            .filter_map(|id| self.to_android_node_info(id, package_name))
            .collect()
    }

    /// Exports the entire accessibility tree as a deterministic RFC 8259 JSON payload
    /// ready for Android `AccessibilityNodeProvider` / JNI bridge consumption.
    pub fn export_talkback_json(&self, package_name: &str) -> String {
        let list = self.export_talkback_tree(package_name);
        let mut out = String::with_capacity(list.len() * 256 + 64);
        out.push_str("{\"rootId\":");
        let _ = write!(out, "{}", self.root.0);
        out.push_str(",\"focusedId\":");
        match self.focused {
            Some(f) => {
                let _ = write!(out, "{}", f.0);
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"nodes\":[");
        for (i, item) in list.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(&mut out);
        }
        out.push_str("]}");
        out
    }
}

// ============================================================================
// Internal AxTreeBuilder
// ============================================================================

struct AxTreeBuilder<'a> {
    dom: &'a DomTree,
    rects: Option<&'a HashMap<NodeId, AxRect>>,
    options: &'a AxTreeOptions,
    focused_dom: Option<NodeId>,
    nodes: Vec<AxNode>,
    dom_to_ax: HashMap<NodeId, AxNodeId>,
    visited_dom: HashSet<NodeId>,
    focused_ax: Option<AxNodeId>,
}

impl<'a> AxTreeBuilder<'a> {
    fn alloc_node(&mut self, mut node: AxNode) -> AxNodeId {
        let id = AxNodeId(self.nodes.len() as u32);
        node.id = id;
        self.nodes.push(node);
        id
    }

    fn link_child(&mut self, parent: AxNodeId, child: AxNodeId) {
        if let Some(c) = self.nodes.get_mut(child.index()) {
            c.parent = Some(parent);
        }
        if let Some(p) = self.nodes.get_mut(parent.index())
            && !p.children.contains(&child)
        {
            p.children.push(child);
        }
    }

    fn build_subtree(&mut self, dom_node: NodeId, parent_ax: AxNodeId, inside_presentational_children: bool) {
        if self.visited_dom.contains(&dom_node) {
            return;
        }
        self.visited_dom.insert(dom_node);

        let Some(node_ref) = self.dom.get_node(dom_node) else {
            return;
        };

        match &node_ref.data {
            NodeData::Comment(_) | NodeData::Document => return,
            NodeData::Text(raw) => {
                if inside_presentational_children {
                    return;
                }
                let text = collapse_whitespace(raw);
                if text.is_empty() {
                    return;
                }
                let ax_id = self.alloc_node(AxNode {
                    id: AxNodeId(0),
                    dom_node: Some(dom_node),
                    parent: Some(parent_ax),
                    children: Vec::new(),
                    role: AriaRole::StaticText,
                    name: text,
                    name_source: NameSource::Contents,
                    description: String::new(),
                    value: None,
                    tag_name: None,
                    dom_id: None,
                    states: AriaStates::default(),
                    bounds: self.rects.and_then(|m| m.get(&dom_node).copied()),
                    focusable: false,
                    tab_index: None,
                    focused: false,
                    clickable: false,
                    editable: false,
                    scrollable: false,
                    live_politeness: LivePoliteness::Off,
                });
                self.dom_to_ax.insert(dom_node, ax_id);
                self.link_child(parent_ax, ax_id);
                return;
            }
            NodeData::Element(_) => {}
        }

        // Prune hidden / inert / non-rendered subtrees entirely.
        if is_node_hidden_for_a11y(self.dom, dom_node)
            || self.dom.get_attribute(dom_node, "inert").is_some()
        {
            return;
        }

        let role = compute_role(self.dom, dom_node);
        let focusable = is_dom_node_focusable(self.dom, dom_node);

        // If an ancestor has `children_are_presentational()`, skip non-focusable descendants.
        if inside_presentational_children && !focusable {
            return;
        }

        // Flatten `role="none"` / `role="presentation"` while keeping accessible children.
        if role.is_presentational() {
            for child in self.dom.composed_children(dom_node) {
                self.build_subtree(child, parent_ax, inside_presentational_children);
            }
            return;
        }

        let states = extract_aria_states(self.dom, dom_node, role);
        let acc = compute_accname_full(self.dom, dom_node);
        let tag_name = self.dom.tag_name(dom_node).map(ToString::to_string);
        let dom_id = self.dom.get_attribute(dom_node, "id").map(ToString::to_string);
        let tab_index = self
            .dom
            .get_attribute(dom_node, "tabindex")
            .and_then(|s| s.trim().parse::<i32>().ok());
        let focused = self.focused_dom == Some(dom_node);

        let value = extract_control_value(self.dom, dom_node, role, &states);
        let editable = is_node_editable(self.dom, dom_node, role, &states);
        let clickable = is_node_clickable(self.dom, dom_node, role, &states);
        let scrollable = is_node_scrollable(role);

        // Prune transparent generic wrappers (e.g. plain <div>, <span>, <body>) when enabled.
        let is_transparent_generic = self.options.prune_generic_wrappers
            && role == AriaRole::Generic
            && !focusable
            && !clickable
            && !editable
            && acc.name.is_empty()
            && acc.description.is_empty()
            && states.live == LivePoliteness::Off
            && !states.disabled
            && states.owns.is_empty();

        if is_transparent_generic {
            for child in self.dom.composed_children(dom_node) {
                self.build_subtree(child, parent_ax, inside_presentational_children);
            }
            return;
        }

        let ax_id = self.alloc_node(AxNode {
            id: AxNodeId(0),
            dom_node: Some(dom_node),
            parent: Some(parent_ax),
            children: Vec::new(),
            role,
            name: acc.name,
            name_source: acc.name_source,
            description: acc.description,
            value,
            tag_name,
            dom_id,
            live_politeness: states.live,
            states,
            bounds: self.rects.and_then(|m| m.get(&dom_node).copied()),
            focusable,
            tab_index,
            focused,
            clickable,
            editable,
            scrollable,
        });
        self.dom_to_ax.insert(dom_node, ax_id);
        self.link_child(parent_ax, ax_id);
        if focused {
            self.focused_ax = Some(ax_id);
        }

        let children_presentational =
            inside_presentational_children || role.children_are_presentational();
        for child in self.dom.composed_children(dom_node) {
            self.build_subtree(child, ax_id, children_presentational);
        }
    }

    fn resolve_aria_owns(&mut self) {
        let mut owns_edges: Vec<(AxNodeId, AxNodeId)> = Vec::new();
        for node in &self.nodes {
            if node.states.owns.is_empty() {
                continue;
            }
            for target_dom_id in &node.states.owns {
                if let Some(dom_target) = find_element_by_id(self.dom, target_dom_id)
                    && let Some(&target_ax) = self.dom_to_ax.get(&dom_target)
                    && target_ax != node.id
                {
                    owns_edges.push((node.id, target_ax));
                }
            }
        }

        for (owner, target) in owns_edges {
            // Prevent cycles: ensure `target` is not an ancestor of `owner`.
            let mut cur = Some(owner);
            let mut is_ancestor = false;
            while let Some(c) = cur {
                if c == target {
                    is_ancestor = true;
                    break;
                }
                cur = self.nodes.get(c.index()).and_then(|n| n.parent);
            }
            if is_ancestor {
                continue;
            }
            // Detach `target` from its old parent.
            if let Some(old_parent) = self.nodes[target.index()].parent
                && old_parent != owner
            {
                self.nodes[old_parent.index()]
                    .children
                    .retain(|&c| c != target);
            }
            self.link_child(owner, target);
        }
    }

    fn compute_implicit_collection_metadata(&mut self) {
        let node_count = self.nodes.len();
        for i in 0..node_count {
            let role = self.nodes[i].role;
            let children = self.nodes[i].children.clone();

            // List / Listbox / TabList / RadioGroup / Menu / Tree set_size & pos_in_set
            if matches!(
                role,
                AriaRole::List
                    | AriaRole::Listbox
                    | AriaRole::TabList
                    | AriaRole::RadioGroup
                    | AriaRole::Menu
                    | AriaRole::MenuBar
                    | AriaRole::Tree
            ) {
                let items: Vec<AxNodeId> = children
                    .iter()
                    .copied()
                    .filter(|&cid| {
                        matches!(
                            self.nodes[cid.index()].role,
                            AriaRole::ListItem
                                | AriaRole::Option
                                | AriaRole::Tab
                                | AriaRole::Radio
                                | AriaRole::MenuItem
                                | AriaRole::MenuItemCheckbox
                                | AriaRole::MenuItemRadio
                                | AriaRole::TreeItem
                        )
                    })
                    .collect();
                let total = items.len();
                for (idx, cid) in items.into_iter().enumerate() {
                    let st = &mut self.nodes[cid.index()].states;
                    if st.set_size.is_none() {
                        st.set_size = Some(total);
                    }
                    if st.pos_in_set.is_none() {
                        st.pos_in_set = Some(idx + 1);
                    }
                }
            }

            // Table / Grid / TreeGrid row & column counts and cell indices
            if matches!(role, AriaRole::Table | AriaRole::Grid | AriaRole::TreeGrid) {
                let mut rows = Vec::new();
                for &cid in &children {
                    match self.nodes[cid.index()].role {
                        AriaRole::Row => rows.push(cid),
                        AriaRole::RowGroup => {
                            for &gc in &self.nodes[cid.index()].children {
                                if self.nodes[gc.index()].role == AriaRole::Row {
                                    rows.push(gc);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let row_count = rows.len();
                let mut max_cols = 0usize;
                for (r_idx, &row_id) in rows.iter().enumerate() {
                    if self.nodes[row_id.index()].states.row_index.is_none() {
                        self.nodes[row_id.index()].states.row_index = Some(r_idx + 1);
                    }
                    let cells: Vec<AxNodeId> = self.nodes[row_id.index()]
                        .children
                        .iter()
                        .copied()
                        .filter(|&c| {
                            matches!(
                                self.nodes[c.index()].role,
                                AriaRole::Cell
                                    | AriaRole::GridCell
                                    | AriaRole::ColumnHeader
                                    | AriaRole::RowHeader
                            )
                        })
                        .collect();
                    let mut col_cursor = 0usize;
                    for &cell_id in &cells {
                        let st = &mut self.nodes[cell_id.index()].states;
                        if st.row_index.is_none() {
                            st.row_index = Some(r_idx + 1);
                        }
                        if st.col_index.is_none() {
                            st.col_index = Some(col_cursor + 1);
                        }
                        col_cursor += st.col_span.unwrap_or(1);
                    }
                    max_cols = max_cols.max(col_cursor);
                }

                let tbl_st = &mut self.nodes[i].states;
                if tbl_st.row_count.is_none() {
                    tbl_st.row_count = Some(row_count as isize);
                }
                if tbl_st.col_count.is_none() {
                    tbl_st.col_count = Some(max_cols as isize);
                }
            }
        }
    }

    fn propagate_container_bounds(&mut self, id: AxNodeId) -> Option<AxRect> {
        let children = self.nodes[id.index()].children.clone();
        let mut union_rect = AxRect::ZERO;
        for cid in children {
            if let Some(cb) = self.propagate_container_bounds(cid) {
                union_rect = union_rect.union(cb);
            }
        }
        if self.nodes[id.index()].bounds.is_none() && !union_rect.is_empty() {
            self.nodes[id.index()].bounds = Some(union_rect);
        }
        self.nodes[id.index()].bounds
    }
}

fn extract_document_title(dom: &DomTree) -> String {
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.tag_name(id) == Some("title") {
            let mut txt = String::new();
            for c in dom.children(id) {
                if let Some(n) = dom.get_node(c)
                    && let NodeData::Text(t) = &n.data
                {
                    txt.push_str(t);
                }
            }
            let clean = collapse_whitespace(&txt);
            if !clean.is_empty() {
                return clean;
            }
        }
        let kids = dom.children(id);
        for c in kids.into_iter().rev() {
            stack.push(c);
        }
    }
    String::new()
}

fn extract_control_value(
    dom: &DomTree,
    node: NodeId,
    role: AriaRole,
    states: &AriaStates,
) -> Option<String> {
    if let Some(vt) = &states.value_text {
        return Some(vt.clone());
    }
    if let Some(vn) = states.value_now {
        return Some(format_number(vn));
    }
    let tag = dom.tag_name(node)?;
    match tag {
        "input" => {
            let ty = dom
                .get_attribute(node, "type")
                .unwrap_or("text")
                .trim()
                .to_ascii_lowercase();
            if matches!(ty.as_str(), "button" | "submit" | "reset" | "checkbox" | "radio") {
                return None;
            }
            dom.get_attribute(node, "value").map(ToString::to_string)
        }
        "textarea" => {
            if let Some(v) = dom.get_attribute(node, "value") {
                return Some(v.to_string());
            }
            let mut out = String::new();
            for c in dom.children(node) {
                if let Some(n) = dom.get_node(c)
                    && let NodeData::Text(t) = &n.data
                {
                    out.push_str(t);
                }
            }
            if out.is_empty() { None } else { Some(out) }
        }
        "select" => {
            for c in dom.children(node) {
                if dom.tag_name(c) == Some("option")
                    && dom.get_attribute(c, "selected").is_some()
                    && let Some(v) = dom.get_attribute(c, "value")
                {
                    return Some(v.to_string());
                }
            }
            None
        }
        _ => match role {
            AriaRole::Textbox | AriaRole::Searchbox | AriaRole::Combobox => {
                dom.get_attribute(node, "value").map(ToString::to_string)
            }
            _ => None,
        },
    }
}

fn format_number(v: f64) -> String {
    if (v - v.trunc()).abs() < 1e-9 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn is_node_editable(dom: &DomTree, node: NodeId, role: AriaRole, states: &AriaStates) -> bool {
    if states.disabled || states.readonly {
        return false;
    }
    if matches!(
        role,
        AriaRole::Textbox | AriaRole::Searchbox | AriaRole::Spinbutton | AriaRole::Combobox
    ) {
        return true;
    }
    if let Some(ce) = dom.get_attribute(node, "contenteditable") {
        let low = ce.trim().to_ascii_lowercase();
        return low.is_empty() || low == "true" || low == "plaintext-only";
    }
    false
}

fn is_node_clickable(dom: &DomTree, node: NodeId, role: AriaRole, states: &AriaStates) -> bool {
    if states.disabled {
        return false;
    }
    if matches!(
        role,
        AriaRole::Button
            | AriaRole::Link
            | AriaRole::Checkbox
            | AriaRole::Radio
            | AriaRole::Switch
            | AriaRole::Tab
            | AriaRole::Option
            | AriaRole::MenuItem
            | AriaRole::MenuItemCheckbox
            | AriaRole::MenuItemRadio
            | AriaRole::Combobox
            | AriaRole::TreeItem
    ) {
        return true;
    }
    dom.get_attribute(node, "onclick").is_some()
}

fn is_node_scrollable(role: AriaRole) -> bool {
    matches!(
        role,
        AriaRole::RootWebArea
            | AriaRole::Document
            | AriaRole::Listbox
            | AriaRole::Grid
            | AriaRole::Tree
            | AriaRole::TreeGrid
            | AriaRole::Feed
            | AriaRole::List
    )
}

// ============================================================================
// Tree Diffing / Accessibility Events
// ============================================================================

/// Semantic accessibility events emitted when comparing two [`AxTree`] snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AxTreeEvent {
    NodeAdded {
        dom_node: NodeId,
        ax_node: AxNodeId,
        role: AriaRole,
    },
    NodeRemoved {
        dom_node: NodeId,
        old_ax_node: AxNodeId,
    },
    FocusChanged {
        old_focus: Option<AxNodeId>,
        new_focus: Option<AxNodeId>,
    },
    NameChanged {
        ax_node: AxNodeId,
        old_name: String,
        new_name: String,
    },
    ValueChanged {
        ax_node: AxNodeId,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    CheckedChanged {
        ax_node: AxNodeId,
        checked: TriState,
    },
    ExpandedChanged {
        ax_node: AxNodeId,
        expanded: Option<bool>,
    },
    LiveRegionAnnouncement {
        ax_node: AxNodeId,
        politeness: LivePoliteness,
        text: String,
    },
}

/// Computes accessibility change events between `old` and `new` trees (keyed by DOM `NodeId`).
pub fn diff_trees(old: &AxTree, new: &AxTree) -> Vec<AxTreeEvent> {
    let mut events = Vec::new();

    if old.focused != new.focused {
        events.push(AxTreeEvent::FocusChanged {
            old_focus: old.focused,
            new_focus: new.focused,
        });
    }

    // Removed nodes
    for (&dom_id, &old_ax) in &old.dom_to_ax {
        if !new.dom_to_ax.contains_key(&dom_id) {
            events.push(AxTreeEvent::NodeRemoved {
                dom_node: dom_id,
                old_ax_node: old_ax,
            });
        }
    }

    // Added & mutated nodes
    for (&dom_id, &new_ax) in &new.dom_to_ax {
        let Some(new_node) = new.get(new_ax) else {
            continue;
        };
        let Some(&old_ax) = old.dom_to_ax.get(&dom_id) else {
            events.push(AxTreeEvent::NodeAdded {
                dom_node: dom_id,
                ax_node: new_ax,
                role: new_node.role,
            });
            if new_node.live_politeness != LivePoliteness::Off && !new_node.name.is_empty() {
                events.push(AxTreeEvent::LiveRegionAnnouncement {
                    ax_node: new_ax,
                    politeness: new_node.live_politeness,
                    text: new_node.name.clone(),
                });
            }
            continue;
        };

        let Some(old_node) = old.get(old_ax) else {
            continue;
        };

        if old_node.name != new_node.name {
            events.push(AxTreeEvent::NameChanged {
                ax_node: new_ax,
                old_name: old_node.name.clone(),
                new_name: new_node.name.clone(),
            });
            if new_node.live_politeness != LivePoliteness::Off && !new_node.name.is_empty() {
                events.push(AxTreeEvent::LiveRegionAnnouncement {
                    ax_node: new_ax,
                    politeness: new_node.live_politeness,
                    text: new_node.name.clone(),
                });
            }
        }
        if old_node.value != new_node.value {
            events.push(AxTreeEvent::ValueChanged {
                ax_node: new_ax,
                old_value: old_node.value.clone(),
                new_value: new_node.value.clone(),
            });
        }
        if old_node.states.checked != new_node.states.checked {
            events.push(AxTreeEvent::CheckedChanged {
                ax_node: new_ax,
                checked: new_node.states.checked,
            });
        }
        if old_node.states.expanded != new_node.states.expanded {
            events.push(AxTreeEvent::ExpandedChanged {
                ax_node: new_ax,
                expanded: new_node.states.expanded,
            });
        }
    }

    events
}

// ============================================================================
// Android TalkBack AccessibilityNodeInfo Export + Pure-Rust JSON Serializer
// ============================================================================

/// Standard Android `AccessibilityNodeInfo.AccessibilityAction` identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AndroidAction {
    Focus,
    ClearFocus,
    Select,
    ClearSelection,
    Click,
    LongClick,
    AccessibilityFocus,
    ClearAccessibilityFocus,
    NextAtMovementGranularity,
    PreviousAtMovementGranularity,
    ScrollForward,
    ScrollBackward,
    Copy,
    Paste,
    Cut,
    SetSelection,
    Expand,
    Collapse,
    Dismiss,
    SetText,
    ShowOnScreen,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    SetProgress,
}

impl AndroidAction {
    /// Exact Android SDK integer action ID (`android.view.accessibility.AccessibilityNodeInfo`).
    pub const fn android_id(self) -> i32 {
        match self {
            Self::Focus => 0x0000_0001,
            Self::ClearFocus => 0x0000_0002,
            Self::Select => 0x0000_0004,
            Self::ClearSelection => 0x0000_0008,
            Self::Click => 0x0000_0010,
            Self::LongClick => 0x0000_0020,
            Self::AccessibilityFocus => 0x0000_0040,
            Self::ClearAccessibilityFocus => 0x0000_0080,
            Self::NextAtMovementGranularity => 0x0000_0100,
            Self::PreviousAtMovementGranularity => 0x0000_0200,
            Self::ScrollForward => 0x0000_1000,
            Self::ScrollBackward => 0x0000_2000,
            Self::Copy => 0x0000_4000,
            Self::Paste => 0x0000_8000,
            Self::Cut => 0x0001_0000,
            Self::SetSelection => 0x0002_0000,
            Self::Expand => 0x0004_0000,
            Self::Collapse => 0x0008_0000,
            Self::Dismiss => 0x0010_0000,
            Self::SetText => 0x0020_0000,
            Self::ShowOnScreen => 0x0102_0036,
            Self::ScrollUp => 0x0102_0038,
            Self::ScrollLeft => 0x0102_0039,
            Self::ScrollDown => 0x0102_003a,
            Self::ScrollRight => 0x0102_003b,
            Self::SetProgress => 0x0102_003d,
        }
    }

    /// Canonical action name string.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Focus => "FOCUS",
            Self::ClearFocus => "CLEAR_FOCUS",
            Self::Select => "SELECT",
            Self::ClearSelection => "CLEAR_SELECTION",
            Self::Click => "CLICK",
            Self::LongClick => "LONG_CLICK",
            Self::AccessibilityFocus => "ACCESSIBILITY_FOCUS",
            Self::ClearAccessibilityFocus => "CLEAR_ACCESSIBILITY_FOCUS",
            Self::NextAtMovementGranularity => "NEXT_AT_MOVEMENT_GRANULARITY",
            Self::PreviousAtMovementGranularity => "PREVIOUS_AT_MOVEMENT_GRANULARITY",
            Self::ScrollForward => "SCROLL_FORWARD",
            Self::ScrollBackward => "SCROLL_BACKWARD",
            Self::Copy => "COPY",
            Self::Paste => "PASTE",
            Self::Cut => "CUT",
            Self::SetSelection => "SET_SELECTION",
            Self::Expand => "EXPAND",
            Self::Collapse => "COLLAPSE",
            Self::Dismiss => "DISMISS",
            Self::SetText => "SET_TEXT",
            Self::ShowOnScreen => "SHOW_ON_SCREEN",
            Self::ScrollUp => "SCROLL_UP",
            Self::ScrollDown => "SCROLL_DOWN",
            Self::ScrollLeft => "SCROLL_LEFT",
            Self::ScrollRight => "SCROLL_RIGHT",
            Self::SetProgress => "SET_PROGRESS",
        }
    }
}

/// Integer screen rectangle matching `android.graphics.Rect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AndroidRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl AndroidRect {
    pub fn from_ax_rect(r: AxRect) -> Self {
        Self {
            left: r.x.round() as i32,
            top: r.y.round() as i32,
            right: r.right().round() as i32,
            bottom: r.bottom().round() as i32,
        }
    }
}

/// Mirrors `android.view.accessibility.AccessibilityNodeInfo.CollectionInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidCollectionInfo {
    pub row_count: i32,
    pub column_count: i32,
    pub hierarchical: bool,
    /// 0 = NONE, 1 = SINGLE, 2 = MULTIPLE
    pub selection_mode: u8,
}

/// Mirrors `android.view.accessibility.AccessibilityNodeInfo.CollectionItemInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidCollectionItemInfo {
    pub row_index: i32,
    pub row_span: i32,
    pub column_index: i32,
    pub column_span: i32,
    pub heading: bool,
    pub selected: bool,
}

/// Mirrors `android.view.accessibility.AccessibilityNodeInfo.RangeInfo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AndroidRangeInfo {
    /// 0 = RANGE_TYPE_INT, 1 = RANGE_TYPE_FLOAT, 2 = RANGE_TYPE_PERCENT
    pub range_type: u8,
    pub min: f32,
    pub max: f32,
    pub current: f32,
}

/// Complete Android TalkBack `AccessibilityNodeInfo` export struct.
#[derive(Debug, Clone, PartialEq)]
pub struct AndroidAccessibilityNodeInfo {
    pub id: u32,
    pub parent_id: Option<u32>,
    pub child_ids: Vec<u32>,
    pub role: String,
    pub class_name: String,
    pub package_name: String,
    pub text: Option<String>,
    pub content_description: Option<String>,
    pub hint_text: Option<String>,
    pub state_description: Option<String>,
    pub role_description: Option<String>,
    pub error: Option<String>,
    pub bounds_in_screen: AndroidRect,
    pub checkable: bool,
    pub checked: bool,
    pub clickable: bool,
    pub enabled: bool,
    pub focusable: bool,
    pub focused: bool,
    pub scrollable: bool,
    pub long_clickable: bool,
    pub password: bool,
    pub selected: bool,
    pub visible_to_user: bool,
    pub heading: bool,
    pub editable: bool,
    pub multiline: bool,
    pub dismissable: bool,
    pub live_region: u8,
    pub pane_title: Option<String>,
    pub actions: Vec<AndroidAction>,
    pub collection_info: Option<AndroidCollectionInfo>,
    pub collection_item_info: Option<AndroidCollectionItemInfo>,
    pub range_info: Option<AndroidRangeInfo>,
}

impl AndroidAccessibilityNodeInfo {
    /// Serializes this node to deterministic RFC 8259 JSON.
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        self.write_json(&mut out);
        out
    }

    pub(crate) fn write_json(&self, out: &mut String) {
        out.push('{');
        let _ = write!(out, "\"id\":{}", self.id);
        out.push_str(",\"parentId\":");
        match self.parent_id {
            Some(p) => {
                let _ = write!(out, "{p}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"childIds\":[");
        for (i, cid) in self.child_ids.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{cid}");
        }
        out.push(']');

        write_json_str_field(out, "role", &self.role);
        write_json_str_field(out, "className", &self.class_name);
        write_json_str_field(out, "packageName", &self.package_name);
        write_json_opt_str_field(out, "text", self.text.as_deref());
        write_json_opt_str_field(out, "contentDescription", self.content_description.as_deref());
        write_json_opt_str_field(out, "hintText", self.hint_text.as_deref());
        write_json_opt_str_field(out, "stateDescription", self.state_description.as_deref());
        write_json_opt_str_field(out, "roleDescription", self.role_description.as_deref());
        write_json_opt_str_field(out, "error", self.error.as_deref());
        write_json_opt_str_field(out, "paneTitle", self.pane_title.as_deref());

        let b = self.bounds_in_screen;
        let _ = write!(
            out,
            ",\"boundsInScreen\":{{\"left\":{},\"top\":{},\"right\":{},\"bottom\":{}}}",
            b.left, b.top, b.right, b.bottom
        );

        let _ = write!(
            out,
            ",\"checkable\":{},\"checked\":{},\"clickable\":{},\"enabled\":{},\"focusable\":{},\"focused\":{},\"scrollable\":{},\"longClickable\":{},\"password\":{},\"selected\":{},\"visibleToUser\":{},\"heading\":{},\"editable\":{},\"multiline\":{},\"dismissable\":{},\"liveRegion\":{}",
            self.checkable,
            self.checked,
            self.clickable,
            self.enabled,
            self.focusable,
            self.focused,
            self.scrollable,
            self.long_clickable,
            self.password,
            self.selected,
            self.visible_to_user,
            self.heading,
            self.editable,
            self.multiline,
            self.dismissable,
            self.live_region,
        );

        out.push_str(",\"actions\":[");
        for (i, act) in self.actions.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"id\":{},\"name\":\"{}\"}}",
                act.android_id(),
                act.name()
            );
        }
        out.push(']');

        out.push_str(",\"collectionInfo\":");
        match self.collection_info {
            Some(ci) => {
                let _ = write!(
                    out,
                    "{{\"rowCount\":{},\"columnCount\":{},\"hierarchical\":{},\"selectionMode\":{}}}",
                    ci.row_count, ci.column_count, ci.hierarchical, ci.selection_mode
                );
            }
            None => out.push_str("null"),
        }

        out.push_str(",\"collectionItemInfo\":");
        match self.collection_item_info {
            Some(cii) => {
                let _ = write!(
                    out,
                    "{{\"rowIndex\":{},\"rowSpan\":{},\"columnIndex\":{},\"columnSpan\":{},\"heading\":{},\"selected\":{}}}",
                    cii.row_index,
                    cii.row_span,
                    cii.column_index,
                    cii.column_span,
                    cii.heading,
                    cii.selected
                );
            }
            None => out.push_str("null"),
        }

        out.push_str(",\"rangeInfo\":");
        match self.range_info {
            Some(ri) => {
                let _ = write!(
                    out,
                    "{{\"type\":{},\"min\":{},\"max\":{},\"current\":{}}}",
                    ri.range_type, ri.min, ri.max, ri.current
                );
            }
            None => out.push_str("null"),
        }

        out.push('}');
    }
}

/// Maps an [`AxNode`]'s WAI-ARIA role to the canonical Android TalkBack widget `className`.
pub fn android_class_name_for_node(node: &AxNode) -> &'static str {
    match node.role {
        AriaRole::RootWebArea => "android.webkit.WebView",
        AriaRole::Button | AriaRole::MenuItem => "android.widget.Button",
        AriaRole::Textbox | AriaRole::Searchbox | AriaRole::Spinbutton => {
            "android.widget.EditText"
        }
        AriaRole::Checkbox | AriaRole::MenuItemCheckbox => "android.widget.CheckBox",
        AriaRole::Radio | AriaRole::MenuItemRadio => "android.widget.RadioButton",
        AriaRole::Switch => "android.widget.Switch",
        AriaRole::Slider => "android.widget.SeekBar",
        AriaRole::Combobox => "android.widget.Spinner",
        AriaRole::ProgressBar | AriaRole::Meter => "android.widget.ProgressBar",
        AriaRole::Img | AriaRole::GraphicsDocument | AriaRole::GraphicsSymbol => {
            "android.widget.ImageView"
        }
        AriaRole::List | AriaRole::Listbox | AriaRole::Menu | AriaRole::Tree => {
            "android.widget.ListView"
        }
        AriaRole::Table | AriaRole::Grid | AriaRole::TreeGrid => "android.widget.GridView",
        AriaRole::TabList => "android.widget.TabWidget",
        AriaRole::RadioGroup => "android.widget.RadioGroup",
        AriaRole::Dialog | AriaRole::AlertDialog => "android.app.Dialog",
        AriaRole::StaticText
        | AriaRole::Heading
        | AriaRole::Paragraph
        | AriaRole::Link
        | AriaRole::Code
        | AriaRole::Emphasis
        | AriaRole::Strong
        | AriaRole::Time
        | AriaRole::Status
        | AriaRole::Alert => "android.widget.TextView",
        _ => "android.view.View",
    }
}

fn compute_android_actions(node: &AxNode) -> Vec<AndroidAction> {
    let mut actions = Vec::new();
    actions.push(AndroidAction::AccessibilityFocus);
    actions.push(AndroidAction::ClearAccessibilityFocus);
    actions.push(AndroidAction::ShowOnScreen);

    if node.focusable && !node.states.disabled {
        if node.focused {
            actions.push(AndroidAction::ClearFocus);
        } else {
            actions.push(AndroidAction::Focus);
        }
    }

    if node.clickable && !node.states.disabled {
        actions.push(AndroidAction::Click);
        actions.push(AndroidAction::LongClick);
    }

    if node.editable && !node.states.disabled {
        actions.push(AndroidAction::SetText);
        actions.push(AndroidAction::Copy);
        actions.push(AndroidAction::Paste);
        actions.push(AndroidAction::Cut);
        actions.push(AndroidAction::SetSelection);
    }

    if node.scrollable {
        actions.push(AndroidAction::ScrollForward);
        actions.push(AndroidAction::ScrollBackward);
        actions.push(AndroidAction::ScrollUp);
        actions.push(AndroidAction::ScrollDown);
    }

    if let Some(exp) = node.states.expanded
        && !node.states.disabled
    {
        if exp {
            actions.push(AndroidAction::Collapse);
        } else {
            actions.push(AndroidAction::Expand);
        }
    }

    if node.role.supports_selected() && !node.states.disabled {
        if node.states.selected == Some(true) {
            actions.push(AndroidAction::ClearSelection);
        } else {
            actions.push(AndroidAction::Select);
        }
    }

    if matches!(node.role, AriaRole::Slider | AriaRole::Spinbutton) && !node.states.disabled {
        actions.push(AndroidAction::SetProgress);
    }

    if matches!(node.role, AriaRole::Dialog | AriaRole::AlertDialog) {
        actions.push(AndroidAction::Dismiss);
    }

    if !node.name.is_empty() || node.editable {
        actions.push(AndroidAction::NextAtMovementGranularity);
        actions.push(AndroidAction::PreviousAtMovementGranularity);
    }

    actions
}

fn compute_android_collection_info(tree: &AxTree, node: &AxNode) -> Option<AndroidCollectionInfo> {
    match node.role {
        AriaRole::Table | AriaRole::Grid | AriaRole::TreeGrid => Some(AndroidCollectionInfo {
            row_count: node.states.row_count.unwrap_or(0) as i32,
            column_count: node.states.col_count.unwrap_or(0) as i32,
            hierarchical: node.role == AriaRole::TreeGrid,
            selection_mode: if node.states.multiselectable { 2 } else { 0 },
        }),
        AriaRole::List
        | AriaRole::Listbox
        | AriaRole::TabList
        | AriaRole::RadioGroup
        | AriaRole::Menu
        | AriaRole::Tree => {
            let count = node
                .children
                .iter()
                .filter(|&&c| {
                    tree.get(c).is_some_and(|cn| {
                        matches!(
                            cn.role,
                            AriaRole::ListItem
                                | AriaRole::Option
                                | AriaRole::Tab
                                | AriaRole::Radio
                                | AriaRole::MenuItem
                                | AriaRole::MenuItemCheckbox
                                | AriaRole::MenuItemRadio
                                | AriaRole::TreeItem
                        )
                    })
                })
                .count() as i32;
            let selection_mode = if node.states.multiselectable {
                2
            } else if matches!(
                node.role,
                AriaRole::Listbox | AriaRole::TabList | AriaRole::RadioGroup
            ) {
                1
            } else {
                0
            };
            Some(AndroidCollectionInfo {
                row_count: count,
                column_count: 1,
                hierarchical: node.role == AriaRole::Tree,
                selection_mode,
            })
        }
        _ => None,
    }
}

fn compute_android_collection_item_info(node: &AxNode) -> Option<AndroidCollectionItemInfo> {
    match node.role {
        AriaRole::Cell | AriaRole::GridCell | AriaRole::ColumnHeader | AriaRole::RowHeader => {
            Some(AndroidCollectionItemInfo {
                row_index: node.states.row_index.unwrap_or(1).saturating_sub(1) as i32,
                row_span: node.states.row_span.unwrap_or(1) as i32,
                column_index: node.states.col_index.unwrap_or(1).saturating_sub(1) as i32,
                column_span: node.states.col_span.unwrap_or(1) as i32,
                heading: matches!(node.role, AriaRole::ColumnHeader | AriaRole::RowHeader),
                selected: node.states.selected.unwrap_or(false),
            })
        }
        AriaRole::ListItem
        | AriaRole::Option
        | AriaRole::Tab
        | AriaRole::Radio
        | AriaRole::TreeItem => Some(AndroidCollectionItemInfo {
            row_index: node.states.pos_in_set.unwrap_or(1).saturating_sub(1) as i32,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: false,
            selected: node.states.selected.unwrap_or(false),
        }),
        _ => None,
    }
}

fn compute_android_range_info(node: &AxNode) -> Option<AndroidRangeInfo> {
    if !node.role.is_range() {
        return None;
    }
    let min = node.states.value_min.unwrap_or(0.0) as f32;
    let max = node.states.value_max.unwrap_or(100.0) as f32;
    let current = node.states.value_now.unwrap_or(min as f64) as f32;
    Some(AndroidRangeInfo {
        range_type: 1, // RANGE_TYPE_FLOAT
        min,
        max,
        current,
    })
}

fn build_android_state_description(node: &AxNode) -> Option<String> {
    let mut parts = Vec::new();
    if node.states.checked == TriState::Mixed {
        parts.push("partially checked".to_string());
    }
    if node.states.pressed == TriState::True {
        parts.push("pressed".to_string());
    } else if node.states.pressed == TriState::Mixed {
        parts.push("partially pressed".to_string());
    }
    if let Some(exp) = node.states.expanded {
        parts.push(if exp { "expanded" } else { "collapsed" }.to_string());
    }
    if node.states.required {
        parts.push("required".to_string());
    }
    if node.states.current.is_current() {
        parts.push(format!("current {}", node.states.current.as_str()));
    }
    if let Some(vt) = &node.states.value_text {
        parts.push(vt.clone());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

fn non_empty_opt(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn write_json_str_field(out: &mut String, key: &str, val: &str) {
    out.push(',');
    write_json_escaped(out, key);
    out.push(':');
    write_json_escaped(out, val);
}

fn write_json_opt_str_field(out: &mut String, key: &str, val: Option<&str>) {
    out.push(',');
    write_json_escaped(out, key);
    out.push(':');
    match val {
        Some(v) => write_json_escaped(out, v),
        None => out.push_str("null"),
    }
}

fn write_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_hidden_and_script_nodes() {
        let mut dom = DomTree::new();
        let body = dom.create_element("body");
        let script = dom.create_element("script");
        let stxt = dom.create_text("console.log('hi')");
        dom.append_child(script, stxt).unwrap();

        let hidden_div = dom.create_element("div");
        dom.set_attribute(hidden_div, "aria-hidden", "true").unwrap();
        let hidden_btn = dom.create_element("button");
        let htxt = dom.create_text("Secret");
        dom.append_child(hidden_btn, htxt).unwrap();
        dom.append_child(hidden_div, hidden_btn).unwrap();

        let visible_btn = dom.create_element("button");
        let vtxt = dom.create_text("Continue");
        dom.append_child(visible_btn, vtxt).unwrap();

        dom.append_child(dom.root_id(), body).unwrap();
        dom.append_child(body, script).unwrap();
        dom.append_child(body, hidden_div).unwrap();
        dom.append_child(body, visible_btn).unwrap();

        let tree = AxTree::from_dom(&dom, None);
        let buttons = tree.find_by_role(AriaRole::Button);
        assert_eq!(buttons.len(), 1);
        assert_eq!(tree.get(buttons[0]).unwrap().name, "Continue");
    }

    #[test]
    fn tab_order_positive_then_natural_excludes_negative() {
        let mut dom = DomTree::new();
        let body = dom.create_element("body");
        dom.append_child(dom.root_id(), body).unwrap();

        let b_natural = dom.create_element("button");
        let t1 = dom.create_text("Natural");
        dom.append_child(b_natural, t1).unwrap();

        let b_neg = dom.create_element("button");
        dom.set_attribute(b_neg, "tabindex", "-1").unwrap();
        let t2 = dom.create_text("Skipped");
        dom.append_child(b_neg, t2).unwrap();

        let b_pos2 = dom.create_element("button");
        dom.set_attribute(b_pos2, "tabindex", "2").unwrap();
        let t3 = dom.create_text("Second");
        dom.append_child(b_pos2, t3).unwrap();

        let b_pos1 = dom.create_element("button");
        dom.set_attribute(b_pos1, "tabindex", "1").unwrap();
        let t4 = dom.create_text("First");
        dom.append_child(b_pos1, t4).unwrap();

        dom.append_child(body, b_natural).unwrap();
        dom.append_child(body, b_neg).unwrap();
        dom.append_child(body, b_pos2).unwrap();
        dom.append_child(body, b_pos1).unwrap();

        let tree = AxTree::from_dom(&dom, None);
        let names: Vec<String> = tree
            .build_tab_order()
            .into_iter()
            .map(|id| tree.get(id).unwrap().name.clone())
            .collect();
        assert_eq!(names, vec!["First", "Second", "Natural"]);
    }

    #[test]
    fn explore_by_touch_hits_deepest_interactive_node() {
        let mut dom = DomTree::new();
        let nav = dom.create_element("nav");
        let link = dom.create_element("a");
        dom.set_attribute(link, "href", "https://example.com").unwrap();
        let ltxt = dom.create_text("Home");
        dom.append_child(link, ltxt).unwrap();
        dom.append_child(nav, link).unwrap();
        dom.append_child(dom.root_id(), nav).unwrap();

        let mut rects = HashMap::new();
        rects.insert(nav, AxRect::new(0.0, 0.0, 400.0, 60.0));
        rects.insert(link, AxRect::new(16.0, 10.0, 80.0, 40.0));

        let tree = AxTree::from_dom(&dom, Some(&rects));
        let hit_link = tree.hit_test(30.0, 25.0).unwrap();
        assert_eq!(tree.get(hit_link).unwrap().role, AriaRole::Link);
        let hit_nav = tree.hit_test(250.0, 25.0).unwrap();
        assert_eq!(tree.get(hit_nav).unwrap().role, AriaRole::Navigation);
        assert!(tree.hit_test(500.0, 500.0).is_none());
    }
}
