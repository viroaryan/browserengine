//! Built-in Android & Desktop Inspector ViewModel, Box-Model Overlay Geometry,
//! Console/Network Formatters, and Self-Contained HTML/CSS Frontend Generator.
//!
//! Zero external dependencies, `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use nirvana_dom::{DomTree, NodeData, NodeId};
use nirvana_layout::{EdgeSizes, LayoutBox};
use nirvana_style::StyleTree;

use crate::domains::{
    ConsoleLevel, ConsoleStore, DevToolsSession, HighlightConfig, HighlightRgba, NetworkEntry,
    NetworkEntryStatus, NetworkStore, TrackedCssRule, find_layout_box_for_node, node_id_to_cdp,
};
use crate::json::{JsonObjectBuilder, JsonValue};

// ============================================================================
// Inspector Tabs, Themes & Layout Configuration
// ============================================================================

/// Top-level panels available in the built-in Nirvana DevTools Inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorTab {
    /// Live DOM tree, attribute editor, computed styles, and box-model diagram.
    Elements,
    /// JavaScript REPL, `console.*` output stream, and level/text filtering.
    Console,
    /// HTTP/HTTPS transaction table, timing waterfall, and HAR 1.2 export.
    Network,
    /// Frame-time histogram (p50/p95/p99/FPS), engine counters, and CPU flamegraph.
    Performance,
    /// Evaluated scripts and DOM outerHTML source viewer.
    Sources,
}

impl InspectorTab {
    /// Returns the human-readable tab label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Elements => "Elements",
            Self::Console => "Console",
            Self::Network => "Network",
            Self::Performance => "Performance",
            Self::Sources => "Sources",
        }
    }

    /// Returns the lowercase machine identifier for URL hashes and CSS data attributes.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Elements => "elements",
            Self::Console => "console",
            Self::Network => "network",
            Self::Performance => "performance",
            Self::Sources => "sources",
        }
    }

    /// Parses a tab identifier case-insensitively, defaulting to [`InspectorTab::Elements`].
    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "console" => Self::Console,
            "network" => Self::Network,
            "performance" | "perf" => Self::Performance,
            "sources" => Self::Sources,
            _ => Self::Elements,
        }
    }

    /// Returns all tabs in display order.
    pub const fn all() -> [Self; 5] {
        [
            Self::Elements,
            Self::Console,
            Self::Network,
            Self::Performance,
            Self::Sources,
        ]
    }
}

/// Visual color theme for the Inspector UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InspectorTheme {
    #[default]
    Dark,
    Light,
    HighContrast,
}

impl InspectorTheme {
    /// Returns the CSS theme identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }
}

// ============================================================================
// Live DOM Tree Flattener with Expand / Collapse & Search
// ============================================================================

/// A single visible row produced by flattening a [`DomTree`] for virtualized list rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlattenedDomNode {
    /// Arena node ID.
    pub node_id: NodeId,
    /// 1-based CDP node ID.
    pub cdp_id: u32,
    /// Nesting depth (`0` for document root).
    pub depth: usize,
    /// W3C nodeType (`9` = Document, `1` = Element, `3` = Text, `8` = Comment).
    pub node_type: u16,
    /// Lowercase tag name or pseudo-name (`#document`, `#text`, `#comment`).
    pub tag_name: String,
    /// `id` attribute if present on an element.
    pub id_attr: Option<String>,
    /// Whitespace-split `class` tokens if present on an element.
    pub classes: Vec<String>,
    /// All element attributes in declaration order.
    pub attributes: Vec<(String, String)>,
    /// Truncated preview for `#text` and `#comment` nodes.
    pub text_preview: Option<String>,
    /// Number of direct children in the DOM tree.
    pub child_count: usize,
    /// Whether this node is currently expanded in the inspector tree.
    pub expanded: bool,
    /// Whether this node is currently selected.
    pub selected: bool,
    /// Whether this node is currently hovered (e.g., during element-picker mode).
    pub hovered: bool,
    /// Whether this node matches the active search query.
    pub is_search_match: bool,
    /// Whether this node has any direct children.
    pub has_children: bool,
    /// Whether this element is an HTML void element (`br`, `img`, `meta`, etc.).
    pub is_void: bool,
}

impl FlattenedDomNode {
    /// Formats a concise CSS-style selector badge (e.g. `div#main.container.active`).
    pub fn selector_summary(&self) -> String {
        if self.node_type != 1 {
            return self.tag_name.clone();
        }
        let mut out = self.tag_name.clone();
        if let Some(ref id) = self.id_attr
            && !id.is_empty()
        {
            out.push('#');
            out.push_str(id);
        }
        for cls in &self.classes {
            out.push('.');
            out.push_str(cls);
        }
        out
    }

    /// Serializes this flattened row to JSON for UI consumption or IPC.
    pub fn to_json(&self) -> JsonValue {
        let classes_json: Vec<JsonValue> = self
            .classes
            .iter()
            .map(|c| JsonValue::String(c.clone()))
            .collect();
        let attrs_json: Vec<JsonValue> = self
            .attributes
            .iter()
            .map(|(k, v)| {
                JsonObjectBuilder::new()
                    .field("name", k.as_str())
                    .field("value", v.as_str())
                    .build()
            })
            .collect();

        JsonObjectBuilder::new()
            .field("nodeId", self.cdp_id)
            .field("depth", self.depth)
            .field("nodeType", u32::from(self.node_type))
            .field("tagName", self.tag_name.as_str())
            .opt_field("idAttr", self.id_attr.as_deref())
            .field("classes", JsonValue::Array(classes_json))
            .field("attributes", JsonValue::Array(attrs_json))
            .opt_field("textPreview", self.text_preview.as_deref())
            .field("childCount", self.child_count)
            .field("expanded", self.expanded)
            .field("selected", self.selected)
            .field("hovered", self.hovered)
            .field("isSearchMatch", self.is_search_match)
            .field("hasChildren", self.has_children)
            .field("isVoid", self.is_void)
            .build()
    }
}

/// Stateful DOM tree flattener tracking expanded nodes, selection, hover, and search matches.
#[derive(Debug, Clone, Default)]
pub struct DomTreeFlattener {
    expanded_nodes: HashSet<NodeId>,
    selected_node: Option<NodeId>,
    hovered_node: Option<NodeId>,
    search_query: String,
    search_matches: Vec<NodeId>,
    active_match_idx: usize,
    hide_whitespace_text_nodes: bool,
}

impl DomTreeFlattener {
    /// Creates a new DOM flattener with whitespace-only text nodes hidden by default.
    pub fn new() -> Self {
        Self {
            expanded_nodes: HashSet::new(),
            selected_node: None,
            hovered_node: None,
            search_query: String::new(),
            search_matches: Vec::new(),
            active_match_idx: 0,
            hide_whitespace_text_nodes: true,
        }
    }

    /// Configures whether pure-whitespace `#text` nodes are omitted from the flattened view.
    pub fn set_hide_whitespace_text_nodes(&mut self, hide: bool) {
        self.hide_whitespace_text_nodes = hide;
    }

    /// Expands a single DOM node.
    pub fn expand(&mut self, id: NodeId) {
        self.expanded_nodes.insert(id);
    }

    /// Collapses a single DOM node.
    pub fn collapse(&mut self, id: NodeId) {
        self.expanded_nodes.remove(&id);
    }

    /// Toggles the expanded state of `id` and returns the new state (`true` = expanded).
    pub fn toggle(&mut self, id: NodeId) -> bool {
        if self.expanded_nodes.contains(&id) {
            self.expanded_nodes.remove(&id);
            false
        } else {
            self.expanded_nodes.insert(id);
            true
        }
    }

    /// Returns `true` if `id` is currently expanded.
    pub fn is_expanded(&self, id: NodeId) -> bool {
        self.expanded_nodes.contains(&id)
    }

    /// Expands the root and first `max_depth` levels of `dom` (useful for initial view).
    pub fn expand_initial(&mut self, dom: &DomTree, max_depth: usize) {
        self.expand_recursive(dom, dom.root_id(), 0, max_depth);
    }

    fn expand_recursive(&mut self, dom: &DomTree, id: NodeId, depth: usize, max_depth: usize) {
        if depth >= max_depth {
            return;
        }
        let children = dom.children(id);
        if !children.is_empty() {
            self.expanded_nodes.insert(id);
            for child in children {
                self.expand_recursive(dom, child, depth + 1, max_depth);
            }
        }
    }

    /// Expands every node in `dom` that has children.
    pub fn expand_all(&mut self, dom: &DomTree) {
        self.expand_recursive(dom, dom.root_id(), 0, usize::MAX);
    }

    /// Collapses all nodes except the document root.
    pub fn collapse_all(&mut self, dom: &DomTree) {
        self.expanded_nodes.clear();
        self.expanded_nodes.insert(dom.root_id());
    }

    /// Expands all ancestors of `target` so `target` is guaranteed to be visible when flattened.
    pub fn expand_to_node(&mut self, dom: &DomTree, target: NodeId) {
        let mut cur = dom.parent(target);
        while let Some(p) = cur {
            self.expanded_nodes.insert(p);
            cur = dom.parent(p);
        }
    }

