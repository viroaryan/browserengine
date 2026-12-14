//! Phase 4/10 Part A — Modern Web Observers, Resource Lifecycles, React 18 Hydration,
//! Session History, and the W3C Navigation API for `nirvana_js`.
//!
//! This module implements five interrelated browser platform subsystems required for
//! modern web applications (React 18, Next.js App Router, Vite, SPAs, lazy media):
//!
//! - **`F-01` / `F-02` [`MutationObserverRegistry`] & [`HydrationBoundaryTracker`]**:
//!   Full WHATWG DOM `MutationObserver` (`childList`, `attributes`, `characterData`,
//!   `subtree`, `attributeOldValue`, `characterDataOldValue`, `attributeFilter`),
//!   transient registered observers for detached subtrees, microtask-coalesced batch
//!   delivery, `takeRecords()`, `disconnect()`, and React 18 / Next.js streaming SSR
//!   hydration comment marker (`<!--$-->`, `<!--$?-->`, `<!--$!-->`, `<!--/$-->`)
//!   reconciliation.
//! - **`F-02` [`ImageLoadLifecycleManager`] & [`ScriptLoadCoordinator`]**:
//!   HTML `<img>` loading lifecycle (`load`/`error` events, `complete`, `naturalWidth`,
//!   `naturalHeight`, `srcset`/`sizes` candidate selection, `loading="lazy"` deferral,
//!   and `decode()` promise resolution) plus `<script>` execution ordering (`blocking`,
//!   `async`, `defer`, ES `module`, `nomodule`, dynamic ordered-as-inserted scripts,
//!   and `onload`/`onerror` callbacks).
//! - **`F-03` / `F-08` [`SessionHistoryAndNavApi`]**:
//!   HTML5 Session History (`pushState`, `replaceState`, `go`, `back`, `forward`,
//!   `state`, `scrollRestoration`, same-origin enforcement, `popstate` & `hashchange`)
//!   unified with the W3C Navigation API (`navigation.navigate`, `navigation.reload`,
//!   `navigation.traverseTo`, `navigation.entries()`, `navigation.currentEntry`,
//!   `canGoBack`, `canGoForward`, `NavigationHistoryEntry`, `NavigateEvent::intercept`).
//! - **`F-09` [`IntersectionObserverEngine`] & [`ResizeObserverEngine`]**:
//!   W3C Intersection Observer Level 2 (viewport/root rect, CSS `rootMargin` 1..4
//!   value `px`/`%` parser, sorted `thresholds`, ancestor overflow clipping,
//!   `intersectionRatio`, `isIntersecting`, `boundingClientRect`, `intersectionRect`,
//!   `rootBounds`, `takeRecords()`, multi-target batch delivery) and W3C Resize Observer
//!   (`contentBoxSize`, `borderBoxSize`, `devicePixelContentBoxSize`,
//!   `ResizeObserverBoxOptions`, and depth-tracking resize loop error detection).
//! - **[`WebObserversAndNavHost`]**:
//!   Unified per-document coordinator wiring microtask checkpoints, animation-frame
//!   observer steps, lazy-image viewport triggers, and `DOMContentLoaded`/`load` gates.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

// ============================================================================
// Section 1: Shared Identifiers, Geometry, Structured Values, and DOM Snapshot
// ============================================================================

/// Stable identifier for a DOM node within a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DomNodeId(pub u64);

impl DomNodeId {
    /// Creates a new `DomNodeId` from a raw numeric handle.
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying raw identifier.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for DomNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Node#{}", self.0)
    }
}

/// Identifier for a registered observer instance (`MutationObserver`,
/// `IntersectionObserver`, or `ResizeObserver`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObserverId(pub u64);

impl ObserverId {
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ObserverId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Observer#{}", self.0)
    }
}

/// Opaque handle referencing a JavaScript callback function registered in the host realm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallbackId(pub u64);

impl CallbackId {
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier for a managed `<img>` element in [`ImageLoadLifecycleManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImageId(pub u64);

impl ImageId {
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier for a pending `HTMLImageElement.decode()` promise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DecodePromiseId(pub u64);

impl DecodePromiseId {
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier for a managed `<script>` element in [`ScriptLoadCoordinator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptId(pub u64);

impl ScriptId {
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Unique identifier for a specific `NavigationHistoryEntry` instance.
///
/// Per the W3C Navigation API, `id` changes whenever an entry is replaced via
/// `replaceState` or `navigation.navigate(..., { history: "replace" })`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationEntryId(pub String);

impl NavigationEntryId {
    pub fn from_counter(seq: u64) -> Self {
        Self(format!("nav-id-{seq:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NavigationEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Slot key for a `NavigationHistoryEntry` in the session history list.
///
/// Per the W3C Navigation API, `key` persists across `replaceState` and `reload`
/// operations at the same history slot, enabling `navigation.traverseTo(key)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationKey(pub String);

impl NavigationKey {
    pub fn from_counter(seq: u64) -> Self {
        Self(format!("nav-key-{seq:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NavigationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Axis-aligned rectangle matching the W3C Geometry Interfaces `DOMRectReadOnly`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DomRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl DomRect {
    /// Constructs a new `DomRect` from origin `(x, y)` and dimensions `(width, height)`.
    #[inline]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Constructs a `DomRect` from explicit edge coordinates `(left, top, right, bottom)`.
    #[inline]
    pub fn from_edges(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    /// Returns a zero-sized rectangle at the origin.
    #[inline]
    pub const fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0, 0.0)
    }

    /// Top edge coordinate (`min(y, y + height)` per `DOMRectReadOnly`).
    #[inline]
    pub fn top(&self) -> f64 {
        if self.height < 0.0 {
            self.y + self.height
        } else {
            self.y
        }
    }

    /// Bottom edge coordinate (`max(y, y + height)` per `DOMRectReadOnly`).
    #[inline]
    pub fn bottom(&self) -> f64 {
        if self.height < 0.0 {
            self.y
        } else {
            self.y + self.height
        }
    }

    /// Left edge coordinate (`min(x, x + width)` per `DOMRectReadOnly`).
    #[inline]
    pub fn left(&self) -> f64 {
        if self.width < 0.0 {
            self.x + self.width
        } else {
            self.x
        }
    }

    /// Right edge coordinate (`max(x, x + width)` per `DOMRectReadOnly`).
    #[inline]
    pub fn right(&self) -> f64 {
        if self.width < 0.0 {
            self.x
        } else {
            self.x + self.width
        }
    }

    /// Non-negative geometric area of the rectangle.
    #[inline]
    pub fn area(&self) -> f64 {
        let w = (self.right() - self.left()).max(0.0);
        let h = (self.bottom() - self.top()).max(0.0);
        w * h
    }

    /// Returns `true` if either dimension is zero or negative.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Expands (or shrinks with negative margins) the rectangle by CSS box margins.
    #[inline]
    pub fn expand_by_margins(&self, top: f64, right: f64, bottom: f64, left: f64) -> Self {
        let new_left = self.left() - left;
        let new_top = self.top() - top;
        let new_right = self.right() + right;
        let new_bottom = self.bottom() + bottom;
        Self::from_edges(new_left, new_top, new_right, new_bottom)
    }

    /// Computes the closed-interval intersection of two rectangles.
    ///
    /// Per W3C Intersection Observer, touching edges (zero-width or zero-height overlap
    /// where `left <= right` and `top <= bottom`) still count as intersecting!
    /// Returns `None` only when the two rectangles are strictly disjoint.
    #[inline]
    pub fn intersect_inclusive(&self, other: &DomRect) -> Option<DomRect> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if left <= right && top <= bottom {
            Some(Self::from_edges(left, top, right, bottom))
        } else {
            None
        }
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn translate(&self, dx: f64, dy: f64) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    /// Returns `true` if the point `(px, py)` lies inside or on the boundary of this rect.
    #[inline]
    pub fn contains_point(&self, px: f64, py: f64) -> bool {
        px >= self.left() && px <= self.right() && py >= self.top() && py <= self.bottom()
    }
}

/// Structured-cloneable JavaScript value used for `history.state`,
/// `NavigationHistoryEntry.getState()`, and `NavigateEvent.info`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum StructuredValue {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<StructuredValue>),
    Object(BTreeMap<String, StructuredValue>),
}

impl StructuredValue {
    /// Creates an object value from key-value pairs.
    pub fn object<I, K>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, StructuredValue)>,
        K: Into<String>,
    {
        let mut map = BTreeMap::new();
        for (k, v) in pairs {
            map.insert(k.into(), v);
        }
        Self::Object(map)
    }

    /// Estimates the serialized byte size for HTML history state quota enforcement.
    pub fn estimated_byte_size(&self) -> usize {
        match self {
            Self::Undefined | Self::Null => 1,
            Self::Bool(_) => 2,
            Self::Number(_) => 9,
            Self::String(s) => 4 + s.len(),
            Self::Bytes(b) => 4 + b.len(),
            Self::Array(items) => {
                4 + items
                    .iter()
                    .map(Self::estimated_byte_size)
                    .sum::<usize>()
            }
            Self::Object(map) => {
                4 + map
                    .iter()
                    .map(|(k, v)| 4 + k.len() + v.estimated_byte_size())
                    .sum::<usize>()
            }
        }
    }

    /// Performs a structured clone, validating finite depth and size limits.
    pub fn structured_clone(&self, max_bytes: usize) -> Result<Self, String> {
        let size = self.estimated_byte_size();
        if size > max_bytes {
            return Err(format!(
                "DataCloneError: serialized state size ({size} bytes) exceeds limit ({max_bytes} bytes)"
            ));
        }
        self.clone_with_depth(0, 128)
    }

    fn clone_with_depth(&self, depth: usize, max_depth: usize) -> Result<Self, String> {
        if depth > max_depth {
            return Err("DataCloneError: maximum nesting depth exceeded".to_string());
        }
        match self {
            Self::Undefined => Ok(Self::Undefined),
            Self::Null => Ok(Self::Null),
            Self::Bool(b) => Ok(Self::Bool(*b)),
            Self::Number(n) => Ok(Self::Number(*n)),
            Self::String(s) => Ok(Self::String(s.clone())),
            Self::Bytes(b) => Ok(Self::Bytes(b.clone())),
            Self::Array(items) => {
                let mut cloned = Vec::with_capacity(items.len());
                for item in items {
                    cloned.push(item.clone_with_depth(depth + 1, max_depth)?);
                }
                Ok(Self::Array(cloned))
            }
            Self::Object(map) => {
                let mut cloned = BTreeMap::new();
                for (k, v) in map {
                    cloned.insert(k.clone(), v.clone_with_depth(depth + 1, max_depth)?);
                }
                Ok(Self::Object(cloned))
            }
        }
    }

    /// Returns `true` if the value is `Undefined` or `Null`.
    #[inline]
    pub fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    /// Looks up a property on an `Object` value.
    pub fn get_field(&self, key: &str) -> Option<&StructuredValue> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    /// Extracts a string slice if this value is `StructuredValue::String`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Extracts an `f64` if this value is `StructuredValue::Number`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }
}

/// Kind of DOM node represented in [`DomTreeSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DomNodeKind {
    Document,
    DocumentFragment,
    Element,
    Text,
    Comment,
}

/// Lightweight structural snapshot of a DOM node for observer traversal,
/// ancestor resolution, depth calculation, and React 18 hydration inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomNodeRecord {
    pub id: DomNodeId,
    pub kind: DomNodeKind,
    pub tag_name: Option<String>,
    pub parent: Option<DomNodeId>,
    pub children: Vec<DomNodeId>,
    pub attributes: BTreeMap<String, String>,
    pub character_data: Option<String>,
}

impl DomNodeRecord {
    /// Creates an element node record.
    pub fn element(id: DomNodeId, tag: impl Into<String>) -> Self {
        Self {
            id,
            kind: DomNodeKind::Element,
            tag_name: Some(tag.into().to_ascii_lowercase()),
            parent: None,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            character_data: None,
        }
    }

    /// Creates a text node record.
    pub fn text(id: DomNodeId, content: impl Into<String>) -> Self {
        Self {
            id,
            kind: DomNodeKind::Text,
            tag_name: None,
            parent: None,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            character_data: Some(content.into()),
        }
    }

    /// Creates a comment node record (used by React 18 Suspense/hydration boundaries).
    pub fn comment(id: DomNodeId, data: impl Into<String>) -> Self {
        Self {
            id,
            kind: DomNodeKind::Comment,
            tag_name: None,
            parent: None,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            character_data: Some(data.into()),
        }
    }

    /// Creates a document root node record.
    pub fn document(id: DomNodeId) -> Self {
        Self {
            id,
            kind: DomNodeKind::Document,
            tag_name: None,
            parent: None,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            character_data: None,
        }
    }
}

/// Self-contained DOM tree index used by observers and hydration checkers.
#[derive(Debug, Clone, Default)]
pub struct DomTreeSnapshot {
    nodes: HashMap<DomNodeId, DomNodeRecord>,
    root_id: Option<DomNodeId>,
}

impl DomTreeSnapshot {
    /// Creates an empty DOM snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a DOM snapshot initialized with a document root node.
    pub fn with_document_root(root_id: DomNodeId) -> Self {
        let mut tree = Self::new();
        tree.insert_node(DomNodeRecord::document(root_id));
        tree.root_id = Some(root_id);
        tree
    }

    /// Inserts or replaces a node record.
    pub fn insert_node(&mut self, record: DomNodeRecord) {
        if record.kind == DomNodeKind::Document && self.root_id.is_none() {
            self.root_id = Some(record.id);
        }
        self.nodes.insert(record.id, record);
    }

    /// Returns a reference to a node record by ID.
    pub fn get(&self, id: DomNodeId) -> Option<&DomNodeRecord> {
        self.nodes.get(&id)
    }

    /// Returns a mutable reference to a node record by ID.
    pub fn get_mut(&mut self, id: DomNodeId) -> Option<&mut DomNodeRecord> {
        self.nodes.get_mut(&id)
    }

    /// Appends `child_id` to `parent_id`, returning `(previous_sibling, next_sibling)`.
    pub fn append_child(
        &mut self,
        parent_id: DomNodeId,
        child_id: DomNodeId,
    ) -> Option<(Option<DomNodeId>, Option<DomNodeId>)> {
        if !self.nodes.contains_key(&parent_id) || !self.nodes.contains_key(&child_id) {
            return None;
        }
        // Detach from any previous parent first.
        if let Some(old_parent) = self.nodes.get(&child_id).and_then(|n| n.parent) {
            if let Some(old_p) = self.nodes.get_mut(&old_parent) {
                old_p.children.retain(|&c| c != child_id);
            }
        }
        let prev_sibling = self
            .nodes
            .get(&parent_id)
            .and_then(|p| p.children.last().copied());
        if let Some(parent) = self.nodes.get_mut(&parent_id) {
            parent.children.push(child_id);
        }
        if let Some(child) = self.nodes.get_mut(&child_id) {
            child.parent = Some(parent_id);
        }
        Some((prev_sibling, None))
    }

    /// Inserts `child_id` before `ref_child_id` under `parent_id`.
    pub fn insert_before(
        &mut self,
        parent_id: DomNodeId,
        child_id: DomNodeId,
        ref_child_id: Option<DomNodeId>,
    ) -> Option<(Option<DomNodeId>, Option<DomNodeId>)> {
        let Some(ref_id) = ref_child_id else {
            return self.append_child(parent_id, child_id);
        };
        if !self.nodes.contains_key(&parent_id) || !self.nodes.contains_key(&child_id) {
            return None;
        }
        if let Some(old_parent) = self.nodes.get(&child_id).and_then(|n| n.parent) {
            if let Some(old_p) = self.nodes.get_mut(&old_parent) {
                old_p.children.retain(|&c| c != child_id);
            }
        }
        let pos = self
            .nodes
            .get(&parent_id)
            .and_then(|p| p.children.iter().position(|&c| c == ref_id))?;
        let prev_sibling = if pos > 0 {
            self.nodes.get(&parent_id).map(|p| p.children[pos - 1])
        } else {
            None
        };
        if let Some(parent) = self.nodes.get_mut(&parent_id) {
            parent.children.insert(pos, child_id);
        }
        if let Some(child) = self.nodes.get_mut(&child_id) {
            child.parent = Some(parent_id);
        }
        Some((prev_sibling, Some(ref_id)))
    }

    /// Removes `child_id` from `parent_id`, returning `(previous_sibling, next_sibling)`.
    pub fn remove_child(
        &mut self,
        parent_id: DomNodeId,
        child_id: DomNodeId,
    ) -> Option<(Option<DomNodeId>, Option<DomNodeId>)> {
        let pos = self
            .nodes
            .get(&parent_id)
            .and_then(|p| p.children.iter().position(|&c| c == child_id))?;
        let (prev_sibling, next_sibling) = {
            let parent = self.nodes.get(&parent_id)?;
            let prev = if pos > 0 {
                Some(parent.children[pos - 1])
            } else {
                None
            };
            let next = parent.children.get(pos + 1).copied();
            (prev, next)
        };
        if let Some(parent) = self.nodes.get_mut(&parent_id) {
            parent.children.remove(pos);
        }
        if let Some(child) = self.nodes.get_mut(&child_id) {
            child.parent = None;
        }
        Some((prev_sibling, next_sibling))
    }

    /// Sets an attribute on `node_id` and returns the previous value (if any).
    pub fn set_attribute(
        &mut self,
        node_id: DomNodeId,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Option<Option<String>> {
        let node = self.nodes.get_mut(&node_id)?;
        let old = node.attributes.insert(name.into(), value.into());
        Some(old)
    }

    /// Removes an attribute from `node_id` and returns the previous value (if any).
    pub fn remove_attribute(&mut self, node_id: DomNodeId, name: &str) -> Option<Option<String>> {
        let node = self.nodes.get_mut(&node_id)?;
        let old = node.attributes.remove(name);
        Some(old)
    }

    /// Updates character data on a text or comment node, returning the previous string.
    pub fn set_character_data(
        &mut self,
        node_id: DomNodeId,
        new_data: impl Into<String>,
    ) -> Option<String> {
        let node = self.nodes.get_mut(&node_id)?;
        let old = node.character_data.replace(new_data.into())?;
        Some(old)
    }

    /// Returns the inclusive ancestor chain of `node_id` ordered from nearest parent up to root
    /// (excluding `node_id` itself).
    pub fn ancestors(&self, node_id: DomNodeId) -> Vec<DomNodeId> {
        let mut chain = Vec::new();
        let mut cursor = self.nodes.get(&node_id).and_then(|n| n.parent);
        let mut seen = HashSet::new();
        while let Some(curr) = cursor {
            if !seen.insert(curr) {
                break;
            }
            chain.push(curr);
            cursor = self.nodes.get(&curr).and_then(|n| n.parent);
        }
        chain
    }

    /// Computes the DOM tree depth of `node_id` (root = 0, direct child of root = 1, etc.).
    pub fn depth(&self, node_id: DomNodeId) -> usize {
        self.ancestors(node_id).len()
    }

    /// Returns `true` if `node_id` is connected to the document root.
    pub fn is_connected(&self, node_id: DomNodeId) -> bool {
        let Some(root) = self.root_id else {
            return false;
        };
        if node_id == root {
            return true;
        }
        self.ancestors(node_id).contains(&root)
    }

    /// Returns all nodes in the subtree rooted at `root_id` in pre-order traversal.
    pub fn subtree_preorder(&self, root_id: DomNodeId) -> Vec<DomNodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root_id];
        let mut visited = HashSet::new();
        while let Some(curr) = stack.pop() {
            if !visited.insert(curr) {
                continue;
            }
            out.push(curr);
            if let Some(node) = self.nodes.get(&curr) {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// Returns the document root ID, if set.
    pub fn root_id(&self) -> Option<DomNodeId> {
        self.root_id
    }
}

// ============================================================================
// Section 2: F-01 / F-02 MutationObserverRegistry & React 18 Hydration Support
// ============================================================================

/// Error returned by [`MutationObserverRegistry::observe`] when options violate
/// WHATWG DOM §4.3.1 `observe(target, options)` validation rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationObserverError {
    /// Observer ID does not exist in the registry.
    UnknownObserver(ObserverId),
    /// Invalid combination of `MutationObserverInit` options (corresponds to JS `TypeError`).
    InvalidOptions(String),
}

impl fmt::Display for MutationObserverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownObserver(id) => write!(f, "Unknown MutationObserver {id}"),
            Self::InvalidOptions(msg) => write!(f, "TypeError: {msg}"),
        }
    }
}

impl std::error::Error for MutationObserverError {}

/// WHATWG DOM `MutationObserverInit` configuration dictionary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MutationObserverInit {
    pub child_list: bool,
    pub attributes: Option<bool>,
    pub character_data: Option<bool>,
    pub subtree: bool,
    pub attribute_old_value: Option<bool>,
    pub character_data_old_value: Option<bool>,
    pub attribute_filter: Option<Vec<String>>,
}

/// Validated and normalized `MutationObserverInit` stored on an active registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedMutationOptions {
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
    pub attribute_filter: Option<HashSet<String>>,
}

impl MutationObserverInit {
    /// Convenience builder for observing `childList` mutations.
    pub fn child_list(subtree: bool) -> Self {
        Self {
            child_list: true,
            subtree,
            ..Self::default()
        }
    }

