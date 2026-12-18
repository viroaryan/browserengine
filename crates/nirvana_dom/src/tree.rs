//! Arena-backed DOM Tree with cycle prevention and traversal operations.

use std::collections::{HashMap, HashSet};

use nirvana_core::arena::Arena;
use crate::node::{ElementData, Namespace, Node, NodeData, NodeId, NodeType};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomError {
    NodeNotFound,
    CycleDetected,
    NotAnElement,
    CannotAppendToLeafNode,
    CannotAppendDocumentRoot,
}

impl std::fmt::Display for DomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NodeNotFound => write!(f, "Node not found in DOM arena"),
            Self::CycleDetected => write!(f, "Cycle detected in DOM tree mutation"),
            Self::NotAnElement => write!(f, "Target node is not an element"),
            Self::CannotAppendToLeafNode => write!(f, "Cannot append children to a text or comment node"),
            Self::CannotAppendDocumentRoot => write!(f, "Cannot append document root as a child node"),
        }
    }
}

impl std::error::Error for DomError {}

/// Document compatibility mode decided from the DOCTYPE during parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuirksMode {
    #[default]
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

#[derive(Debug, Clone)]
pub struct DomTree {
    arena: Arena<Node>,
    root: NodeId,
    quirks_mode: QuirksMode,
    defined_custom_elements: HashSet<String>,
    shadow_hosts: HashSet<NodeId>,
    /// Top-level nodes of shadow trees: children of a host inserted through its shadow
    /// root. The engine stores them beside the host's light children.
    shadow_nodes: HashSet<NodeId>,
    /// Shadow hosts created via declarative `<template shadowrootmode="open|closed">`:
    /// `true` for `"open"`, `false` for `"closed"`.
    declarative_shadow_open: HashMap<NodeId, bool>,
    /// Changes on every mutation. Values come from one process-wide counter, so two trees
    /// share a version only when one is an unchanged clone of the other.
    version: u64,
    /// User-interaction state read by `:focus`, `:hover`, `:active` and `:target`.
    element_state: ElementState,
    /// `<script>` elements whose "already started" flag is set without having run: those
    /// a fragment parser created (`innerHTML`, `insertAdjacentHTML`). They never run
    /// (HTML §4.12.1.1 "prepare the script element").
    started_scripts: HashSet<NodeId>,
}

/// Which elements the user is interacting with. Not part of the document's content, but
/// selectors such as `:focus` and `:hover` depend on it, so changing it changes `version`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ElementState {
    /// The element with keyboard focus (`:focus`, `:focus-within`, `:focus-visible`).
    pub focused: Option<NodeId>,
    /// The element under the pointer, or the last one tapped on a touch screen (`:hover`).
    pub hovered: Option<NodeId>,
    /// The element being pressed (`:active`).
    pub active: Option<NodeId>,
    /// The element named by the URL fragment (`:target`).
    pub target: Option<NodeId>,
}

fn next_dom_version() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Default for DomTree {
    fn default() -> Self {
        Self::new()
    }
}

impl DomTree {
    pub fn new() -> Self {
        let mut arena = Arena::new();
        let root = arena.alloc(Node::new(NodeData::Document));
        Self {
            arena,
            root,
            quirks_mode: QuirksMode::NoQuirks,
            defined_custom_elements: HashSet::new(),
            shadow_hosts: HashSet::new(),
            shadow_nodes: HashSet::new(),
            declarative_shadow_open: HashMap::new(),
            version: next_dom_version(),
            element_state: ElementState::default(),
            started_scripts: HashSet::new(),
        }
    }

    /// Identifies this tree's content: any mutation through `&mut self` changes it, and a
    /// clone keeps it until either copy is changed.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The interaction state that dynamic pseudo-classes match against.
    #[inline]
    pub fn element_state(&self) -> ElementState {
        self.element_state
    }

    /// Replaces the interaction state; changes `version` only when the state differs.
    pub fn set_element_state(&mut self, state: ElementState) {
        if self.element_state != state {
            self.element_state = state;
            self.touch();
        }
    }