    /// Selects `id` and ensures all of its ancestors are expanded.
    pub fn select(&mut self, dom: &DomTree, id: NodeId) {
        self.selected_node = Some(id);
        self.expand_to_node(dom, id);
    }

    /// Clears the current selection.
    pub fn clear_selection(&mut self) {
        self.selected_node = None;
    }

    /// Returns the currently selected node ID, if any.
    pub fn selected_node(&self) -> Option<NodeId> {
        self.selected_node
    }

    /// Sets or clears the hovered node ID (used by element-picker / box-model highlight).
    pub fn set_hovered(&mut self, id: Option<NodeId>) {
        self.hovered_node = id;
    }

    /// Returns the currently hovered node ID, if any.
    pub fn hovered_node(&self) -> Option<NodeId> {
        self.hovered_node
    }

    /// Searches `dom` for nodes matching `query` (tag name, `#id`, `.class`, attribute, or text).
    ///
    /// Automatically selects and reveals the first match if any are found.
    pub fn search(&mut self, dom: &DomTree, query: &str) -> &[NodeId] {
        self.search_query = query.trim().to_string();
        self.search_matches.clear();
        self.active_match_idx = 0;

        if self.search_query.is_empty() {
            return &self.search_matches;
        }

        let needle = self.search_query.to_ascii_lowercase();
        let mut stack = vec![dom.root_id()];
        while let Some(id) = stack.pop() {
            if let Some(node) = dom.get_node(id)
                && node_matches_query(&node.data, &needle)
            {
                self.search_matches.push(id);
            }
            let children = dom.children(id);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }

        if let Some(&first) = self.search_matches.first() {
            self.select(dom, first);
        }
        &self.search_matches
    }

    /// Advances to the next search match and reveals it in the tree.
    pub fn next_match(&mut self, dom: &DomTree) -> Option<NodeId> {
        if self.search_matches.is_empty() {
            return None;
        }
        self.active_match_idx = (self.active_match_idx + 1) % self.search_matches.len();
        let id = self.search_matches[self.active_match_idx];
        self.select(dom, id);
        Some(id)
    }

    /// Moves to the previous search match and reveals it in the tree.
    pub fn prev_match(&mut self, dom: &DomTree) -> Option<NodeId> {
        if self.search_matches.is_empty() {
            return None;
        }
        self.active_match_idx = if self.active_match_idx == 0 {
            self.search_matches.len() - 1
        } else {
            self.active_match_idx - 1
        };
        let id = self.search_matches[self.active_match_idx];
        self.select(dom, id);
        Some(id)
    }

    /// Returns the breadcrumb trail from the document element down to `target`.
    pub fn breadcrumb_path(&self, dom: &DomTree, target: NodeId) -> Vec<(NodeId, String)> {
        let mut trail = Vec::new();
        let mut cur = Some(target);
        while let Some(id) = cur {
            if let Some(node) = dom.get_node(id) {
                let label = match &node.data {
                    NodeData::Document => "#document".to_string(),
                    NodeData::Element(el) => {
                        let mut s = el.tag_name.clone();
                        if let Some((_, id_val)) = el.attributes.iter().find(|(k, _)| k == "id")
                            && !id_val.is_empty()
                        {
                            s.push('#');
                            s.push_str(id_val);
                        }
                        s
                    }
                    NodeData::Text(_) => "#text".to_string(),
                    NodeData::Comment(_) => "#comment".to_string(),
                };
                trail.push((id, label));
            }
            cur = dom.parent(id);
        }
        trail.reverse();
        trail
    }

    /// Flattens the visible portion of `dom` into a linear list of [`FlattenedDomNode`] rows.
    pub fn flatten(&self, dom: &DomTree) -> Vec<FlattenedDomNode> {
        let mut out = Vec::new();
        let match_set: HashSet<NodeId> = self.search_matches.iter().copied().collect();
        self.flatten_recursive(dom, dom.root_id(), 0, &match_set, &mut out);
        out
    }

    fn flatten_recursive(
        &self,
        dom: &DomTree,
        id: NodeId,
        depth: usize,
        match_set: &HashSet<NodeId>,
        out: &mut Vec<FlattenedDomNode>,
    ) {
        let Some(node) = dom.get_node(id) else {
            return;
        };

        if self.hide_whitespace_text_nodes
            && let NodeData::Text(t) = &node.data
            && t.trim().is_empty()
        {
            return;
        }

        let children = dom.children(id);
        let visible_children: Vec<NodeId> = children
            .into_iter()
            .filter(|&cid| {
                if !self.hide_whitespace_text_nodes {
                    return true;
                }
                match dom.get_node(cid).map(|n| &n.data) {
                    Some(NodeData::Text(t)) => !t.trim().is_empty(),
                    _ => true,
                }
            })
            .collect();

        let has_children = !visible_children.is_empty();
        let expanded = self.expanded_nodes.contains(&id);
        let selected = self.selected_node == Some(id);
        let hovered = self.hovered_node == Some(id);
        let is_search_match = match_set.contains(&id);

        let (node_type, tag_name, id_attr, classes, attributes, text_preview, is_void) =
            match &node.data {
                NodeData::Document => (9, "#document".to_string(), None, Vec::new(), Vec::new(), None, false),
                NodeData::Element(el) => {
                    let id_attr = el
                        .attributes
                        .iter()
                        .find(|(k, _)| k == "id")
                        .map(|(_, v)| v.clone());
                    let classes = el
                        .attributes
                        .iter()
                        .find(|(k, _)| k == "class")
                        .map(|(_, v)| {
                            v.split_whitespace()
                                .map(str::to_string)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let void = is_void_tag(&el.tag_name);
                    (
                        1,
                        el.tag_name.clone(),
                        id_attr,
                        classes,
                        el.attributes.clone(),
                        None,
                        void,
                    )
                }
                NodeData::Text(text) => (
                    3,
                    "#text".to_string(),
                    None,
                    Vec::new(),
                    Vec::new(),
                    Some(truncate_preview(text.trim(), 96)),
                    false,
                ),
                NodeData::Comment(comment) => (
                    8,
                    "#comment".to_string(),
                    None,
                    Vec::new(),
                    Vec::new(),
                    Some(truncate_preview(comment.trim(), 96)),
                    false,
                ),
            };

        out.push(FlattenedDomNode {
            node_id: id,
            cdp_id: node_id_to_cdp(id),
            depth,
            node_type,
            tag_name,
            id_attr,
            classes,
            attributes,
            text_preview,
            child_count: visible_children.len(),
            expanded,
            selected,
            hovered,
            is_search_match,
            has_children,
            is_void,
        });

        if expanded && has_children {
            for child_id in visible_children {
                self.flatten_recursive(dom, child_id, depth + 1, match_set, out);
            }
        }
    }
}

fn node_matches_query(data: &NodeData, needle_lower: &str) -> bool {
    match data {
        NodeData::Document => "#document".contains(needle_lower),
        NodeData::Text(t) => t.to_ascii_lowercase().contains(needle_lower),
        NodeData::Comment(c) => c.to_ascii_lowercase().contains(needle_lower),
        NodeData::Element(el) => {
            if el.tag_name.to_ascii_lowercase().contains(needle_lower) {
                return true;
            }
            if let Some(rest) = needle_lower.strip_prefix('#') {
                return el
                    .attributes
                    .iter()
                    .any(|(k, v)| k == "id" && v.to_ascii_lowercase().contains(rest));
            }
            if let Some(rest) = needle_lower.strip_prefix('.') {
                return el.attributes.iter().any(|(k, v)| {
                    k == "class"
                        && v.split_whitespace()
                            .any(|cls| cls.to_ascii_lowercase().contains(rest))
                });
            }
            el.attributes.iter().any(|(k, v)| {
                k.to_ascii_lowercase().contains(needle_lower)
                    || v.to_ascii_lowercase().contains(needle_lower)
            })
        }
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

// ============================================================================
// Box-Model Overlay Geometry (Margin / Border / Padding / Content Painting)
// ============================================================================

/// Axis-aligned rectangle in CSS pixels used for overlay paint commands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl OverlayRect {
    /// Creates a new overlay rectangle.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` if either dimension is zero or negative.
    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Returns `true` if `(px, py)` lies inside this rectangle.
    pub fn contains(&self, px: f32, py: f32) -> bool {
        !self.is_empty()
            && px >= self.x
            && px <= self.x + self.width
            && py >= self.y
            && py <= self.y + self.height
    }

    /// Serializes this rectangle to JSON `{ x, y, width, height }`.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("x", f64::from(self.x))
            .field("y", f64::from(self.y))
            .field("width", f64::from(self.width))
            .field("height", f64::from(self.height))
            .build()
    }
}

/// Four non-overlapping rectangular strips (top, right, bottom, left) forming a box-model ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayRing {
    pub top: OverlayRect,
    pub right: OverlayRect,
    pub bottom: OverlayRect,
    pub left: OverlayRect,
}

impl OverlayRing {
    /// Computes the 4 non-overlapping strips between `outer` and `inner`.
    pub fn from_outer_inner(outer: OverlayRect, inner: OverlayRect) -> Self {
        let top_h = (inner.y - outer.y).max(0.0);
        let bottom_y = inner.y + inner.height;
        let bottom_h = ((outer.y + outer.height) - bottom_y).max(0.0);
        let left_w = (inner.x - outer.x).max(0.0);
        let right_x = inner.x + inner.width;
        let right_w = ((outer.x + outer.width) - right_x).max(0.0);

        Self {
            top: OverlayRect::new(outer.x, outer.y, outer.width.max(0.0), top_h),
            bottom: OverlayRect::new(outer.x, bottom_y, outer.width.max(0.0), bottom_h),
            left: OverlayRect::new(outer.x, inner.y, left_w, inner.height.max(0.0)),
            right: OverlayRect::new(right_x, inner.y, right_w, inner.height.max(0.0)),
        }
    }