    /// Convenience builder for observing `attributes` mutations.
    pub fn attributes(subtree: bool, old_value: bool, filter: Option<Vec<String>>) -> Self {
        Self {
            attributes: Some(true),
            subtree,
            attribute_old_value: if old_value { Some(true) } else { None },
            attribute_filter: filter,
            ..Self::default()
        }
    }

    /// Convenience builder for observing `characterData` mutations.
    pub fn character_data(subtree: bool, old_value: bool) -> Self {
        Self {
            character_data: Some(true),
            subtree,
            character_data_old_value: if old_value { Some(true) } else { None },
            ..Self::default()
        }
    }

    /// Convenience builder observing all three mutation types across a subtree.
    pub fn all_subtree() -> Self {
        Self {
            child_list: true,
            attributes: Some(true),
            character_data: Some(true),
            subtree: true,
            attribute_old_value: Some(true),
            character_data_old_value: Some(true),
            attribute_filter: None,
        }
    }

    /// Validates and normalizes `MutationObserverInit` strictly per WHATWG DOM §4.3.1.
    pub fn validate_and_normalize(&self) -> Result<NormalizedMutationOptions, MutationObserverError> {
        let mut attributes = self.attributes;
        let mut character_data = self.character_data;

        // Step 1: If either attributeOldValue or attributeFilter is present and attributes
        // is omitted, set attributes to true.
        if (self.attribute_old_value.is_some() || self.attribute_filter.is_some())
            && attributes.is_none()
        {
            attributes = Some(true);
        }

        // Step 2: If characterDataOldValue is present and characterData is omitted,
        // set characterData to true.
        if self.character_data_old_value.is_some() && character_data.is_none() {
            character_data = Some(true);
        }

        let child_list = self.child_list;
        let attrs_enabled = attributes.unwrap_or(false);
        let char_data_enabled = character_data.unwrap_or(false);

        // Step 3: At least one of childList, attributes, or characterData must be true.
        if !child_list && !attrs_enabled && !char_data_enabled {
            return Err(MutationObserverError::InvalidOptions(
                "MutationObserver.observe requires at least one of childList, attributes, or characterData to be true".to_string(),
            ));
        }

        // Step 4: attributeOldValue cannot be true when attributes is false.
        if self.attribute_old_value == Some(true) && !attrs_enabled {
            return Err(MutationObserverError::InvalidOptions(
                "attributeOldValue cannot be true when attributes is false".to_string(),
            ));
        }

        // Step 5: attributeFilter cannot be present when attributes is false.
        if self.attribute_filter.is_some() && !attrs_enabled {
            return Err(MutationObserverError::InvalidOptions(
                "attributeFilter cannot be specified when attributes is false".to_string(),
            ));
        }

        // Step 6: characterDataOldValue cannot be true when characterData is false.
        if self.character_data_old_value == Some(true) && !char_data_enabled {
            return Err(MutationObserverError::InvalidOptions(
                "characterDataOldValue cannot be true when characterData is false".to_string(),
            ));
        }

        let filter_set = self
            .attribute_filter
            .as_ref()
            .map(|list| list.iter().cloned().collect::<HashSet<String>>());

        Ok(NormalizedMutationOptions {
            child_list,
            attributes: attrs_enabled,
            character_data: char_data_enabled,
            subtree: self.subtree,
            attribute_old_value: self.attribute_old_value.unwrap_or(false),
            character_data_old_value: self.character_data_old_value.unwrap_or(false),
            attribute_filter: filter_set,
        })
    }
}

/// Discriminant for [`MutationRecord::record_type`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MutationRecordType {
    Attributes,
    CharacterData,
    ChildList,
}

impl MutationRecordType {
    /// Returns the DOM string representation (`"attributes"`, `"characterData"`, `"childList"`).
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::Attributes => "attributes",
            Self::CharacterData => "characterData",
            Self::ChildList => "childList",
        }
    }
}

/// Single WHATWG DOM `MutationRecord` delivered to an observer callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecord {
    pub record_type: MutationRecordType,
    pub target: DomNodeId,
    pub added_nodes: Vec<DomNodeId>,
    pub removed_nodes: Vec<DomNodeId>,
    pub previous_sibling: Option<DomNodeId>,
    pub next_sibling: Option<DomNodeId>,
    pub attribute_name: Option<String>,
    pub attribute_namespace: Option<String>,
    pub old_value: Option<String>,
    pub sequence_number: u64,
}

/// A batch of coalesced `MutationRecord`s delivered to one observer in a microtask turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationDeliveryBatch {
    pub observer_id: ObserverId,
    pub callback_id: CallbackId,
    pub records: Vec<MutationRecord>,
}

/// Internal observer registration attached to a target DOM node.
#[derive(Debug, Clone)]
struct RegisteredMutationObserver {
    observer_id: ObserverId,
    options: NormalizedMutationOptions,
    /// When `Some(source_target)`, this is a WHATWG transient registered observer
    /// created when a node was detached from an observed subtree.
    transient_source_target: Option<DomNodeId>,
}

/// Internal state for a single `MutationObserver` instance.
#[derive(Debug, Clone)]
struct MutationObserverEntry {
    callback_id: CallbackId,
    /// Targets explicitly observed via `observe()`.
    observed_targets: HashSet<DomNodeId>,
    /// Targets currently holding transient registrations for this observer.
    transient_targets: HashSet<DomNodeId>,
    /// Pending `MutationRecord` queue awaiting microtask delivery or `takeRecords()`.
    record_queue: VecDeque<MutationRecord>,
}

/// Diagnostic counters for [`MutationObserverRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MutationObserverStats {
    pub total_observers: usize,
    pub active_registrations: usize,
    pub transient_registrations: usize,
    pub pending_records: usize,
    pub total_delivered_records: u64,
    pub total_microtask_flushes: u64,
}

/// Full WHATWG DOM `MutationObserver` registry with microtask-coalesced delivery,
/// transient subtree observers, `takeRecords()`, and `disconnect()`.
#[derive(Debug, Default)]
pub struct MutationObserverRegistry {
    next_observer_id: u64,
    next_sequence: u64,
    /// Observers stored in creation order (`BTreeMap` preserves deterministic delivery order).
    observers: BTreeMap<ObserverId, MutationObserverEntry>,
    /// Map from target node ID to its registered (and transient) observers.
    node_registrations: HashMap<DomNodeId, Vec<RegisteredMutationObserver>>,
    /// Whether a `notify mutation observers` compound microtask is currently scheduled.
    microtask_queued: bool,
    total_delivered_records: u64,
    total_microtask_flushes: u64,
}

impl MutationObserverRegistry {
    /// Creates an empty `MutationObserverRegistry`.
    pub fn new() -> Self {
        Self {
            next_observer_id: 1,
            next_sequence: 1,
            observers: BTreeMap::new(),
            node_registrations: HashMap::new(),
            microtask_queued: false,
            total_delivered_records: 0,
            total_microtask_flushes: 0,
        }
    }

    /// Registers a new `MutationObserver` bound to `callback_id`.
    pub fn create_observer(&mut self, callback_id: CallbackId) -> ObserverId {
        let id = ObserverId::new(self.next_observer_id);
        self.next_observer_id += 1;
        self.observers.insert(
            id,
            MutationObserverEntry {
                callback_id,
                observed_targets: HashSet::new(),
                transient_targets: HashSet::new(),
                record_queue: VecDeque::new(),
            },
        );
        id
    }

    /// Starts (or updates) observing `target` with `init` options per WHATWG DOM §4.3.1.
    pub fn observe(
        &mut self,
        observer_id: ObserverId,
        target: DomNodeId,
        init: MutationObserverInit,
    ) -> Result<(), MutationObserverError> {
        if !self.observers.contains_key(&observer_id) {
            return Err(MutationObserverError::UnknownObserver(observer_id));
        }
        let normalized = init.validate_and_normalize()?;

        // Per WHATWG DOM §4.3.1 step 7: For each existing registered observer on target
        // matching observer_id, remove matching transient observers sourced from target
        // and replace the registration's options.
        let mut replaced = false;
        let regs = self.node_registrations.entry(target).or_default();
        for reg in regs.iter_mut() {
            if reg.observer_id == observer_id && reg.transient_source_target.is_none() {
                reg.options = normalized.clone();
                replaced = true;
            }
        }
        if !replaced {
            regs.push(RegisteredMutationObserver {
                observer_id,
                options: normalized,
                transient_source_target: None,
            });
        }

        // Remove any transient observers belonging to (observer_id, source = target).
        if let Some(entry) = self.observers.get_mut(&observer_id) {
            entry.observed_targets.insert(target);
            let transient_list: Vec<DomNodeId> = entry.transient_targets.iter().copied().collect();
            for t_node in transient_list {
                if let Some(t_regs) = self.node_registrations.get_mut(&t_node) {
                    t_regs.retain(|r| {
                        !(r.observer_id == observer_id
                            && r.transient_source_target == Some(target))
                    });
                    if t_regs.is_empty() {
                        self.node_registrations.remove(&t_node);
                    }
                }
            }
        }
        Ok(())
    }

    /// Disconnects `observer_id` from all observed and transient targets and empties its record queue.
    pub fn disconnect(&mut self, observer_id: ObserverId) {
        let Some(entry) = self.observers.get_mut(&observer_id) else {
            return;
        };
        let all_targets: Vec<DomNodeId> = entry
            .observed_targets
            .drain()
            .chain(entry.transient_targets.drain())
            .collect();
        entry.record_queue.clear();

        for node_id in all_targets {
            if let Some(regs) = self.node_registrations.get_mut(&node_id) {
                regs.retain(|r| r.observer_id != observer_id);
                if regs.is_empty() {
                    self.node_registrations.remove(&node_id);
                }
            }
        }
    }

    /// Synchronously drains and returns all pending `MutationRecord`s for `observer_id`.
    pub fn take_records(&mut self, observer_id: ObserverId) -> Vec<MutationRecord> {
        let Some(entry) = self.observers.get_mut(&observer_id) else {
            return Vec::new();
        };
        entry.record_queue.drain(..).collect()
    }

    /// Returns `true` if a microtask flush is currently scheduled to deliver queued records.
    #[inline]
    pub fn has_pending_microtask(&self) -> bool {
        self.microtask_queued
    }

    /// Queues an `"attributes"` mutation record per WHATWG DOM §4.3.3.
    pub fn queue_attribute_mutation(
        &mut self,
        target: DomNodeId,
        ancestors: &[DomNodeId],
        attribute_name: &str,
        attribute_namespace: Option<&str>,
        old_value: Option<String>,
    ) {
        let mut interested: BTreeMap<ObserverId, Option<String>> = BTreeMap::new();
        self.collect_interested_observers(
            target,
            ancestors,
            MutationRecordType::Attributes,
            Some(attribute_name),
            attribute_namespace,
            &old_value,
            &mut interested,
        );
        if interested.is_empty() {
            return;
        }
        let seq = self.next_sequence;
        self.next_sequence += 1;

        for (obs_id, mapped_old_value) in interested {
            let record = MutationRecord {
                record_type: MutationRecordType::Attributes,
                target,
                added_nodes: Vec::new(),
                removed_nodes: Vec::new(),
                previous_sibling: None,
                next_sibling: None,
                attribute_name: Some(attribute_name.to_string()),
                attribute_namespace: attribute_namespace.map(str::to_string),
                old_value: mapped_old_value,
                sequence_number: seq,
            };
            if let Some(entry) = self.observers.get_mut(&obs_id) {
                entry.record_queue.push_back(record);
                self.microtask_queued = true;
            }
        }
    }

    /// Queues a `"characterData"` mutation record per WHATWG DOM §4.3.3.
    pub fn queue_character_data_mutation(
        &mut self,
        target: DomNodeId,
        ancestors: &[DomNodeId],
        old_value: String,
    ) {
        let old_opt = Some(old_value);
        let mut interested: BTreeMap<ObserverId, Option<String>> = BTreeMap::new();
        self.collect_interested_observers(
            target,
            ancestors,
            MutationRecordType::CharacterData,
            None,
            None,
            &old_opt,
            &mut interested,
        );
        if interested.is_empty() {
            return;
        }
        let seq = self.next_sequence;
        self.next_sequence += 1;

        for (obs_id, mapped_old_value) in interested {
            let record = MutationRecord {
                record_type: MutationRecordType::CharacterData,
                target,
                added_nodes: Vec::new(),
                removed_nodes: Vec::new(),
                previous_sibling: None,
                next_sibling: None,
                attribute_name: None,
                attribute_namespace: None,
                old_value: mapped_old_value,
                sequence_number: seq,
            };
            if let Some(entry) = self.observers.get_mut(&obs_id) {
                entry.record_queue.push_back(record);
                self.microtask_queued = true;
            }
        }
    }

    /// Queues a `"childList"` mutation record per WHATWG DOM §4.3.3 and attaches transient
    /// registered observers to any `removed_nodes` when subtree observers are present.
    pub fn queue_child_list_mutation(
        &mut self,
        target: DomNodeId,
        ancestors: &[DomNodeId],
        added_nodes: Vec<DomNodeId>,
        removed_nodes: Vec<DomNodeId>,
        previous_sibling: Option<DomNodeId>,
        next_sibling: Option<DomNodeId>,
    ) {
        if added_nodes.is_empty() && removed_nodes.is_empty() {
            return;
        }

        // Per WHATWG DOM §4.4 "remove" step 15: for every inclusive ancestor of target
        // with a subtree registered observer, attach a transient registered observer
        // to each removed node so subsequent mutations in the detached subtree still fire
        // until the end of the current microtask delivery.
        if !removed_nodes.is_empty() {
            let mut transient_to_attach: Vec<(DomNodeId, RegisteredMutationObserver)> = Vec::new();
            let inclusive_ancestors = std::iter::once(target).chain(ancestors.iter().copied());
            for anc in inclusive_ancestors {
                if let Some(regs) = self.node_registrations.get(&anc) {
                    for reg in regs {
                        if reg.options.subtree {
                            let source = reg.transient_source_target.unwrap_or(anc);
                            for &removed in &removed_nodes {
                                transient_to_attach.push((
                                    removed,
                                    RegisteredMutationObserver {
                                        observer_id: reg.observer_id,
                                        options: reg.options.clone(),
                                        transient_source_target: Some(source),
                                    },
                                ));
                            }
                        }
                    }
                }
            }
            for (removed_node, transient_reg) in transient_to_attach {
                let obs_id = transient_reg.observer_id;
                let regs = self.node_registrations.entry(removed_node).or_default();
                let already_present = regs.iter().any(|existing| {
                    existing.observer_id == transient_reg.observer_id
                        && existing.transient_source_target == transient_reg.transient_source_target
                });
                if !already_present {
                    regs.push(transient_reg);
                    if let Some(entry) = self.observers.get_mut(&obs_id) {
                        entry.transient_targets.insert(removed_node);
                    }
                }
            }
        }

        let mut interested: BTreeMap<ObserverId, Option<String>> = BTreeMap::new();
        self.collect_interested_observers(
            target,
            ancestors,
            MutationRecordType::ChildList,
            None,
            None,
            &None,
            &mut interested,
        );
        if interested.is_empty() {
            return;
        }
        let seq = self.next_sequence;
        self.next_sequence += 1;

        for obs_id in interested.into_keys() {
            let record = MutationRecord {
                record_type: MutationRecordType::ChildList,
                target,
                added_nodes: added_nodes.clone(),
                removed_nodes: removed_nodes.clone(),
                previous_sibling,
                next_sibling,
                attribute_name: None,
                attribute_namespace: None,
                old_value: None,
                sequence_number: seq,
            };
            if let Some(entry) = self.observers.get_mut(&obs_id) {
                entry.record_queue.push_back(record);
                self.microtask_queued = true;
            }
        }
    }

    /// Executes the WHATWG DOM §4.3.3 "notify mutation observers" compound microtask.
    ///
    /// Returns coalesced batches ordered by observer creation time and clears all
    /// transient registered observers.
    pub fn flush_microtask_delivery(&mut self) -> Vec<MutationDeliveryBatch> {
        self.microtask_queued = false;
        self.total_microtask_flushes += 1;

        let mut batches = Vec::new();
        let observer_ids: Vec<ObserverId> = self.observers.keys().copied().collect();

        for obs_id in observer_ids {
            let (callback_id, records, transient_nodes) = {
                let Some(entry) = self.observers.get_mut(&obs_id) else {
                    continue;
                };
                let recs: Vec<MutationRecord> = entry.record_queue.drain(..).collect();
                let transients: Vec<DomNodeId> = entry.transient_targets.drain().collect();
                (entry.callback_id, recs, transients)
            };

            // Purge transient registrations for this observer per spec step 4.3.
            for t_node in transient_nodes {
                if let Some(regs) = self.node_registrations.get_mut(&t_node) {
                    regs.retain(|r| {
                        !(r.observer_id == obs_id && r.transient_source_target.is_some())
                    });
                    if regs.is_empty() {
                        self.node_registrations.remove(&t_node);
                    }
                }
            }

            if !records.is_empty() {
                self.total_delivered_records += records.len() as u64;
                batches.push(MutationDeliveryBatch {
                    observer_id: obs_id,
                    callback_id,
                    records,
                });
            }
        }

        batches
    }

    /// Returns diagnostic statistics for this registry.
    pub fn stats(&self) -> MutationObserverStats {
        let mut active_registrations = 0usize;
        let mut transient_registrations = 0usize;
        for regs in self.node_registrations.values() {
            for r in regs {
                if r.transient_source_target.is_some() {
                    transient_registrations += 1;
                } else {
                    active_registrations += 1;
                }
            }
        }
        let pending_records = self
            .observers
            .values()
            .map(|o| o.record_queue.len())
            .sum();
        MutationObserverStats {
            total_observers: self.observers.len(),
            active_registrations,
            transient_registrations,
            pending_records,
            total_delivered_records: self.total_delivered_records,
            total_microtask_flushes: self.total_microtask_flushes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_interested_observers(
        &self,
        target: DomNodeId,
        ancestors: &[DomNodeId],
        kind: MutationRecordType,
        attribute_name: Option<&str>,
        attribute_namespace: Option<&str>,
        old_value: &Option<String>,
        interested: &mut BTreeMap<ObserverId, Option<String>>,
    ) {
        let inclusive_nodes = std::iter::once((target, true))
            .chain(ancestors.iter().copied().map(|anc| (anc, false)));

        for (node_id, is_direct_target) in inclusive_nodes {
            let Some(regs) = self.node_registrations.get(&node_id) else {
                continue;
            };
            for reg in regs {
                if !is_direct_target && !reg.options.subtree {
                    continue;
                }
                let matches = match kind {
                    MutationRecordType::ChildList => reg.options.child_list,
                    MutationRecordType::CharacterData => reg.options.character_data,
                    MutationRecordType::Attributes => {
                        if !reg.options.attributes {
                            false
                        } else if let Some(filter) = &reg.options.attribute_filter {
                            // Per WHATWG DOM: attributeFilter only matches when namespace is null
                            // and local name is in filter.
                            attribute_namespace.is_none()
                                && attribute_name.is_some_and(|name| filter.contains(name))
                        } else {
                            true
                        }
                    }
                };
                if !matches {
                    continue;
                }

                let wants_old = match kind {
                    MutationRecordType::Attributes => reg.options.attribute_old_value,
                    MutationRecordType::CharacterData => reg.options.character_data_old_value,
                    MutationRecordType::ChildList => false,
                };
                let entry = interested.entry(reg.observer_id).or_insert(None);
                if wants_old && entry.is_none() {
                    *entry = old_value.clone();
                }
            }
        }
    }
}

// ----------------------------------------------------------------------------
// React 18 / Next.js SSR Hydration Marker & Streaming Suspense Compatibility
// ----------------------------------------------------------------------------

/// Recognized React 18 / Next.js streaming SSR comment & element marker kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HydrationMarkerKind {
    /// `<!--$-->`: resolved SSR Suspense boundary start.
    SuspenseStart,
    /// `<!--$?-->`: pending SSR Suspense fallback boundary awaiting streamed `$RC(...)` swap.
    SuspensePending,
    /// `<!--$!-->`: client-rendered or errored SSR Suspense boundary.
    SuspenseClientFallback,
    /// `<!--/$-->`: closing marker for a Suspense boundary.
    SuspenseEnd,
    /// `<!-- -->`: React text node separator comment preventing adjacent text coalescing.
    TextSeparator,
    /// `<template id="B:...">`: Next.js / React streaming placeholder template.
    StreamingTemplatePlaceholder,
    /// `<div hidden id="S:...">`: Next.js / React streamed replacement segment.
    StreamingHiddenSegment,
}

/// Parses a DOM comment node's character data into a React 18 hydration marker kind.
pub fn parse_hydration_comment(comment_data: &str) -> Option<HydrationMarkerKind> {
    match comment_data {
        "$" => Some(HydrationMarkerKind::SuspenseStart),
        "$?" => Some(HydrationMarkerKind::SuspensePending),
        "$!" => Some(HydrationMarkerKind::SuspenseClientFallback),
        "/$" => Some(HydrationMarkerKind::SuspenseEnd),
        " " => Some(HydrationMarkerKind::TextSeparator),
        _ => None,
    }
}

/// Lifecycle state of a React 18 Suspense / hydration boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HydrationBoundaryState {
    /// Boundary rendered complete SSR markup (`<!--$--> ... <!--/$-->`).
    ServerRendered,
    /// Boundary rendered fallback markup (`<!--$?--> ... <!--/$-->`) awaiting streamed content.
    PendingFallback,
    /// Boundary fell back to client rendering (`<!--$!--> ... <!--/$-->`).
    ClientRendered,
    /// Boundary was successfully hydrated or swapped via `$RC(boundary, segment)`.
    Hydrated,
    /// Boundary encountered a hydration mismatch or unclosed marker.
    Mismatched,
}