    /// True when `ancestor` is `node` or one of its ancestors (flat-tree parents).
    pub fn is_inclusive_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut cur = Some(node);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            guard += 1;
            if guard > 100_000 {
                return false;
            }
            cur = self.parent(id);
        }
        false
    }

    #[inline]
    fn touch(&mut self) {
        self.version = next_dom_version();
    }

    /// Registers an autonomous custom element tag name as defined (`:defined` pseudo-class).
    pub fn define_custom_element(&mut self, tag: &str) {
        self.touch();
        let lower = tag.trim().to_ascii_lowercase();
        if lower.contains('-') {
            self.defined_custom_elements.insert(lower);
        }
    }

    /// Returns `true` if `tag` is an autonomous custom element registered via `customElements.define`.
    pub fn is_custom_element_defined(&self, tag: &str) -> bool {
        if self.defined_custom_elements.is_empty() {
            return false;
        }
        if tag.bytes().any(|b| b.is_ascii_uppercase()) {
            self.defined_custom_elements.contains(&tag.to_ascii_lowercase())
        } else {
            self.defined_custom_elements.contains(tag)
        }
    }

    /// Returns `true` if any custom element tags have been defined in this document.
    #[inline]
    pub fn has_defined_custom_elements(&self) -> bool {
        !self.defined_custom_elements.is_empty()
    }

    /// Marks `id` as a shadow root host (`:host` pseudo-class).
    pub fn mark_shadow_host(&mut self, id: NodeId) {
        self.touch();
        self.shadow_hosts.insert(id);
    }

    /// Returns `true` if `id` hosts a shadow root (`attachShadow` or declarative `shadowrootmode`).
    #[inline]
    pub fn is_shadow_host(&self, id: NodeId) -> bool {
        self.shadow_hosts.contains(&id)
    }

    /// Marks `id`, a child of a shadow host, as part of the host's shadow tree.
    pub fn mark_shadow_node(&mut self, id: NodeId) {
        self.touch();
        self.shadow_nodes.insert(id);
    }

    /// Forgets that `id` belongs to a shadow tree (it was removed from it).
    pub fn unmark_shadow_node(&mut self, id: NodeId) {
        self.touch();
        self.shadow_nodes.remove(&id);
    }

    /// Returns `true` if `id` is a top-level node of a shadow tree.
    #[inline]
    pub fn is_shadow_node(&self, id: NodeId) -> bool {
        !self.shadow_nodes.is_empty() && self.shadow_nodes.contains(&id)
    }

    /// Returns `"open"` or `"closed"` if `id` hosts a declarative shadow root.
    pub fn declarative_shadow_mode(&self, id: NodeId) -> Option<&'static str> {
        self.declarative_shadow_open
            .get(&id)
            .map(|&open| if open { "open" } else { "closed" })
    }

    /// Direct children belonging to a node's light DOM (excluding shadow root children when `id`
    /// is a shadow host, and excluding light siblings if needed).
    pub fn light_children(&self, id: NodeId) -> Vec<NodeId> {
        if self.shadow_nodes.is_empty() || !self.is_shadow_host(id) {
            return self.children(id);
        }
        self.children(id)
            .into_iter()
            .filter(|c| !self.shadow_nodes.contains(c))
            .collect()
    }

    /// Promotes HTML `<template shadowrootmode="open|closed">` (and legacy `shadowroot="..."`)
    /// elements into real shadow roots on their parent host element. Moving children out of the
    /// `<template>` and marking them as shadow nodes hides the `<template>` element while allowing
    /// Lit/custom elements to hydrate onto `host.shadowRoot` and slots to distribute light DOM.
    pub fn promote_declarative_shadow_roots(&mut self) {
        self.touch();
        let templates: Vec<(NodeId, bool)> = self
            .nodes()
            .filter_map(|id| {
                if !self.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("template")) {
                    return None;
                }
                let raw = self
                    .get_attribute(id, "shadowrootmode")
                    .or_else(|| self.get_attribute(id, "shadowroot"))?
                    .trim();
                if raw.eq_ignore_ascii_case("open") {
                    Some((id, true))
                } else if raw.eq_ignore_ascii_case("closed") {
                    Some((id, false))
                } else {
                    None
                }
            })
            .collect();

        for (tpl_id, open) in templates {
            let Some(host_id) = self.parent(tpl_id) else { continue };
            if self.node_type(host_id) != Some(NodeType::Element) || self.is_shadow_host(host_id) {
                continue;
            }
            let children = self.children(tpl_id);
            for child in children {
                let _ = self.append_child(host_id, child);
                self.mark_shadow_node(child);
            }
            let _ = self.remove_child(host_id, tpl_id);
            self.mark_shadow_host(host_id);
            self.declarative_shadow_open.insert(host_id, open);
        }
    }

    /// Children in the flat tree that rendering uses (CSS Scoping §2.2, HTML slots):
    /// a shadow host shows its shadow tree, not its light children; a `<slot>` in that
    /// tree shows the light children assigned to it (`slot="name"`, or unnamed ones for
    /// the default slot), or its own fallback content when none are assigned. Other
    /// nodes, and hosts whose shadow tree is not tracked, keep their DOM children.
    pub fn composed_children(&self, id: NodeId) -> Vec<NodeId> {
        if self.shadow_nodes.is_empty() {
            return self.children(id);
        }
        let kids = self.children(id);
        if self.is_shadow_host(id) && kids.iter().any(|&c| self.shadow_nodes.contains(&c)) {
            return kids.into_iter().filter(|c| self.shadow_nodes.contains(c)).collect();
        }
        if self.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("slot"))
            && let Some(host) = self.shadow_host_of(id)
        {
            let name = self.get_attribute(id, "name").unwrap_or("").trim().to_string();
            let assigned: Vec<NodeId> = self
                .children(host)
                .into_iter()
                .filter(|&c| !self.shadow_nodes.contains(&c))
                .filter(|&c| match self.node_type(c) {
                    Some(NodeType::Element) => {
                        self.get_attribute(c, "slot").unwrap_or("").trim() == name
                    }
                    // Text goes to the default slot; whitespace-only text renders nothing.
                    Some(NodeType::Text) => name.is_empty(),
                    _ => false,
                })
                .collect();
            if !assigned.is_empty() {
                return assigned;
            }
        }
        kids
    }

    /// The host whose shadow tree contains `id`, if any.
    fn shadow_host_of(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = id;
        while let Some(parent) = self.parent(cur) {
            if self.shadow_nodes.contains(&cur) && self.is_shadow_host(parent) {
                return Some(parent);
            }
            cur = parent;
        }
        None
    }

    /// Returns the document's compatibility mode.
    #[inline]
    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        self.touch();
        self.quirks_mode = mode;
    }

    /// Creates an element in the given namespace.
    pub fn create_element_ns(&mut self, tag: &str, namespace: Namespace) -> NodeId {
        self.touch();
        self.arena
            .alloc(Node::new(NodeData::Element(ElementData::new_ns(tag, namespace))))
    }

    /// Sets the "already started" flag of a `<script>` element, so that inserting it into
    /// the document never runs it. The fragment parsers behind `innerHTML` and
    /// `insertAdjacentHTML` do this for every script they create.
    pub fn mark_script_already_started(&mut self, id: NodeId) {
        self.started_scripts.insert(id);
    }

    /// Whether a `<script>` element was marked by [`Self::mark_script_already_started`].
    pub fn script_already_started(&self, id: NodeId) -> bool {
        self.started_scripts.contains(&id)
    }

    /// Returns the namespace of an element node.
    pub fn namespace(&self, id: NodeId) -> Option<Namespace> {
        match &self.arena.get(id)?.data {
            NodeData::Element(data) => Some(data.namespace),
            _ => None,
        }
    }

    #[inline]
    pub fn root_id(&self) -> NodeId {
        self.root
    }

    /// Returns the total number of allocated nodes in the DOM tree.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.arena.len()
    }

    /// Returns an iterator over all active NodeIds in the tree.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.arena.iter().map(|(id, _)| id)
    }

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        self.touch();
        self.arena
            .alloc(Node::new(NodeData::Element(ElementData::new(tag))))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.touch();
        self.arena
            .alloc(Node::new(NodeData::Text(text.to_string())))
    }

    pub fn create_comment(&mut self, comment: &str) -> NodeId {
        self.touch();
        self.arena
            .alloc(Node::new(NodeData::Comment(comment.to_string())))
    }

    pub fn get_node(&self, id: NodeId) -> Option<&Node> {
        self.arena.get(id)
    }

    pub fn get_node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.touch();
        self.arena.get_mut(id)
    }

    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> Result<bool, DomError> {
        self.touch();
        let node = self.arena.get_mut(id).ok_or(DomError::NodeNotFound)?;
        match &mut node.data {
            NodeData::Element(data) => Ok(data.remove_attribute(name)),
            _ => Err(DomError::NotAnElement),
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.arena.get(id)?.parent
    }

    pub fn node_type(&self, id: NodeId) -> Option<NodeType> {
        self.arena.get(id).map(|n| n.node_type())
    }

    pub fn children(&self, parent: NodeId) -> Vec<NodeId> {
        let mut result = Vec::new();
        let mut curr = match self.arena.get(parent) {
            Some(node) => node.first_child,
            None => return result,
        };

        while let Some(child_id) = curr {
            result.push(child_id);
            curr = self.arena.get(child_id).and_then(|n| n.next_sibling);
        }

        result
    }

    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: &str) -> Result<(), DomError> {
        self.touch();
        let node = self.arena.get_mut(id).ok_or(DomError::NodeNotFound)?;
        match &mut node.data {
            NodeData::Element(data) => {
                data.set_attribute(name, value);
                Ok(())
            }
            _ => Err(DomError::NotAnElement),
        }
    }

    pub fn get_attribute(&self, id: NodeId, name: &str) -> Option<&str> {
        let node = self.arena.get(id)?;
        match &node.data {
            NodeData::Element(data) => data.get_attribute(name),
            _ => None,
        }
    }

    pub fn tag_name(&self, id: NodeId) -> Option<&str> {
        let node = self.arena.get(id)?;
        match &node.data {
            NodeData::Element(data) => Some(&data.tag_name),
            _ => None,
        }
    }

    /// Appends `child` as the last child of `parent`.
    /// Performs cycle prevention checks and updates doubly-linked sibling pointers.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.touch();
        if parent == child {
            return Err(DomError::CycleDetected);
        }

        if child == self.root
            || matches!(
                self.arena.get(child).map(|n| &n.data),
                Some(NodeData::Document)
            )
        {
            return Err(DomError::CannotAppendDocumentRoot);
        }

        // Verify parent and child exist
        let parent_node = self.arena.get(parent).ok_or(DomError::NodeNotFound)?;
        if matches!(parent_node.data, NodeData::Text(_) | NodeData::Comment(_)) {
            return Err(DomError::CannotAppendToLeafNode);
        }

        if self.arena.get(child).is_none() {
            return Err(DomError::NodeNotFound);
        }

        // Cycle check: verify child is not an ancestor of parent
        let mut ancestor = Some(parent);
        while let Some(anc_id) = ancestor {
            if anc_id == child {
                return Err(DomError::CycleDetected);
            }
            ancestor = self.arena.get(anc_id).and_then(|n| n.parent);
        }

        // Detach child from old parent/siblings if it was attached anywhere
        self.detach_node(child)?;

        // Attach child to parent
        let old_last_child = self
            .arena
            .get(parent)
            .and_then(|p| p.last_child);

        if let Some(last_id) = old_last_child {
            // Update old last child's next_sibling to child
            if let Some(last_node) = self.arena.get_mut(last_id) {
                last_node.next_sibling = Some(child);
            }
            // Update child's prev_sibling to old last child
            if let Some(child_node) = self.arena.get_mut(child) {
                child_node.prev_sibling = Some(last_id);
                child_node.next_sibling = None;
                child_node.parent = Some(parent);
            }
            // Update parent's last_child
            if let Some(parent_node) = self.arena.get_mut(parent) {
                parent_node.last_child = Some(child);
            }
        } else {
            // First child of parent
            if let Some(child_node) = self.arena.get_mut(child) {
                child_node.prev_sibling = None;
                child_node.next_sibling = None;
                child_node.parent = Some(parent);
            }
            if let Some(parent_node) = self.arena.get_mut(parent) {
                parent_node.first_child = Some(child);
                parent_node.last_child = Some(child);
            }
        }

        Ok(())
    }

    /// Inserts `new_child` immediately before `ref_child` under `parent`, or appends if `ref_child` is `None`.
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        new_child: NodeId,
        ref_child: Option<NodeId>,
    ) -> Result<(), DomError> {
        self.touch();
        let Some(ref_id) = ref_child else {
            return self.append_child(parent, new_child);
        };
        if new_child == ref_id {
            return Ok(());
        }
        if parent == new_child {
            return Err(DomError::CycleDetected);
        }
        if new_child == self.root
            || matches!(
                self.arena.get(new_child).map(|n| &n.data),
                Some(NodeData::Document)
            )
        {
            return Err(DomError::CannotAppendDocumentRoot);
        }
        let parent_node = self.arena.get(parent).ok_or(DomError::NodeNotFound)?;
        if matches!(parent_node.data, NodeData::Text(_) | NodeData::Comment(_)) {
            return Err(DomError::CannotAppendToLeafNode);
        }
        if self.arena.get(new_child).is_none() {
            return Err(DomError::NodeNotFound);
        }
        if self.arena.get(ref_id).and_then(|n| n.parent) != Some(parent) {
            return Err(DomError::NodeNotFound);
        }
        let mut ancestor = Some(parent);
        while let Some(anc_id) = ancestor {
            if anc_id == new_child {
                return Err(DomError::CycleDetected);
            }
            ancestor = self.arena.get(anc_id).and_then(|n| n.parent);
        }

        self.detach_node(new_child)?;

        let prev_of_ref = self.arena.get(ref_id).and_then(|n| n.prev_sibling);
        if let Some(prev_id) = prev_of_ref {
            if let Some(prev_node) = self.arena.get_mut(prev_id) {
                prev_node.next_sibling = Some(new_child);
            }
        } else if let Some(p_node) = self.arena.get_mut(parent) {
            p_node.first_child = Some(new_child);
        }
        if let Some(ref_node) = self.arena.get_mut(ref_id) {
            ref_node.prev_sibling = Some(new_child);
        }
        if let Some(child_node) = self.arena.get_mut(new_child) {
            child_node.parent = Some(parent);
            child_node.prev_sibling = prev_of_ref;
            child_node.next_sibling = Some(ref_id);
        }

        Ok(())
    }

    /// Removes a child node from its parent.
    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.touch();
        let parent_of_child = self.arena.get(child).and_then(|n| n.parent);
        if parent_of_child != Some(parent) {
            return Err(DomError::NodeNotFound);
        }
        self.detach_node(child)
    }

    /// Detaches a node from its current parent and sibling links.
    pub fn detach_node(&mut self, node_id: NodeId) -> Result<(), DomError> {
        self.touch();
        let (parent, prev, next) = match self.arena.get(node_id) {
            Some(n) => (n.parent, n.prev_sibling, n.next_sibling),
            None => return Err(DomError::NodeNotFound),
        };

        if let Some(parent_node) = parent.and_then(|id| self.arena.get_mut(id)) {
            if parent_node.first_child == Some(node_id) {
                parent_node.first_child = next;
            }
            if parent_node.last_child == Some(node_id) {
                parent_node.last_child = prev;
            }
        }

        if let Some(prev_node) = prev.and_then(|id| self.arena.get_mut(id)) {
            prev_node.next_sibling = next;
        }

        if let Some(next_node) = next.and_then(|id| self.arena.get_mut(id)) {
            next_node.prev_sibling = prev;
        }

        if let Some(node) = self.arena.get_mut(node_id) {
            node.parent = None;
            node.prev_sibling = None;
            node.next_sibling = None;
        }

        Ok(())
    }
}