    /// Returns all non-empty strips in `[top, right, bottom, left]` order.
    pub fn non_empty_strips(&self) -> Vec<OverlayRect> {
        [self.top, self.right, self.bottom, self.left]
            .into_iter()
            .filter(|r| !r.is_empty())
            .collect()
    }

    /// Serializes non-empty strips to a JSON array.
    pub fn to_json_array(&self) -> JsonValue {
        let strips: Vec<JsonValue> = self
            .non_empty_strips()
            .into_iter()
            .map(|r| r.to_json())
            .collect();
        JsonValue::Array(strips)
    }
}

/// Dashed ruler guide line extending across the viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulerLine {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl RulerLine {
    /// Serializes this ruler line to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("x1", f64::from(self.x1))
            .field("y1", f64::from(self.y1))
            .field("x2", f64::from(self.x2))
            .field("y2", f64::from(self.y2))
            .build()
    }
}

/// Floating dimension & selector tooltip anchored near the highlighted element.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayTooltip {
    /// Selector label (e.g. `div#hero.banner`).
    pub selector_label: String,
    /// Formatted dimensions (e.g. `320 × 180`).
    pub dimensions_label: String,
    /// Clamped top-left X coordinate in viewport CSS pixels.
    pub x: f32,
    /// Clamped top-left Y coordinate in viewport CSS pixels.
    pub y: f32,
    /// Estimated badge width in CSS pixels.
    pub width: f32,
    /// Estimated badge height in CSS pixels.
    pub height: f32,
}

impl OverlayTooltip {
    /// Serializes this tooltip to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("selectorLabel", self.selector_label.as_str())
            .field("dimensionsLabel", self.dimensions_label.as_str())
            .field("x", f64::from(self.x))
            .field("y", f64::from(self.y))
            .field("width", f64::from(self.width))
            .field("height", f64::from(self.height))
            .build()
    }
}

/// Complete paint-ready box-model overlay geometry for a highlighted DOM node.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxModelOverlay {
    pub node_id: NodeId,
    pub cdp_id: u32,
    pub content_rect: OverlayRect,
    pub padding_rect: OverlayRect,
    pub border_rect: OverlayRect,
    pub margin_rect: OverlayRect,
    pub padding_edges: EdgeSizes,
    pub border_edges: EdgeSizes,
    pub margin_edges: EdgeSizes,
    pub padding_ring: OverlayRing,
    pub border_ring: OverlayRing,
    pub margin_ring: OverlayRing,
    pub rulers: Vec<RulerLine>,
    pub tooltip: Option<OverlayTooltip>,
    pub content_color: HighlightRgba,
    pub padding_color: HighlightRgba,
    pub border_color: HighlightRgba,
    pub margin_color: HighlightRgba,
}

impl BoxModelOverlay {
    /// Serializes all paint geometry and colors into a JSON command payload for the compositor.
    pub fn to_paint_commands_json(&self) -> JsonValue {
        let rulers_json: Vec<JsonValue> = self.rulers.iter().map(RulerLine::to_json).collect();
        JsonObjectBuilder::new()
            .field("nodeId", self.cdp_id)
            .field("contentRect", self.content_rect.to_json())
            .field("paddingRect", self.padding_rect.to_json())
            .field("borderRect", self.border_rect.to_json())
            .field("marginRect", self.margin_rect.to_json())
            .field("paddingStrips", self.padding_ring.to_json_array())
            .field("borderStrips", self.border_ring.to_json_array())
            .field("marginStrips", self.margin_ring.to_json_array())
            .field("rulers", JsonValue::Array(rulers_json))
            .opt_field("tooltip", self.tooltip.as_ref().map(OverlayTooltip::to_json))
            .field("contentColor", self.content_color.to_json())
            .field("paddingColor", self.padding_color.to_json())
            .field("borderColor", self.border_color.to_json())
            .field("marginColor", self.margin_color.to_json())
            .build()
    }

    /// Renders an SVG overlay layer of size `(viewport_w × viewport_h)` for visual debugging.
    pub fn to_svg_overlay(&self, viewport_w: f32, viewport_h: f32) -> String {
        let mut svg = String::with_capacity(1024);
        let _ = writeln!(
            svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\">",
            viewport_w, viewport_h, viewport_w, viewport_h
        );

        let emit_rect = |out: &mut String, r: OverlayRect, c: HighlightRgba| {
            if !r.is_empty() {
                let _ = writeln!(
                    out,
                    "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"rgba({},{},{},{:.3})\" />",
                    r.x, r.y, r.width, r.height, c.r, c.g, c.b, c.a
                );
            }
        };

        for r in self.margin_ring.non_empty_strips() {
            emit_rect(&mut svg, r, self.margin_color);
        }
        for r in self.border_ring.non_empty_strips() {
            emit_rect(&mut svg, r, self.border_color);
        }
        for r in self.padding_ring.non_empty_strips() {
            emit_rect(&mut svg, r, self.padding_color);
        }
        emit_rect(&mut svg, self.content_rect, self.content_color);

        for ruler in &self.rulers {
            let _ = writeln!(
                svg,
                "  <line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"rgba(130,130,130,0.65)\" stroke-dasharray=\"4 4\" stroke-width=\"1\" />",
                ruler.x1, ruler.y1, ruler.x2, ruler.y2
            );
        }

        if let Some(ref tip) = self.tooltip {
            let _ = writeln!(
                svg,
                "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" rx=\"3\" fill=\"#1e1e1e\" stroke=\"#3c3c3c\" />",
                tip.x, tip.y, tip.width, tip.height
            );
            let _ = writeln!(
                svg,
                "  <text x=\"{:.2}\" y=\"{:.2}\" fill=\"#e8eaed\" font-family=\"monospace\" font-size=\"11\">{} | {}</text>",
                tip.x + 6.0,
                tip.y + 15.0,
                escape_html(&tip.selector_label),
                escape_html(&tip.dimensions_label)
            );
        }

        svg.push_str("</svg>");
        svg
    }
}

/// Computes paint-ready [`BoxModelOverlay`] geometry for `node_id`.
pub fn compute_box_model_overlay(
    dom: &DomTree,
    layout_root: Option<&LayoutBox>,
    styles: Option<&StyleTree>,
    node_id: NodeId,
    config: &HighlightConfig,
    viewport_w: f32,
    viewport_h: f32,
) -> Option<BoxModelOverlay> {
    dom.get_node(node_id)?;

    let dims = if let Some(lbox) = layout_root.and_then(|r| find_layout_box_for_node(r, node_id)) {
        lbox.dimensions
    } else if let Some(cv) = styles.and_then(|st| st.get_style(node_id)) {
        let mut d = nirvana_layout::Dimensions::default();
        if let nirvana_style::values::Length::Px(w) = cv.width {
            d.content.size.width = w;
        }
        if let nirvana_style::values::Length::Px(h) = cv.height {
            d.content.size.height = h;
        }
        let px = |l: nirvana_style::values::Length| match l {
            nirvana_style::values::Length::Px(v) => v,
            _ => 0.0,
        };
        d.padding = EdgeSizes::new(
            px(cv.padding_top),
            px(cv.padding_right),
            px(cv.padding_bottom),
            px(cv.padding_left),
        );
        d.border = EdgeSizes::new(
            cv.border_top_width,
            cv.border_right_width,
            cv.border_bottom_width,
            cv.border_left_width,
        );
        d.margin = EdgeSizes::new(
            px(cv.margin_top),
            px(cv.margin_right),
            px(cv.margin_bottom),
            px(cv.margin_left),
        );
        d
    } else {
        nirvana_layout::Dimensions::default()
    };

    let c = dims.content;
    let p = dims.padding_box();
    let b = dims.border_box();
    let m = dims.margin_box();

    let content_rect = OverlayRect::new(c.x(), c.y(), c.width(), c.height());
    let padding_rect = OverlayRect::new(p.x(), p.y(), p.width(), p.height());
    let border_rect = OverlayRect::new(b.x(), b.y(), b.width(), b.height());
    let margin_rect = OverlayRect::new(m.x(), m.y(), m.width(), m.height());

    let padding_ring = OverlayRing::from_outer_inner(padding_rect, content_rect);
    let border_ring = OverlayRing::from_outer_inner(border_rect, padding_rect);
    let margin_ring = OverlayRing::from_outer_inner(margin_rect, border_rect);

    let rulers = if config.show_rulers {
        vec![
            RulerLine {
                x1: 0.0,
                y1: border_rect.y,
                x2: viewport_w,
                y2: border_rect.y,
            },
            RulerLine {
                x1: 0.0,
                y1: border_rect.y + border_rect.height,
                x2: viewport_w,
                y2: border_rect.y + border_rect.height,
            },
            RulerLine {
                x1: border_rect.x,
                y1: 0.0,
                x2: border_rect.x,
                y2: viewport_h,
            },
            RulerLine {
                x1: border_rect.x + border_rect.width,
                y1: 0.0,
                x2: border_rect.x + border_rect.width,
                y2: viewport_h,
            },
        ]
    } else {
        Vec::new()
    };

    let tooltip = if config.show_info {
        let selector_label = build_selector_label(dom, node_id);
        let dimensions_label = format!(
            "{:.0} × {:.0}",
            border_rect.width.round(),
            border_rect.height.round()
        );
        let char_count = selector_label.len() + dimensions_label.len() + 3;
        let tip_w = ((char_count as f32) * 7.2 + 16.0).max(110.0);
        let tip_h = 22.0;

        let max_x = (viewport_w - tip_w - 4.0).max(4.0);
        let tip_x = border_rect.x.clamp(4.0, max_x);
        let tip_y = if border_rect.y >= tip_h + 6.0 {
            border_rect.y - tip_h - 4.0
        } else {
            (border_rect.y + border_rect.height + 4.0)
                .min((viewport_h - tip_h - 4.0).max(4.0))
        };

        Some(OverlayTooltip {
            selector_label,
            dimensions_label,
            x: tip_x,
            y: tip_y,
            width: tip_w,
            height: tip_h,
        })
    } else {
        None
    };

    Some(BoxModelOverlay {
        node_id,
        cdp_id: node_id_to_cdp(node_id),
        content_rect,
        padding_rect,
        border_rect,
        margin_rect,
        padding_edges: dims.padding,
        border_edges: dims.border,
        margin_edges: dims.margin,
        padding_ring,
        border_ring,
        margin_ring,
        rulers,
        tooltip,
        content_color: config.content_color,
        padding_color: config.padding_color,
        border_color: config.border_color,
        margin_color: config.margin_color,
    })
}