/// Describes a discovered React 18 Suspense boundary in the DOM tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydrationBoundary {
    pub boundary_id: String,
    pub parent_node: DomNodeId,
    pub start_comment: DomNodeId,
    pub end_comment: Option<DomNodeId>,
    pub template_node: Option<DomNodeId>,
    pub state: HydrationBoundaryState,
    pub content_nodes: Vec<DomNodeId>,
    pub nesting_depth: usize,
}

/// Kind of mismatch detected during React 18 hydration validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HydrationMismatchKind {
    TagNameMismatch {
        expected_ssr: String,
        actual_client: String,
    },
    TextContentMismatch {
        expected_ssr: String,
        actual_client: String,
    },
    AttributeMismatch {
        attribute: String,
        expected_ssr: Option<String>,
        actual_client: Option<String>,
    },
    UnclosedSuspenseBoundary {
        start_comment: DomNodeId,
    },
    UnexpectedExternalMutation {
        target: DomNodeId,
        mutation_type: MutationRecordType,
    },
}

/// Detailed diagnostic report for a React 18 hydration mismatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydrationMismatchReport {
    pub node_id: DomNodeId,
    pub kind: HydrationMismatchKind,
    pub suppressed: bool,
}

/// Tracks React 18 / Next.js hydration comment boundaries, streaming `$RC` Suspense
/// swaps, and external `MutationObserver` interference detection.
#[derive(Debug, Default)]
pub struct HydrationBoundaryTracker {
    boundaries: BTreeMap<String, HydrationBoundary>,
    boundary_comment_nodes: HashSet<DomNodeId>,
    text_separator_nodes: HashSet<DomNodeId>,
    mismatches: Vec<HydrationMismatchReport>,
    hydration_complete: bool,
}

impl HydrationBoundaryTracker {
    /// Creates a new `HydrationBoundaryTracker`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans `tree` to discover all React 18 Suspense comment boundaries (`<!--$-->`,
    /// `<!--$?-->`, `<!--$!-->`, `<!--/$-->`), text separators (`<!-- -->`), and
    /// Next.js streaming template placeholders (`<template id="B:...">`).
    pub fn scan_tree(&mut self, tree: &DomTreeSnapshot) -> usize {
        self.boundaries.clear();
        self.boundary_comment_nodes.clear();
        self.text_separator_nodes.clear();

        let Some(root_id) = tree.root_id() else {
            return 0;
        };
        let all_nodes = tree.subtree_preorder(root_id);
        let mut auto_boundary_counter = 0usize;

        for parent_id in all_nodes {
            let Some(parent) = tree.get(parent_id) else {
                continue;
            };
            if parent.children.is_empty() {
                continue;
            }

            let mut open_stack: Vec<HydrationBoundary> = Vec::new();
            for &child_id in &parent.children {
                let Some(child) = tree.get(child_id) else {
                    continue;
                };
                if child.kind == DomNodeKind::Comment {
                    if let Some(data) = child.character_data.as_deref() {
                        match parse_hydration_comment(data) {
                            Some(
                                marker @ (HydrationMarkerKind::SuspenseStart
                                | HydrationMarkerKind::SuspensePending
                                | HydrationMarkerKind::SuspenseClientFallback),
                            ) => {
                                self.boundary_comment_nodes.insert(child_id);
                                let state = match marker {
                                    HydrationMarkerKind::SuspenseStart => {
                                        HydrationBoundaryState::ServerRendered
                                    }
                                    HydrationMarkerKind::SuspensePending => {
                                        HydrationBoundaryState::PendingFallback
                                    }
                                    _ => HydrationBoundaryState::ClientRendered,
                                };
                                let boundary_id = format!("B:auto-{auto_boundary_counter}");
                                auto_boundary_counter += 1;
                                open_stack.push(HydrationBoundary {
                                    boundary_id,
                                    parent_node: parent_id,
                                    start_comment: child_id,
                                    end_comment: None,
                                    template_node: None,
                                    state,
                                    content_nodes: Vec::new(),
                                    nesting_depth: open_stack.len(),
                                });
                                continue;
                            }
                            Some(HydrationMarkerKind::SuspenseEnd) => {
                                self.boundary_comment_nodes.insert(child_id);
                                if let Some(mut closed) = open_stack.pop() {
                                    closed.end_comment = Some(child_id);
                                    self.boundaries.insert(closed.boundary_id.clone(), closed);
                                }
                                continue;
                            }
                            Some(HydrationMarkerKind::TextSeparator) => {
                                self.text_separator_nodes.insert(child_id);
                            }
                            _ => {}
                        }
                    }
                }

                // If inside an open Suspense boundary, check for `<template id="B:...">`
                // and record content nodes.
                if let Some(top) = open_stack.last_mut() {
                    if child.kind == DomNodeKind::Element
                        && child.tag_name.as_deref() == Some("template")
                    {
                        if let Some(tmpl_id) = child.attributes.get("id") {
                            if tmpl_id.starts_with("B:") {
                                top.boundary_id = tmpl_id.clone();
                                top.template_node = Some(child_id);
                            }
                        }
                    }
                    top.content_nodes.push(child_id);
                }
            }

            // Any unclosed boundaries at end of parent's children are reported as mismatches.
            for mut unclosed in open_stack {
                unclosed.state = HydrationBoundaryState::Mismatched;
                self.mismatches.push(HydrationMismatchReport {
                    node_id: unclosed.start_comment,
                    kind: HydrationMismatchKind::UnclosedSuspenseBoundary {
                        start_comment: unclosed.start_comment,
                    },
                    suppressed: false,
                });
                self.boundaries.insert(unclosed.boundary_id.clone(), unclosed);
            }
        }

        self.boundaries.len()
    }

    /// Executes a React 18 / Next.js streaming Suspense swap (`$RC(boundary_id, segment_id)`):
    /// removes fallback nodes between `<!--$?-->` and `<!--/$-->`, moves children of
    /// `segment_node` into place while preserving React comment markers, updates `<!--$?-->`
    /// to `<!--$-->`, and queues spec-accurate `MutationObserver` records.
    pub fn resolve_suspense_boundary(
        &mut self,
        boundary_id: &str,
        segment_node: DomNodeId,
        tree: &mut DomTreeSnapshot,
        mutations: &mut MutationObserverRegistry,
    ) -> Result<Vec<DomNodeId>, String> {
        let boundary = self
            .boundaries
            .get(boundary_id)
            .cloned()
            .ok_or_else(|| format!("Suspense boundary '{boundary_id}' not found"))?;
        let end_comment = boundary
            .end_comment
            .ok_or_else(|| format!("Suspense boundary '{boundary_id}' has no closing <!--/$-->"))?;

        let parent_id = boundary.parent_node;
        let parent_ancestors = tree.ancestors(parent_id);

        // 1. Remove fallback nodes between start_comment and end_comment.
        let mut removed = Vec::new();
        for &node_id in &boundary.content_nodes {
            if let Some((prev, next)) = tree.remove_child(parent_id, node_id) {
                removed.push(node_id);
                mutations.queue_child_list_mutation(
                    parent_id,
                    &parent_ancestors,
                    Vec::new(),
                    vec![node_id],
                    prev,
                    next,
                );
            }
        }

        // 2. Move children from hidden streamed segment `<div hidden id="S:...">` before `end_comment`.
        let segment_children: Vec<DomNodeId> = tree
            .get(segment_node)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        let mut inserted = Vec::new();
        for child_id in segment_children {
            if let Some((prev, next)) = tree.insert_before(parent_id, child_id, Some(end_comment)) {
                inserted.push(child_id);
                mutations.queue_child_list_mutation(
                    parent_id,
                    &parent_ancestors,
                    vec![child_id],
                    Vec::new(),
                    prev,
                    next,
                );
            }
        }

        // 3. Upgrade `<!--$?-->` comment data to `<!--$-->` (resolved).
        let comment_ancestors = tree.ancestors(boundary.start_comment);
        if let Some(old_data) = tree.set_character_data(boundary.start_comment, "$") {
            mutations.queue_character_data_mutation(
                boundary.start_comment,
                &comment_ancestors,
                old_data,
            );
        }

        // 4. Update tracked boundary state.
        if let Some(b) = self.boundaries.get_mut(boundary_id) {
            b.state = HydrationBoundaryState::Hydrated;
            b.content_nodes = inserted.clone();
            b.template_node = None;
        }

        Ok(inserted)
    }

    /// Validates an SSR DOM node against React client VDOM expectations, honoring
    /// `suppressHydrationWarning` (e.g. for timestamps or locale strings).
    pub fn validate_hydration_node(
        &mut self,
        tree: &DomTreeSnapshot,
        node_id: DomNodeId,
        expected_client_tag: Option<&str>,
        expected_client_text: Option<&str>,
        expected_client_attrs: &BTreeMap<String, String>,
        suppress_hydration_warning: bool,
    ) -> Vec<HydrationMismatchReport> {
        let mut local_reports = Vec::new();
        let Some(node) = tree.get(node_id) else {
            return local_reports;
        };

        if let (Some(ssr_tag), Some(client_tag)) = (node.tag_name.as_deref(), expected_client_tag) {
            if !ssr_tag.eq_ignore_ascii_case(client_tag) {
                let report = HydrationMismatchReport {
                    node_id,
                    kind: HydrationMismatchKind::TagNameMismatch {
                        expected_ssr: ssr_tag.to_string(),
                        actual_client: client_tag.to_ascii_lowercase(),
                    },
                    suppressed: false, // Tag mismatches cannot be suppressed in React 18.
                };
                local_reports.push(report);
            }
        }

        if let (Some(ssr_text), Some(client_text)) =
            (node.character_data.as_deref(), expected_client_text)
        {
            if ssr_text != client_text {
                let report = HydrationMismatchReport {
                    node_id,
                    kind: HydrationMismatchKind::TextContentMismatch {
                        expected_ssr: ssr_text.to_string(),
                        actual_client: client_text.to_string(),
                    },
                    suppressed: suppress_hydration_warning,
                };
                local_reports.push(report);
            }
        }

        for (attr_name, client_val) in expected_client_attrs {
            let ssr_val = node.attributes.get(attr_name);
            if ssr_val != Some(client_val) {
                let report = HydrationMismatchReport {
                    node_id,
                    kind: HydrationMismatchKind::AttributeMismatch {
                        attribute: attr_name.clone(),
                        expected_ssr: ssr_val.cloned(),
                        actual_client: Some(client_val.clone()),
                    },
                    suppressed: suppress_hydration_warning,
                };
                local_reports.push(report);
            }
        }

        self.mismatches.extend(local_reports.iter().cloned());
        local_reports
    }

    /// Checks whether a `MutationRecord` interferes with an active React hydration
    /// comment boundary (e.g. a third-party script mutating a `<!--$-->` or `<!-- -->` node
    /// before hydration finishes).
    pub fn check_mutation_interference(
        &mut self,
        record: &MutationRecord,
    ) -> Option<HydrationMismatchReport> {
        if self.hydration_complete {
            return None;
        }
        let touches_marker = self.boundary_comment_nodes.contains(&record.target)
            || self.text_separator_nodes.contains(&record.target)
            || record
                .removed_nodes
                .iter()
                .any(|n| self.boundary_comment_nodes.contains(n) || self.text_separator_nodes.contains(n));
        if touches_marker {
            let report = HydrationMismatchReport {
                node_id: record.target,
                kind: HydrationMismatchKind::UnexpectedExternalMutation {
                    target: record.target,
                    mutation_type: record.record_type,
                },
                suppressed: false,
            };
            self.mismatches.push(report.clone());
            return Some(report);
        }
        None
    }

    /// Marks hydration as complete for the document.
    pub fn mark_hydration_complete(&mut self) {
        self.hydration_complete = true;
    }

    /// Returns `true` if hydration has been marked complete.
    pub fn is_hydration_complete(&self) -> bool {
        self.hydration_complete
    }

    /// Returns a discovered boundary by ID.
    pub fn get_boundary(&self, boundary_id: &str) -> Option<&HydrationBoundary> {
        self.boundaries.get(boundary_id)
    }

    /// Returns all discovered boundaries.
    pub fn boundaries(&self) -> &BTreeMap<String, HydrationBoundary> {
        &self.boundaries
    }

    /// Returns all discovered React text separator comment nodes (`<!-- -->`).
    pub fn text_separator_nodes(&self) -> &HashSet<DomNodeId> {
        &self.text_separator_nodes
    }

    /// Returns all recorded hydration mismatches.
    pub fn mismatches(&self) -> &[HydrationMismatchReport] {
        &self.mismatches
    }
}

// ============================================================================
// Section 3: F-02 ImageLoadLifecycleManager & ScriptLoadCoordinator
// ============================================================================

/// HTML `loading` attribute for `<img>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageLoadingMode {
    #[default]
    Eager,
    Lazy,
}

impl ImageLoadingMode {
    pub fn from_attr(value: &str) -> Self {
        if value.eq_ignore_ascii_case("lazy") {
            Self::Lazy
        } else {
            Self::Eager
        }
    }
}

/// HTML `decoding` attribute for `<img>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageDecodingMode {
    #[default]
    Auto,
    Sync,
    Async,
}

impl ImageDecodingMode {
    pub fn from_attr(value: &str) -> Self {
        if value.eq_ignore_ascii_case("sync") {
            Self::Sync
        } else if value.eq_ignore_ascii_case("async") {
            Self::Async
        } else {
            Self::Auto
        }
    }
}

/// HTML `crossorigin` attribute for `<img>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageCrossOrigin {
    #[default]
    None,
    Anonymous,
    UseCredentials,
}

/// HTML `fetchpriority` attribute for `<img>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageFetchPriority {
    #[default]
    Auto,
    High,
    Low,
}

/// HTML Living Standard §4.8.4.3.1 image request state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageReadyState {
    #[default]
    Unavailable,
    PartiallyAvailable,
    CompletelyAvailable,
    Broken,
}

/// Error returned when `HTMLImageElement.decode()` rejects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDecodeError {
    /// Image has no source URL or was reset before decode completed.
    EmptySource,
    /// Network fetch failed or returned an HTTP error.
    NetworkError(String),
    /// Image data could not be decoded (`EncodingError` per HTML spec).
    EncodingError(String),
    /// Source changed while decode was pending (stale generation).
    SourceChanged,
}

impl fmt::Display for ImageDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySource => write!(f, "EncodingError: image has no source URL"),
            Self::NetworkError(msg) => write!(f, "EncodingError: image fetch failed: {msg}"),
            Self::EncodingError(msg) => write!(f, "EncodingError: {msg}"),
            Self::SourceChanged => {
                write!(f, "EncodingError: image source changed before decode completed")
            }
        }
    }
}

impl std::error::Error for ImageDecodeError {}

/// Settlement state of a `HTMLImageElement.decode()` promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodePromiseState {
    Pending,
    Resolved,
    Rejected(ImageDecodeError),
}

/// A parsed candidate entry from an HTML `srcset` attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageSourceCandidate {
    pub url: String,
    pub width_descriptor: Option<u32>,
    pub density_descriptor: Option<f64>,
}

/// Parses an HTML `srcset` attribute string into candidate entries per HTML §4.8.4.3.6.
pub fn parse_srcset(raw: &str) -> Vec<ImageSourceCandidate> {
    let mut candidates = Vec::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return candidates;
    }

    // Split candidates carefully: URLs may contain commas only inside query strings if no
    // whitespace follows, whereas srcset candidates are separated by commas after descriptors
    // or trailing commas after bare URLs.
    let bytes = trimmed.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        // Skip leading whitespace and commas.
        while idx < bytes.len() && (bytes[idx].is_ascii_whitespace() || bytes[idx] == b',') {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }

        // Collect URL until ASCII whitespace.
        let url_start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let mut url_str = trimmed[url_start..idx].to_string();

        // If URL ends with a comma, strip trailing commas and treat as 1x candidate.
        if url_str.ends_with(',') {
            while url_str.ends_with(',') {
                url_str.pop();
            }
            if !url_str.is_empty() {
                candidates.push(ImageSourceCandidate {
                    url: url_str,
                    width_descriptor: None,
                    density_descriptor: Some(1.0),
                });
            }
            continue;
        }

        // Skip whitespace before optional descriptor.
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }

        // Collect descriptors until next comma.
        let desc_start = idx;
        while idx < bytes.len() && bytes[idx] != b',' {
            idx += 1;
        }
        let desc_str = trimmed[desc_start..idx].trim();
        if idx < bytes.len() && bytes[idx] == b',' {
            idx += 1;
        }

        let mut width_descriptor = None;
        let mut density_descriptor = None;
        let mut valid = true;

        if desc_str.is_empty() {
            density_descriptor = Some(1.0);
        } else {
            let tokens: Vec<&str> = desc_str.split_ascii_whitespace().collect();
            if tokens.len() != 1 {
                valid = false;
            } else {
                let tok = tokens[0];
                if let Some(w_str) = tok.strip_suffix('w') {
                    match w_str.parse::<u32>() {
                        Ok(w) if w > 0 => width_descriptor = Some(w),
                        _ => valid = false,
                    }
                } else if let Some(x_str) = tok.strip_suffix('x') {
                    match x_str.parse::<f64>() {
                        Ok(x) if x.is_finite() && x > 0.0 => density_descriptor = Some(x),
                        _ => valid = false,
                    }
                } else {
                    valid = false;
                }
            }
        }

        if valid && !url_str.is_empty() {
            candidates.push(ImageSourceCandidate {
                url: url_str,
                width_descriptor,
                density_descriptor,
            });
        }
    }

    candidates
}

/// Selects the best image source URL from `srcset` candidates given `viewport_width`,
/// `device_pixel_ratio`, and an optional fallback `src`.
pub fn select_best_image_source(
    src: &str,
    srcset: &str,
    target_css_width: f64,
    device_pixel_ratio: f64,
) -> String {
    let candidates = parse_srcset(srcset);
    if candidates.is_empty() {
        return src.to_string();
    }
    let dpr = if device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 {
        device_pixel_ratio
    } else {
        1.0
    };
    let effective_width = if target_css_width.is_finite() && target_css_width > 0.0 {
        target_css_width
    } else {
        800.0
    };

    // Compute effective density for every candidate and pick the smallest candidate
    // with effective_density >= dpr, or the highest-density candidate if all are below dpr.
    let mut scored: Vec<(f64, &str)> = candidates
        .iter()
        .map(|c| {
            let eff_density = if let Some(w) = c.width_descriptor {
                f64::from(w) / effective_width
            } else {
                c.density_descriptor.unwrap_or(1.0)
            };
            (eff_density, c.url.as_str())
        })
        .collect();

    scored.sort_by(|a, b| a.0.total_cmp(&b.0));

    if let Some((_, url)) = scored.iter().find(|(d, _)| *d >= dpr) {
        (*url).to_string()
    } else if let Some((_, url)) = scored.last() {
        (*url).to_string()
    } else {
        src.to_string()
    }
}

/// Outbound fetch request emitted by [`ImageLoadLifecycleManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFetchRequest {
    pub image_id: ImageId,
    pub node_id: DomNodeId,
    pub url: String,
    pub generation: u64,
    pub cross_origin: ImageCrossOrigin,
    pub priority: ImageFetchPriority,
}

/// Lifecycle event emitted when an `<img>` finishes loading, errors, or settles `decode()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageLifecycleEvent {
    Load {
        image_id: ImageId,
        node_id: DomNodeId,
        current_src: String,
        natural_width: u32,
        natural_height: u32,
        callbacks: Vec<CallbackId>,
    },
    Error {
        image_id: ImageId,
        node_id: DomNodeId,
        attempted_src: String,
        reason: String,
        callbacks: Vec<CallbackId>,
    },
    DecodeResolved {
        image_id: ImageId,
        promise_id: DecodePromiseId,
    },
    DecodeRejected {
        image_id: ImageId,
        promise_id: DecodePromiseId,
        error: ImageDecodeError,
    },
}

/// Runtime state of a managed `HTMLImageElement`.
#[derive(Debug, Clone)]
pub struct ImageElementState {
    pub id: ImageId,
    pub node_id: DomNodeId,
    pub src: String,
    pub srcset: String,
    pub sizes: String,
    pub current_src: String,
    pub alt: String,
    pub loading: ImageLoadingMode,
    pub decoding: ImageDecodingMode,
    pub cross_origin: ImageCrossOrigin,
    pub fetch_priority: ImageFetchPriority,
    pub ready_state: ImageReadyState,
    pub complete: bool,
    pub natural_width: u32,
    pub natural_height: u32,
    pub decoded_bytes: usize,
    pub mime_type: Option<String>,
    pub in_viewport: bool,
    pub fetch_dispatched: bool,
    pub request_generation: u64,
    pub onload_callbacks: Vec<CallbackId>,
    pub onerror_callbacks: Vec<CallbackId>,
    pending_decode_promises: Vec<DecodePromiseId>,
}

impl ImageElementState {
    /// Returns whether this image currently blocks the document `window.onload` event.
    pub fn blocks_document_load(&self) -> bool {
        self.loading == ImageLoadingMode::Eager
            && !self.current_src.is_empty()
            && !self.complete
    }
}

