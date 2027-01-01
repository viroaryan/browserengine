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
    /// An offset past the end of a node's data (`IndexSizeError`).
    IndexOutOfRange,
}

impl std::fmt::Display for DomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NodeNotFound => write!(f, "Node not found in DOM arena"),
            Self::CycleDetected => write!(f, "Cycle detected in DOM tree mutation"),
            Self::IndexOutOfRange => write!(f, "Offset is past the end of the node's data"),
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

/// A file the user chose for an `<input type=file>` (File API §4: name, type,
/// lastModified and the bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct FileData {
    pub name: String,
    pub mime: String,
    /// Milliseconds since the Unix epoch.
    pub last_modified: f64,
    pub bytes: std::sync::Arc<[u8]>,
}

/// One value of a form's entry list (HTML §4.10.21.4): text, or a file.
#[derive(Debug, Clone, PartialEq)]
pub enum FormValue {
    Text(String),
    File(std::sync::Arc<FileData>),
}

impl FormValue {
    /// The value as text: a file stands for its name (urlencoded and text/plain bodies,
    /// GET queries).
    pub fn as_text(&self) -> &str {
        match self {
            FormValue::Text(s) => s,
            FormValue::File(f) => &f.name,
        }
    }
}

/// Why an element is in the top layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopLayerKind {
    /// A dialog opened with `showModal()`.
    Modal,
    /// A popover in its showing state.
    Popover,
    /// The element shown fullscreen (`requestFullscreen()`).
    Fullscreen,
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
    /// Live `Range`s over this tree, kept valid across mutations (WHATWG DOM §5.2).
    live_ranges: crate::range_selection::LiveRangeRegistry,
    /// The live range the document's selection holds (Selection API §2), painted as a
    /// highlight. Changing it changes `version`, so the page repaints.
    selection_range: Option<u64>,
    /// The XML-only character data kinds: CDATA sections (kept as Text) and processing
    /// instructions (kept as Comments, which are not rendered either).
    char_kinds: HashMap<NodeId, CharKind>,
    /// Names of elements that `createElementNS` made outside the defaults: a prefix, a
    /// namespace other than HTML, SVG and MathML, or a local name with upper-case letters
    /// (element tag names are otherwise stored lower-cased).
    element_names: HashMap<NodeId, crate::names::QualifiedName>,
    /// Style sheet text that script made through the CSS Object Model for a `<style>`
    /// element: `(text, source)`. It stands in for the element's own text while that
    /// text still equals `source`; once the element's text changes, the new text wins.
    sheet_overrides: HashMap<NodeId, (String, String)>,
    /// Form control state that is not markup (HTML §4.10.5.4, §4.10.18.1): the current
    /// value of an `<input>` in "value" mode or a `<textarea>` once script or the user
    /// changed it (its "dirty value flag" is set), and the checkedness of a checkbox or
    /// radio button once it changed. The `value` / `checked` attributes stay the defaults.
    control_values: HashMap<NodeId, String>,
    control_checked: HashMap<NodeId, bool>,
    /// `setCustomValidity` messages (HTML §4.10.20.3): a control with one is invalid.
    custom_validity: HashMap<NodeId, String>,
    /// Controls whose "user validity" is set (HTML §4.10.18.4): the user changed and
    /// committed their value, or a submission was attempted. `:user-valid` and
    /// `:user-invalid` apply only to these.
    user_validity: std::collections::HashSet<NodeId>,
    /// The document's top layer (CSS Positioned Layout 4 §3): modal dialogs and showing
    /// popovers, painted above everything else in this order, the last on top.
    top_layer: Vec<(NodeId, TopLayerKind)>,
    /// `<img>` elements that got a `src` while not in the document (`new Image()`
    /// preloads): HTML loads them all the same.
    detached_images: Vec<NodeId>,
    /// The files chosen in each `<input type=file>` (its "selected files").
    input_files: HashMap<NodeId, Vec<std::sync::Arc<FileData>>>,
}