fn build_selector_label(dom: &DomTree, node_id: NodeId) -> String {
    let Some(node) = dom.get_node(node_id) else {
        return String::new();
    };
    match &node.data {
        NodeData::Document => "#document".to_string(),
        NodeData::Text(_) => "#text".to_string(),
        NodeData::Comment(_) => "#comment".to_string(),
        NodeData::Element(el) => {
            let mut label = el.tag_name.clone();
            if let Some((_, id)) = el.attributes.iter().find(|(k, _)| k == "id")
                && !id.is_empty()
            {
                label.push('#');
                label.push_str(id);
            }
            if let Some((_, cls)) = el.attributes.iter().find(|(k, _)| k == "class") {
                for c in cls.split_whitespace().take(3) {
                    label.push('.');
                    label.push_str(c);
                }
            }
            label
        }
    }
}

// ============================================================================
// Styles Inspector Helper
// ============================================================================

/// A single CSS declaration row shown in the Elements -> Styles side pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StylePropertyRow {
    pub name: String,
    pub value: String,
    pub important: bool,
    pub source_selector: String,
    pub rule_id: String,
}

/// Extracts matched CSS declaration rows for `node_id` from tracked stylesheet rules.
pub fn extract_matched_style_rows(
    rules: &[TrackedCssRule],
    dom: &DomTree,
    node_id: NodeId,
) -> Vec<StylePropertyRow> {
    let mut rows = Vec::new();
    for rule in rules {
        if crate::domains::element_matches_selector_list(dom, node_id, &rule.selector_text) {
            for decl in &rule.declarations {
                rows.push(StylePropertyRow {
                    name: decl.name.clone(),
                    value: decl.value.clone(),
                    important: decl.important,
                    source_selector: rule.selector_text.clone(),
                    rule_id: rule.style_sheet_id.clone(),
                });
            }
        }
    }
    rows
}

// ============================================================================
// Console Filter & Search
// ============================================================================

/// Bitmask-style filter controlling which [`ConsoleLevel`] severities are visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleLevelFilter {
    pub show_log: bool,
    pub show_info: bool,
    pub show_warn: bool,
    pub show_error: bool,
    pub show_debug: bool,
    pub show_trace: bool,
}

impl Default for ConsoleLevelFilter {
    fn default() -> Self {
        Self::all()
    }
}

impl ConsoleLevelFilter {
    /// Enables all console severity levels.
    pub const fn all() -> Self {
        Self {
            show_log: true,
            show_info: true,
            show_warn: true,
            show_error: true,
            show_debug: true,
            show_trace: true,
        }
    }

    /// Shows only errors.
    pub const fn errors_only() -> Self {
        Self {
            show_log: false,
            show_info: false,
            show_warn: false,
            show_error: true,
            show_debug: false,
            show_trace: false,
        }
    }

    /// Shows warnings and errors.
    pub const fn warnings_and_errors() -> Self {
        Self {
            show_log: false,
            show_info: false,
            show_warn: true,
            show_error: true,
            show_debug: false,
            show_trace: false,
        }
    }

    /// Returns `true` if `level` passes this filter.
    pub const fn matches(self, level: ConsoleLevel) -> bool {
        match level {
            ConsoleLevel::Log | ConsoleLevel::Table | ConsoleLevel::Dir => self.show_log,
            ConsoleLevel::Info => self.show_info,
            ConsoleLevel::Warn => self.show_warn,
            ConsoleLevel::Error | ConsoleLevel::Assert => self.show_error,
            ConsoleLevel::Debug => self.show_debug,
            ConsoleLevel::Trace => self.show_trace,
        }
    }
}

/// Complete filter & display state for the Console panel.
#[derive(Debug, Clone, Default)]
pub struct ConsoleFilterState {
    pub levels: ConsoleLevelFilter,
    pub search_text: String,
    pub case_sensitive: bool,
    pub group_identical: bool,
    pub show_timestamps: bool,
}

/// Summary counts of console messages by severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConsoleLevelCounts {
    pub total: usize,
    pub errors: usize,
    pub warnings: usize,
    pub info: usize,
    pub debug: usize,
    pub logs: usize,
}

/// A formatted console row ready for UI rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct FilteredConsoleRow {
    pub id: u64,
    pub level: ConsoleLevel,
    pub badge: &'static str,
    pub text: String,
    pub timestamp_ms: f64,
    pub source_location: Option<String>,
    pub repeat_count: usize,
}

impl FilteredConsoleRow {
    /// Serializes this console row to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("id", self.id)
            .field("level", self.level.as_cdp_str())
            .field("badge", self.badge)
            .field("text", self.text.as_str())
            .field("timestampMs", self.timestamp_ms)
            .opt_field("sourceLocation", self.source_location.as_deref())
            .field("repeatCount", self.repeat_count)
            .build()
    }
}

/// Computes severity counts across all retained messages in `store`.
pub fn console_level_counts(store: &ConsoleStore) -> ConsoleLevelCounts {
    let mut counts = ConsoleLevelCounts::default();
    for msg in store.messages() {
        counts.total += 1;
        match msg.level {
            ConsoleLevel::Error | ConsoleLevel::Assert => counts.errors += 1,
            ConsoleLevel::Warn => counts.warnings += 1,
            ConsoleLevel::Info => counts.info += 1,
            ConsoleLevel::Debug => counts.debug += 1,
            ConsoleLevel::Log | ConsoleLevel::Table | ConsoleLevel::Dir | ConsoleLevel::Trace => {
                counts.logs += 1;
            }
        }
    }
    counts
}

/// Filters, searches, and optionally groups consecutive identical messages in `store`.
pub fn filter_console_messages(
    store: &ConsoleStore,
    filter: &ConsoleFilterState,
) -> Vec<FilteredConsoleRow> {
    let needle = if filter.case_sensitive {
        filter.search_text.clone()
    } else {
        filter.search_text.to_ascii_lowercase()
    };

    let mut rows: Vec<FilteredConsoleRow> = Vec::new();
    for msg in store.messages() {
        if !filter.levels.matches(msg.level) {
            continue;
        }
        let source_location = msg.url.as_ref().map(|u| match msg.line_number {
            Some(ln) => format!("{u}:{ln}"),
            None => u.clone(),
        });

        if !needle.is_empty() {
            let text_match = if filter.case_sensitive {
                msg.text.contains(&needle)
            } else {
                msg.text.to_ascii_lowercase().contains(&needle)
            };
            let src_match = source_location.as_ref().is_some_and(|s| {
                if filter.case_sensitive {
                    s.contains(&needle)
                } else {
                    s.to_ascii_lowercase().contains(&needle)
                }
            });
            if !text_match && !src_match {
                continue;
            }
        }

        if filter.group_identical
            && let Some(prev) = rows.last_mut()
            && prev.level == msg.level
            && prev.text == msg.text
            && prev.source_location == source_location
        {
            prev.repeat_count += 1;
            continue;
        }

        rows.push(FilteredConsoleRow {
            id: msg.id,
            level: msg.level,
            badge: console_level_badge(msg.level),
            text: msg.text.clone(),
            timestamp_ms: msg.timestamp_ms,
            source_location,
            repeat_count: 1,
        });
    }

    rows
}