/// Manages `<img>` element loading, `load`/`error` event dispatch, `complete`,
/// `naturalWidth`/`naturalHeight`, `srcset` selection, `loading="lazy"`, and `decode()` promises.
#[derive(Debug, Default)]
pub struct ImageLoadLifecycleManager {
    next_image_id: u64,
    next_promise_id: u64,
    viewport_width: f64,
    device_pixel_ratio: f64,
    images: BTreeMap<ImageId, ImageElementState>,
    node_to_image: HashMap<DomNodeId, ImageId>,
    decode_promises: HashMap<DecodePromiseId, DecodePromiseState>,
    outbound_fetches: VecDeque<ImageFetchRequest>,
    event_queue: VecDeque<ImageLifecycleEvent>,
}

impl ImageLoadLifecycleManager {
    /// Creates a new `ImageLoadLifecycleManager` with default viewport metrics (`1280px`, `1.0x`).
    pub fn new() -> Self {
        Self::with_viewport(1280.0, 1.0)
    }

    /// Creates a new `ImageLoadLifecycleManager` with explicit viewport width and DPR.
    pub fn with_viewport(viewport_width: f64, device_pixel_ratio: f64) -> Self {
        Self {
            next_image_id: 1,
            next_promise_id: 1,
            viewport_width,
            device_pixel_ratio,
            images: BTreeMap::new(),
            node_to_image: HashMap::new(),
            decode_promises: HashMap::new(),
            outbound_fetches: VecDeque::new(),
            event_queue: VecDeque::new(),
        }
    }

    /// Updates viewport width and device pixel ratio used for `srcset` selection.
    pub fn set_viewport_metrics(&mut self, viewport_width: f64, device_pixel_ratio: f64) {
        self.viewport_width = viewport_width;
        self.device_pixel_ratio = device_pixel_ratio;
    }

    /// Registers a new `<img>` element bound to `node_id`.
    ///
    /// Per HTML §4.8.4.3, an `<img>` with empty `src` and empty `srcset` initially has
    /// `complete == true`, `naturalWidth == 0`, `naturalHeight == 0`.
    pub fn register_image(&mut self, node_id: DomNodeId) -> ImageId {
        if let Some(&existing) = self.node_to_image.get(&node_id) {
            return existing;
        }
        let id = ImageId::new(self.next_image_id);
        self.next_image_id += 1;
        let state = ImageElementState {
            id,
            node_id,
            src: String::new(),
            srcset: String::new(),
            sizes: String::new(),
            current_src: String::new(),
            alt: String::new(),
            loading: ImageLoadingMode::Eager,
            decoding: ImageDecodingMode::Auto,
            cross_origin: ImageCrossOrigin::None,
            fetch_priority: ImageFetchPriority::Auto,
            ready_state: ImageReadyState::Unavailable,
            complete: true,
            natural_width: 0,
            natural_height: 0,
            decoded_bytes: 0,
            mime_type: None,
            in_viewport: false,
            fetch_dispatched: false,
            request_generation: 0,
            onload_callbacks: Vec::new(),
            onerror_callbacks: Vec::new(),
            pending_decode_promises: Vec::new(),
        };
        self.images.insert(id, state);
        self.node_to_image.insert(node_id, id);
        id
    }

    /// Looks up the `ImageId` associated with `node_id`.
    pub fn image_id_for_node(&self, node_id: DomNodeId) -> Option<ImageId> {
        self.node_to_image.get(&node_id).copied()
    }

    /// Returns an immutable reference to an image's state.
    pub fn get(&self, image_id: ImageId) -> Option<&ImageElementState> {
        self.images.get(&image_id)
    }

    /// Registers an `onload` callback on `image_id`.
    pub fn add_onload_callback(&mut self, image_id: ImageId, callback: CallbackId) {
        if let Some(img) = self.images.get_mut(&image_id) {
            if !img.onload_callbacks.contains(&callback) {
                img.onload_callbacks.push(callback);
            }
        }
    }

    /// Registers an `onerror` callback on `image_id`.
    pub fn add_onerror_callback(&mut self, image_id: ImageId, callback: CallbackId) {
        if let Some(img) = self.images.get_mut(&image_id) {
            if !img.onerror_callbacks.contains(&callback) {
                img.onerror_callbacks.push(callback);
            }
        }
    }

    /// Sets `loading="lazy"` or `loading="eager"` on `image_id`.
    pub fn set_loading_mode(&mut self, image_id: ImageId, mode: ImageLoadingMode) {
        let should_dispatch = if let Some(img) = self.images.get_mut(&image_id) {
            img.loading = mode;
            mode == ImageLoadingMode::Eager
                && !img.current_src.is_empty()
                && !img.fetch_dispatched
                && !img.complete
        } else {
            false
        };
        if should_dispatch {
            self.enqueue_fetch_if_needed(image_id);
        }
    }

    /// Sets `decoding`, `crossOrigin`, and `fetchPriority` attributes.
    pub fn configure_attributes(
        &mut self,
        image_id: ImageId,
        decoding: ImageDecodingMode,
        cross_origin: ImageCrossOrigin,
        fetch_priority: ImageFetchPriority,
    ) {
        if let Some(img) = self.images.get_mut(&image_id) {
            img.decoding = decoding;
            img.cross_origin = cross_origin;
            img.fetch_priority = fetch_priority;
        }
    }

    /// Sets the `src` attribute on `image_id` and triggers the HTML "update the image data" steps.
    pub fn set_src(&mut self, image_id: ImageId, src: impl Into<String>) {
        let src_str = src.into();
        if let Some(img) = self.images.get_mut(&image_id) {
            img.src = src_str;
        } else {
            return;
        }
        self.update_image_data(image_id);
    }

    /// Sets `srcset` and `sizes` attributes on `image_id` and re-runs candidate selection.
    pub fn set_srcset_and_sizes(
        &mut self,
        image_id: ImageId,
        srcset: impl Into<String>,
        sizes: impl Into<String>,
    ) {
        if let Some(img) = self.images.get_mut(&image_id) {
            img.srcset = srcset.into();
            img.sizes = sizes.into();
        } else {
            return;
        }
        self.update_image_data(image_id);
    }

    /// Notifies the manager that `image_id` entered or left the viewport (e.g. from
    /// [`IntersectionObserverEngine`]), triggering deferred `loading="lazy"` fetches.
    pub fn set_viewport_visibility(&mut self, image_id: ImageId, in_viewport: bool) {
        let should_dispatch = if let Some(img) = self.images.get_mut(&image_id) {
            img.in_viewport = in_viewport;
            in_viewport
                && img.loading == ImageLoadingMode::Lazy
                && !img.current_src.is_empty()
                && !img.fetch_dispatched
                && !img.complete
        } else {
            false
        };
        if should_dispatch {
            self.enqueue_fetch_if_needed(image_id);
        }
    }

    /// Implements `HTMLImageElement.decode()` returning a [`DecodePromiseId`].
    ///
    /// - If the image is already `CompletelyAvailable`, the promise resolves immediately.
    /// - If the image has an empty source or is `Broken`, the promise rejects immediately
    ///   with `EncodingError`.
    /// - If the image is still fetching (or lazy-deferred), the promise stays `Pending`
    ///   and settles when the fetch completes or errors. Calling `decode()` on a lazy
    ///   image also forces its fetch to start immediately per HTML spec.
    pub fn decode(&mut self, image_id: ImageId) -> DecodePromiseId {
        let promise_id = DecodePromiseId::new(self.next_promise_id);
        self.next_promise_id += 1;

        let Some(img) = self.images.get_mut(&image_id) else {
            self.decode_promises.insert(
                promise_id,
                DecodePromiseState::Rejected(ImageDecodeError::EmptySource),
            );
            return promise_id;
        };

        if img.current_src.is_empty() {
            let err = ImageDecodeError::EmptySource;
            self.decode_promises
                .insert(promise_id, DecodePromiseState::Rejected(err.clone()));
            self.event_queue.push_back(ImageLifecycleEvent::DecodeRejected {
                image_id,
                promise_id,
                error: err,
            });
            return promise_id;
        }

        match img.ready_state {
            ImageReadyState::CompletelyAvailable => {
                self.decode_promises
                    .insert(promise_id, DecodePromiseState::Resolved);
                self.event_queue.push_back(ImageLifecycleEvent::DecodeResolved {
                    image_id,
                    promise_id,
                });
            }
            ImageReadyState::Broken => {
                let err = ImageDecodeError::EncodingError(
                    "Cannot decode broken image resource".to_string(),
                );
                self.decode_promises
                    .insert(promise_id, DecodePromiseState::Rejected(err.clone()));
                self.event_queue.push_back(ImageLifecycleEvent::DecodeRejected {
                    image_id,
                    promise_id,
                    error: err,
                });
            }
            ImageReadyState::Unavailable | ImageReadyState::PartiallyAvailable => {
                self.decode_promises
                    .insert(promise_id, DecodePromiseState::Pending);
                img.pending_decode_promises.push(promise_id);
                let needs_fetch = !img.fetch_dispatched;
                if needs_fetch {
                    self.enqueue_fetch_if_needed(image_id);
                }
            }
        }

        promise_id
    }

    /// Queries the current settlement state of a `decode()` promise.
    pub fn decode_promise_state(&self, promise_id: DecodePromiseId) -> Option<&DecodePromiseState> {
        self.decode_promises.get(&promise_id)
    }

    /// Notifies the manager that the image network fetch & decode succeeded.
    ///
    /// Ignores stale completions whose `generation` does not match the image's current
    /// `request_generation`.
    pub fn notify_fetch_complete(
        &mut self,
        image_id: ImageId,
        generation: u64,
        natural_width: u32,
        natural_height: u32,
        decoded_bytes: usize,
        mime_type: Option<String>,
    ) -> bool {
        let Some(img) = self.images.get_mut(&image_id) else {
            return false;
        };
        if img.request_generation != generation {
            return false;
        }

        // Zero-dimension decoded images are treated as decode failures per HTML spec.
        if natural_width == 0 || natural_height == 0 {
            return self.notify_fetch_error(
                image_id,
                generation,
                "Decoded image has zero dimensions",
            );
        }

        img.ready_state = ImageReadyState::CompletelyAvailable;
        img.complete = true;
        img.natural_width = natural_width;
        img.natural_height = natural_height;
        img.decoded_bytes = decoded_bytes;
        img.mime_type = mime_type;

        let pending_promises: Vec<DecodePromiseId> = img.pending_decode_promises.drain(..).collect();
        let node_id = img.node_id;
        let current_src = img.current_src.clone();
        let callbacks = img.onload_callbacks.clone();

        for pid in pending_promises {
            self.decode_promises
                .insert(pid, DecodePromiseState::Resolved);
            self.event_queue.push_back(ImageLifecycleEvent::DecodeResolved {
                image_id,
                promise_id: pid,
            });
        }

        self.event_queue.push_back(ImageLifecycleEvent::Load {
            image_id,
            node_id,
            current_src,
            natural_width,
            natural_height,
            callbacks,
        });
        true
    }

    /// Notifies the manager that the image fetch or decode failed.
    ///
    /// Sets `complete = true`, `naturalWidth = 0`, `naturalHeight = 0`, rejects all
    /// pending `decode()` promises with `EncodingError`, and emits an `error` event.
    pub fn notify_fetch_error(
        &mut self,
        image_id: ImageId,
        generation: u64,
        reason: impl Into<String>,
    ) -> bool {
        let Some(img) = self.images.get_mut(&image_id) else {
            return false;
        };
        if img.request_generation != generation {
            return false;
        }

        let reason_str = reason.into();
        img.ready_state = ImageReadyState::Broken;
        img.complete = true;
        img.natural_width = 0;
        img.natural_height = 0;
        img.decoded_bytes = 0;

        let pending_promises: Vec<DecodePromiseId> = img.pending_decode_promises.drain(..).collect();
        let node_id = img.node_id;
        let attempted_src = img.current_src.clone();
        let callbacks = img.onerror_callbacks.clone();

        for pid in pending_promises {
            let err = ImageDecodeError::NetworkError(reason_str.clone());
            self.decode_promises
                .insert(pid, DecodePromiseState::Rejected(err.clone()));
            self.event_queue.push_back(ImageLifecycleEvent::DecodeRejected {
                image_id,
                promise_id: pid,
                error: err,
            });
        }

        self.event_queue.push_back(ImageLifecycleEvent::Error {
            image_id,
            node_id,
            attempted_src,
            reason: reason_str,
            callbacks,
        });
        true
    }

    /// Drains pending outbound image fetch requests for the network layer.
    pub fn drain_fetch_requests(&mut self) -> Vec<ImageFetchRequest> {
        self.outbound_fetches.drain(..).collect()
    }

    /// Drains emitted `load`, `error`, and `decode()` settlement events.
    pub fn drain_events(&mut self) -> Vec<ImageLifecycleEvent> {
        self.event_queue.drain(..).collect()
    }

    /// Returns `true` if any eager `<img>` is still in-flight (blocking `window.onload`).
    pub fn has_load_blocking_images(&self) -> bool {
        self.images.values().any(ImageElementState::blocks_document_load)
    }

    fn update_image_data(&mut self, image_id: ImageId) {
        let viewport_width = self.viewport_width;
        let dpr = self.device_pixel_ratio;

        let (selected_url, stale_promises) = {
            let Some(img) = self.images.get_mut(&image_id) else {
                return;
            };
            let selected = select_best_image_source(&img.src, &img.srcset, viewport_width, dpr);
            img.request_generation += 1;
            let stale: Vec<DecodePromiseId> = img.pending_decode_promises.drain(..).collect();

            if selected.is_empty() {
                img.current_src.clear();
                img.ready_state = ImageReadyState::Unavailable;
                img.complete = true;
                img.natural_width = 0;
                img.natural_height = 0;
                img.decoded_bytes = 0;
                img.fetch_dispatched = false;
            } else {
                img.current_src = selected.clone();
                img.ready_state = ImageReadyState::Unavailable;
                img.complete = false;
                img.natural_width = 0;
                img.natural_height = 0;
                img.decoded_bytes = 0;
                img.fetch_dispatched = false;
            }
            (selected, stale)
        };

        for pid in stale_promises {
            let err = ImageDecodeError::SourceChanged;
            self.decode_promises
                .insert(pid, DecodePromiseState::Rejected(err.clone()));
            self.event_queue.push_back(ImageLifecycleEvent::DecodeRejected {
                image_id,
                promise_id: pid,
                error: err,
            });
        }

        if selected_url.is_empty() {
            return;
        }

        let should_fetch_now = self
            .images
            .get(&image_id)
            .is_some_and(|img| img.loading == ImageLoadingMode::Eager || img.in_viewport);
        if should_fetch_now {
            self.enqueue_fetch_if_needed(image_id);
        }
    }

    fn enqueue_fetch_if_needed(&mut self, image_id: ImageId) {
        let Some(img) = self.images.get_mut(&image_id) else {
            return;
        };
        if img.fetch_dispatched || img.current_src.is_empty() {
            return;
        }
        img.fetch_dispatched = true;
        self.outbound_fetches.push_back(ImageFetchRequest {
            image_id: img.id,
            node_id: img.node_id,
            url: img.current_src.clone(),
            generation: img.request_generation,
            cross_origin: img.cross_origin,
            priority: img.fetch_priority,
        });
    }
}

// ----------------------------------------------------------------------------
// ScriptLoadCoordinator (HTML §4.12.1 <script> execution ordering)
// ----------------------------------------------------------------------------

/// Script type classification from the `<script type="...">` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScriptKind {
    #[default]
    Classic,
    Module,
    ImportMap,
    NomoduleClassic,
}

/// Execution scheduling mode derived from `<script>` attributes and insertion context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptExecutionMode {
    /// Inline classic script: executes synchronously upon discovery.
    InlineImmediate,
    /// Parser-inserted external classic script without `async`/`defer`: blocks HTML parser.
    ParserBlocking,
    /// `async` classic script (or dynamic external script with default `async = true`).
    Async,
    /// Parser-inserted `defer` classic script: executes in document order after DOM parsing.
    Defer,
    /// ES `type="module"` script without `async`: executes in document order after DOM parsing
    /// once its module dependency graph is fetched.
    ModuleDeferred,
    /// ES `type="module" async` script: executes as soon as its module dependency graph is fetched.
    ModuleAsync,
    /// Dynamically created external script with `script.async = false`: executes in insertion order.
    OrderedDynamic,
    /// Skipped script (e.g. `<script nomodule>` in a module-supporting engine).
    Skipped,
}

/// Lifecycle state of a managed `<script>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptState {
    Created,
    Fetching,
    FetchedWaitingForOrder,
    FetchedWaitingForDependencies,
    ReadyToExecute,
    Executing,
    Executed,
    Skipped,
    Failed(String),
}

/// Configuration for registering a `<script>` element with [`ScriptLoadCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRegistration {
    pub node_id: DomNodeId,
    pub kind: ScriptKind,
    pub src: Option<String>,
    pub inline_source: Option<String>,
    pub is_async: bool,
    pub is_defer: bool,
    pub is_nomodule: bool,
    pub parser_inserted: bool,
    pub integrity: Option<String>,
    pub nonce: Option<String>,
}

/// Runtime descriptor for a registered `<script>` element.
#[derive(Debug, Clone)]
pub struct ScriptDescriptor {
    pub id: ScriptId,
    pub node_id: DomNodeId,
    pub kind: ScriptKind,
    pub mode: ScriptExecutionMode,
    pub src: Option<String>,
    pub source_text: Option<String>,
    pub parser_inserted: bool,
    pub insertion_order: u64,
    pub pending_dependencies: HashSet<ScriptId>,
    pub onload_callbacks: Vec<CallbackId>,
    pub onerror_callbacks: Vec<CallbackId>,
    pub state: ScriptState,
}

/// Action returned by [`ScriptLoadCoordinator::next_ready_scripts`] instructing the JS
/// engine which scripts to evaluate in exact HTML spec order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptExecutionAction {
    pub script_id: ScriptId,
    pub node_id: DomNodeId,
    pub kind: ScriptKind,
    pub mode: ScriptExecutionMode,
    pub src: Option<String>,
    pub source_text: String,
}

/// Lifecycle event emitted when a `<script>` finishes execution or fails to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptLifecycleEvent {
    Load {
        script_id: ScriptId,
        node_id: DomNodeId,
        src: Option<String>,
        callbacks: Vec<CallbackId>,
    },
    Error {
        script_id: ScriptId,
        node_id: DomNodeId,
        src: Option<String>,
        reason: String,
        callbacks: Vec<CallbackId>,
    },
}

/// Coordinates `<script>` fetching, parser blocking, ES module dependency readiness,
/// `async` / `defer` / dynamic-ordered execution queues, and `onload`/`onerror` callbacks.
#[derive(Debug, Default)]
pub struct ScriptLoadCoordinator {
    next_script_id: u64,
    next_insertion_order: u64,
    scripts: BTreeMap<ScriptId, ScriptDescriptor>,
    /// Currently active parser-blocking script, if any.
    parser_blocking_script: Option<ScriptId>,
    /// Queue of parser-inserted `defer` and non-async `type="module"` scripts in document order.
    deferred_queue: VecDeque<ScriptId>,
    /// Queue of dynamically inserted scripts with `async = false` in insertion order.
    ordered_dynamic_queue: VecDeque<ScriptId>,
    /// Ready-to-execute async / inline scripts.
    immediate_ready_queue: VecDeque<ScriptId>,
    dom_parsing_complete: bool,
    executed_order: Vec<ScriptId>,
    event_queue: VecDeque<ScriptLifecycleEvent>,
}

impl ScriptLoadCoordinator {
    /// Creates a new `ScriptLoadCoordinator`.
    pub fn new() -> Self {
        Self {
            next_script_id: 1,
            next_insertion_order: 1,
            scripts: BTreeMap::new(),
            parser_blocking_script: None,
            deferred_queue: VecDeque::new(),
            ordered_dynamic_queue: VecDeque::new(),
            immediate_ready_queue: VecDeque::new(),
            dom_parsing_complete: false,
            executed_order: Vec::new(),
            event_queue: VecDeque::new(),
        }
    }