/// What a Text or Comment node stands for when it is not a plain one (WHATWG DOM §4.11,
/// §4.13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CharKind {
    /// A `CDATASection` (a Text node).
    CData,
    /// A `ProcessingInstruction` with this target (a Comment node holding its data).
    ProcessingInstruction(String),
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
            live_ranges: crate::range_selection::LiveRangeRegistry::new(),
            selection_range: None,
            char_kinds: HashMap::new(),
            element_names: HashMap::new(),
            sheet_overrides: HashMap::new(),
            control_values: HashMap::new(),
            control_checked: HashMap::new(),
            custom_validity: HashMap::new(),
            user_validity: std::collections::HashSet::new(),
            top_layer: Vec::new(),
            detached_images: Vec::new(),
            input_files: HashMap::new(),
        }
    }

    /// Sets (or with `None` clears) the CSSOM text of the `<style>` element `node`, made
    /// while the element's own text was `source`.
    pub fn set_sheet_override(&mut self, node: NodeId, value: Option<(String, String)>) {
        let changed = match value {
            Some(v) => self.sheet_overrides.insert(node, v.clone()).as_ref() != Some(&v),
            None => self.sheet_overrides.remove(&node).is_some(),
        };
        if changed {
            self.touch();
        }
    }

    /// The sheet text to use for the `<style>` element `node` whose own text is
    /// `current`: the CSSOM text when script changed the sheet since, else `None`.
    pub fn sheet_override(&self, node: NodeId, current: &str) -> Option<&str> {
        match self.sheet_overrides.get(&node) {
            Some((text, source)) if source == current => Some(text),
            _ => None,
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

    /// Replaces the interaction state without changing `version`: for a change the caller
    /// has shown cannot alter any computed style (a `:hover` move no selector depends on),
    /// so caches keyed by the version stay valid.
    pub fn set_element_state_keeping_version(&mut self, state: ElementState) {
        self.element_state = state;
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

    /// Creates a `CDATASection` node holding `data`.
    pub fn create_cdata_section(&mut self, data: &str) -> NodeId {
        let id = self.create_text(data);
        self.char_kinds.insert(id, CharKind::CData);
        id
    }

    /// Creates a `ProcessingInstruction` node `<?target data?>`.
    pub fn create_processing_instruction(&mut self, target: &str, data: &str) -> NodeId {
        let id = self.create_comment(data);
        self.char_kinds.insert(id, CharKind::ProcessingInstruction(target.to_string()));
        id
    }

    /// The XML-only kind of a Text or Comment node, if it has one.
    pub fn char_kind(&self, id: NodeId) -> Option<&CharKind> {
        self.char_kinds.get(&id)
    }

    /// Gives `id` the kind of node `like` has (for clones).
    pub fn copy_char_kind(&mut self, like: NodeId, id: NodeId) {
        if let Some(k) = self.char_kinds.get(&like).cloned() {
            self.char_kinds.insert(id, k);
        }
    }

    /// Creates an element from a name that "validate and extract" accepted
    /// (`createElementNS`). HTML, SVG and MathML names without a prefix are stored the
    /// usual way; any other name is remembered beside the element.
    pub fn create_element_qualified(&mut self, name: &crate::names::QualifiedName) -> NodeId {
        use crate::names::{HTML_NS, MATHML_NS, SVG_NS};
        let namespace = match name.namespace.as_deref() {
            Some(SVG_NS) => Namespace::Svg,
            Some(MATHML_NS) => Namespace::MathMl,
            _ => Namespace::Html,
        };
        let id = self.create_element_ns(&name.local_name, namespace);
        let standard = matches!(name.namespace.as_deref(), Some(HTML_NS | SVG_NS | MATHML_NS));
        if !standard || name.prefix.is_some() || name.local_name.chars().any(|c| c.is_ascii_uppercase()) {
            self.element_names.insert(id, name.clone());
        }
        id
    }

    /// The namespace, prefix and local name of an element (WHATWG DOM §4.9).
    pub fn element_name(&self, id: NodeId) -> Option<crate::names::QualifiedName> {
        use crate::names::{HTML_NS, MATHML_NS, SVG_NS};
        if let Some(n) = self.element_names.get(&id) {
            return Some(n.clone());
        }
        let NodeData::Element(data) = &self.arena.get(id)?.data else { return None };
        let ns = match data.namespace {
            Namespace::Html => HTML_NS,
            Namespace::Svg => SVG_NS,
            Namespace::MathMl => MATHML_NS,
        };
        Some(crate::names::QualifiedName { namespace: Some(ns.to_string()), prefix: None, local_name: data.tag_name.clone() })
    }

    /// The element's `tagName` in an HTML document: its qualified name, upper-cased when
    /// the element is in the HTML namespace.
    pub fn html_tag_name(&self, id: NodeId) -> Option<String> {
        let name = self.element_name(id)?;
        let q = name.qualified();
        Some(if name.namespace.as_deref() == Some(crate::names::HTML_NS) { q.to_ascii_uppercase() } else { q })
    }

    /// Gives element `id` the name element `like` has (for clones).
    pub fn copy_element_name(&mut self, like: NodeId, id: NodeId) {
        if let Some(n) = self.element_names.get(&like).cloned() {
            self.element_names.insert(id, n);
        }
    }

    /// True for a Text node that is not a CDATA section ("exclusive Text node").
    pub fn is_exclusive_text(&self, id: NodeId) -> bool {
        matches!(self.arena.get(id).map(|x| &x.data), Some(NodeData::Text(_))) && !self.char_kinds.contains_key(&id)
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
                if (name.eq_ignore_ascii_case("src") || name.eq_ignore_ascii_case("srcset"))
                    && self.is_tag(id, "img")
                    && !self.is_inclusive_ancestor(self.root, id)
                    && !self.detached_images.contains(&id)
                {
                    self.detached_images.push(id);
                }
                Ok(())
            }
            _ => Err(DomError::NotAnElement),
        }
    }

    /// `<img>` elements given a source while out of the document that are still out of
    /// it (inserted ones are found in the tree). Their loads go on like any image's.
    pub fn detached_images(&self) -> Vec<NodeId> {
        self.detached_images
            .iter()
            .copied()
            .filter(|&id| self.arena.get(id).is_some() && !self.is_inclusive_ancestor(self.root, id))
            .collect()
    }

    pub fn get_attribute(&self, id: NodeId, name: &str) -> Option<&str> {
        let node = self.arena.get(id)?;
        match &node.data {
            NodeData::Element(data) => data.get_attribute(name),
            _ => None,
        }
    }

    /// The value a form control holds now: the dirty value if it has one, else its
    /// default (the `value` attribute, or a `<textarea>`'s text). `None` for non-elements.
    pub fn control_value(&self, id: NodeId) -> Option<String> {
        if let Some(v) = self.control_values.get(&id) {
            return Some(v.clone());
        }
        let node = self.arena.get(id)?;
        let NodeData::Element(data) = &node.data else { return None };
        if data.tag_name == "textarea" {
            let mut text = String::new();
            for child in self.children(id) {
                if let Some(Node { data: NodeData::Text(t), .. }) = self.arena.get(child) {
                    text.push_str(t);
                }
            }
            return Some(text);
        }
        Some(data.get_attribute("value").unwrap_or("").to_string())
    }

    /// The dirty value of a form control, if script or the user has set one.
    pub fn dirty_control_value(&self, id: NodeId) -> Option<&str> {
        self.control_values.get(&id).map(String::as_str)
    }

    /// Sets a form control's current value (sets its dirty value flag).
    pub fn set_control_value(&mut self, id: NodeId, value: &str) {
        if self.control_values.get(&id).map(String::as_str) != Some(value) {
            self.control_values.insert(id, value.to_string());
            self.touch();
        }
    }

    /// Whether a checkbox or radio button is checked now (its attribute until it changed).
    /// For an `<option>` this is its selectedness (the `selected` attribute until it
    /// changed); [`Self::selected_options`] applies the select element's rules on top.
    pub fn checkedness(&self, id: NodeId) -> bool {
        self.control_checked.get(&id).copied().unwrap_or_else(|| {
            let attr = if self.is_tag(id, "option") { "selected" } else { "checked" };
            self.get_attribute(id, attr).is_some()
        })
    }

    fn is_tag(&self, id: NodeId, tag: &str) -> bool {
        self.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag))
    }

    /// A `<select>`'s options in tree order: its `<option>` children and those of its
    /// `<optgroup>` children (HTML "list of options").
    pub fn select_options(&self, select: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        for c in self.children(select) {
            if self.is_tag(c, "option") {
                out.push(c);
            } else if self.is_tag(c, "optgroup") {
                out.extend(self.children(c).into_iter().filter(|&g| self.is_tag(g, "option")));
            }
        }
        out
    }

    /// Whether an option cannot be chosen: its own `disabled`, or its optgroup's.
    pub fn option_disabled(&self, option: NodeId) -> bool {
        self.get_attribute(option, "disabled").is_some()
            || self.parent(option).is_some_and(|p| self.is_tag(p, "optgroup") && self.get_attribute(p, "disabled").is_some())
    }

    /// The options selected now, after HTML's selectedness setting algorithm: a single
    /// `<select>` (no `multiple`, no `size` above 1) shows exactly one, the last selected
    /// one, or the first that is not disabled when none is.
    pub fn selected_options(&self, select: NodeId) -> Vec<NodeId> {
        let options = self.select_options(select);
        let selected: Vec<NodeId> = options.iter().copied().filter(|&o| self.checkedness(o)).collect();
        let multiple = self.get_attribute(select, "multiple").is_some();
        let size = self.get_attribute(select, "size").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(1);
        if multiple {
            return selected;
        }
        if let Some(&last) = selected.last() {
            return vec![last];
        }
        // The first enabled option shows when nothing was chosen yet; once script or the
        // user has set the selection (to nothing, e.g. `value = "no match"`), it stays empty.
        let chosen = options.iter().any(|o| self.control_checked.contains_key(o));
        if size <= 1
            && !chosen
            && let Some(first) = options.iter().copied().find(|&o| !self.option_disabled(o))
        {
            return vec![first];
        }
        Vec::new()
    }

    /// The `<select>` an option belongs to (directly or through an optgroup).
    pub fn option_select(&self, option: NodeId) -> Option<NodeId> {
        let p = self.parent(option)?;
        if self.is_tag(p, "select") {
            Some(p)
        } else if self.is_tag(p, "optgroup") {
            self.parent(p).filter(|&s| self.is_tag(s, "select"))
        } else {
            None
        }
    }

    /// Whether an option is selected now, by its select's rules (`:checked`, `selected`).
    pub fn option_is_selected(&self, option: NodeId) -> bool {
        match self.option_select(option) {
            Some(sel) => self.selected_options(sel).contains(&option),
            None => self.checkedness(option),
        }
    }

    /// Selects `option` (or deselects it). In a single select, selecting one deselects
    /// the others (HTML: setting `selected` or `selectedIndex`).
    pub fn set_option_selected(&mut self, option: NodeId, on: bool) {
        let select = self.option_select(option);
        if on
            && let Some(sel) = select
            && self.get_attribute(sel, "multiple").is_none()
        {
            for o in self.select_options(sel) {
                if o != option {
                    self.set_checkedness(o, false);
                }
            }
        }
        self.set_checkedness(option, on);
    }

    /// The files chosen in an `<input type=file>`, in order.
    pub fn input_files(&self, id: NodeId) -> &[std::sync::Arc<FileData>] {
        self.input_files.get(&id).map_or(&[], |v| v.as_slice())
    }

    /// Replaces the files chosen in an `<input type=file>` (empty clears them).
    pub fn set_input_files(&mut self, id: NodeId, files: Vec<std::sync::Arc<FileData>>) {
        if files.is_empty() {
            self.input_files.remove(&id);
        } else {
            self.input_files.insert(id, files);
        }
        self.touch();
    }

    /// The top layer, bottom first.
    pub fn top_layer(&self) -> &[(NodeId, TopLayerKind)] {
        &self.top_layer
    }

    /// Whether `id` is in the top layer.
    pub fn in_top_layer(&self, id: NodeId) -> bool {
        self.top_layer.iter().any(|&(n, _)| n == id)
    }

    /// `:modal`: a dialog opened with `showModal()`.
    pub fn is_modal(&self, id: NodeId) -> bool {
        self.top_layer.iter().any(|&(n, k)| n == id && k == TopLayerKind::Modal)
    }

    /// `:popover-open`: a popover in its showing state.
    pub fn is_popover_open(&self, id: NodeId) -> bool {
        self.top_layer.iter().any(|&(n, k)| n == id && k == TopLayerKind::Popover)
    }

    /// `:fullscreen`: the element shown fullscreen.
    pub fn is_fullscreen(&self, id: NodeId) -> bool {
        self.fullscreen_element() == Some(id)
    }

    /// The fullscreen element (`document.fullscreenElement`): the topmost one requested.
    pub fn fullscreen_element(&self) -> Option<NodeId> {
        self.top_layer.iter().rev().find(|&&(_, k)| k == TopLayerKind::Fullscreen).map(|&(n, _)| n)
    }

    /// Adds `id` to the top of the top layer (moving it there when it is already in).
    pub fn add_to_top_layer(&mut self, id: NodeId, kind: TopLayerKind) {
        self.top_layer.retain(|&(n, _)| n != id);
        self.top_layer.push((id, kind));
        self.touch();
    }

    /// Removes `id` from the top layer. Returns whether it was there.
    pub fn remove_from_top_layer(&mut self, id: NodeId) -> bool {
        let before = self.top_layer.len();
        self.top_layer.retain(|&(n, _)| n != id);
        let removed = self.top_layer.len() != before;
        if removed {
            self.touch();
        }
        removed
    }

    /// Sets a checkbox's or radio button's checkedness (sets its dirty checkedness flag).
    pub fn set_checkedness(&mut self, id: NodeId, checked: bool) {
        if self.control_checked.insert(id, checked) != Some(checked) {
            self.touch();
        }
    }

    /// The control's `setCustomValidity` message, if it has a non-empty one.
    pub fn custom_validity(&self, id: NodeId) -> Option<&str> {
        self.custom_validity.get(&id).map(String::as_str)
    }

    /// `setCustomValidity(message)`: an empty message clears it.
    pub fn set_custom_validity(&mut self, id: NodeId, message: &str) {
        let changed = if message.is_empty() {
            self.custom_validity.remove(&id).is_some()
        } else {
            self.custom_validity.insert(id, message.to_string()).as_deref() != Some(message)
        };
        if changed {
            self.touch();
        }
    }

    /// Whether the control's user validity is set (see [`Self::set_user_validity`]).
    pub fn user_validity(&self, id: NodeId) -> bool {
        self.user_validity.contains(&id)
    }

    /// Sets or clears the control's user validity: set when the user commits a change
    /// or a form submission is attempted, cleared by the reset algorithm.
    pub fn set_user_validity(&mut self, id: NodeId, on: bool) {
        let changed = if on { self.user_validity.insert(id) } else { self.user_validity.remove(&id) };
        if changed {
            self.touch();
        }
    }

    /// HTML "reset algorithm" state part: drops the dirty value and checkedness, so the
    /// control shows its defaults again.
    pub fn reset_control_state(&mut self, id: NodeId) {
        let a = self.control_values.remove(&id).is_some()
            | self.input_files.remove(&id).is_some()
            | self.user_validity.remove(&id);
        let b = self.control_checked.remove(&id).is_some();
        // A select resets its options to their `selected` attributes.
        let mut c = false;
        if self.is_tag(id, "select") {
            for o in self.select_options(id) {
                c |= self.control_checked.remove(&o).is_some();
            }
        }
        if a || b || c {
            self.touch();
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
        let insert_index = (!self.live_ranges.is_empty()).then(|| self.child_count(parent));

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
        if let Some(index) = insert_index {
            self.live_ranges.notify_insert(parent, index, 1);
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
        let insert_index = (!self.live_ranges.is_empty()).then(|| self.index_in_parent(ref_id));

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
        if let Some(index) = insert_index {
            self.live_ranges.notify_insert(parent, index, 1);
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
        let removed_at = match parent {
            Some(p) if !self.live_ranges.is_empty() => Some((p, self.index_in_parent(node_id))),
            _ => None,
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
        if let Some((old_parent, index)) = removed_at {
            // The detached subtree keeps its inner links, so boundary points inside it are
            // still found by walking up to `node_id`.
            let mut ranges = std::mem::take(&mut self.live_ranges);
            ranges.notify_remove(self, node_id, old_parent, index);
            self.live_ranges = ranges;
        }

        Ok(())
    }

    /// The position of `node` among its parent's children (0 when it has no parent).
    /// WHATWG DOM §4.2.3 "ensure pre-insert validity" (and its replace-a-child variant
    /// when `replacing` names the child being replaced): `Err` carries the name of the
    /// DOMException to throw. Fragments are elements tagged `__fragment__` here.
    pub fn check_pre_insert(
        &self,
        parent: NodeId,
        node: NodeId,
        child: Option<NodeId>,
        replacing: Option<NodeId>,
    ) -> Result<(), &'static str> {
        let (Some(p), Some(n)) = (self.get_node(parent), self.get_node(node)) else {
            return Err("NotFoundError");
        };
        // 1. Only documents, fragments and elements hold children.
        if matches!(p.data, NodeData::Text(_) | NodeData::Comment(_)) {
            return Err("HierarchyRequestError");
        }
        // 2. A node cannot go inside itself or its own descendants.
        if self.is_inclusive_ancestor(node, parent) {
            return Err("HierarchyRequestError");
        }
        // 3. The reference (or replaced) child must belong to `parent`.
        if let Some(c) = child.or(replacing)
            && self.parent(c) != Some(parent)
        {
            return Err("NotFoundError");
        }
        // 4. A document is never inserted.
        if matches!(n.data, NodeData::Document) {
            return Err("HierarchyRequestError");
        }
        let node_is_text = matches!(n.data, NodeData::Text(_))
            && !matches!(self.char_kind(node), Some(CharKind::ProcessingInstruction(_)));
        // 5. Text never sits directly under a document.
        if node_is_text && matches!(p.data, NodeData::Document) {
            return Err("HierarchyRequestError");
        }
        // 6. A document keeps at most one element child.
        if matches!(p.data, NodeData::Document) {
            let other_elements = self
                .children(parent)
                .into_iter()
                .filter(|&c| Some(c) != replacing && self.is_element(c))
                .count();
            let incoming = if self.is_fragment(node) {
                let kids = self.children(node);
                if kids.iter().any(|&k| self.is_text_like(k)) {
                    return Err("HierarchyRequestError");
                }
                kids.iter().filter(|&&k| self.is_element(k)).count()
            } else {
                usize::from(self.is_element(node))
            };
            if incoming > 1 || (incoming == 1 && other_elements > 0) {
                return Err("HierarchyRequestError");
            }
        }
        Ok(())
    }

    fn is_element(&self, id: NodeId) -> bool {
        matches!(self.get_node(id).map(|n| &n.data), Some(NodeData::Element(_))) && !self.is_fragment(id)
    }

    fn is_fragment(&self, id: NodeId) -> bool {
        self.tag_name(id) == Some("__fragment__")
    }

    fn is_text_like(&self, id: NodeId) -> bool {
        matches!(self.get_node(id).map(|n| &n.data), Some(NodeData::Text(_)))
            && !matches!(self.char_kind(id), Some(CharKind::ProcessingInstruction(_)))
    }

    pub fn index_in_parent(&self, node: NodeId) -> usize {
        let mut index = 0;
        let mut cur = self.arena.get(node).and_then(|n| n.prev_sibling);
        while let Some(id) = cur {
            index += 1;
            cur = self.arena.get(id).and_then(|n| n.prev_sibling);
        }
        index
    }

    /// How many children `node` has.
    pub fn child_count(&self, node: NodeId) -> usize {
        let mut count = 0;
        let mut cur = self.arena.get(node).and_then(|n| n.first_child);
        while let Some(id) = cur {
            count += 1;
            cur = self.arena.get(id).and_then(|n| n.next_sibling);
        }
        count
    }

    /// The live ranges over this tree.
    pub fn live_ranges(&self) -> &crate::range_selection::LiveRangeRegistry {
        &self.live_ranges
    }

    /// The live ranges over this tree, to create, change or drop one.
    pub fn live_ranges_mut(&mut self) -> &mut crate::range_selection::LiveRangeRegistry {
        &mut self.live_ranges
    }

    /// The live range id of the document's selection, if it has one.
    pub fn selection_range(&self) -> Option<u64> {
        self.selection_range
    }

    /// The document's selection range: the selection, as painted, when it is not
    /// collapsed.
    pub fn selection(&self) -> Option<&crate::range_selection::Range> {
        self.live_ranges.get(self.selection_range?)
    }

    /// Makes live range `id` the document's selection (`None` empties it).
    pub fn set_selection_range(&mut self, id: Option<u64>) {
        if self.selection_range != id {
            self.selection_range = id;
            self.touch();
        }
    }

    /// Marks the document's selection as changed in place (its range moved), so the
    /// highlight is painted again.
    pub fn selection_moved(&mut self) {
        if self.selection_range.is_some() {
            self.touch();
        }
    }

    /// The character data of a `Text` or `Comment` node.
    pub fn character_data(&self, node: NodeId) -> Option<&str> {
        match &self.arena.get(node)?.data {
            NodeData::Text(s) | NodeData::Comment(s) => Some(s),
            _ => None,
        }
    }

    /// WHATWG DOM "replace data": replaces `count` characters of `node`'s data from
    /// `offset` (both in Unicode scalar values) with `data`, and moves live range
    /// boundary points as the standard says. `count` is clamped to the data's end.
    pub fn replace_data(&mut self, node: NodeId, offset: usize, count: usize, data: &str) -> Result<(), DomError> {
        self.touch();
        let (removed, inserted) = {
            let n = self.arena.get_mut(node).ok_or(DomError::NodeNotFound)?;
            let (NodeData::Text(s) | NodeData::Comment(s)) = &mut n.data else {
                return Err(DomError::CannotAppendToLeafNode);
            };
            let len = s.chars().count();
            if offset > len {
                return Err(DomError::IndexOutOfRange);
            }
            let count = count.min(len - offset);
            let start = char_to_byte(s, offset);
            let end = char_to_byte(s, offset + count);
            s.replace_range(start..end, data);
            (count, data.chars().count())
        };
        if !self.live_ranges.is_empty() {
            self.live_ranges.notify_replace_data(node, offset, removed, inserted);
        }
        Ok(())
    }

    /// WHATWG DOM "split a Text node": cuts `node` at `offset` (in Unicode scalar values),
    /// inserts the tail as a new `Text` node after it and returns that node. Live ranges
    /// in the tail move into the new node.
    pub fn split_text(&mut self, node: NodeId, offset: usize) -> Result<NodeId, DomError> {
        let tail = match self.arena.get(node).map(|n| &n.data) {
            Some(NodeData::Text(s)) => {
                let len = s.chars().count();
                if offset > len {
                    return Err(DomError::IndexOutOfRange);
                }
                s[char_to_byte(s, offset)..].to_string()
            }
            Some(_) => return Err(DomError::CannotAppendToLeafNode),
            None => return Err(DomError::NodeNotFound),
        };
        let count = tail.chars().count();
        let new_node = self.create_text(&tail);
        if let Some(parent) = self.parent(node) {
            let index = self.index_in_parent(node);
            let next = self.arena.get(node).and_then(|n| n.next_sibling);
            self.insert_before(parent, new_node, next)?;
            if !self.live_ranges.is_empty() {
                self.live_ranges.notify_split_text(node, new_node, offset);
                self.live_ranges.notify_split_parent(parent, index);
            }
        }
        self.replace_data(node, offset, count, "")?;
        Ok(new_node)
    }

    /// WHATWG DOM `Node.normalize()`: removes empty `Text` descendants and merges runs of
    /// adjacent ones into the first, moving live range boundary points along.
    pub fn normalize(&mut self, root: NodeId) {
        let mut stack = vec![root];
        let mut texts = Vec::new();
        while let Some(n) = stack.pop() {
            let kids = self.children(n);
            for &k in kids.iter().rev() {
                stack.push(k);
            }
            if n != root && self.is_exclusive_text(n) {
                texts.push(n);
            }
        }
        for node in texts {
            // Merged into an earlier text node already.
            if self.arena.get(node).is_none_or(|n| n.parent.is_none()) && node != root {
                continue;
            }
            let Some(length) = self.character_data(node).map(|s| s.chars().count()) else { continue };
            if length == 0 {
                if let Some(p) = self.parent(node) {
                    let _ = self.remove_child(p, node);
                }
                continue;
            }
            let mut following = Vec::new();
            let mut cur = self.arena.get(node).and_then(|n| n.next_sibling);
            while let Some(id) = cur {
                if !self.is_exclusive_text(id) {
                    break;
                }
                following.push(id);
                cur = self.arena.get(id).and_then(|n| n.next_sibling);
            }
            if following.is_empty() {
                continue;
            }
            let data: String = following.iter().filter_map(|&id| self.character_data(id)).collect();
            let _ = self.replace_data(node, length, 0, &data);
            let mut at = length;
            for &id in &following {
                if !self.live_ranges.is_empty() {
                    let parent = self.parent(id);
                    let index = self.index_in_parent(id);
                    self.live_ranges.notify_merge_text(id, parent, index, node, at);
                }
                at += self.character_data(id).map_or(0, |s| s.chars().count());
            }
            for id in following {
                if let Some(p) = self.parent(id) {
                    let _ = self.remove_child(p, id);
                }
            }
        }
    }
}

/// The byte index of the `chars`-th Unicode scalar value of `s` (its length past the end).
fn char_to_byte(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i)
}