const fn console_level_badge(level: ConsoleLevel) -> &'static str {
    match level {
        ConsoleLevel::Error | ConsoleLevel::Assert => "ERR",
        ConsoleLevel::Warn => "WARN",
        ConsoleLevel::Info => "INFO",
        ConsoleLevel::Debug => "DBG",
        ConsoleLevel::Trace => "TRC",
        ConsoleLevel::Table => "TBL",
        ConsoleLevel::Dir => "DIR",
        ConsoleLevel::Log => "LOG",
    }
}

// ============================================================================
// Network Waterfall Row Formatter
// ============================================================================

/// Resource-type filter pill in the Network panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NetworkResourceFilter {
    #[default]
    All,
    Document,
    Script,
    Stylesheet,
    Image,
    XhrFetch,
    Font,
    Media,
    Other,
}

impl NetworkResourceFilter {
    /// Returns `true` if the given CDP `resourceType` matches this filter.
    pub fn matches(self, resource_type: &str) -> bool {
        let rt = resource_type.trim().to_ascii_lowercase();
        match self {
            Self::All => true,
            Self::Document => rt == "document",
            Self::Script => rt == "script",
            Self::Stylesheet => rt == "stylesheet" || rt == "css",
            Self::Image => rt == "image" || rt == "img",
            Self::XhrFetch => rt == "xhr" || rt == "fetch",
            Self::Font => rt == "font",
            Self::Media => rt == "media" || rt == "audio" || rt == "video",
            Self::Other => !matches!(
                rt.as_str(),
                "document"
                    | "script"
                    | "stylesheet"
                    | "css"
                    | "image"
                    | "img"
                    | "xhr"
                    | "fetch"
                    | "font"
                    | "media"
                    | "audio"
                    | "video"
            ),
        }
    }
}

/// Sort column for the Network table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkSortColumn {
    #[default]
    Waterfall,
    Name,
    Status,
    Type,
    Size,
    Time,
}

/// Filter & sort state for the Network panel.
#[derive(Debug, Clone, Default)]
pub struct NetworkFilterState {
    pub resource_filter: NetworkResourceFilter,
    pub search_text: String,
    pub only_errors: bool,
    pub hide_data_urls: bool,
    pub sort_by: NetworkSortColumn,
    pub sort_asc: bool,
}

/// Normalized `[0.0..=100.0]` percentage segments for a single request's waterfall bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterfallBar {
    pub start_pct: f64,
    pub blocked_pct: f64,
    pub dns_pct: f64,
    pub connect_pct: f64,
    pub ssl_pct: f64,
    pub send_pct: f64,
    pub wait_pct: f64,
    pub receive_pct: f64,
    pub total_ms: f64,
}

impl WaterfallBar {
    /// Serializes this waterfall bar to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("startPct", self.start_pct)
            .field("blockedPct", self.blocked_pct)
            .field("dnsPct", self.dns_pct)
            .field("connectPct", self.connect_pct)
            .field("sslPct", self.ssl_pct)
            .field("sendPct", self.send_pct)
            .field("waitPct", self.wait_pct)
            .field("receivePct", self.receive_pct)
            .field("totalMs", self.total_ms)
            .build()
    }
}

/// A formatted row in the Network Inspector table.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkWaterfallRow {
    pub request_id: String,
    pub name: String,
    pub domain: String,
    pub url: String,
    pub method: String,
    pub status_code: Option<u16>,
    pub status_text: String,
    pub status_category: &'static str,
    pub resource_type: String,
    pub mime_type: String,
    pub encoded_bytes: usize,
    pub decoded_bytes: usize,
    pub size_formatted: String,
    pub time_formatted: String,
    pub from_cache: bool,
    pub waterfall: WaterfallBar,
}

impl NetworkWaterfallRow {
    /// Serializes this network row to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("requestId", self.request_id.as_str())
            .field("name", self.name.as_str())
            .field("domain", self.domain.as_str())
            .field("url", self.url.as_str())
            .field("method", self.method.as_str())
            .opt_field("statusCode", self.status_code.map(u32::from))
            .field("statusText", self.status_text.as_str())
            .field("statusCategory", self.status_category)
            .field("resourceType", self.resource_type.as_str())
            .field("mimeType", self.mime_type.as_str())
            .field("encodedBytes", self.encoded_bytes)
            .field("decodedBytes", self.decoded_bytes)
            .field("sizeFormatted", self.size_formatted.as_str())
            .field("timeFormatted", self.time_formatted.as_str())
            .field("fromCache", self.from_cache)
            .field("waterfall", self.waterfall.to_json())
            .build()
    }
}

/// Aggregate footer statistics for the Network panel.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NetworkWaterfallSummary {
    pub total_requests: usize,
    pub failed_requests: usize,
    pub total_encoded_bytes: usize,
    pub total_decoded_bytes: usize,
    pub total_span_ms: f64,
    pub min_start_ms: f64,
    pub max_end_ms: f64,
}

impl NetworkWaterfallSummary {
    /// Serializes this summary to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("totalRequests", self.total_requests)
            .field("failedRequests", self.failed_requests)
            .field("totalEncodedBytes", self.total_encoded_bytes)
            .field("totalDecodedBytes", self.total_decoded_bytes)
            .field("totalSpanMs", self.total_span_ms)
            .field("minStartMs", self.min_start_ms)
            .field("maxEndMs", self.max_end_ms)
            .build()
    }
}

/// Formats filtered & sorted [`NetworkWaterfallRow`]s and summary statistics from `store`.
pub fn format_network_waterfall(
    store: &NetworkStore,
    filter: &NetworkFilterState,
) -> (Vec<NetworkWaterfallRow>, NetworkWaterfallSummary) {
    let needle = filter.search_text.trim().to_ascii_lowercase();
    let filtered: Vec<&NetworkEntry> = store
        .entries()
        .iter()
        .filter(|e| {
            if !filter.resource_filter.matches(&e.resource_type) {
                return false;
            }
            if filter.hide_data_urls && e.url.starts_with("data:") {
                return false;
            }
            if filter.only_errors {
                let is_err = e.status == NetworkEntryStatus::Failed
                    || e.status_code.is_some_and(|c| c >= 400);
                if !is_err {
                    return false;
                }
            }
            if !needle.is_empty() {
                let url_match = e.url.to_ascii_lowercase().contains(&needle);
                let method_match = e.method.to_ascii_lowercase().contains(&needle);
                let mime_match = e.mime_type.to_ascii_lowercase().contains(&needle);
                if !url_match && !method_match && !mime_match {
                    return false;
                }
            }
            true
        })
        .collect();

    if filtered.is_empty() {
        return (Vec::new(), NetworkWaterfallSummary::default());
    }

    let min_start_ms = filtered
        .iter()
        .map(|e| e.started_timestamp_ms)
        .fold(f64::INFINITY, f64::min);
    let max_end_ms = filtered
        .iter()
        .map(|e| e.started_timestamp_ms + e.timing.total_ms())
        .fold(f64::NEG_INFINITY, f64::max);
    let total_span_ms = (max_end_ms - min_start_ms).max(1.0);

    let mut summary = NetworkWaterfallSummary {
        total_requests: filtered.len(),
        failed_requests: 0,
        total_encoded_bytes: 0,
        total_decoded_bytes: 0,
        total_span_ms,
        min_start_ms,
        max_end_ms,
    };

    let mut rows = Vec::with_capacity(filtered.len());
    for entry in filtered {
        let total_ms = entry.timing.total_ms();
        let start_pct = ((entry.started_timestamp_ms - min_start_ms) / total_span_ms * 100.0)
            .clamp(0.0, 100.0);
        let pct = |ms: f64| -> f64 {
            if ms > 0.0 {
                (ms / total_span_ms * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        };

        let is_failed = entry.status == NetworkEntryStatus::Failed
            || entry.status_code.is_some_and(|c| c >= 400);
        if is_failed {
            summary.failed_requests += 1;
        }
        summary.total_encoded_bytes += entry.encoded_data_length;
        summary.total_decoded_bytes += entry.decoded_body_size;

        let (name, domain) = extract_url_name_and_domain(&entry.url);
        let status_category = match entry.status {
            NetworkEntryStatus::Failed => "failed",
            NetworkEntryStatus::Pending | NetworkEntryStatus::Receiving => "pending",
            NetworkEntryStatus::Finished => match entry.status_code.unwrap_or(0) {
                200..=299 => "2xx",
                300..=399 => "3xx",
                400..=499 => "4xx",
                500..=599 => "5xx",
                _ => "other",
            },
        };

        let size_formatted = if entry.from_cache {
            "(disk cache)".to_string()
        } else {
            format_byte_size(entry.encoded_data_length)
        };

        let time_formatted = match entry.status {
            NetworkEntryStatus::Pending | NetworkEntryStatus::Receiving => "Pending".to_string(),
            NetworkEntryStatus::Failed => entry
                .error_text
                .clone()
                .unwrap_or_else(|| "Failed".to_string()),
            NetworkEntryStatus::Finished => format_duration_ms(total_ms),
        };

        rows.push(NetworkWaterfallRow {
            request_id: entry.request_id.clone(),
            name,
            domain,
            url: entry.url.clone(),
            method: entry.method.clone(),
            status_code: entry.status_code,
            status_text: entry.status_text.clone(),
            status_category,
            resource_type: entry.resource_type.clone(),
            mime_type: entry.mime_type.clone(),
            encoded_bytes: entry.encoded_data_length,
            decoded_bytes: entry.decoded_body_size,
            size_formatted,
            time_formatted,
            from_cache: entry.from_cache,
            waterfall: WaterfallBar {
                start_pct,
                blocked_pct: pct(entry.timing.blocked_ms),
                dns_pct: pct(entry.timing.dns_ms),
                connect_pct: pct(entry.timing.connect_ms),
                ssl_pct: pct(entry.timing.ssl_ms),
                send_pct: pct(entry.timing.send_ms),
                wait_pct: pct(entry.timing.wait_ms),
                receive_pct: pct(entry.timing.receive_ms),
                total_ms,
            },
        });
    }

    rows.sort_by(|a, b| {
        let ord = match filter.sort_by {
            NetworkSortColumn::Waterfall => a
                .waterfall
                .start_pct
                .partial_cmp(&b.waterfall.start_pct)
                .unwrap_or(std::cmp::Ordering::Equal),
            NetworkSortColumn::Name => a.name.cmp(&b.name),
            NetworkSortColumn::Status => a.status_code.cmp(&b.status_code),
            NetworkSortColumn::Type => a.resource_type.cmp(&b.resource_type),
            NetworkSortColumn::Size => a.encoded_bytes.cmp(&b.encoded_bytes),
            NetworkSortColumn::Time => a
                .waterfall
                .total_ms
                .partial_cmp(&b.waterfall.total_ms)
                .unwrap_or(std::cmp::Ordering::Equal),
        };
        if filter.sort_asc || matches!(filter.sort_by, NetworkSortColumn::Waterfall) {
            ord
        } else {
            ord.reverse()
        }
    });

    (rows, summary)
}

/// Formats a byte count into a human-readable string (`B`, `KB`, `MB`).
pub fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", (bytes as f64) / 1024.0)
    } else {
        format!("{:.2} MB", (bytes as f64) / (1024.0 * 1024.0))
    }
}