    /// Registers a `<script>` element and computes its HTML §4.12.1 execution mode.
    pub fn register_script(&mut self, reg: ScriptRegistration) -> ScriptId {
        let id = ScriptId::new(self.next_script_id);
        self.next_script_id += 1;
        let order = self.next_insertion_order;
        self.next_insertion_order += 1;

        let is_external = reg.src.is_some();
        let effective_kind = if reg.is_nomodule && reg.kind == ScriptKind::Classic {
            ScriptKind::NomoduleClassic
        } else {
            reg.kind
        };

        let mode = match effective_kind {
            ScriptKind::NomoduleClassic => ScriptExecutionMode::Skipped,
            ScriptKind::ImportMap => ScriptExecutionMode::InlineImmediate,
            ScriptKind::Module => {
                if reg.is_async {
                    ScriptExecutionMode::ModuleAsync
                } else {
                    ScriptExecutionMode::ModuleDeferred
                }
            }
            ScriptKind::Classic => {
                if !is_external {
                    ScriptExecutionMode::InlineImmediate
                } else if reg.parser_inserted {
                    if reg.is_async {
                        ScriptExecutionMode::Async
                    } else if reg.is_defer {
                        ScriptExecutionMode::Defer
                    } else {
                        ScriptExecutionMode::ParserBlocking
                    }
                } else if reg.is_async {
                    ScriptExecutionMode::Async
                } else {
                    ScriptExecutionMode::OrderedDynamic
                }
            }
        };

        let initial_state = match mode {
            ScriptExecutionMode::Skipped => ScriptState::Skipped,
            ScriptExecutionMode::InlineImmediate => ScriptState::ReadyToExecute,
            ScriptExecutionMode::ModuleDeferred if !is_external => {
                ScriptState::FetchedWaitingForOrder
            }
            ScriptExecutionMode::ModuleAsync if !is_external => ScriptState::ReadyToExecute,
            _ => ScriptState::Fetching,
        };

        let descriptor = ScriptDescriptor {
            id,
            node_id: reg.node_id,
            kind: effective_kind,
            mode,
            src: reg.src,
            source_text: reg.inline_source,
            parser_inserted: reg.parser_inserted,
            insertion_order: order,
            pending_dependencies: HashSet::new(),
            onload_callbacks: Vec::new(),
            onerror_callbacks: Vec::new(),
            state: initial_state.clone(),
        };
        self.scripts.insert(id, descriptor);

        match mode {
            ScriptExecutionMode::Skipped => {}
            ScriptExecutionMode::InlineImmediate => {
                self.immediate_ready_queue.push_back(id);
            }
            ScriptExecutionMode::ParserBlocking => {
                self.parser_blocking_script = Some(id);
            }
            ScriptExecutionMode::Defer | ScriptExecutionMode::ModuleDeferred => {
                self.deferred_queue.push_back(id);
            }
            ScriptExecutionMode::OrderedDynamic => {
                self.ordered_dynamic_queue.push_back(id);
            }
            ScriptExecutionMode::Async | ScriptExecutionMode::ModuleAsync => {
                if initial_state == ScriptState::ReadyToExecute {
                    self.immediate_ready_queue.push_back(id);
                }
            }
        }

        id
    }

    /// Declares an ES module dependency `dep_id` that must finish fetching before `script_id`
    /// can execute.
    pub fn add_module_dependency(&mut self, script_id: ScriptId, dep_id: ScriptId) {
        if let Some(script) = self.scripts.get_mut(&script_id) {
            script.pending_dependencies.insert(dep_id);
            if script.state == ScriptState::ReadyToExecute
                || script.state == ScriptState::FetchedWaitingForOrder
            {
                script.state = ScriptState::FetchedWaitingForDependencies;
            }
        }
    }

    /// Registers an `onload` callback on `script_id`.
    pub fn add_onload_callback(&mut self, script_id: ScriptId, callback: CallbackId) {
        if let Some(script) = self.scripts.get_mut(&script_id) {
            if !script.onload_callbacks.contains(&callback) {
                script.onload_callbacks.push(callback);
            }
        }
    }

    /// Registers an `onerror` callback on `script_id`.
    pub fn add_onerror_callback(&mut self, script_id: ScriptId, callback: CallbackId) {
        if let Some(script) = self.scripts.get_mut(&script_id) {
            if !script.onerror_callbacks.contains(&callback) {
                script.onerror_callbacks.push(callback);
            }
        }
    }

    /// Notifies the coordinator that `script_id`'s external source text has been fetched.
    pub fn notify_script_fetched(&mut self, script_id: ScriptId, source_text: impl Into<String>) {
        let mode = {
            let Some(script) = self.scripts.get_mut(&script_id) else {
                return;
            };
            script.source_text = Some(source_text.into());
            if !script.pending_dependencies.is_empty() {
                script.state = ScriptState::FetchedWaitingForDependencies;
                return;
            }
            script.mode
        };

        match mode {
            ScriptExecutionMode::ParserBlocking
            | ScriptExecutionMode::Async
            | ScriptExecutionMode::ModuleAsync => {
                if let Some(script) = self.scripts.get_mut(&script_id) {
                    script.state = ScriptState::ReadyToExecute;
                }
                if mode != ScriptExecutionMode::ParserBlocking {
                    self.immediate_ready_queue.push_back(script_id);
                }
            }
            ScriptExecutionMode::Defer
            | ScriptExecutionMode::ModuleDeferred
            | ScriptExecutionMode::OrderedDynamic => {
                if let Some(script) = self.scripts.get_mut(&script_id) {
                    script.state = ScriptState::FetchedWaitingForOrder;
                }
            }
            ScriptExecutionMode::InlineImmediate | ScriptExecutionMode::Skipped => {}
        }
    }

    /// Marks module dependency `dep_id` as fetched/resolved for all waiting parent modules.
    pub fn notify_module_dependency_ready(&mut self, dep_id: ScriptId) {
        let mut newly_ready = Vec::new();
        for script in self.scripts.values_mut() {
            if script.pending_dependencies.remove(&dep_id)
                && script.pending_dependencies.is_empty()
                && script.source_text.is_some()
                && script.state == ScriptState::FetchedWaitingForDependencies
            {
                match script.mode {
                    ScriptExecutionMode::ModuleAsync => {
                        script.state = ScriptState::ReadyToExecute;
                        newly_ready.push(script.id);
                    }
                    ScriptExecutionMode::ModuleDeferred => {
                        script.state = ScriptState::FetchedWaitingForOrder;
                    }
                    _ => {}
                }
            }
        }
        for id in newly_ready {
            self.immediate_ready_queue.push_back(id);
        }
    }

    /// Notifies the coordinator that fetching `script_id` failed (network or CORS/SRI error).
    pub fn notify_script_error(&mut self, script_id: ScriptId, reason: impl Into<String>) {
        let reason_str = reason.into();
        let (node_id, src, callbacks) = {
            let Some(script) = self.scripts.get_mut(&script_id) else {
                return;
            };
            script.state = ScriptState::Failed(reason_str.clone());
            (
                script.node_id,
                script.src.clone(),
                script.onerror_callbacks.clone(),
            )
        };

        if self.parser_blocking_script == Some(script_id) {
            self.parser_blocking_script = None;
        }

        // Remove failed script from ordered queues so subsequent scripts are not deadlocked.
        self.deferred_queue.retain(|&id| id != script_id);
        self.ordered_dynamic_queue.retain(|&id| id != script_id);
        self.immediate_ready_queue.retain(|&id| id != script_id);

        self.event_queue.push_back(ScriptLifecycleEvent::Error {
            script_id,
            node_id,
            src,
            reason: reason_str,
            callbacks,
        });
    }

    /// Signals that the HTML parser has reached EOF, releasing `defer` and `type="module"`
    /// scripts for in-order execution prior to `DOMContentLoaded`.
    pub fn notify_dom_parsing_complete(&mut self) {
        self.dom_parsing_complete = true;
    }

    /// Returns `true` if a parser-blocking `<script>` has not yet finished executing.
    pub fn is_parser_blocked(&self) -> bool {
        self.parser_blocking_script.is_some()
    }

    /// Returns `true` if HTML parsing is complete and all `defer` / `type="module"` scripts
    /// have finished executing or failed, allowing `DOMContentLoaded` to fire.
    pub fn can_fire_dom_content_loaded(&self) -> bool {
        self.dom_parsing_complete
            && self.parser_blocking_script.is_none()
            && self.deferred_queue.is_empty()
    }

    /// Pops and returns all scripts currently eligible to execute in strict HTML spec order.
    pub fn next_ready_scripts(&mut self) -> Vec<ScriptExecutionAction> {
        let mut ready = Vec::new();

        // 1. Parser-blocking script takes priority if fetched.
        if let Some(blocking_id) = self.parser_blocking_script {
            if let Some(action) = self.try_take_executable(blocking_id) {
                ready.push(action);
                return ready;
            }
        }

        // 2. Inline immediate and ready async / async-module scripts.
        while let Some(id) = self.immediate_ready_queue.pop_front() {
            if let Some(action) = self.try_take_executable(id) {
                ready.push(action);
            }
        }

        // 3. Dynamically inserted ordered scripts (`async = false`) — head-of-line in insertion order.
        while let Some(&front_id) = self.ordered_dynamic_queue.front() {
            let is_ready = self
                .scripts
                .get(&front_id)
                .is_some_and(|s| s.state == ScriptState::FetchedWaitingForOrder);
            if !is_ready {
                break;
            }
            self.ordered_dynamic_queue.pop_front();
            if let Some(action) = self.try_take_executable(front_id) {
                ready.push(action);
            }
        }

        // 4. Parser-deferred scripts (`defer` and non-async `type="module"`) once DOM parsing completes.
        if self.dom_parsing_complete && self.parser_blocking_script.is_none() {
            while let Some(&front_id) = self.deferred_queue.front() {
                let is_ready = self
                    .scripts
                    .get(&front_id)
                    .is_some_and(|s| s.state == ScriptState::FetchedWaitingForOrder);
                if !is_ready {
                    break;
                }
                self.deferred_queue.pop_front();
                if let Some(action) = self.try_take_executable(front_id) {
                    ready.push(action);
                }
            }
        }

        ready
    }

    /// Marks a script as having completed execution, unblocking the parser (if blocking)
    /// and emitting its `onload` event.
    pub fn mark_script_executed(&mut self, script_id: ScriptId) {
        let (node_id, src, callbacks, is_external) = {
            let Some(script) = self.scripts.get_mut(&script_id) else {
                return;
            };
            script.state = ScriptState::Executed;
            (
                script.node_id,
                script.src.clone(),
                script.onload_callbacks.clone(),
                script.src.is_some(),
            )
        };

        if self.parser_blocking_script == Some(script_id) {
            self.parser_blocking_script = None;
        }
        self.executed_order.push(script_id);

        // Per HTML spec, `load` fires on external scripts (and modules).
        if is_external || !callbacks.is_empty() {
            self.event_queue.push_back(ScriptLifecycleEvent::Load {
                script_id,
                node_id,
                src,
                callbacks,
            });
        }
    }

    /// Returns a script descriptor by ID.
    pub fn get(&self, script_id: ScriptId) -> Option<&ScriptDescriptor> {
        self.scripts.get(&script_id)
    }

    /// Returns the exact sequence of `ScriptId`s that have completed execution.
    pub fn executed_order(&self) -> &[ScriptId] {
        &self.executed_order
    }

    /// Drains emitted `onload` / `onerror` script lifecycle events.
    pub fn drain_events(&mut self) -> Vec<ScriptLifecycleEvent> {
        self.event_queue.drain(..).collect()
    }

    fn try_take_executable(&mut self, script_id: ScriptId) -> Option<ScriptExecutionAction> {
        let script = self.scripts.get_mut(&script_id)?;
        let can_run = matches!(
            script.state,
            ScriptState::ReadyToExecute | ScriptState::FetchedWaitingForOrder
        ) && script.pending_dependencies.is_empty();
        if !can_run {
            return None;
        }
        script.state = ScriptState::Executing;
        Some(ScriptExecutionAction {
            script_id: script.id,
            node_id: script.node_id,
            kind: script.kind,
            mode: script.mode,
            src: script.src.clone(),
            source_text: script.source_text.clone().unwrap_or_default(),
        })
    }
}

// ============================================================================
// Section 4: F-03 / F-08 SessionHistoryAndNavApi (HTML5 History + W3C Nav API)
// ============================================================================

/// Default maximum structured-clone state size for `history.pushState` / `navigation.navigate`
/// (16 MiB per HTML specification guidance).
pub const MAX_HISTORY_STATE_BYTES: usize = 16 * 1024 * 1024;

/// Parsed URL representation supporting same-origin checks, relative URL resolution,
/// and hash-only navigation detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNavUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl ParsedNavUrl {
    /// Parses an absolute URL (e.g. `https://example.com:8443/app/page?a=1#top`).
    pub fn parse_absolute(input: &str) -> Result<Self, NavigationError> {
        let trimmed = input.trim();
        let Some(scheme_end) = trimmed.find("://") else {
            return Err(NavigationError::SyntaxError(format!(
                "Invalid absolute URL '{input}'"
            )));
        };
        let scheme = trimmed[..scheme_end].to_ascii_lowercase();
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(NavigationError::SyntaxError(format!(
                "Invalid URL scheme in '{input}'"
            )));
        }

        let rest = &trimmed[scheme_end + 3..];
        let (before_frag, fragment) = match rest.find('#') {
            Some(idx) => (&rest[..idx], Some(rest[idx + 1..].to_string())),
            None => (rest, None),
        };
        let (before_query, query) = match before_frag.find('?') {
            Some(idx) => (&before_frag[..idx], Some(before_frag[idx + 1..].to_string())),
            None => (before_frag, None),
        };
        let (authority, raw_path) = match before_query.find('/') {
            Some(idx) => (&before_query[..idx], &before_query[idx..]),
            None => (before_query, "/"),
        };

        // Strip optional userinfo (`user:pass@host`).
        let host_port = match authority.rfind('@') {
            Some(idx) => &authority[idx + 1..],
            None => authority,
        };

        let (host, port) = if host_port.starts_with('[') {
            // IPv6 literal `[::1]:8080`
            let Some(close_bracket) = host_port.find(']') else {
                return Err(NavigationError::SyntaxError(format!(
                    "Unclosed IPv6 host in '{input}'"
                )));
            };
            let h = host_port[..=close_bracket].to_ascii_lowercase();
            let tail = &host_port[close_bracket + 1..];
            let p = if let Some(p_str) = tail.strip_prefix(':') {
                Some(p_str.parse::<u16>().map_err(|_| {
                    NavigationError::SyntaxError(format!("Invalid port in '{input}'"))
                })?)
            } else {
                None
            };
            (h, p)
        } else if let Some(colon) = host_port.rfind(':') {
            let h = host_port[..colon].to_ascii_lowercase();
            let p_str = &host_port[colon + 1..];
            let p = if p_str.is_empty() {
                None
            } else {
                Some(p_str.parse::<u16>().map_err(|_| {
                    NavigationError::SyntaxError(format!("Invalid port in '{input}'"))
                })?)
            };
            (h, p)
        } else {
            (host_port.to_ascii_lowercase(), None)
        };

        if host.is_empty() && scheme != "file" && scheme != "about" {
            return Err(NavigationError::SyntaxError(format!(
                "Missing host in URL '{input}'"
            )));
        }

        let normalized_port = match (scheme.as_str(), port) {
            ("http", Some(80)) | ("https", Some(443)) | ("ws", Some(80)) | ("wss", Some(443)) => {
                None
            }
            _ => port,
        };

        let path = normalize_dot_segments(raw_path);

        Ok(Self {
            scheme,
            host,
            port: normalized_port,
            path,
            query,
            fragment,
        })
    }

    /// Resolves a relative or absolute URL reference against `base`.
    pub fn resolve(base: &ParsedNavUrl, input: &str) -> Result<Self, NavigationError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(base.clone());
        }
        if trimmed.contains("://") {
            return Self::parse_absolute(trimmed);
        }
        if let Some(scheme_rel) = trimmed.strip_prefix("//") {
            return Self::parse_absolute(&format!("{}://{scheme_rel}", base.scheme));
        }

        if let Some(frag) = trimmed.strip_prefix('#') {
            let mut out = base.clone();
            out.fragment = Some(frag.to_string());
            return Ok(out);
        }

        if let Some(q_and_frag) = trimmed.strip_prefix('?') {
            let (q, f) = match q_and_frag.find('#') {
                Some(idx) => (
                    Some(q_and_frag[..idx].to_string()),
                    Some(q_and_frag[idx + 1..].to_string()),
                ),
                None => (Some(q_and_frag.to_string()), None),
            };
            let mut out = base.clone();
            out.query = q;
            out.fragment = f;
            return Ok(out);
        }

        let (before_frag, fragment) = match trimmed.find('#') {
            Some(idx) => (&trimmed[..idx], Some(trimmed[idx + 1..].to_string())),
            None => (trimmed, None),
        };
        let (path_part, query) = match before_frag.find('?') {
            Some(idx) => (
                &before_frag[..idx],
                Some(before_frag[idx + 1..].to_string()),
            ),
            None => (before_frag, None),
        };

        let merged_path = if path_part.starts_with('/') {
            normalize_dot_segments(path_part)
        } else {
            let base_dir = match base.path.rfind('/') {
                Some(idx) => &base.path[..=idx],
                None => "/",
            };
            normalize_dot_segments(&format!("{base_dir}{path_part}"))
        };

        Ok(Self {
            scheme: base.scheme.clone(),
            host: base.host.clone(),
            port: base.port,
            path: merged_path,
            query,
            fragment,
        })
    }

    /// Returns the serialized origin tuple (`scheme://host[:port]`).
    pub fn origin(&self) -> String {
        match self.port {
            Some(p) => format!("{}://{}:{}", self.scheme, self.host, p),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Returns `true` if `self` and `other` share the exact same origin `(scheme, host, port)`.
    pub fn is_same_origin(&self, other: &ParsedNavUrl) -> bool {
        self.scheme == other.scheme && self.host == other.host && self.port == other.port
    }

    /// Returns `true` if `self` and `other` are identical except for their `#fragment`.
    pub fn is_hash_change_from(&self, other: &ParsedNavUrl) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.port == other.port
            && self.path == other.path
            && self.query == other.query
            && self.fragment != other.fragment
    }

    /// Serializes the URL back to its canonical string representation.
    pub fn serialize(&self) -> String {
        let mut s = self.origin();
        s.push_str(&self.path);
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        if let Some(f) = &self.fragment {
            s.push('#');
            s.push_str(f);
        }
        s
    }
}

fn normalize_dot_segments(raw_path: &str) -> String {
    let trailing_slash = raw_path.ends_with('/') || raw_path.ends_with("/.") || raw_path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_string()
    } else {
        let mut out = String::from("/");
        out.push_str(&stack.join("/"));
        if trailing_slash && !out.ends_with('/') {
            out.push('/');
        }
        out
    }
}

/// Errors produced by `history.*` and `navigation.*` APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationError {
    /// Cross-origin URL passed to `history.pushState`/`replaceState` or illegal `intercept()`.
    SecurityError(String),
    /// Invalid URL syntax.
    SyntaxError(String),
    /// State object failed structured clone or exceeded size limits.
    DataCloneError(String),
    /// Invalid state (e.g. calling `NavigateEvent::intercept()` when `can_intercept == false`,
    /// or `traverseTo(unknown_key)`).
    InvalidStateError(String),
    /// Navigation was aborted by a newer navigation or `preventDefault()`.
    AbortError(String),
}

impl fmt::Display for NavigationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecurityError(m) => write!(f, "SecurityError: {m}"),
            Self::SyntaxError(m) => write!(f, "SyntaxError: {m}"),
            Self::DataCloneError(m) => write!(f, "DataCloneError: {m}"),
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
            Self::AbortError(m) => write!(f, "AbortError: {m}"),
        }
    }
}

impl std::error::Error for NavigationError {}

/// HTML5 `history.scrollRestoration` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollRestoration {
    #[default]
    Auto,
    Manual,
}

impl ScrollRestoration {
    pub fn from_str_value(val: &str) -> Option<Self> {
        match val {
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

/// W3C Navigation API `NavigationType` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavigationType {
    Push,
    Replace,
    Reload,
    Traverse,
}

impl NavigationType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Replace => "replace",
            Self::Reload => "reload",
            Self::Traverse => "traverse",
        }
    }
}

/// W3C Navigation API `NavigationHistoryBehavior` option for `navigation.navigate()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NavigationHistoryBehavior {
    #[default]
    Auto,
    Push,
    Replace,
}

/// W3C Navigation API `NavigationFocusReset` option for `NavigateEvent::intercept()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NavigationFocusReset {
    #[default]
    AfterTransition,
    Manual,
}

/// W3C Navigation API `NavigationScrollBehavior` option for `NavigateEvent::intercept()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NavigationScrollBehavior {
    #[default]
    AfterTransition,
    Manual,
}

/// Options dictionary for `navigation.navigate(url, options)`.
#[derive(Debug, Clone, Default)]
pub struct NavigateOptions {
    pub state: StructuredValue,
    pub info: StructuredValue,
    pub history: NavigationHistoryBehavior,
}

/// Options dictionary for `navigation.reload(options)`.
#[derive(Debug, Clone, Default)]
pub struct NavigationReloadOptions {
    pub state: Option<StructuredValue>,
    pub info: StructuredValue,
}

/// Options dictionary for `navigation.traverseTo(key, options)`, `back()`, and `forward()`.
#[derive(Debug, Clone, Default)]
pub struct NavigationOptions {
    pub info: StructuredValue,
}

/// Options dictionary for `NavigateEvent::intercept(options)`.
#[derive(Debug, Clone, Default)]
pub struct InterceptOptions {
    pub handler_id: Option<CallbackId>,
    pub focus_reset: NavigationFocusReset,
    pub scroll: NavigationScrollBehavior,
}

/// W3C Navigation API `NavigationHistoryEntry`.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationHistoryEntry {
    pub id: NavigationEntryId,
    pub key: NavigationKey,
    pub url: String,
    pub index: usize,
    pub same_document: bool,
    /// `history.state` (HTML5 classic state).
    pub history_state: StructuredValue,
    /// `NavigationHistoryEntry.getState()` (W3C Navigation API isolated state).
    pub nav_state: StructuredValue,
    pub scroll_position: (f64, f64),
    pub scroll_restoration: ScrollRestoration,
}

impl NavigationHistoryEntry {
    /// Returns a structured clone of the W3C Navigation API entry state (`entry.getState()`).
    pub fn get_state(&self) -> StructuredValue {
        self.nav_state.clone()
    }
}