/// Formats a millisecond duration into `ms` or `s`.
pub fn format_duration_ms(ms: f64) -> String {
    if ms < 1.0 {
        format!("{ms:.2} ms")
    } else if ms < 1000.0 {
        format!("{:.0} ms", ms.round())
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}

/// Extracts `(resource_name, domain)` from a URL for the Network Name column.
pub fn extract_url_name_and_domain(url: &str) -> (String, String) {
    if url.starts_with("data:") {
        let preview = truncate_preview(url, 32);
        return (preview, "data:".to_string());
    }
    let without_scheme = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest);
    let (host_port, path_and_query) = without_scheme
        .split_once('/')
        .map_or((without_scheme, ""), |(h, p)| (h, p));
    let domain = host_port.split(':').next().unwrap_or(host_port).to_string();
    let path_only = path_and_query.split('?').next().unwrap_or(path_and_query);
    let last_seg = path_only
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let name = if last_seg.is_empty() {
        if domain.is_empty() {
            "/".to_string()
        } else {
            domain.clone()
        }
    } else {
        last_seg.to_string()
    };
    (name, domain)
}

// ============================================================================
// Performance Panel Snapshot
// ============================================================================

/// Summary of Performance & Profiler telemetry for the Inspector UI.
#[derive(Debug, Clone, PartialEq)]
pub struct PerformancePanelSnapshot {
    pub fps: f64,
    pub p50_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub jank_frames: u64,
    pub total_frames: u64,
    pub dom_nodes: usize,
    pub layout_count: u64,
    pub recalc_style_count: u64,
    pub js_heap_used_bytes: u64,
    pub js_heap_total_bytes: u64,
}

impl PerformancePanelSnapshot {
    /// Serializes this performance snapshot to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("fps", self.fps)
            .field("p50FrameMs", self.p50_frame_ms)
            .field("p95FrameMs", self.p95_frame_ms)
            .field("p99FrameMs", self.p99_frame_ms)
            .field("jankFrames", self.jank_frames)
            .field("totalFrames", self.total_frames)
            .field("domNodes", self.dom_nodes)
            .field("layoutCount", self.layout_count)
            .field("recalcStyleCount", self.recalc_style_count)
            .field("jsHeapUsedBytes", self.js_heap_used_bytes)
            .field("jsHeapTotalBytes", self.js_heap_total_bytes)
            .build()
    }
}

// ============================================================================
// Unified InspectorViewModel
// ============================================================================

/// Complete ViewModel driving both the native Android/Desktop Inspector panel
/// and the self-contained HTML/CSS DevTools frontend.
#[derive(Debug, Clone)]
pub struct InspectorViewModel {
    pub active_tab: InspectorTab,
    pub theme: InspectorTheme,
    pub dom_tree: DomTreeFlattener,
    pub console_filter: ConsoleFilterState,
    pub network_filter: NetworkFilterState,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub device_pixel_ratio: f32,
    pub mobile_drawer_open: bool,
    pub split_ratio: f32,
}

impl Default for InspectorViewModel {
    fn default() -> Self {
        Self::new(1280.0, 800.0)
    }
}

impl InspectorViewModel {
    /// Creates a new [`InspectorViewModel`] for the given viewport dimensions.
    pub fn new(viewport_width: f32, viewport_height: f32) -> Self {
        Self {
            active_tab: InspectorTab::Elements,
            theme: InspectorTheme::Dark,
            dom_tree: DomTreeFlattener::new(),
            console_filter: ConsoleFilterState::default(),
            network_filter: NetworkFilterState::default(),
            viewport_width: viewport_width.max(1.0),
            viewport_height: viewport_height.max(1.0),
            device_pixel_ratio: 1.0,
            mobile_drawer_open: false,
            split_ratio: 0.62,
        }
    }

    /// Updates the inspected page viewport size (used for overlay clamping & rulers).
    pub fn set_viewport(&mut self, width: f32, height: f32, dpr: f32) {
        self.viewport_width = width.max(1.0);
        self.viewport_height = height.max(1.0);
        self.device_pixel_ratio = dpr.max(0.5);
    }

    /// Switches the active inspector tab.
    pub fn set_tab(&mut self, tab: InspectorTab) {
        self.active_tab = tab;
    }

    /// Returns flattened visible DOM rows.
    pub fn snapshot_dom(&self, dom: &DomTree) -> Vec<FlattenedDomNode> {
        self.dom_tree.flatten(dom)
    }

    /// Computes the active [`BoxModelOverlay`] from `session.active_highlight()` or the hovered/selected node.
    pub fn compute_active_overlay(
        &self,
        session: &DevToolsSession,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
        styles: Option<&StyleTree>,
    ) -> Option<BoxModelOverlay> {
        if let Some(active) = session.active_highlight() {
            return compute_box_model_overlay(
                dom,
                layout_root,
                styles,
                active.node_id,
                &active.config,
                self.viewport_width,
                self.viewport_height,
            );
        }
        let target = self
            .dom_tree
            .hovered_node()
            .or_else(|| self.dom_tree.selected_node())?;
        compute_box_model_overlay(
            dom,
            layout_root,
            styles,
            target,
            &HighlightConfig::default(),
            self.viewport_width,
            self.viewport_height,
        )
    }

    /// Returns filtered console rows from `session.console()`.
    pub fn snapshot_console(&self, session: &DevToolsSession) -> Vec<FilteredConsoleRow> {
        filter_console_messages(session.console(), &self.console_filter)
    }

    /// Returns formatted network waterfall rows and summary from `session.network()`.
    pub fn snapshot_network(
        &self,
        session: &DevToolsSession,
    ) -> (Vec<NetworkWaterfallRow>, NetworkWaterfallSummary) {
        format_network_waterfall(session.network(), &self.network_filter)
    }

    /// Returns a performance metrics snapshot from `session.performance()`.
    pub fn snapshot_performance(
        &self,
        session: &DevToolsSession,
        dom: &DomTree,
    ) -> PerformancePanelSnapshot {
        let perf = session.performance();
        let hist = &perf.frame_histogram;
        PerformancePanelSnapshot {
            fps: hist.estimated_fps(),
            p50_frame_ms: hist.percentile(50.0),
            p95_frame_ms: hist.percentile(95.0),
            p99_frame_ms: hist.percentile(99.0),
            jank_frames: hist.jank_frames() as u64,
            total_frames: hist.total_frames(),
            dom_nodes: dom.node_count(),
            layout_count: perf.layout_count,
            recalc_style_count: perf.recalc_style_count,
            js_heap_used_bytes: perf.heap.js_heap_used_bytes,
            js_heap_total_bytes: perf.heap.js_heap_total_bytes,
        }
    }

    /// Serializes a complete UI snapshot into JSON for Android/Desktop native bridges or web UI.
    pub fn to_json_snapshot(
        &self,
        session: &DevToolsSession,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
        styles: Option<&StyleTree>,
    ) -> JsonValue {
        let dom_rows: Vec<JsonValue> = self
            .snapshot_dom(dom)
            .into_iter()
            .map(|r| r.to_json())
            .collect();
        let console_rows: Vec<JsonValue> = self
            .snapshot_console(session)
            .into_iter()
            .map(|r| r.to_json())
            .collect();
        let (net_rows, net_summary) = self.snapshot_network(session);
        let net_rows_json: Vec<JsonValue> = net_rows.into_iter().map(|r| r.to_json()).collect();
        let overlay_json = self
            .compute_active_overlay(session, dom, layout_root, styles)
            .map(|o| o.to_paint_commands_json());
        let perf_json = self.snapshot_performance(session, dom).to_json();

        let matched_styles_json: Vec<JsonValue> = self
            .dom_tree
            .selected_node()
            .map(|id| {
                extract_matched_style_rows(session.tracked_css_rules(), dom, id)
                    .into_iter()
                    .map(|row| {
                        JsonObjectBuilder::new()
                            .field("name", row.name.as_str())
                            .field("value", row.value.as_str())
                            .field("important", row.important)
                            .field("selector", row.source_selector.as_str())
                            .field("ruleId", row.rule_id.as_str())
                            .build()
                    })
                    .collect()
            })
            .unwrap_or_default();

        JsonObjectBuilder::new()
            .field("activeTab", self.active_tab.id())
            .field("theme", self.theme.as_str())
            .field("dom", JsonValue::Array(dom_rows))
            .field("matchedStyles", JsonValue::Array(matched_styles_json))
            .opt_field("overlay", overlay_json)
            .field("console", JsonValue::Array(console_rows))
            .field("network", JsonValue::Array(net_rows_json))
            .field("networkSummary", net_summary.to_json())
            .field("performance", perf_json)
            .build()
    }
}

// ============================================================================
// Self-Contained HTML / CSS / Vanilla-JS Inspector Frontend Generator
// ============================================================================

/// Options controlling the generated self-contained `/inspector.html` frontend.
#[derive(Debug, Clone)]
pub struct InspectorHtmlOptions {
    /// WebSocket endpoint URL (e.g. `"ws://127.0.0.1:9222/devtools/page/nirvana-main-page"`).
    pub ws_url: String,
    /// Document `<title>` shown in the inspector tab.
    pub title: String,
    /// Initial color theme.
    pub theme: InspectorTheme,
    /// Initial active tab.
    pub initial_tab: InspectorTab,
    /// When `true`, embeds the current [`InspectorViewModel`] snapshot JSON directly in the HTML.
    pub include_snapshot_data: bool,
}

impl Default for InspectorHtmlOptions {
    fn default() -> Self {
        Self {
            ws_url: "ws://127.0.0.1:9222/devtools/page/nirvana-main-page".to_string(),
            title: "Nirvana DevTools".to_string(),
            theme: InspectorTheme::Dark,
            initial_tab: InspectorTab::Elements,
            include_snapshot_data: true,
        }
    }
}

/// Generates a complete, self-contained HTML5/CSS3/JS DevTools Inspector frontend
/// with responsive Android mobile & Desktop split-pane layouts, zero external assets.
pub fn generate_inspector_html(
    view_model: &InspectorViewModel,
    session: Option<&DevToolsSession>,
    dom: Option<&DomTree>,
    layout_root: Option<&LayoutBox>,
    styles: Option<&StyleTree>,
    options: &InspectorHtmlOptions,
) -> String {
    let snapshot_json = if options.include_snapshot_data
        && let (Some(sess), Some(d)) = (session, dom)
    {
        view_model
            .to_json_snapshot(sess, d, layout_root, styles)
            .to_json_string()
    } else {
        "{}".to_string()
    };

    let escaped_title = escape_html(&options.title);
    let escaped_ws = escape_html(&options.ws_url);
    let theme_attr = options.theme.as_str();
    let initial_tab_id = options.initial_tab.id();

    let mut tab_buttons = String::new();
    for tab in InspectorTab::all() {
        let active_cls = if tab == options.initial_tab {
            " active"
        } else {
            ""
        };
        let _ = writeln!(
            tab_buttons,
            "      <button class=\"tab-btn{active_cls}\" data-tab=\"{}\" role=\"tab\">{}</button>",
            tab.id(),
            tab.label()
        );
    }

    let safe_snapshot_script = snapshot_json.replace("</script>", "<\\/script>");

    format!(
        r#"<!DOCTYPE html>
<html lang="en" data-theme="{theme_attr}">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0" />
  <title>{escaped_title}</title>
  <style>
    :root {{
      --bg: #1e1f22;
      --bg-elev: #26282e;
      --bg-hover: #2f3239;
      --border: #393b40;
      --fg: #dfe1e5;
      --fg-muted: #8c919b;
      --accent: #569cd6;
      --tag: #569cd6;
      --attr-name: #9cdcfe;
      --attr-val: #ce9178;
      --err: #f48771;
      --warn: #cca700;
      --ok: #89d185;
      --margin-box: rgba(246, 178, 107, 0.45);
      --border-box: rgba(255, 229, 153, 0.45);
      --padding-box: rgba(147, 196, 125, 0.45);
      --content-box: rgba(111, 168, 220, 0.55);
      --font-mono: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
      --font-sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    }}
    html[data-theme="light"] {{
      --bg: #ffffff;
      --bg-elev: #f3f4f6;
      --bg-hover: #e5e7eb;
      --border: #d1d5db;
      --fg: #1f2937;
      --fg-muted: #6b7280;
      --accent: #2563eb;
      --tag: #881280;
      --attr-name: #994500;
      --attr-val: #1a1aa6;
      --err: #dc2626;
      --warn: #d97706;
      --ok: #16a34a;
    }}
    html[data-theme="high-contrast"] {{
      --bg: #000000;
      --bg-elev: #111111;
      --bg-hover: #222222;
      --border: #ffffff;
      --fg: #ffffff;
      --fg-muted: #d4d4d4;
      --accent: #00ffff;
      --tag: #00ffff;
      --attr-name: #ffff00;
      --attr-val: #00ff00;
      --err: #ff5555;
      --warn: #ffff00;
      --ok: #00ff00;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: var(--font-sans);
      font-size: 13px;
      height: 100vh;
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }}
    header.toolbar {{
      display: flex;
      align-items: center;
      gap: 6px;
      padding: 0 10px;
      height: 36px;
      background: var(--bg-elev);
      border-bottom: 1px solid var(--border);
      overflow-x: auto;
      flex-shrink: 0;
    }}
    .brand {{ font-weight: 700; color: var(--accent); margin-right: 8px; white-space: nowrap; }}
    .tab-btn {{
      background: transparent;
      border: none;
      color: var(--fg-muted);
      padding: 8px 10px;
      cursor: pointer;
      font-size: 12px;
      border-bottom: 2px solid transparent;
      white-space: nowrap;
    }}
    .tab-btn.active {{ color: var(--fg); border-bottom-color: var(--accent); font-weight: 600; }}
    .ws-pill {{
      margin-left: auto;
      font-size: 11px;
      padding: 2px 8px;
      border-radius: 999px;
      border: 1px solid var(--border);
      color: var(--fg-muted);
      white-space: nowrap;
    }}
    .ws-pill.connected {{ color: var(--ok); border-color: var(--ok); }}
    main.workspace {{ flex: 1; display: flex; overflow: hidden; }}
    section.panel {{ display: none; width: 100%; height: 100%; overflow: hidden; }}
    section.panel.active {{ display: flex; flex-direction: column; }}
    .split-pane {{ display: flex; flex: 1; overflow: hidden; }}
    .pane-left {{ flex: 1 1 60%; overflow: auto; padding: 8px; font-family: var(--font-mono); font-size: 12px; }}
    .pane-right {{ flex: 1 1 40%; border-left: 1px solid var(--border); overflow: auto; padding: 10px; }}
    @media (max-width: 768px) {{
      .split-pane {{ flex-direction: column; }}
      .pane-right {{ border-left: none; border-top: 1px solid var(--border); max-height: 45%; }}
    }}
    .dom-row {{
      display: flex;
      align-items: center;
      gap: 4px;
      padding: 2px 6px;
      border-radius: 3px;
      cursor: pointer;
      white-space: nowrap;
    }}
    .dom-row:hover {{ background: var(--bg-hover); }}
    .dom-row.selected {{ background: rgba(86, 156, 214, 0.22); }}
    .dom-tag {{ color: var(--tag); }}
    .dom-attr-k {{ color: var(--attr-name); }}
    .dom-attr-v {{ color: var(--attr-val); }}
    .box-model-diagram {{
      margin: 10px auto;
      max-width: 280px;
      font-family: var(--font-mono);
      font-size: 11px;
      text-align: center;
    }}
    .bm-layer {{ padding: 10px; border: 1px dashed rgba(255,255,255,0.25); position: relative; }}
    .bm-margin {{ background: var(--margin-box); }}
    .bm-border {{ background: var(--border-box); }}
    .bm-padding {{ background: var(--padding-box); }}
    .bm-content {{ background: var(--content-box); padding: 10px; font-weight: 600; }}
    .filter-bar {{
      display: flex;
      align-items: center;
      gap: 8px;
      padding: 6px 10px;
      background: var(--bg-elev);
      border-bottom: 1px solid var(--border);
    }}
    .filter-input {{
      flex: 1;
      background: var(--bg);
      border: 1px solid var(--border);
      color: var(--fg);
      padding: 4px 8px;
      border-radius: 4px;
      font-size: 12px;
    }}
    .scroll-body {{ flex: 1; overflow: auto; padding: 6px 10px; font-family: var(--font-mono); font-size: 12px; }}
    .console-row {{ padding: 4px 6px; border-bottom: 1px solid var(--border); display: flex; gap: 8px; }}
    .console-row.error {{ color: var(--err); }}
    .console-row.warning {{ color: var(--warn); }}
    table.net-table {{ width: 100%; border-collapse: collapse; font-size: 12px; }}
    table.net-table th, table.net-table td {{
      text-align: left;
      padding: 5px 8px;
      border-bottom: 1px solid var(--border);
      white-space: nowrap;
    }}
    .wf-track {{ width: 120px; height: 10px; background: var(--bg-elev); position: relative; border-radius: 2px; }}
    .wf-fill {{ height: 100%; background: var(--accent); position: absolute; border-radius: 2px; }}
    .perf-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(160px, 1fr)); gap: 10px; padding: 12px; }}
    .perf-card {{ background: var(--bg-elev); border: 1px solid var(--border); border-radius: 6px; padding: 10px; }}
    .perf-label {{ color: var(--fg-muted); font-size: 11px; }}
    .perf-val {{ font-size: 20px; font-weight: 700; margin-top: 4px; font-family: var(--font-mono); }}
  </style>