/// W3C Navigation API `NavigationDestination` attached to a [`NavigateEvent`].
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationDestination {
    pub url: String,
    pub key: Option<NavigationKey>,
    pub id: Option<NavigationEntryId>,
    pub index: isize,
    pub same_document: bool,
    pub state: StructuredValue,
}

/// W3C Navigation API `NavigateEvent` dispatched synchronously before committing a navigation.
#[derive(Debug, Clone)]
pub struct NavigateEvent {
    pub transition_id: u64,
    pub navigation_type: NavigationType,
    pub destination: NavigationDestination,
    pub can_intercept: bool,
    pub user_initiated: bool,
    pub hash_change: bool,
    pub download_request: Option<String>,
    pub form_data: Option<BTreeMap<String, String>>,
    pub info: StructuredValue,
    pub has_ua_visual_transition: bool,
    pub cancelable: bool,
    pub default_prevented: bool,
    pub intercepted: bool,
    pub intercept_handlers: Vec<InterceptOptions>,
    pub manual_scroll_invoked: bool,
    pub signal_aborted: bool,
}

impl NavigateEvent {
    /// Cancels the navigation (`event.preventDefault()`) if cancelable.
    pub fn prevent_default(&mut self) {
        if self.cancelable {
            self.default_prevented = true;
        }
    }

    /// Intercepts the navigation for single-page app handling (`event.intercept(options)`).
    pub fn intercept(&mut self, options: InterceptOptions) -> Result<(), NavigationError> {
        if !self.can_intercept {
            return Err(NavigationError::SecurityError(
                "Cannot intercept a cross-origin or non-interceptable navigation".to_string(),
            ));
        }
        if self.default_prevented {
            return Err(NavigationError::InvalidStateError(
                "Cannot intercept a canceled NavigateEvent".to_string(),
            ));
        }
        if self.signal_aborted {
            return Err(NavigationError::AbortError(
                "Cannot intercept an aborted NavigateEvent".to_string(),
            ));
        }
        self.intercepted = true;
        self.intercept_handlers.push(options);
        Ok(())
    }

    /// Manually triggers scroll restoration inside an intercepted `NavigateEvent` handler.
    pub fn scroll(&mut self) -> Result<(), NavigationError> {
        if !self.intercepted {
            return Err(NavigationError::InvalidStateError(
                "NavigateEvent.scroll() may only be called after intercept()".to_string(),
            ));
        }
        if self.manual_scroll_invoked {
            return Err(NavigationError::InvalidStateError(
                "NavigateEvent.scroll() has already been called".to_string(),
            ));
        }
        self.manual_scroll_invoked = true;
        Ok(())
    }
}

/// Settlement state of the `committed` and `finished` promises returned by `navigation.*`.
#[derive(Debug, Clone, PartialEq)]
pub enum NavigationPromiseState {
    Pending,
    Fulfilled(NavigationHistoryEntry),
    Rejected(NavigationError),
}

/// Pair of `{ committed, finished }` promise states returned by `navigation.navigate()`,
/// `navigation.reload()`, `navigation.traverseTo()`, `back()`, and `forward()`.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationResult {
    pub transition_id: u64,
    pub committed: NavigationPromiseState,
    pub finished: NavigationPromiseState,
}

/// Active W3C `NavigationTransition` (`navigation.transition`).
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationTransition {
    pub transition_id: u64,
    pub navigation_type: NavigationType,
    pub from: NavigationHistoryEntry,
    pub finished: NavigationPromiseState,
}

/// Events emitted by [`SessionHistoryAndNavApi`] for dispatch on `window` and `window.navigation`.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionNavigationEvent {
    PopState {
        state: StructuredValue,
        url: String,
        from_index: usize,
        to_index: usize,
    },
    HashChange {
        old_url: String,
        new_url: String,
    },
    CurrentEntryChange {
        navigation_type: Option<NavigationType>,
        from: NavigationHistoryEntry,
        to: NavigationHistoryEntry,
    },
    NavigateSuccess {
        transition_id: u64,
        entry: NavigationHistoryEntry,
    },
    NavigateError {
        transition_id: u64,
        error: NavigationError,
    },
    EntryDisposed {
        entry_id: NavigationEntryId,
        key: NavigationKey,
    },
}

/// Unified HTML5 Session History (`window.history`) and W3C Navigation API (`window.navigation`).
#[derive(Debug)]
pub struct SessionHistoryAndNavApi {
    entries: Vec<NavigationHistoryEntry>,
    current_index: usize,
    scroll_restoration: ScrollRestoration,
    next_id_counter: u64,
    next_key_counter: u64,
    next_transition_id: u64,
    active_transition: Option<NavigationTransition>,
    transition_results: HashMap<u64, NavigationResult>,
    event_queue: VecDeque<SessionNavigationEvent>,
    max_state_bytes: usize,
}

impl SessionHistoryAndNavApi {
    /// Initializes session history with the document's initial URL.
    pub fn new(initial_url: &str) -> Result<Self, NavigationError> {
        let parsed = ParsedNavUrl::parse_absolute(initial_url)?;
        let initial_entry = NavigationHistoryEntry {
            id: NavigationEntryId::from_counter(1),
            key: NavigationKey::from_counter(1),
            url: parsed.serialize(),
            index: 0,
            same_document: true,
            history_state: StructuredValue::Null,
            nav_state: StructuredValue::Undefined,
            scroll_position: (0.0, 0.0),
            scroll_restoration: ScrollRestoration::Auto,
        };
        Ok(Self {
            entries: vec![initial_entry],
            current_index: 0,
            scroll_restoration: ScrollRestoration::Auto,
            next_id_counter: 2,
            next_key_counter: 2,
            next_transition_id: 1,
            active_transition: None,
            transition_results: HashMap::new(),
            event_queue: VecDeque::new(),
            max_state_bytes: MAX_HISTORY_STATE_BYTES,
        })
    }

    /// Sets a custom maximum byte quota for structured-cloned history state objects.
    pub fn set_max_state_bytes(&mut self, max_bytes: usize) {
        self.max_state_bytes = max_bytes;
    }

    // ---- Classic HTML5 `window.history` API ----

    /// Returns `history.length`.
    #[inline]
    pub fn length(&self) -> usize {
        self.entries.len()
    }

    /// Returns `history.state` (a clone of the current entry's classic state).
    pub fn state(&self) -> StructuredValue {
        self.entries[self.current_index].history_state.clone()
    }

    /// Returns `history.scrollRestoration`.
    #[inline]
    pub fn scroll_restoration(&self) -> ScrollRestoration {
        self.scroll_restoration
    }

    /// Sets `history.scrollRestoration`.
    pub fn set_scroll_restoration(&mut self, mode: ScrollRestoration) {
        self.scroll_restoration = mode;
        self.entries[self.current_index].scroll_restoration = mode;
    }

    /// Records the current viewport scroll position on the active history entry.
    pub fn save_scroll_position(&mut self, x: f64, y: f64) {
        self.entries[self.current_index].scroll_position = (x, y);
    }

    /// Returns the current document URL.
    pub fn current_url(&self) -> &str {
        &self.entries[self.current_index].url
    }

    /// Implements `history.pushState(data, unused, url)` with strict same-origin enforcement.
    pub fn push_state(
        &mut self,
        state: StructuredValue,
        url: Option<&str>,
    ) -> Result<&NavigationHistoryEntry, NavigationError> {
        let cloned_state = state
            .structured_clone(self.max_state_bytes)
            .map_err(NavigationError::DataCloneError)?;

        let current_parsed = ParsedNavUrl::parse_absolute(&self.entries[self.current_index].url)?;
        let target_parsed = match url {
            Some(u) if !u.is_empty() => ParsedNavUrl::resolve(&current_parsed, u)?,
            _ => current_parsed.clone(),
        };

        if !current_parsed.is_same_origin(&target_parsed) {
            return Err(NavigationError::SecurityError(format!(
                "Failed to execute 'pushState' on 'History': A history state object with URL '{}' cannot be created in a document with origin '{}'",
                target_parsed.serialize(),
                current_parsed.origin()
            )));
        }

        let from_entry = self.entries[self.current_index].clone();

        // Truncate any forward entries and emit EntryDisposed for each removed entry.
        if self.current_index + 1 < self.entries.len() {
            let disposed: Vec<NavigationHistoryEntry> =
                self.entries.drain(self.current_index + 1..).collect();
            for d in disposed {
                self.event_queue.push_back(SessionNavigationEvent::EntryDisposed {
                    entry_id: d.id,
                    key: d.key,
                });
            }
        }

        let new_id = self.alloc_id();
        let new_key = self.alloc_key();
        let new_index = self.entries.len();
        let new_entry = NavigationHistoryEntry {
            id: new_id,
            key: new_key,
            url: target_parsed.serialize(),
            index: new_index,
            same_document: true,
            history_state: cloned_state,
            nav_state: StructuredValue::Undefined,
            scroll_position: (0.0, 0.0),
            scroll_restoration: self.scroll_restoration,
        };
        self.entries.push(new_entry.clone());
        self.current_index = new_index;

        self.event_queue
            .push_back(SessionNavigationEvent::CurrentEntryChange {
                navigation_type: Some(NavigationType::Push),
                from: from_entry,
                to: new_entry,
            });

        Ok(&self.entries[self.current_index])
    }

    /// Implements `history.replaceState(data, unused, url)` with strict same-origin enforcement.
    ///
    /// Per the W3C Navigation API, `replaceState` preserves the current entry's `key` while
    /// assigning a fresh `id`.
    pub fn replace_state(
        &mut self,
        state: StructuredValue,
        url: Option<&str>,
    ) -> Result<&NavigationHistoryEntry, NavigationError> {
        let cloned_state = state
            .structured_clone(self.max_state_bytes)
            .map_err(NavigationError::DataCloneError)?;

        let current_parsed = ParsedNavUrl::parse_absolute(&self.entries[self.current_index].url)?;
        let target_parsed = match url {
            Some(u) if !u.is_empty() => ParsedNavUrl::resolve(&current_parsed, u)?,
            _ => current_parsed.clone(),
        };

        if !current_parsed.is_same_origin(&target_parsed) {
            return Err(NavigationError::SecurityError(format!(
                "Failed to execute 'replaceState' on 'History': A history state object with URL '{}' cannot be created in a document with origin '{}'",
                target_parsed.serialize(),
                current_parsed.origin()
            )));
        }

        let from_entry = self.entries[self.current_index].clone();
        let new_id = self.alloc_id();
        let entry = &mut self.entries[self.current_index];
        entry.id = new_id;
        entry.url = target_parsed.serialize();
        entry.history_state = cloned_state;
        let to_entry = entry.clone();

        self.event_queue
            .push_back(SessionNavigationEvent::CurrentEntryChange {
                navigation_type: Some(NavigationType::Replace),
                from: from_entry,
                to: to_entry,
            });

        Ok(&self.entries[self.current_index])
    }

    /// Implements `history.go(delta)`.
    ///
    /// Out-of-bounds deltas are silently ignored per HTML §7.4.2 (returning `Ok(None)`).
    /// Valid traversals update `current_index` and emit `PopState`, `HashChange` (if only
    /// fragment changed), and `CurrentEntryChange`.
    pub fn go(&mut self, delta: isize) -> Result<Option<&NavigationHistoryEntry>, NavigationError> {
        if delta == 0 {
            // Per HTML spec, history.go(0) reloads the current entry.
            let curr = self.entries[self.current_index].clone();
            self.event_queue
                .push_back(SessionNavigationEvent::CurrentEntryChange {
                    navigation_type: Some(NavigationType::Reload),
                    from: curr.clone(),
                    to: curr,
                });
            return Ok(Some(&self.entries[self.current_index]));
        }

        let target_isize = self.current_index as isize + delta;
        if target_isize < 0 || (target_isize as usize) >= self.entries.len() {
            return Ok(None);
        }
        let target_index = target_isize as usize;
        let from_index = self.current_index;
        let from_entry = self.entries[from_index].clone();
        let to_entry = self.entries[target_index].clone();

        let from_url = ParsedNavUrl::parse_absolute(&from_entry.url)?;
        let to_url = ParsedNavUrl::parse_absolute(&to_entry.url)?;
        let is_hash_change = to_url.is_hash_change_from(&from_url);

        self.current_index = target_index;

        self.event_queue.push_back(SessionNavigationEvent::PopState {
            state: to_entry.history_state.clone(),
            url: to_entry.url.clone(),
            from_index,
            to_index: target_index,
        });

        if is_hash_change {
            self.event_queue
                .push_back(SessionNavigationEvent::HashChange {
                    old_url: from_entry.url.clone(),
                    new_url: to_entry.url.clone(),
                });
        }

        self.event_queue
            .push_back(SessionNavigationEvent::CurrentEntryChange {
                navigation_type: Some(NavigationType::Traverse),
                from: from_entry,
                to: to_entry,
            });

        Ok(Some(&self.entries[self.current_index]))
    }

    /// Implements `history.back()`.
    pub fn back(&mut self) -> Result<Option<&NavigationHistoryEntry>, NavigationError> {
        self.go(-1)
    }

    /// Implements `history.forward()`.
    pub fn forward(&mut self) -> Result<Option<&NavigationHistoryEntry>, NavigationError> {
        self.go(1)
    }

    // ---- Modern W3C Navigation API (`window.navigation`) ----

    /// Implements `navigation.entries()`.
    pub fn entries(&self) -> &[NavigationHistoryEntry] {
        &self.entries
    }

    /// Implements `navigation.currentEntry`.
    pub fn current_entry(&self) -> &NavigationHistoryEntry {
        &self.entries[self.current_index]
    }

    /// Implements `navigation.canGoBack`.
    #[inline]
    pub fn can_go_back(&self) -> bool {
        self.current_index > 0
    }

    /// Implements `navigation.canGoForward`.
    #[inline]
    pub fn can_go_forward(&self) -> bool {
        self.current_index + 1 < self.entries.len()
    }

    /// Implements `navigation.transition`.
    pub fn transition(&self) -> Option<&NavigationTransition> {
        self.active_transition.as_ref()
    }

    /// Implements `navigation.updateCurrentEntry({ state })`.
    ///
    /// Updates the current entry's Navigation API state without triggering a navigation,
    /// firing `currententrychange` with `navigation_type = None`.
    pub fn update_current_entry(
        &mut self,
        state: StructuredValue,
    ) -> Result<&NavigationHistoryEntry, NavigationError> {
        let cloned = state
            .structured_clone(self.max_state_bytes)
            .map_err(NavigationError::DataCloneError)?;
        let from_entry = self.entries[self.current_index].clone();
        self.entries[self.current_index].nav_state = cloned;
        let to_entry = self.entries[self.current_index].clone();

        self.event_queue
            .push_back(SessionNavigationEvent::CurrentEntryChange {
                navigation_type: None,
                from: from_entry,
                to: to_entry,
            });

        Ok(&self.entries[self.current_index])
    }

    /// Begins a W3C `navigation.navigate(url, options)` operation by constructing a
    /// [`NavigateEvent`] for listeners to inspect, `preventDefault()`, or `intercept()`.
    ///
    /// Pass the resulting event to [`Self::commit_navigate_event`] after JS listeners run.
    pub fn begin_navigate(
        &mut self,
        url: &str,
        options: NavigateOptions,
    ) -> Result<NavigateEvent, NavigationError> {
        let cloned_state = options
            .state
            .structured_clone(self.max_state_bytes)
            .map_err(NavigationError::DataCloneError)?;
        let current_parsed = ParsedNavUrl::parse_absolute(&self.entries[self.current_index].url)?;
        let target_parsed = ParsedNavUrl::resolve(&current_parsed, url)?;
        let same_origin = current_parsed.is_same_origin(&target_parsed);
        let target_serialized = target_parsed.serialize();
        let hash_change = target_parsed.is_hash_change_from(&current_parsed);

        let nav_type = match options.history {
            NavigationHistoryBehavior::Push => NavigationType::Push,
            NavigationHistoryBehavior::Replace => NavigationType::Replace,
            NavigationHistoryBehavior::Auto => {
                if target_serialized == self.entries[self.current_index].url {
                    NavigationType::Replace
                } else {
                    NavigationType::Push
                }
            }
        };

        let transition_id = self.alloc_transition_id();
        Ok(NavigateEvent {
            transition_id,
            navigation_type: nav_type,
            destination: NavigationDestination {
                url: target_serialized,
                key: None,
                id: None,
                index: -1,
                same_document: hash_change,
                state: cloned_state,
            },
            can_intercept: same_origin,
            user_initiated: false,
            hash_change,
            download_request: None,
            form_data: None,
            info: options.info,
            has_ua_visual_transition: false,
            cancelable: true,
            default_prevented: false,
            intercepted: false,
            intercept_handlers: Vec::new(),
            manual_scroll_invoked: false,
            signal_aborted: false,
        })
    }

    /// Begins a W3C `navigation.reload(options)` operation, returning a [`NavigateEvent`].
    pub fn begin_reload(
        &mut self,
        options: NavigationReloadOptions,
    ) -> Result<NavigateEvent, NavigationError> {
        let transition_id = self.alloc_transition_id();
        let current = &self.entries[self.current_index];
        let state = match options.state {
            Some(s) => s
                .structured_clone(self.max_state_bytes)
                .map_err(NavigationError::DataCloneError)?,
            None => current.nav_state.clone(),
        };
        Ok(NavigateEvent {
            transition_id,
            navigation_type: NavigationType::Reload,
            destination: NavigationDestination {
                url: current.url.clone(),
                key: Some(current.key.clone()),
                id: Some(current.id.clone()),
                index: current.index as isize,
                same_document: false,
                state,
            },
            can_intercept: true,
            user_initiated: false,
            hash_change: false,
            download_request: None,
            form_data: None,
            info: options.info,
            has_ua_visual_transition: false,
            cancelable: true,
            default_prevented: false,
            intercepted: false,
            intercept_handlers: Vec::new(),
            manual_scroll_invoked: false,
            signal_aborted: false,
        })
    }

    /// Begins a W3C `navigation.traverseTo(key, options)` operation, returning a [`NavigateEvent`].
    pub fn begin_traverse_to(
        &mut self,
        key: &NavigationKey,
        options: NavigationOptions,
    ) -> Result<NavigateEvent, NavigationError> {
        let Some(target_idx) = self.entries.iter().position(|e| &e.key == key) else {
            return Err(NavigationError::InvalidStateError(format!(
                "No NavigationHistoryEntry found for key '{key}'"
            )));
        };

        let transition_id = self.alloc_transition_id();
        let current_parsed = ParsedNavUrl::parse_absolute(&self.entries[self.current_index].url)?;
        let target_entry = &self.entries[target_idx];
        let target_parsed = ParsedNavUrl::parse_absolute(&target_entry.url)?;
        let hash_change = target_parsed.is_hash_change_from(&current_parsed);

        Ok(NavigateEvent {
            transition_id,
            navigation_type: NavigationType::Traverse,
            destination: NavigationDestination {
                url: target_entry.url.clone(),
                key: Some(target_entry.key.clone()),
                id: Some(target_entry.id.clone()),
                index: target_idx as isize,
                same_document: target_entry.same_document,
                state: target_entry.nav_state.clone(),
            },
            can_intercept: current_parsed.is_same_origin(&target_parsed),
            user_initiated: false,
            hash_change,
            download_request: None,
            form_data: None,
            info: options.info,
            has_ua_visual_transition: false,
            cancelable: true,
            default_prevented: false,
            intercepted: false,
            intercept_handlers: Vec::new(),
            manual_scroll_invoked: false,
            signal_aborted: false,
        })
    }

    /// Begins `navigation.back(options)` if `can_go_back()` is true.
    pub fn begin_back(
        &mut self,
        options: NavigationOptions,
    ) -> Result<NavigateEvent, NavigationError> {
        if !self.can_go_back() {
            return Err(NavigationError::InvalidStateError(
                "Cannot navigate back: already at the first history entry".to_string(),
            ));
        }
        let target_key = self.entries[self.current_index - 1].key.clone();
        self.begin_traverse_to(&target_key, options)
    }

    /// Begins `navigation.forward(options)` if `can_go_forward()` is true.
    pub fn begin_forward(
        &mut self,
        options: NavigationOptions,
    ) -> Result<NavigateEvent, NavigationError> {
        if !self.can_go_forward() {
            return Err(NavigationError::InvalidStateError(
                "Cannot navigate forward: already at the last history entry".to_string(),
            ));
        }
        let target_key = self.entries[self.current_index + 1].key.clone();
        self.begin_traverse_to(&target_key, options)
    }