</head>
<body>
  <header class="toolbar" role="tablist">
    <span class="brand">Nirvana DevTools</span>
{tab_buttons}    <span id="ws-status" class="ws-pill" data-ws="{escaped_ws}">Connecting...</span>
  </header>
  <main class="workspace">
    <section id="panel-elements" class="panel" data-panel="elements">
      <div class="split-pane">
        <div id="dom-tree-container" class="pane-left"></div>
        <aside class="pane-right">
          <h3>Box Model</h3>
          <div class="box-model-diagram">
            <div class="bm-layer bm-margin">margin
              <div class="bm-layer bm-border">border
                <div class="bm-layer bm-padding">padding
                  <div class="bm-content" id="bm-content-size">0 × 0</div>
                </div>
              </div>
            </div>
          </div>
          <h3>Matched Styles</h3>
          <div id="styles-container"></div>
        </aside>
      </div>
    </section>
    <section id="panel-console" class="panel" data-panel="console">
      <div class="filter-bar">
        <input id="console-filter" class="filter-input" type="search" placeholder="Filter console output..." />
      </div>
      <div id="console-list" class="scroll-body"></div>
      <div class="filter-bar">
        <input id="console-repl" class="filter-input" type="text" placeholder="Evaluate JavaScript (Runtime.evaluate)..." />
      </div>
    </section>
    <section id="panel-network" class="panel" data-panel="network">
      <div class="filter-bar">
        <input id="network-filter" class="filter-input" type="search" placeholder="Filter network URLs..." />
        <span id="network-summary"></span>
      </div>
      <div class="scroll-body">
        <table class="net-table">
          <thead><tr><th>Name</th><th>Status</th><th>Type</th><th>Size</th><th>Time</th><th>Waterfall</th></tr></thead>
          <tbody id="network-tbody"></tbody>
        </table>
      </div>
    </section>
    <section id="panel-performance" class="panel" data-panel="performance">
      <div id="perf-grid" class="perf-grid"></div>
    </section>
    <section id="panel-sources" class="panel" data-panel="sources">
      <div class="scroll-body" id="sources-view">Connected target: {escaped_ws}</div>
    </section>
  </main>
  <script id="nirvana-initial-snapshot" type="application/json">{safe_snapshot_script}</script>
  <script>
    (function() {{
      const initialTab = "{initial_tab_id}";
      const wsStatus = document.getElementById("ws-status");
      const wsUrl = wsStatus.getAttribute("data-ws");
      let rpcId = 1;

      function activateTab(id) {{
        document.querySelectorAll(".tab-btn").forEach(b => b.classList.toggle("active", b.dataset.tab === id));
        document.querySelectorAll(".panel").forEach(p => p.classList.toggle("active", p.dataset.panel === id));
      }}
      document.querySelectorAll(".tab-btn").forEach(btn => {{
        btn.addEventListener("click", () => activateTab(btn.dataset.tab));
      }});
      activateTab(initialTab);

      let snapshot = {{}};
      try {{
        snapshot = JSON.parse(document.getElementById("nirvana-initial-snapshot").textContent || "{{}}");
      }} catch (_) {{}}

      function renderSnapshot(data) {{
        const domEl = document.getElementById("dom-tree-container");
        if (Array.isArray(data.dom)) {{
          domEl.innerHTML = data.dom.map(n => {{
            const pad = n.depth * 14;
            const attrs = (n.attributes || []).map(a => ` <span class="dom-attr-k">${{a.name}}</span>="<span class="dom-attr-v">${{a.value}}</span>"`).join("");
            const label = n.nodeType === 1 ? `&lt;<span class="dom-tag">${{n.tagName}}</span>${{attrs}}&gt;` : `${{n.tagName}} ${{n.textPreview || ""}}`;
            return `<div class="dom-row${{n.selected ? " selected" : ""}}" style="padding-left:${{pad}}px">${{label}}</div>`;
          }}).join("");
        }}
        const conEl = document.getElementById("console-list");
        if (Array.isArray(data.console)) {{
          conEl.innerHTML = data.console.map(c => `<div class="console-row ${{c.level}}"><span>[${{c.badge}}]</span><span>${{c.text}}</span></div>`).join("");
        }}
        const netBody = document.getElementById("network-tbody");
        if (Array.isArray(data.network)) {{
          netBody.innerHTML = data.network.map(r => {{
            const wf = r.waterfall || {{ startPct: 0, totalMs: 0 }};
            return `<tr><td>${{r.name}}</td><td>${{r.statusCode || "-"}}</td><td>${{r.resourceType}}</td><td>${{r.sizeFormatted}}</td><td>${{r.timeFormatted}}</td><td><div class="wf-track"><div class="wf-fill" style="left:${{wf.startPct}}%;width:12%"></div></div></td></tr>`;
          }}).join("");
        }}
        const perfEl = document.getElementById("perf-grid");
        if (data.performance) {{
          const p = data.performance;
          const cards = [["FPS", p.fps.toFixed(1)], ["P95 Frame", p.p95FrameMs.toFixed(2) + " ms"], ["DOM Nodes", p.domNodes], ["Layouts", p.layoutCount]];
          perfEl.innerHTML = cards.map(([k, v]) => `<div class="perf-card"><div class="perf-label">${{k}}</div><div class="perf-val">${{v}}</div></div>`).join("");
        }}
      }}
      renderSnapshot(snapshot);

      try {{
        const ws = new WebSocket(wsUrl);
        ws.onopen = () => {{
          wsStatus.textContent = "Connected";
          wsStatus.classList.add("connected");
          ws.send(JSON.stringify({{ id: rpcId++, method: "DOM.enable", params: {{}} }}));
          ws.send(JSON.stringify({{ id: rpcId++, method: "Runtime.enable", params: {{}} }}));
          ws.send(JSON.stringify({{ id: rpcId++, method: "Network.enable", params: {{}} }}));
        }};
        ws.onclose = () => {{ wsStatus.textContent = "Disconnected"; wsStatus.classList.remove("connected"); }};
        const repl = document.getElementById("console-repl");
        repl.addEventListener("keydown", (e) => {{
          if (e.key === "Enter" && repl.value.trim()) {{
            ws.send(JSON.stringify({{ id: rpcId++, method: "Runtime.evaluate", params: {{ expression: repl.value }} }}));
            repl.value = "";
          }}
        }});
      }} catch (_) {{}}
    }})();
  </script>
</body>
</html>"#,
    )
}

/// Escapes `&`, `<`, `>`, `"`, and `'` for safe HTML text and attribute interpolation.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_ring_strips_non_overlapping() {
        let outer = OverlayRect::new(0.0, 0.0, 100.0, 80.0);
        let inner = OverlayRect::new(10.0, 20.0, 70.0, 40.0);
        let ring = OverlayRing::from_outer_inner(outer, inner);
        assert_eq!(ring.top, OverlayRect::new(0.0, 0.0, 100.0, 20.0));
        assert_eq!(ring.bottom, OverlayRect::new(0.0, 60.0, 100.0, 20.0));
        assert_eq!(ring.left, OverlayRect::new(0.0, 20.0, 10.0, 40.0));
        assert_eq!(ring.right, OverlayRect::new(80.0, 20.0, 20.0, 40.0));
    }
}