    /// Commits a dispatched [`NavigateEvent`] after JS `navigate` listeners have executed.
    ///
    /// - If `event.default_prevented` is true, rejects both `committed` and `finished` with
    ///   `AbortError` and leaves history untouched.
    /// - If another `active_transition` was in flight, aborts it with `AbortError` and emits
    ///   `NavigateError`.
    /// - If `event.intercepted` is true (SPA navigation), commits the history entry immediately,
    ///   sets `navigation.transition`, and leaves `finished` as `Pending` until
    ///   [`Self::complete_intercept_transition`] is called (or resolves immediately if no async
    ///   handler was registered).
    pub fn commit_navigate_event(&mut self, event: NavigateEvent) -> NavigationResult {
        let tid = event.transition_id;

        if event.default_prevented {
            let err = NavigationError::AbortError("Navigation canceled by preventDefault()".to_string());
            let res = NavigationResult {
                transition_id: tid,
                committed: NavigationPromiseState::Rejected(err.clone()),
                finished: NavigationPromiseState::Rejected(err.clone()),
            };
            self.transition_results.insert(tid, res.clone());
            self.event_queue.push_back(SessionNavigationEvent::NavigateError {
                transition_id: tid,
                error: err,
            });
            return res;
        }

        // Abort any previously in-flight transition.
        if let Some(prev) = self.active_transition.take() {
            let abort_err = NavigationError::AbortError(
                "Navigation aborted by a subsequent navigation".to_string(),
            );
            if let Some(prev_res) = self.transition_results.get_mut(&prev.transition_id) {
                prev_res.finished = NavigationPromiseState::Rejected(abort_err.clone());
            }
            self.event_queue.push_back(SessionNavigationEvent::NavigateError {
                transition_id: prev.transition_id,
                error: abort_err,
            });
        }

        let from_entry = self.entries[self.current_index].clone();
        let from_index = self.current_index;

        match event.navigation_type {
            NavigationType::Push => {
                if self.current_index + 1 < self.entries.len() {
                    let disposed: Vec<NavigationHistoryEntry> =
                        self.entries.drain(self.current_index + 1..).collect();
                    for d in disposed {
                        self.event_queue.push_back(SessionNavigationEvent::EntryDisposed {
                            entry_id: d.id,
                            key: d.key,
                        });
                    }
                }
                let new_id = self.alloc_id();
                let new_key = self.alloc_key();
                let new_index = self.entries.len();
                let entry = NavigationHistoryEntry {
                    id: new_id,
                    key: new_key,
                    url: event.destination.url.clone(),
                    index: new_index,
                    same_document: event.intercepted || event.hash_change,
                    history_state: StructuredValue::Null,
                    nav_state: event.destination.state.clone(),
                    scroll_position: (0.0, 0.0),
                    scroll_restoration: self.scroll_restoration,
                };
                self.entries.push(entry);
                self.current_index = new_index;
            }
            NavigationType::Replace => {
                let new_id = self.alloc_id();
                let entry = &mut self.entries[self.current_index];
                entry.id = new_id;
                entry.url = event.destination.url.clone();
                entry.same_document = event.intercepted || event.hash_change;
                entry.nav_state = event.destination.state.clone();
            }
            NavigationType::Reload => {
                let entry = &mut self.entries[self.current_index];
                entry.nav_state = event.destination.state.clone();
                entry.same_document = event.intercepted;
            }
            NavigationType::Traverse => {
                if let Some(target_key) = &event.destination.key {
                    if let Some(idx) = self.entries.iter().position(|e| &e.key == target_key) {
                        self.current_index = idx;
                    }
                }
            }
        }

        let committed_entry = self.entries[self.current_index].clone();

        if event.navigation_type == NavigationType::Traverse {
            self.event_queue.push_back(SessionNavigationEvent::PopState {
                state: committed_entry.history_state.clone(),
                url: committed_entry.url.clone(),
                from_index,
                to_index: self.current_index,
            });
        }
        if event.hash_change {
            self.event_queue
                .push_back(SessionNavigationEvent::HashChange {
                    old_url: from_entry.url.clone(),
                    new_url: committed_entry.url.clone(),
                });
        }

        self.event_queue
            .push_back(SessionNavigationEvent::CurrentEntryChange {
                navigation_type: Some(event.navigation_type),
                from: from_entry.clone(),
                to: committed_entry.clone(),
            });

        let has_async_handlers = event
            .intercept_handlers
            .iter()
            .any(|h| h.handler_id.is_some());

        if event.intercepted && has_async_handlers {
            let transition = NavigationTransition {
                transition_id: tid,
                navigation_type: event.navigation_type,
                from: from_entry,
                finished: NavigationPromiseState::Pending,
            };
            self.active_transition = Some(transition);
            let res = NavigationResult {
                transition_id: tid,
                committed: NavigationPromiseState::Fulfilled(committed_entry),
                finished: NavigationPromiseState::Pending,
            };
            self.transition_results.insert(tid, res.clone());
            res
        } else {
            let res = NavigationResult {
                transition_id: tid,
                committed: NavigationPromiseState::Fulfilled(committed_entry.clone()),
                finished: NavigationPromiseState::Fulfilled(committed_entry.clone()),
            };
            self.transition_results.insert(tid, res.clone());
            self.event_queue
                .push_back(SessionNavigationEvent::NavigateSuccess {
                    transition_id: tid,
                    entry: committed_entry,
                });
            res
        }
    }

    /// Resolves or rejects an in-flight intercepted SPA navigation transition once its
    /// `NavigateEvent::intercept({ handler })` promise settles.
    pub fn complete_intercept_transition(
        &mut self,
        transition_id: u64,
        outcome: Result<(), String>,
    ) -> Option<NavigationResult> {
        let is_active = self
            .active_transition
            .as_ref()
            .is_some_and(|t| t.transition_id == transition_id);
        if is_active {
            self.active_transition = None;
        }
        let current_entry = self.entries[self.current_index].clone();
        let res = self.transition_results.get_mut(&transition_id)?;
        match outcome {
            Ok(()) => {
                res.finished = NavigationPromiseState::Fulfilled(current_entry.clone());
                self.event_queue
                    .push_back(SessionNavigationEvent::NavigateSuccess {
                        transition_id,
                        entry: current_entry,
                    });
            }
            Err(msg) => {
                let err = NavigationError::AbortError(msg);
                res.finished = NavigationPromiseState::Rejected(err.clone());
                self.event_queue
                    .push_back(SessionNavigationEvent::NavigateError {
                        transition_id,
                        error: err,
                    });
            }
        }
        Some(res.clone())
    }

    /// Looks up the [`NavigationResult`] for a previously initiated transition.
    pub fn transition_result(&self, transition_id: u64) -> Option<&NavigationResult> {
        self.transition_results.get(&transition_id)
    }

    /// Drains all queued session history and Navigation API events.
    pub fn drain_events(&mut self) -> Vec<SessionNavigationEvent> {
        self.event_queue.drain(..).collect()
    }

    fn alloc_id(&mut self) -> NavigationEntryId {
        let id = NavigationEntryId::from_counter(self.next_id_counter);
        self.next_id_counter += 1;
        id
    }

    fn alloc_key(&mut self) -> NavigationKey {
        let key = NavigationKey::from_counter(self.next_key_counter);
        self.next_key_counter += 1;
        key
    }

    fn alloc_transition_id(&mut self) -> u64 {
        let tid = self.next_transition_id;
        self.next_transition_id += 1;
        tid
    }
}

// ============================================================================
// Section 5: F-09 IntersectionObserverEngine & ResizeObserverEngine
// ============================================================================

/// Error returned when constructing or configuring an `IntersectionObserver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntersectionObserverError {
    /// Invalid CSS `rootMargin` or `scrollMargin` syntax (`SyntaxError`).
    InvalidMargin(String),
    /// Threshold outside `[0.0, 1.0]` or `NaN` (`RangeError`).
    InvalidThreshold(String),
    /// Referenced observer ID does not exist.
    UnknownObserver(ObserverId),
}

impl fmt::Display for IntersectionObserverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMargin(m) => write!(f, "SyntaxError: {m}"),
            Self::InvalidThreshold(m) => write!(f, "RangeError: {m}"),
            Self::UnknownObserver(id) => write!(f, "Unknown IntersectionObserver {id}"),
        }
    }
}

impl std::error::Error for IntersectionObserverError {}

/// Single length token in CSS `rootMargin` (`px` or `%`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RootMarginLength {
    Px(f64),
    Percent(f64),
}

impl RootMarginLength {
    /// Resolves this length against a reference axis dimension (width for left/right, height for top/bottom).
    #[inline]
    pub fn resolve(self, reference_axis: f64) -> f64 {
        match self {
            Self::Px(px) => px,
            Self::Percent(pct) => (pct / 100.0) * reference_axis,
        }
    }

    /// Serializes this length token to CSS syntax (e.g. `"0px"`, `"10%"`).
    pub fn to_css_string(self) -> String {
        match self {
            Self::Px(v) => format!("{v}px"),
            Self::Percent(v) => format!("{v}%"),
        }
    }
}

/// Parsed 4-sided CSS `rootMargin` (`top`, `right`, `bottom`, `left`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RootMargin {
    pub top: RootMarginLength,
    pub right: RootMarginLength,
    pub bottom: RootMarginLength,
    pub left: RootMarginLength,
}

impl Default for RootMargin {
    fn default() -> Self {
        let z = RootMarginLength::Px(0.0);
        Self {
            top: z,
            right: z,
            bottom: z,
            left: z,
        }
    }
}

impl RootMargin {
    /// Parses a W3C Intersection Observer CSS `rootMargin` string (1 to 4 `px`/`%` values).
    ///
    /// Follows CSS margin shorthand expansion:
    /// - 1 value: `[a, a, a, a]`
    /// - 2 values: `[a, b, a, b]`
    /// - 3 values: `[a, b, c, b]`
    /// - 4 values: `[a, b, c, d]`
    pub fn parse(input: &str) -> Result<Self, IntersectionObserverError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(Self::default());
        }
        let tokens: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        if tokens.is_empty() || tokens.len() > 4 {
            return Err(IntersectionObserverError::InvalidMargin(format!(
                "rootMargin must contain 1 to 4 values, got {} in '{input}'",
                tokens.len()
            )));
        }

        let mut parsed = Vec::with_capacity(tokens.len());
        for tok in tokens {
            if let Some(px_str) = tok.strip_suffix("px") {
                let v = px_str.parse::<f64>().map_err(|_| {
                    IntersectionObserverError::InvalidMargin(format!(
                        "Invalid pixel value '{tok}' in rootMargin"
                    ))
                })?;
                if !v.is_finite() {
                    return Err(IntersectionObserverError::InvalidMargin(format!(
                        "Non-finite pixel value '{tok}' in rootMargin"
                    )));
                }
                parsed.push(RootMarginLength::Px(v));
            } else if let Some(pct_str) = tok.strip_suffix('%') {
                let v = pct_str.parse::<f64>().map_err(|_| {
                    IntersectionObserverError::InvalidMargin(format!(
                        "Invalid percentage value '{tok}' in rootMargin"
                    ))
                })?;
                if !v.is_finite() {
                    return Err(IntersectionObserverError::InvalidMargin(format!(
                        "Non-finite percentage value '{tok}' in rootMargin"
                    )));
                }
                parsed.push(RootMarginLength::Percent(v));
            } else {
                return Err(IntersectionObserverError::InvalidMargin(format!(
                    "rootMargin values must end in 'px' or '%', got '{tok}'"
                )));
            }
        }

        let (top, right, bottom, left) = match parsed.as_slice() {
            [a] => (*a, *a, *a, *a),
            [a, b] => (*a, *b, *a, *b),
            [a, b, c] => (*a, *b, *c, *b),
            [a, b, c, d] => (*a, *b, *c, *d),
            _ => unreachable!(),
        };

        Ok(Self {
            top,
            right,
            bottom,
            left,
        })
    }

    /// Resolves all four margin edges against `root_rect` and returns `(top, right, bottom, left)`.
    #[inline]
    pub fn resolve_edges(&self, root_rect: &DomRect) -> (f64, f64, f64, f64) {
        let top = self.top.resolve(root_rect.height);
        let right = self.right.resolve(root_rect.width);
        let bottom = self.bottom.resolve(root_rect.height);
        let left = self.left.resolve(root_rect.width);
        (top, right, bottom, left)
    }

    /// Expands `root_rect` by this `RootMargin`.
    #[inline]
    pub fn expand_rect(&self, root_rect: &DomRect) -> DomRect {
        let (top, right, bottom, left) = self.resolve_edges(root_rect);
        root_rect.expand_by_margins(top, right, bottom, left)
    }

    /// Returns the canonical 4-value CSS serialization (`"0px 0px 0px 0px"`).
    pub fn to_css_string(&self) -> String {
        format!(
            "{} {} {} {}",
            self.top.to_css_string(),
            self.right.to_css_string(),
            self.bottom.to_css_string(),
            self.left.to_css_string()
        )
    }
}

/// Configuration dictionary for `new IntersectionObserver(callback, options)`.
#[derive(Debug, Clone)]
pub struct IntersectionObserverInit {
    /// Explicit root container (`None` means the document viewport).
    pub root: Option<DomNodeId>,
    /// CSS `rootMargin` string (defaults to `"0px 0px 0px 0px"`).
    pub root_margin: String,
    /// Level 2 CSS `scrollMargin` string (defaults to `"0px 0px 0px 0px"`).
    pub scroll_margin: String,
    /// Intersection ratio thresholds in `[0.0, 1.0]` (empty defaults to `[0.0]`).
    pub thresholds: Vec<f64>,
    /// Minimum notification delay in milliseconds (Intersection Observer v2).
    pub delay_ms: f64,
    /// Whether to compute v2 occlusion/opacity `isVisible` (Intersection Observer v2).
    pub track_visibility: bool,
}

impl Default for IntersectionObserverInit {
    fn default() -> Self {
        Self {
            root: None,
            root_margin: "0px 0px 0px 0px".to_string(),
            scroll_margin: "0px 0px 0px 0px".to_string(),
            thresholds: vec![0.0],
            delay_ms: 0.0,
            track_visibility: false,
        }
    }
}

/// W3C `IntersectionObserverEntry` delivered to callbacks and `takeRecords()`.
#[derive(Debug, Clone, PartialEq)]
pub struct IntersectionObserverEntry {
    pub time: f64,
    pub root_bounds: Option<DomRect>,
    pub bounding_client_rect: DomRect,
    pub intersection_rect: DomRect,
    pub is_intersecting: bool,
    pub is_visible: bool,
    pub intersection_ratio: f64,
    pub target: DomNodeId,
}

/// Batch of `IntersectionObserverEntry` items delivered to one observer callback.
#[derive(Debug, Clone, PartialEq)]
pub struct IntersectionDeliveryBatch {
    pub observer_id: ObserverId,
    pub callback_id: CallbackId,
    pub entries: Vec<IntersectionObserverEntry>,
}

/// Per-target tracking state inside an `IntersectionObserver`.
#[derive(Debug, Clone)]
struct IntersectionRegistration {
    target: DomNodeId,
    previous_threshold_index: Option<usize>,
    previous_is_intersecting: Option<bool>,
    previous_is_visible: Option<bool>,
    last_notification_time: f64,
}

/// Internal state of a single `IntersectionObserver` instance.
#[derive(Debug, Clone)]
struct IntersectionObserverInstance {
    id: ObserverId,
    callback_id: CallbackId,
    root: Option<DomNodeId>,
    root_margin: RootMargin,
    scroll_margin: RootMargin,
    thresholds: Vec<f64>,
    delay_ms: f64,
    track_visibility: bool,
    /// Observed targets in registration order.
    targets: Vec<IntersectionRegistration>,
    queued_entries: VecDeque<IntersectionObserverEntry>,
}

/// Layout geometry context provided to [`IntersectionObserverEngine::update_observations`].
#[derive(Debug, Clone, Default)]
pub struct IntersectionLayoutSnapshot {
    /// Implicit document viewport rectangle.
    pub viewport_rect: DomRect,
    /// Bounding client rects for DOM nodes.
    pub node_rects: HashMap<DomNodeId, DomRect>,
    /// Optional ancestor overflow clip rectangles per target node (ordered from nearest
    /// clipping ancestor outward, excluding the root itself).
    pub ancestor_clips: HashMap<DomNodeId, Vec<DomRect>>,
    /// Optional set of nodes currently occluded or transparent for v2 `isVisible`.
    pub occluded_nodes: HashSet<DomNodeId>,
    /// Optional set of nodes currently disconnected from the document tree.
    pub disconnected_nodes: HashSet<DomNodeId>,
}

/// Computes the W3C Intersection Observer threshold index for `(ratio, is_intersecting, thresholds)`.
///
/// Per W3C Intersection Observer §3.2 step 2.2.15:
/// - If `is_intersecting == false`, threshold index is `0`.
/// - Otherwise, count how many thresholds `t` in sorted `thresholds` satisfy `t <= ratio`
///   (with `t == 0.0` always satisfied whenever `is_intersecting == true`, and `t == 1.0`
///   satisfied when `ratio >= 1.0`).
fn compute_threshold_index(ratio: f64, is_intersecting: bool, thresholds: &[f64]) -> usize {
    if !is_intersecting {
        return 0;
    }
    let mut index = 0usize;
    for &t in thresholds {
        if t == 0.0 || ratio >= t {
            index += 1;
        } else {
            break;
        }
    }
    index
}

/// W3C Intersection Observer Level 2 engine supporting viewport & element roots,
/// CSS `rootMargin`/`scrollMargin`, sorted `thresholds`, ancestor overflow clipping,
/// `takeRecords()`, and multi-target batch delivery.
#[derive(Debug, Default)]
pub struct IntersectionObserverEngine {
    next_observer_id: u64,
    observers: BTreeMap<ObserverId, IntersectionObserverInstance>,
}

impl IntersectionObserverEngine {
    /// Creates an empty `IntersectionObserverEngine`.
    pub fn new() -> Self {
        Self {
            next_observer_id: 1,
            observers: BTreeMap::new(),
        }
    }

    /// Creates a new `IntersectionObserver` with validated `rootMargin`, `scrollMargin`,
    /// and sorted `thresholds`.
    pub fn create_observer(
        &mut self,
        callback_id: CallbackId,
        init: IntersectionObserverInit,
    ) -> Result<ObserverId, IntersectionObserverError> {
        let root_margin = RootMargin::parse(&init.root_margin)?;
        let scroll_margin = RootMargin::parse(&init.scroll_margin)?;

        let mut thresholds = if init.thresholds.is_empty() {
            vec![0.0]
        } else {
            init.thresholds
        };
        for &t in &thresholds {
            if !t.is_finite() || !(0.0..=1.0).contains(&t) {
                return Err(IntersectionObserverError::InvalidThreshold(format!(
                    "Threshold value {t} is outside valid range [0.0, 1.0]"
                )));
            }
        }
        thresholds.sort_by(f64::total_cmp);

        let delay_ms = if init.track_visibility {
            init.delay_ms.max(100.0)
        } else {
            init.delay_ms.max(0.0)
        };

        let id = ObserverId::new(self.next_observer_id);
        self.next_observer_id += 1;
        self.observers.insert(
            id,
            IntersectionObserverInstance {
                id,
                callback_id,
                root: init.root,
                root_margin,
                scroll_margin,
                thresholds,
                delay_ms,
                track_visibility: init.track_visibility,
                targets: Vec::new(),
                queued_entries: VecDeque::new(),
            },
        );
        Ok(id)
    }

    /// Returns the sorted thresholds array for `observer_id`.
    pub fn thresholds(&self, observer_id: ObserverId) -> Option<&[f64]> {
        self.observers.get(&observer_id).map(|o| o.thresholds.as_slice())
    }

    /// Returns the canonical CSS `rootMargin` string for `observer_id`.
    pub fn root_margin_css(&self, observer_id: ObserverId) -> Option<String> {
        self.observers
            .get(&observer_id)
            .map(|o| o.root_margin.to_css_string())
    }

    /// Begins observing `target` with `observer_id`.
    pub fn observe(
        &mut self,
        observer_id: ObserverId,
        target: DomNodeId,
    ) -> Result<(), IntersectionObserverError> {
        let obs = self
            .observers
            .get_mut(&observer_id)
            .ok_or(IntersectionObserverError::UnknownObserver(observer_id))?;
        if obs.targets.iter().any(|r| r.target == target) {
            return Ok(());
        }
        obs.targets.push(IntersectionRegistration {
            target,
            previous_threshold_index: None,
            previous_is_intersecting: None,
            previous_is_visible: None,
            last_notification_time: f64::NEG_INFINITY,
        });
        Ok(())
    }

    /// Stops observing `target` on `observer_id`.
    pub fn unobserve(&mut self, observer_id: ObserverId, target: DomNodeId) {
        if let Some(obs) = self.observers.get_mut(&observer_id) {
            obs.targets.retain(|r| r.target != target);
        }
    }

    /// Disconnects `observer_id` from all targets and clears its queued entries.
    pub fn disconnect(&mut self, observer_id: ObserverId) {
        if let Some(obs) = self.observers.get_mut(&observer_id) {
            obs.targets.clear();
            obs.queued_entries.clear();
        }
    }

    /// Synchronously drains and returns pending `IntersectionObserverEntry` items for `observer_id`.
    pub fn take_records(&mut self, observer_id: ObserverId) -> Vec<IntersectionObserverEntry> {
        let Some(obs) = self.observers.get_mut(&observer_id) else {
            return Vec::new();
        };
        obs.queued_entries.drain(..).collect()
    }

    /// Runs the W3C Intersection Observer §3.2 "Update intersection observations steps"
    /// for the current rendering frame at `timestamp_ms`.
    pub fn update_observations(
        &mut self,
        timestamp_ms: f64,
        layout: &IntersectionLayoutSnapshot,
    ) {
        for obs in self.observers.values_mut() {
            // Compute root intersection rectangle.
            let base_root_rect = match obs.root {
                Some(root_node) => match layout.node_rects.get(&root_node) {
                    Some(r) => *r,
                    None => continue,
                },
                None => layout.viewport_rect,
            };
            let root_bounds = obs.root_margin.expand_rect(&base_root_rect);

            for reg in &mut obs.targets {
                if timestamp_ms - reg.last_notification_time < obs.delay_ms {
                    continue;
                }

                let target_disconnected = layout.disconnected_nodes.contains(&reg.target);
                let target_rect = layout
                    .node_rects
                    .get(&reg.target)
                    .copied()
                    .unwrap_or_else(DomRect::zero);

                let (is_intersecting, intersection_rect, intersection_ratio) =
                    if target_disconnected {
                        (false, DomRect::zero(), 0.0)
                    } else {
                        // Start with target bounding box and clip through ancestor scroll containers.
                        let mut clipped: Option<DomRect> = Some(target_rect);
                        if let Some(clips) = layout.ancestor_clips.get(&reg.target) {
                            for clip_rect in clips {
                                let expanded_clip = obs.scroll_margin.expand_rect(clip_rect);
                                clipped = clipped.and_then(|c| c.intersect_inclusive(&expanded_clip));
                            }
                        }
                        // Finally clip against root intersection rectangle.
                        let final_clip =
                            clipped.and_then(|c| c.intersect_inclusive(&root_bounds));

                        match final_clip {
                            Some(inter_rect) => {
                                let target_area = target_rect.area();
                                let ratio = if target_area > 0.0 {
                                    (inter_rect.area() / target_area).clamp(0.0, 1.0)
                                } else {
                                    // Per W3C spec §3.2: if target area is 0, intersectionRatio
                                    // is 1.0 when intersecting and 0.0 otherwise.
                                    1.0
                                };
                                (true, inter_rect, ratio)
                            }
                            None => (false, DomRect::zero(), 0.0),
                        }
                    };

                let is_visible = if !is_intersecting {
                    false
                } else if obs.track_visibility {
                    !layout.occluded_nodes.contains(&reg.target)
                } else {
                    false
                };

                let threshold_index =
                    compute_threshold_index(intersection_ratio, is_intersecting, &obs.thresholds);

                let changed = reg.previous_threshold_index != Some(threshold_index)
                    || reg.previous_is_intersecting != Some(is_intersecting)
                    || (obs.track_visibility && reg.previous_is_visible != Some(is_visible));

                if changed {
                    reg.previous_threshold_index = Some(threshold_index);
                    reg.previous_is_intersecting = Some(is_intersecting);
                    reg.previous_is_visible = Some(is_visible);
                    reg.last_notification_time = timestamp_ms;

                    obs.queued_entries.push_back(IntersectionObserverEntry {
                        time: timestamp_ms,
                        root_bounds: Some(root_bounds),
                        bounding_client_rect: target_rect,
                        intersection_rect,
                        is_intersecting,
                        is_visible,
                        intersection_ratio,
                        target: reg.target,
                    });
                }
            }
        }
    }

    /// Delivers all queued intersection entries grouped by observer in registration order.
    pub fn deliver_notifications(&mut self) -> Vec<IntersectionDeliveryBatch> {
        let mut batches = Vec::new();
        for obs in self.observers.values_mut() {
            if !obs.queued_entries.is_empty() {
                batches.push(IntersectionDeliveryBatch {
                    observer_id: obs.id,
                    callback_id: obs.callback_id,
                    entries: obs.queued_entries.drain(..).collect(),
                });
            }
        }
        batches
    }
}

// ----------------------------------------------------------------------------
// ResizeObserverEngine (W3C Resize Observer with Depth-Tracking Loop Detection)
// ----------------------------------------------------------------------------

/// W3C `ResizeObserverBoxOptions` specifying which CSS box model an observation tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResizeObserverBoxOptions {
    #[default]
    ContentBox,
    BorderBox,
    DevicePixelContentBox,
}

impl ResizeObserverBoxOptions {
    pub fn from_str_value(s: &str) -> Option<Self> {
        match s {
            "content-box" => Some(Self::ContentBox),
            "border-box" => Some(Self::BorderBox),
            "device-pixel-content-box" => Some(Self::DevicePixelContentBox),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContentBox => "content-box",
            Self::BorderBox => "border-box",
            Self::DevicePixelContentBox => "device-pixel-content-box",
        }
    }
}

/// W3C `ResizeObserverSize` (`inlineSize`, `blockSize`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ResizeObserverSize {
    pub inline_size: f64,
    pub block_size: f64,
}

impl ResizeObserverSize {
    #[inline]
    pub const fn new(inline_size: f64, block_size: f64) -> Self {
        Self {
            inline_size,
            block_size,
        }
    }
}

/// Computed layout box sizes and DOM depth for a single element.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementBoxMetrics {
    pub content_rect: DomRect,
    pub content_box_size: Vec<ResizeObserverSize>,
    pub border_box_size: Vec<ResizeObserverSize>,
    pub device_pixel_content_box_size: Vec<ResizeObserverSize>,
    /// DOM tree depth of the element from document root (used by W3C loop detection).
    pub depth: usize,
}

impl ElementBoxMetrics {
    /// Convenience constructor for a standard horizontal-writing-mode element with uniform
    /// border/padding and `device_pixel_ratio`.
    pub fn from_boxes(
        content_rect: DomRect,
        border_width: f64,
        border_height: f64,
        device_pixel_ratio: f64,
        depth: usize,
    ) -> Self {
        let dpr = if device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 {
            device_pixel_ratio
        } else {
            1.0
        };
        Self {
            content_rect,
            content_box_size: vec![ResizeObserverSize::new(
                content_rect.width,
                content_rect.height,
            )],
            border_box_size: vec![ResizeObserverSize::new(border_width, border_height)],
            device_pixel_content_box_size: vec![ResizeObserverSize::new(
                (content_rect.width * dpr).round(),
                (content_rect.height * dpr).round(),
            )],
            depth,
        }
    }

    /// Returns the size vector corresponding to `box_option`.
    pub fn sizes_for(&self, box_option: ResizeObserverBoxOptions) -> &[ResizeObserverSize] {
        match box_option {
            ResizeObserverBoxOptions::ContentBox => &self.content_box_size,
            ResizeObserverBoxOptions::BorderBox => &self.border_box_size,
            ResizeObserverBoxOptions::DevicePixelContentBox => &self.device_pixel_content_box_size,
        }
    }
}

/// W3C `ResizeObserverEntry` delivered to a `ResizeObserver` callback.
#[derive(Debug, Clone, PartialEq)]
pub struct ResizeObserverEntry {
    pub target: DomNodeId,
    pub content_rect: DomRect,
    pub content_box_size: Vec<ResizeObserverSize>,
    pub border_box_size: Vec<ResizeObserverSize>,
    pub device_pixel_content_box_size: Vec<ResizeObserverSize>,
}

/// Batch of `ResizeObserverEntry` items delivered to one observer callback.
#[derive(Debug, Clone, PartialEq)]
pub struct ResizeDeliveryBatch {
    pub observer_id: ObserverId,
    pub callback_id: CallbackId,
    pub entries: Vec<ResizeObserverEntry>,
}

/// Standard W3C ResizeObserver loop error emitted when a resize callback mutates layout
/// at a DOM depth shallower than or equal to the current broadcast depth limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeObserverLoopError {
    pub message: String,
    pub depth_limit: usize,
    pub skipped_observations: usize,
}

impl ResizeObserverLoopError {
    /// Canonical browser error string specified by W3C Resize Observer.
    pub const STANDARD_MESSAGE: &'static str =
        "ResizeObserver loop completed with undelivered notifications.";
}

/// Outcome of a full per-frame W3C Resize Observer cycle.
#[derive(Debug, Clone, PartialEq)]
pub struct ResizeCycleOutcome {
    /// Total broadcast iterations performed in this frame.
    pub iterations: usize,
    /// All delivered batches across all iterations (in exact execution order).
    pub delivered_batches: Vec<ResizeDeliveryBatch>,
    /// Non-`None` if the frame terminated with skipped observations (loop error).
    pub loop_error: Option<ResizeObserverLoopError>,
}

/// Per-target observation state inside a `ResizeObserver`.
#[derive(Debug, Clone)]
struct ResizeObservation {
    target: DomNodeId,
    observed_box: ResizeObserverBoxOptions,
    last_reported_sizes: Option<Vec<ResizeObserverSize>>,
}

impl ResizeObservation {
    fn is_active(&self, metrics: &ElementBoxMetrics) -> bool {
        let current = metrics.sizes_for(self.observed_box);
        match &self.last_reported_sizes {
            None => true,
            Some(prev) => prev.as_slice() != current,
        }
    }
}

/// Internal state of a single `ResizeObserver` instance.
#[derive(Debug, Clone)]
struct ResizeObserverInstance {
    id: ObserverId,
    callback_id: CallbackId,
    observations: Vec<ResizeObservation>,
    /// Indices into `observations` that are active at `depth > depth_limit`.
    active_targets: Vec<(DomNodeId, ElementBoxMetrics)>,
    skipped_targets: usize,
}

/// W3C Resize Observer engine with `contentBoxSize`, `borderBoxSize`,
/// `devicePixelContentBoxSize`, and spec-compliant depth-tracking loop detection.
#[derive(Debug, Default)]
pub struct ResizeObserverEngine {
    next_observer_id: u64,
    observers: BTreeMap<ObserverId, ResizeObserverInstance>,
    loop_errors: VecDeque<ResizeObserverLoopError>,
}

impl ResizeObserverEngine {
    /// Creates an empty `ResizeObserverEngine`.
    pub fn new() -> Self {
        Self {
            next_observer_id: 1,
            observers: BTreeMap::new(),
            loop_errors: VecDeque::new(),
        }
    }

    /// Registers a new `ResizeObserver` bound to `callback_id`.
    pub fn create_observer(&mut self, callback_id: CallbackId) -> ObserverId {
        let id = ObserverId::new(self.next_observer_id);
        self.next_observer_id += 1;
        self.observers.insert(
            id,
            ResizeObserverInstance {
                id,
                callback_id,
                observations: Vec::new(),
                active_targets: Vec::new(),
                skipped_targets: 0,
            },
        );
        id
    }

    /// Starts observing `target` using `box_option` (`content-box`, `border-box`, or
    /// `device-pixel-content-box`). Re-observing replaces the existing observation.
    pub fn observe(
        &mut self,
        observer_id: ObserverId,
        target: DomNodeId,
        box_option: ResizeObserverBoxOptions,
    ) -> bool {
        let Some(obs) = self.observers.get_mut(&observer_id) else {
            return false;
        };
        obs.observations.retain(|o| o.target != target);
        obs.observations.push(ResizeObservation {
            target,
            observed_box: box_option,
            last_reported_sizes: None,
        });
        true
    }

    /// Stops observing `target` on `observer_id`.
    pub fn unobserve(&mut self, observer_id: ObserverId, target: DomNodeId) {
        if let Some(obs) = self.observers.get_mut(&observer_id) {
            obs.observations.retain(|o| o.target != target);
        }
    }

    /// Disconnects `observer_id` from all targets.
    pub fn disconnect(&mut self, observer_id: ObserverId) {
        if let Some(obs) = self.observers.get_mut(&observer_id) {
            obs.observations.clear();
            obs.active_targets.clear();
            obs.skipped_targets = 0;
        }
    }

    /// W3C §4.3.1 "Gather active observations at depth":
    /// partitions changed observations into `active_targets` (`depth > depth_limit`)
    /// and `skipped_targets` (`depth <= depth_limit`).
    pub fn gather_active_observations_at_depth(
        &mut self,
        depth_limit: usize,
        metrics_map: &HashMap<DomNodeId, ElementBoxMetrics>,
    ) {
        for obs in self.observers.values_mut() {
            obs.active_targets.clear();
            obs.skipped_targets = 0;

            for item in &obs.observations {
                let Some(metrics) = metrics_map.get(&item.target) else {
                    continue;
                };
                if !item.is_active(metrics) {
                    continue;
                }
                if metrics.depth > depth_limit {
                    obs.active_targets.push((item.target, metrics.clone()));
                } else {
                    obs.skipped_targets += 1;
                }
            }
        }
    }

    /// Returns `true` if any observer has gathered active observations ready to broadcast.
    pub fn has_active_observations(&self) -> bool {
        self.observers
            .values()
            .any(|o| !o.active_targets.is_empty())
    }

    /// Returns the total count of skipped observations across all observers.
    pub fn skipped_observation_count(&self) -> usize {
        self.observers.values().map(|o| o.skipped_targets).sum()
    }

    /// W3C §4.3.2 "Broadcast active observations":
    /// builds `ResizeDeliveryBatch` entries, updates `last_reported_sizes`, and returns
    /// `(shallowest_delivered_depth, batches)`.
    pub fn broadcast_active_observations(&mut self) -> (usize, Vec<ResizeDeliveryBatch>) {
        let mut shallowest_depth = usize::MAX;
        let mut batches = Vec::new();

        for obs in self.observers.values_mut() {
            if obs.active_targets.is_empty() {
                continue;
            }
            let active = std::mem::take(&mut obs.active_targets);
            let mut entries = Vec::with_capacity(active.len());

            for (target, metrics) in active {
                if metrics.depth < shallowest_depth {
                    shallowest_depth = metrics.depth;
                }
                if let Some(item) = obs.observations.iter_mut().find(|o| o.target == target) {
                    item.last_reported_sizes = Some(metrics.sizes_for(item.observed_box).to_vec());
                }
                entries.push(ResizeObserverEntry {
                    target,
                    content_rect: metrics.content_rect,
                    content_box_size: metrics.content_box_size,
                    border_box_size: metrics.border_box_size,
                    device_pixel_content_box_size: metrics.device_pixel_content_box_size,
                });
            }

            if !entries.is_empty() {
                batches.push(ResizeDeliveryBatch {
                    observer_id: obs.id,
                    callback_id: obs.callback_id,
                    entries,
                });
            }
        }

        (shallowest_depth, batches)
    }

    /// Executes the full W3C Resize Observer rendering-step loop.
    ///
    /// `on_deliver` is invoked with each iteration's batches and mutable access to
    /// `metrics_map`, allowing JS callbacks to trigger layout reflows. Any callback that
    /// resizes a node at `depth <= shallowest_delivered_depth` is detected as a resize
    /// loop and produces [`ResizeObserverLoopError`].
    pub fn run_resize_observation_cycle<F>(
        &mut self,
        metrics_map: &mut HashMap<DomNodeId, ElementBoxMetrics>,
        mut on_deliver: F,
    ) -> ResizeCycleOutcome
    where
        F: FnMut(&[ResizeDeliveryBatch], &mut HashMap<DomNodeId, ElementBoxMetrics>),
    {
        // W3C §4.3: Start with depth = 0 (note: root is depth 0; elements inside document
        // have depth >= 1; if a test uses depth 0 elements directly we start with Option<usize>).
        let mut depth_limit_opt: Option<usize> = None;
        let mut iterations = 0usize;
        let mut all_batches = Vec::new();
        const MAX_ITERATIONS: usize = 64;

        loop {
            if iterations >= MAX_ITERATIONS {
                break;
            }
            // Gather observations strictly deeper than depth_limit (or all on first pass).
            match depth_limit_opt {
                None => {
                    for obs in self.observers.values_mut() {
                        obs.active_targets.clear();
                        obs.skipped_targets = 0;
                        for item in &obs.observations {
                            if let Some(metrics) = metrics_map.get(&item.target) {
                                if item.is_active(metrics) {
                                    obs.active_targets.push((item.target, metrics.clone()));
                                }
                            }
                        }
                    }
                }
                Some(limit) => {
                    self.gather_active_observations_at_depth(limit, metrics_map);
                }
            }

            if !self.has_active_observations() {
                break;
            }

            iterations += 1;
            let (shallowest_depth, batches) = self.broadcast_active_observations();
            on_deliver(&batches, metrics_map);
            all_batches.extend(batches);
            depth_limit_opt = Some(shallowest_depth);
        }

        let skipped = self.skipped_observation_count();
        let loop_error = if skipped > 0 {
            let err = ResizeObserverLoopError {
                message: ResizeObserverLoopError::STANDARD_MESSAGE.to_string(),
                depth_limit: depth_limit_opt.unwrap_or(0),
                skipped_observations: skipped,
            };
            self.loop_errors.push_back(err.clone());
            Some(err)
        } else {
            None
        };

        ResizeCycleOutcome {
            iterations,
            delivered_batches: all_batches,
            loop_error,
        }
    }

    /// Drains any recorded `ResizeObserverLoopError` notifications.
    pub fn drain_loop_errors(&mut self) -> Vec<ResizeObserverLoopError> {
        self.loop_errors.drain(..).collect()
    }
}

// ============================================================================
// Section 6: Unified Per-Document Coordinator (`WebObserversAndNavHost`)
// ============================================================================

/// Summary of work produced during one rendering animation frame step.
#[derive(Debug, Clone, Default)]
pub struct FrameObserverStepResult {
    pub resize_outcome: Option<ResizeCycleOutcome>,
    pub intersection_batches: Vec<IntersectionDeliveryBatch>,
    pub lazy_images_triggered: Vec<ImageId>,
}

/// Unified per-document host coordinating `MutationObserverRegistry`,
/// `HydrationBoundaryTracker`, `ImageLoadLifecycleManager`, `ScriptLoadCoordinator`,
/// `SessionHistoryAndNavApi`, `IntersectionObserverEngine`, and `ResizeObserverEngine`.
#[derive(Debug)]
pub struct WebObserversAndNavHost {
    pub mutations: MutationObserverRegistry,
    pub hydration: HydrationBoundaryTracker,
    pub images: ImageLoadLifecycleManager,
    pub scripts: ScriptLoadCoordinator,
    pub history_nav: SessionHistoryAndNavApi,
    pub intersection: IntersectionObserverEngine,
    pub resize: ResizeObserverEngine,
}

impl WebObserversAndNavHost {
    /// Creates a new document host rooted at `initial_url` with viewport dimensions.
    pub fn new(
        initial_url: &str,
        viewport_width: f64,
        device_pixel_ratio: f64,
    ) -> Result<Self, NavigationError> {
        Ok(Self {
            mutations: MutationObserverRegistry::new(),
            hydration: HydrationBoundaryTracker::new(),
            images: ImageLoadLifecycleManager::with_viewport(viewport_width, device_pixel_ratio),
            scripts: ScriptLoadCoordinator::new(),
            history_nav: SessionHistoryAndNavApi::new(initial_url)?,
            intersection: IntersectionObserverEngine::new(),
            resize: ResizeObserverEngine::new(),
        })
    }

    /// Runs a microtask checkpoint, flushing coalesced `MutationObserver` records and
    /// checking them for React 18 hydration boundary interference.
    pub fn run_microtask_checkpoint(&mut self) -> Vec<MutationDeliveryBatch> {
        if !self.mutations.has_pending_microtask() {
            return Vec::new();
        }
        let batches = self.mutations.flush_microtask_delivery();
        if !self.hydration.is_hydration_complete() {
            for batch in &batches {
                for rec in &batch.records {
                    self.hydration.check_mutation_interference(rec);
                }
            }
        }
        batches
    }

    /// Runs one HTML rendering-frame observer step:
    /// 1. Executes `ResizeObserver` depth-tracked cycle.
    /// 2. Updates `IntersectionObserver` entries and delivers batches.
    /// 3. Automatically marks intersecting `<img>` nodes as visible in
    ///    [`ImageLoadLifecycleManager`] so `loading="lazy"` images begin fetching.
    pub fn run_animation_frame_step<F>(
        &mut self,
        timestamp_ms: f64,
        resize_metrics: &mut HashMap<DomNodeId, ElementBoxMetrics>,
        intersection_layout: &IntersectionLayoutSnapshot,
        on_resize_deliver: F,
    ) -> FrameObserverStepResult
    where
        F: FnMut(&[ResizeDeliveryBatch], &mut HashMap<DomNodeId, ElementBoxMetrics>),
    {
        let resize_outcome = self
            .resize
            .run_resize_observation_cycle(resize_metrics, on_resize_deliver);

        self.intersection
            .update_observations(timestamp_ms, intersection_layout);
        let intersection_batches = self.intersection.deliver_notifications();

        // Trigger lazy-loaded images whose DOM nodes intersect the viewport.
        let mut lazy_images_triggered = Vec::new();
        let mut seen_images: BTreeSet<ImageId> = BTreeSet::new();
        for batch in &intersection_batches {
            for entry in &batch.entries {
                if entry.is_intersecting {
                    if let Some(img_id) = self.images.image_id_for_node(entry.target) {
                        if seen_images.insert(img_id) {
                            let was_dispatched = self
                                .images
                                .get(img_id)
                                .is_some_and(|st| st.fetch_dispatched);
                            self.images.set_viewport_visibility(img_id, true);
                            let now_dispatched = self
                                .images
                                .get(img_id)
                                .is_some_and(|st| st.fetch_dispatched);
                            if !was_dispatched && now_dispatched {
                                lazy_images_triggered.push(img_id);
                            }
                        }
                    }
                }
            }
        }

        FrameObserverStepResult {
            resize_outcome: Some(resize_outcome),
            intersection_batches,
            lazy_images_triggered,
        }
    }

    /// Returns `true` when the document is eligible to fire `DOMContentLoaded`.
    pub fn is_dom_content_loaded_ready(&self) -> bool {
        self.scripts.can_fire_dom_content_loaded()
    }

    /// Returns `true` when the document is eligible to fire `window.onload`
    /// (`DOMContentLoaded` ready and no eager `<img>` resources still in-flight).
    pub fn is_window_load_ready(&self) -> bool {
        self.scripts.can_fire_dom_content_loaded() && !self.images.has_load_blocking_images()
    }
}
