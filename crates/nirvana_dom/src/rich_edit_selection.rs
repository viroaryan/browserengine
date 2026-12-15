//! Rich-Text Editing (`contenteditable` / `execCommand` / `InputEvent`),
//! Multi-Range Selection & Caret Navigation (with UAX #9 Bidi support),
//! DOM Live Range Mutations (`extractContents` / `cloneContents` / `surroundContents`),
//! HTML5 & XML `DOMSerializer` / `DOMParser` / `Range.createContextualFragment`,
//! and Clipboard & Drag-and-Drop `DataTransfer` Engine.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero clippy warnings.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

use crate::node::{ElementData, Namespace, NodeData, NodeId, NodeType};
use crate::tree::{DomError, DomTree};

// ============================================================================
// 1. Core Error Types, Character Utilities & DOM Tree Helpers
// ============================================================================

/// Error returned by live DOM `Range` and `SelectionModel` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomRangeError {
    /// Offset is out of bounds for the container node.
    IndexSizeError(String),
    /// Container or target node has an invalid `NodeType` for the operation.
    InvalidNodeTypeError(String),
    /// Nodes belong to different disconnected trees/documents.
    WrongDocumentError,
    /// Operation or comparison mode is not supported.
    NotSupportedError(String),
    /// Range state violates operation preconditions.
    InvalidStateError(String),
    /// Mutation would violate DOM tree hierarchy constraints.
    HierarchyRequestError(String),
    /// Underlying `DomTree` mutation error.
    Dom(DomError),
}

impl From<DomError> for DomRangeError {
    fn from(err: DomError) -> Self {
        Self::Dom(err)
    }
}

impl fmt::Display for DomRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IndexSizeError(msg) => write!(f, "IndexSizeError: {msg}"),
            Self::InvalidNodeTypeError(msg) => write!(f, "InvalidNodeTypeError: {msg}"),
            Self::WrongDocumentError => {
                write!(f, "WrongDocumentError: boundary points belong to different trees")
            }
            Self::NotSupportedError(msg) => write!(f, "NotSupportedError: {msg}"),
            Self::InvalidStateError(msg) => write!(f, "InvalidStateError: {msg}"),
            Self::HierarchyRequestError(msg) => write!(f, "HierarchyRequestError: {msg}"),
            Self::Dom(err) => write!(f, "DomError: {err}"),
        }
    }
}

impl std::error::Error for DomRangeError {}

/// Error returned by `RichEditor` command execution and transaction management.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorError {
    /// Target selection or node is not inside an editable host.
    NotEditable(String),
    /// Command is disallowed in `contenteditable="plaintext-only"` mode.
    DisallowedInPlaintextOnly(String),
    /// No active selection or caret exists in the editor.
    NoSelection,
    /// Command argument is invalid (e.g., unsupported `formatBlock` tag or unsafe URL).
    InvalidCommandArgument(String),
    /// `beforeinput` event was canceled by a registered listener.
    CanceledByBeforeInput,
    /// Transaction state error (e.g., commit/rollback without an active transaction).
    TransactionError(String),
    /// Underlying DOM range error.
    Range(DomRangeError),
    /// Underlying DOM tree error.
    Dom(DomError),
}

impl From<DomRangeError> for EditorError {
    fn from(err: DomRangeError) -> Self {
        Self::Range(err)
    }
}

impl From<DomError> for EditorError {
    fn from(err: DomError) -> Self {
        Self::Dom(err)
    }
}

impl fmt::Display for EditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEditable(msg) => write!(f, "NotEditable: {msg}"),
            Self::DisallowedInPlaintextOnly(msg) => {
                write!(f, "DisallowedInPlaintextOnly: {msg}")
            }
            Self::NoSelection => write!(f, "NoSelection: editor has no active selection"),
            Self::InvalidCommandArgument(msg) => write!(f, "InvalidCommandArgument: {msg}"),
            Self::CanceledByBeforeInput => {
                write!(f, "CanceledByBeforeInput: beforeinput listener canceled command")
            }
            Self::TransactionError(msg) => write!(f, "TransactionError: {msg}"),
            Self::Range(err) => write!(f, "{err}"),
            Self::Dom(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EditorError {}

/// Error returned by XML/HTML parsing and serialization operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParserError {
    /// Well-formedness error in XML (`application/xhtml+xml` or `image/svg+xml`).
    WellFormednessError(String),
    /// Unsupported MIME type passed to `DOMParser`.
    UnsupportedMimeType(String),
    /// Invalid node or fragment state during serialization or contextual parsing.
    InvalidContext(String),
    /// Underlying DOM range or tree error.
    Range(DomRangeError),
}

impl From<DomRangeError> for ParserError {
    fn from(err: DomRangeError) -> Self {
        Self::Range(err)
    }
}

impl From<DomError> for ParserError {
    fn from(err: DomError) -> Self {
        Self::Range(DomRangeError::Dom(err))
    }
}

impl fmt::Display for ParserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WellFormednessError(msg) => write!(f, "WellFormednessError: {msg}"),
            Self::UnsupportedMimeType(msg) => write!(f, "UnsupportedMimeType: {msg}"),
            Self::InvalidContext(msg) => write!(f, "InvalidContext: {msg}"),
            Self::Range(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ParserError {}

/// Error returned by `DataTransferStore` and `DragDropStateMachine` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataTransferError {
    /// Operation attempted in `Protected` or `ReadOnly` mode when disallowed.
    ModeViolation(String),
    /// Invalid drag-and-drop state transition.
    InvalidTransition(String),
    /// Requested MIME format was invalid or empty.
    InvalidFormat(String),
    /// Underlying editor error during drop application.
    Editor(EditorError),
}

impl From<EditorError> for DataTransferError {
    fn from(err: EditorError) -> Self {
        Self::Editor(err)
    }
}

impl fmt::Display for DataTransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModeViolation(msg) => write!(f, "ModeViolation: {msg}"),
            Self::InvalidTransition(msg) => write!(f, "InvalidTransition: {msg}"),
            Self::InvalidFormat(msg) => write!(f, "InvalidFormat: {msg}"),
            Self::Editor(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for DataTransferError {}

// --- Character & String Helpers ---

/// Returns the number of Unicode scalar values (`char`s) in `s`.
#[inline]
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Converts a `char` offset in `s` into a UTF-8 byte index (clamped to `s.len()`).
#[inline]
pub fn char_to_byte(s: &str, char_offset: usize) -> usize {
    if char_offset == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_offset)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

/// Converts a UTF-8 byte index in `s` into a `char` offset.
#[inline]
pub fn byte_to_char(s: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(s.len());
    let mut safe_byte = clamped;
    while safe_byte > 0 && !s.is_char_boundary(safe_byte) {
        safe_byte -= 1;
    }
    s[..safe_byte].chars().count()
}

/// Returns the substring `[start_char..end_char)` by Unicode scalar offset.
pub fn slice_chars(s: &str, start_char: usize, end_char: usize) -> String {
    if start_char >= end_char {
        return String::new();
    }
    let b_start = char_to_byte(s, start_char);
    let b_end = char_to_byte(s, end_char);
    if b_start >= b_end {
        return String::new();
    }
    s[b_start..b_end].to_string()
}

/// Removes characters `[start_char..end_char)` from `s` and returns the removed substring.
pub fn splice_out_chars(s: &mut String, start_char: usize, end_char: usize) -> String {
    if start_char >= end_char {
        return String::new();
    }
    let b_start = char_to_byte(s, start_char);
    let b_end = char_to_byte(s, end_char);
    if b_start >= b_end {
        return String::new();
    }
    let removed = s[b_start..b_end].to_string();
    s.replace_range(b_start..b_end, "");
    removed
}

/// Inserts `text` into `s` at `char_offset`.
pub fn insert_str_at_char(s: &mut String, char_offset: usize, text: &str) {
    let byte_idx = char_to_byte(s, char_offset);
    s.insert_str(byte_idx, text);
}

// --- Tag Classification Tables (WHATWG HTML §13.3 & Editing) ---

/// HTML5 void elements (WHATWG HTML §13.1.2).
const HTML_VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// HTML5 rawtext / RCDATA elements whose text contents are not escaped on HTML serialization.
const HTML_RAWTEXT_ELEMENTS: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

/// HTML boolean attributes eligible for minimization when value is empty or matches attribute name.
const HTML_BOOLEAN_ATTRIBUTES: &[&str] = &[
    "allowfullscreen",
    "async",
    "autofocus",
    "autoplay",
    "checked",
    "controls",
    "default",
    "defer",
    "disabled",
    "formnovalidate",
    "hidden",
    "inert",
    "ismap",
    "itemscope",
    "loop",
    "multiple",
    "muted",
    "nomodule",
    "novalidate",
    "open",
    "playsinline",
    "readonly",
    "required",
    "reversed",
    "selected",
    "truespeed",
];

/// Block-level HTML element tag names used by editing, block splitting, and caret line/paragraph motion.
const HTML_BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

/// Inline formatting tags recognized by `removeFormat` and inline style toggling.
const INLINE_FORMAT_TAGS: &[&str] = &[
    "b", "strong", "i", "em", "u", "s", "strike", "del", "sub", "sup", "font", "span", "code",
    "mark", "small", "big", "tt", "kbd", "samp", "var", "cite", "q", "ins",
];

/// Returns `true` if `tag` is an HTML void element.
#[inline]
pub fn is_void_html_tag(tag: &str) -> bool {
    HTML_VOID_ELEMENTS
        .iter()
        .any(|&t| t.eq_ignore_ascii_case(tag))
}

/// Returns `true` if `tag` is an HTML rawtext element (unencoded text during HTML serialization).
#[inline]
pub fn is_rawtext_html_tag(tag: &str) -> bool {
    HTML_RAWTEXT_ELEMENTS
        .iter()
        .any(|&t| t.eq_ignore_ascii_case(tag))
}

/// Returns `true` if `attr` is a standard HTML boolean attribute.
#[inline]
pub fn is_boolean_html_attr(attr: &str) -> bool {
    HTML_BOOLEAN_ATTRIBUTES
        .iter()
        .any(|&a| a.eq_ignore_ascii_case(attr))
}

/// Returns `true` if `tag` is a block-level element for rich editing and caret navigation.
#[inline]
pub fn is_block_tag(tag: &str) -> bool {
    HTML_BLOCK_TAGS
        .iter()
        .any(|&t| t.eq_ignore_ascii_case(tag))
}

/// Returns `true` if `tag` is an inline formatting element stripped by `removeFormat`.
#[inline]
pub fn is_inline_formatting_tag(tag: &str) -> bool {
    INLINE_FORMAT_TAGS
        .iter()
        .any(|&t| t.eq_ignore_ascii_case(tag))
}

/// Returns `true` if `tag` is `ul` or `ol`.
#[inline]
pub fn is_list_container_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("ul") || tag.eq_ignore_ascii_case("ol")
}

/// Returns `true` if `tag` is `h1`..`h6`.
#[inline]
pub fn is_heading_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    )
}

/// Returns `true` if `tag` preserves whitespace (`pre`, `textarea`, `listing`).
#[inline]
pub fn is_preformatted_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("pre")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("listing")
}

// --- Core DOM Tree Traversal Helpers ---

/// Returns the WHATWG DOM length of `node`:
/// - `Text` / `Comment`: number of Unicode scalar values (`chars().count()`).
/// - `Document` / `Element`: number of direct children.
pub fn dom_node_length(tree: &DomTree, node: NodeId) -> Result<usize, DomRangeError> {
    let n = tree
        .get_node(node)
        .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
    Ok(match &n.data {
        NodeData::Text(s) | NodeData::Comment(s) => s.chars().count(),
        NodeData::Document | NodeData::Element(_) => tree.children(node).len(),
    })
}

/// Returns the 0-based child index of `node` within its parent, or `None` if detached.
pub fn dom_child_index(tree: &DomTree, node: NodeId) -> Option<usize> {
    let parent = tree.parent(node)?;
    tree.children(parent).iter().position(|&c| c == node)
}

/// Returns the inclusive ancestor chain `[root, ..., node]` in top-down order.
pub fn dom_root_path(tree: &DomTree, node: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    let mut cur = Some(node);
    let mut guard = 0usize;
    while let Some(id) = cur {
        path.push(id);
        guard += 1;
        if guard > 100_000 {
            break;
        }
        cur = tree.parent(id);
    }
    path.reverse();
    path
}

/// Returns the root node of the connected tree containing `node`.
pub fn dom_root_of(tree: &DomTree, node: NodeId) -> NodeId {
    let mut cur = node;
    let mut guard = 0usize;
    while let Some(parent) = tree.parent(cur) {
        cur = parent;
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    cur
}

/// Returns `true` if `node` is connected to `tree.root_id()`.
pub fn is_connected_to_document(tree: &DomTree, node: NodeId) -> bool {
    dom_root_of(tree, node) == tree.root_id()
}

/// Returns the next node in depth-first pre-order traversal bounded within `scope_root`.
pub fn preorder_next(tree: &DomTree, node: NodeId, scope_root: NodeId) -> Option<NodeId> {
    if let Some(first) = tree.get_node(node).and_then(|n| n.first_child) {
        return Some(first);
    }
    let mut cur = node;
    while cur != scope_root {
        if let Some(next) = tree.get_node(cur).and_then(|n| n.next_sibling) {
            return Some(next);
        }
        cur = tree.parent(cur)?;
    }
    None
}

/// Returns the deepest last descendant of `node` (or `node` itself if it has no children).
pub fn deepest_last_descendant(tree: &DomTree, mut node: NodeId) -> NodeId {
    let mut guard = 0usize;
    while let Some(last) = tree.get_node(node).and_then(|n| n.last_child) {
        node = last;
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    node
}

/// Returns the deepest first descendant of `node` (or `node` itself if it has no children).
pub fn deepest_first_descendant(tree: &DomTree, mut node: NodeId) -> NodeId {
    let mut guard = 0usize;
    while let Some(first) = tree.get_node(node).and_then(|n| n.first_child) {
        node = first;
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    node
}

/// Returns the previous node in depth-first pre-order traversal bounded within `scope_root`.
pub fn preorder_prev(tree: &DomTree, node: NodeId, scope_root: NodeId) -> Option<NodeId> {
    if node == scope_root {
        return None;
    }
    if let Some(prev) = tree.get_node(node).and_then(|n| n.prev_sibling) {
        return Some(deepest_last_descendant(tree, prev));
    }
    let parent = tree.parent(node)?;
    Some(parent)
}

/// Returns the next `Text` node in tree order within `scope_root`.
pub fn next_text_node(tree: &DomTree, from: NodeId, scope_root: NodeId) -> Option<NodeId> {
    let mut cur = preorder_next(tree, from, scope_root);
    while let Some(id) = cur {
        if tree.node_type(id) == Some(NodeType::Text) {
            return Some(id);
        }
        cur = preorder_next(tree, id, scope_root);
    }
    None
}

/// Returns the previous `Text` node in tree order within `scope_root`.
pub fn prev_text_node(tree: &DomTree, from: NodeId, scope_root: NodeId) -> Option<NodeId> {
    let mut cur = preorder_prev(tree, from, scope_root);
    while let Some(id) = cur {
        if tree.node_type(id) == Some(NodeType::Text) {
            return Some(id);
        }
        cur = preorder_prev(tree, id, scope_root);
    }
    None
}

/// Collects all descendant `Text` nodes of `root` in document order.
pub fn collect_text_nodes(tree: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(n) = tree.get_node(id) {
            if matches!(n.data, NodeData::Text(_)) {
                out.push(id);
                continue;
            }
            let children = tree.children(id);
            for &c in children.iter().rev() {
                stack.push(c);
            }
        }
    }
    out
}

/// Concatenates all descendant text content of `node` (`Node.textContent`).
pub fn collect_text_content(tree: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        if let Some(n) = tree.get_node(id) {
            match &n.data {
                NodeData::Text(s) => out.push_str(s),
                NodeData::Document | NodeData::Element(_) => {
                    let children = tree.children(id);
                    for &c in children.iter().rev() {
                        stack.push(c);
                    }
                }
                NodeData::Comment(_) => {}
            }
        }
    }
    out
}

/// Deep-clones a single node without children or parent links.
pub fn clone_single_dom_node(tree: &mut DomTree, node: NodeId) -> Result<NodeId, DomRangeError> {
    let data = tree
        .get_node(node)
        .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?
        .data
        .clone();
    Ok(match data {
        NodeData::Document => {
            return Err(DomRangeError::NotSupportedError(
                "cannot clone Document node as fragment child".into(),
            ));
        }
        NodeData::Element(el) => {
            let new_id = tree.create_element_ns(&el.tag_name, el.namespace);
            for (k, v) in el.attributes {
                tree.set_attribute(new_id, &k, &v)?;
            }
            new_id
        }
        NodeData::Text(s) => tree.create_text(&s),
        NodeData::Comment(s) => tree.create_comment(&s),
    })
}

/// Deep-clones `node` and its entire subtree.
pub fn clone_dom_subtree(tree: &mut DomTree, node: NodeId) -> Result<NodeId, DomRangeError> {
    let cloned = clone_single_dom_node(tree, node)?;
    let children = tree.children(node);
    for child in children {
        let cloned_child = clone_dom_subtree(tree, child)?;
        tree.append_child(cloned, cloned_child)?;
    }
    Ok(cloned)
}

/// Splits a `Text` node at `char_offset`, inserting the new tail `Text` node right after `text_id`.
/// Returns the newly created tail `NodeId`.
pub fn split_dom_text_node(
    tree: &mut DomTree,
    text_id: NodeId,
    char_offset: usize,
) -> Result<NodeId, DomRangeError> {
    let parent = tree.parent(text_id);
    let next_sib = tree.get_node(text_id).and_then(|n| n.next_sibling);
    let (head, tail) = {
        let node = tree
            .get_node(text_id)
            .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        let NodeData::Text(ref s) = node.data else {
            return Err(DomRangeError::InvalidNodeTypeError(
                "split_dom_text_node requires a Text node".into(),
            ));
        };
        let total = s.chars().count();
        if char_offset > total {
            return Err(DomRangeError::IndexSizeError(format!(
                "split offset {char_offset} exceeds text length {total}"
            )));
        }
        let split_byte = char_to_byte(s, char_offset);
        (s[..split_byte].to_string(), s[split_byte..].to_string())
    };

    if let Some(n) = tree.get_node_mut(text_id) {
        n.data = NodeData::Text(head);
    }
    let tail_id = tree.create_text(&tail);
    if let Some(p) = parent {
        tree.insert_before(p, tail_id, next_sib)?;
    }
    Ok(tail_id)
}

// ============================================================================
// 2. DOM Live Range & RangeRegistry (WHATWG DOM §5)
// ============================================================================

/// Boundary comparison mode for `LiveDomRange::compare_boundary_points`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum RangeCompareHow {
    StartToStart = 0,
    StartToEnd = 1,
    EndToEnd = 2,
    EndToStart = 3,
}

impl RangeCompareHow {
    /// Converts a numeric JS `Range.START_TO_START`..`END_TO_START` constant.
    pub fn from_u16(value: u16) -> Result<Self, DomRangeError> {
        match value {
            0 => Ok(Self::StartToStart),
            1 => Ok(Self::StartToEnd),
            2 => Ok(Self::EndToEnd),
            3 => Ok(Self::EndToStart),
            _ => Err(DomRangeError::NotSupportedError(format!(
                "invalid compareBoundaryPoints mode {value}"
            ))),
        }
    }
}

/// A DOM boundary point `(container, offset)` (WHATWG DOM §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DomBoundaryPoint {
    pub container: NodeId,
    pub offset: usize,
}

impl DomBoundaryPoint {
    /// Creates a new boundary point at `(container, offset)`.
    #[inline]
    pub const fn new(container: NodeId, offset: usize) -> Self {
        Self { container, offset }
    }

    /// Validates that `container` exists in `tree` and `offset <= length(container)`.
    pub fn validate(&self, tree: &DomTree) -> Result<(), DomRangeError> {
        let len = dom_node_length(tree, self.container)?;
        if self.offset > len {
            return Err(DomRangeError::IndexSizeError(format!(
                "boundary offset {} exceeds container length {len}",
                self.offset
            )));
        }
        Ok(())
    }
}

/// Compares two DOM boundary points `a` and `b` in tree order (WHATWG DOM §5.2).
pub fn compare_dom_boundary_points(
    tree: &DomTree,
    a: DomBoundaryPoint,
    b: DomBoundaryPoint,
) -> Result<Ordering, DomRangeError> {
    if a.container == b.container {
        return Ok(a.offset.cmp(&b.offset));
    }

    let path_a = dom_root_path(tree, a.container);
    let path_b = dom_root_path(tree, b.container);
    if path_a.first() != path_b.first() {
        return Err(DomRangeError::WrongDocumentError);
    }

    let mut lca_idx = 0usize;
    while lca_idx + 1 < path_a.len()
        && lca_idx + 1 < path_b.len()
        && path_a[lca_idx + 1] == path_b[lca_idx + 1]
    {
        lca_idx += 1;
    }

    // Case 1: a.container is an ancestor of b.container.
    if lca_idx + 1 == path_a.len() {
        let child_towards_b = path_b[lca_idx + 1];
        let idx = dom_child_index(tree, child_towards_b).unwrap_or(0);
        return Ok(if a.offset <= idx {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }

    // Case 2: b.container is an ancestor of a.container.
    if lca_idx + 1 == path_b.len() {
        let child_towards_a = path_a[lca_idx + 1];
        let idx = dom_child_index(tree, child_towards_a).unwrap_or(0);
        return Ok(if idx < b.offset {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }

    // Case 3: Diverging siblings under LCA.
    let idx_a = dom_child_index(tree, path_a[lca_idx + 1]).unwrap_or(0);
    let idx_b = dom_child_index(tree, path_b[lca_idx + 1]).unwrap_or(0);
    Ok(idx_a.cmp(&idx_b))
}

/// Computes the lowest common ancestor of `a` and `b` if they share a root.
pub fn common_ancestor_node(tree: &DomTree, a: NodeId, b: NodeId) -> Option<NodeId> {
    let pa = dom_root_path(tree, a);
    let pb = dom_root_path(tree, b);
    if pa.first() != pb.first() {
        return None;
    }
    let mut lca = pa[0];
    for i in 1..pa.len().min(pb.len()) {
        if pa[i] == pb[i] {
            lca = pa[i];
        } else {
            break;
        }
    }
    Some(lca)
}

/// Opaque handle for a range registered in `RangeRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RangeId(pub u64);

/// Event emitted to keep live ranges synchronized with DOM tree mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeMutationEvent {
    /// `count` children were inserted under `parent` starting at `index`.
    InsertNodes {
        parent: NodeId,
        index: usize,
        count: usize,
    },
    /// Node `removed` was removed from `old_parent` at child index `index`.
    RemoveNode {
        removed: NodeId,
        old_parent: NodeId,
        index: usize,
    },
    /// Text node `old_text` was split at `offset` producing sibling `new_text`.
    SplitText {
        old_text: NodeId,
        new_text: NodeId,
        offset: usize,
    },
    /// Adjacent text node `removed_text` was merged into `kept_text` which previously had `old_kept_len` chars.
    MergeText {
        kept_text: NodeId,
        removed_text: NodeId,
        old_kept_len: usize,
    },
    /// Character data in `node` replaced `[offset..offset + removed_len)` with `inserted_len` chars.
    ReplaceData {
        node: NodeId,
        offset: usize,
        removed_len: usize,
        inserted_len: usize,
    },
}

/// A live W3C/WHATWG DOM `Range` (`start`, `end`) whose boundary points automatically
/// track DOM insertions, removals, text splits, text merges, and character replacements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveDomRange {
    id: RangeId,
    start: DomBoundaryPoint,
    end: DomBoundaryPoint,
    detached: bool,
}

impl LiveDomRange {
    /// Creates a new collapsed live range positioned at `(root, 0)`.
    pub fn new(id: RangeId, root: NodeId) -> Self {
        let bp = DomBoundaryPoint::new(root, 0);
        Self {
            id,
            start: bp,
            end: bp,
            detached: false,
        }
    }

    /// Creates a live range from validated boundary points.
    pub fn from_points(
        id: RangeId,
        tree: &DomTree,
        start: DomBoundaryPoint,
        end: DomBoundaryPoint,
    ) -> Result<Self, DomRangeError> {
        start.validate(tree)?;
        end.validate(tree)?;
        let mut range = Self {
            id,
            start,
            end,
            detached: false,
        };
        if compare_dom_boundary_points(tree, start, end)? == Ordering::Greater {
            range.end = start;
        }
        Ok(range)
    }

    /// Returns the registry ID of this range.
    #[inline]
    pub const fn id(&self) -> RangeId {
        self.id
    }

    /// Returns the start boundary point.
    #[inline]
    pub const fn start(&self) -> DomBoundaryPoint {
        self.start
    }

    /// Returns the end boundary point.
    #[inline]
    pub const fn end(&self) -> DomBoundaryPoint {
        self.end
    }

    /// Returns `start.container`.
    #[inline]
    pub const fn start_container(&self) -> NodeId {
        self.start.container
    }

    /// Returns `start.offset`.
    #[inline]
    pub const fn start_offset(&self) -> usize {
        self.start.offset
    }

    /// Returns `end.container`.
    #[inline]
    pub const fn end_container(&self) -> NodeId {
        self.end.container
    }

    /// Returns `end.offset`.
    #[inline]
    pub const fn end_offset(&self) -> usize {
        self.end.offset
    }

    /// Returns `true` if `start == end`.
    #[inline]
    pub fn collapsed(&self) -> bool {
        self.start == self.end
    }

    /// Returns `true` if `detach()` was called on this range.
    #[inline]
    pub const fn is_detached(&self) -> bool {
        self.detached
    }

    /// Marks the range as detached (no-op on DOM).
    pub fn detach(&mut self) {
        self.detached = true;
    }

    /// Returns the deepest common inclusive ancestor of `start` and `end`.
    pub fn common_ancestor_container(&self, tree: &DomTree) -> Option<NodeId> {
        common_ancestor_node(tree, self.start.container, self.end.container)
    }

    /// `Range.prototype.setStart(node, offset)`.
    pub fn set_start(
        &mut self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<(), DomRangeError> {
        let bp = DomBoundaryPoint::new(node, offset);
        bp.validate(tree)?;
        self.start = bp;
        match compare_dom_boundary_points(tree, self.start, self.end) {
            Ok(Ordering::Greater) | Err(DomRangeError::WrongDocumentError) => {
                self.end = self.start;
            }
            Err(err) => return Err(err),
            Ok(_) => {}
        }
        Ok(())
    }

    /// `Range.prototype.setEnd(node, offset)`.
    pub fn set_end(
        &mut self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<(), DomRangeError> {
        let bp = DomBoundaryPoint::new(node, offset);
        bp.validate(tree)?;
        self.end = bp;
        match compare_dom_boundary_points(tree, self.end, self.start) {
            Ok(Ordering::Less) | Err(DomRangeError::WrongDocumentError) => {
                self.start = self.end;
            }
            Err(err) => return Err(err),
            Ok(_) => {}
        }
        Ok(())
    }

    /// `Range.prototype.setStartBefore(node)`.
    pub fn set_start_before(&mut self, tree: &DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            DomRangeError::InvalidNodeTypeError("setStartBefore: node has no parent".into())
        })?;
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        self.set_start(tree, parent, idx)
    }

    /// `Range.prototype.setStartAfter(node)`.
    pub fn set_start_after(&mut self, tree: &DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            DomRangeError::InvalidNodeTypeError("setStartAfter: node has no parent".into())
        })?;
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        self.set_start(tree, parent, idx + 1)
    }

    /// `Range.prototype.setEndBefore(node)`.
    pub fn set_end_before(&mut self, tree: &DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            DomRangeError::InvalidNodeTypeError("setEndBefore: node has no parent".into())
        })?;
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        self.set_end(tree, parent, idx)
    }

    /// `Range.prototype.setEndAfter(node)`.
    pub fn set_end_after(&mut self, tree: &DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            DomRangeError::InvalidNodeTypeError("setEndAfter: node has no parent".into())
        })?;
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        self.set_end(tree, parent, idx + 1)
    }

    /// `Range.prototype.collapse(toStart)`.
    pub fn collapse(&mut self, to_start: bool) {
        if to_start {
            self.end = self.start;
        } else {
            self.start = self.end;
        }
    }

    /// `Range.prototype.selectNode(node)`.
    pub fn select_node(&mut self, tree: &DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            DomRangeError::InvalidNodeTypeError("selectNode: node has no parent".into())
        })?;
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        self.start = DomBoundaryPoint::new(parent, idx);
        self.end = DomBoundaryPoint::new(parent, idx + 1);
        Ok(())
    }

    /// `Range.prototype.selectNodeContents(node)`.
    pub fn select_node_contents(
        &mut self,
        tree: &DomTree,
        node: NodeId,
    ) -> Result<(), DomRangeError> {
        let len = dom_node_length(tree, node)?;
        self.start = DomBoundaryPoint::new(node, 0);
        self.end = DomBoundaryPoint::new(node, len);
        Ok(())
    }

    /// `Range.prototype.compareBoundaryPoints(how, sourceRange)` returning `-1`, `0`, or `1`.
    pub fn compare_boundary_points(
        &self,
        tree: &DomTree,
        how: RangeCompareHow,
        source: &Self,
    ) -> Result<i32, DomRangeError> {
        if dom_root_of(tree, self.start.container) != dom_root_of(tree, source.start.container) {
            return Err(DomRangeError::WrongDocumentError);
        }
        let (this_pt, src_pt) = match how {
            RangeCompareHow::StartToStart => (self.start, source.start),
            RangeCompareHow::StartToEnd => (self.end, source.start),
            RangeCompareHow::EndToEnd => (self.end, source.end),
            RangeCompareHow::EndToStart => (self.start, source.end),
        };
        Ok(match compare_dom_boundary_points(tree, this_pt, src_pt)? {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        })
    }

    /// `Range.prototype.comparePoint(node, offset)` returning `-1`, `0`, or `1`.
    pub fn compare_point(
        &self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<i32, DomRangeError> {
        if dom_root_of(tree, node) != dom_root_of(tree, self.start.container) {
            return Err(DomRangeError::WrongDocumentError);
        }
        let pt = DomBoundaryPoint::new(node, offset);
        pt.validate(tree)?;
        if compare_dom_boundary_points(tree, pt, self.start)? == Ordering::Less {
            return Ok(-1);
        }
        if compare_dom_boundary_points(tree, pt, self.end)? == Ordering::Greater {
            return Ok(1);
        }
        Ok(0)
    }

    /// `Range.prototype.isPointInRange(node, offset)`.
    pub fn is_point_in_range(
        &self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<bool, DomRangeError> {
        if dom_root_of(tree, node) != dom_root_of(tree, self.start.container) {
            return Ok(false);
        }
        Ok(self.compare_point(tree, node, offset)? == 0)
    }

    /// `Range.prototype.intersectsNode(node)` (WHATWG DOM §5.5).
    pub fn intersects_node(&self, tree: &DomTree, node: NodeId) -> Result<bool, DomRangeError> {
        if dom_root_of(tree, node) != dom_root_of(tree, self.start.container) {
            return Ok(false);
        }
        let Some(parent) = tree.parent(node) else {
            return Ok(true);
        };
        let idx = dom_child_index(tree, node).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
        let before = DomBoundaryPoint::new(parent, idx);
        let after = DomBoundaryPoint::new(parent, idx + 1);
        let before_end =
            compare_dom_boundary_points(tree, before, self.end)? == Ordering::Less;
        let after_start =
            compare_dom_boundary_points(tree, after, self.start)? == Ordering::Greater;
        Ok(before_end && after_start)
    }

    /// Returns `true` if `node` is completely contained within `[start, end]`.
    pub fn contains_node_completely(&self, tree: &DomTree, node: NodeId) -> bool {
        let Some(parent) = tree.parent(node) else {
            return false;
        };
        let Some(idx) = dom_child_index(tree, node) else {
            return false;
        };
        let before = DomBoundaryPoint::new(parent, idx);
        let after = DomBoundaryPoint::new(parent, idx + 1);
        matches!(
            compare_dom_boundary_points(tree, before, self.start),
            Ok(Ordering::Greater | Ordering::Equal)
        ) && matches!(
            compare_dom_boundary_points(tree, after, self.end),
            Ok(Ordering::Less | Ordering::Equal)
        )
    }

    /// Returns `true` if `node` is partially contained by this range (inclusive ancestor of start xor end).
    pub fn is_partially_contained(&self, tree: &DomTree, node: NodeId) -> bool {
        let is_anc_start = tree.is_inclusive_ancestor(node, self.start.container);
        let is_anc_end = tree.is_inclusive_ancestor(node, self.end.container);
        is_anc_start ^ is_anc_end
    }

    /// `Range.prototype.toString()` — returns the concatenated selected text in tree order.
    pub fn to_string(&self, tree: &DomTree) -> String {
        if self.collapsed() {
            return String::new();
        }
        if self.start.container == self.end.container
            && let Some(node) = tree.get_node(self.start.container)
            && let NodeData::Text(s) = &node.data
        {
            return slice_chars(s, self.start.offset, self.end.offset);
        }
        let Some(lca) = self.common_ancestor_container(tree) else {
            return String::new();
        };
        let mut out = String::new();
        self.collect_selected_text(tree, lca, &mut out);
        out
    }

    fn collect_selected_text(&self, tree: &DomTree, node: NodeId, out: &mut String) {
        if let Some(n) = tree.get_node(node)
            && let NodeData::Text(s) = &n.data
        {
            let len = char_len(s);
            if node == self.start.container && node == self.end.container {
                out.push_str(&slice_chars(s, self.start.offset, self.end.offset));
            } else if node == self.start.container {
                out.push_str(&slice_chars(s, self.start.offset, len));
            } else if node == self.end.container {
                out.push_str(&slice_chars(s, 0, self.end.offset));
            } else if self.contains_node_completely(tree, node) {
                out.push_str(s);
            }
            return;
        }
        for child in tree.children(node) {
            if self.intersects_node(tree, child).unwrap_or(false)
                || child == self.start.container
                || child == self.end.container
                || tree.is_inclusive_ancestor(child, self.start.container)
                || tree.is_inclusive_ancestor(child, self.end.container)
            {
                self.collect_selected_text(tree, child, out);
            }
        }
    }

    /// Clones this range's boundary points into a new `LiveDomRange` with `new_id`.
    pub fn clone_with_id(&self, new_id: RangeId) -> Self {
        Self {
            id: new_id,
            start: self.start,
            end: self.end,
            detached: false,
        }
    }

    /// `Range.prototype.cloneContents()` (WHATWG DOM §5.5).
    /// Returns a newly allocated detached fragment container element `"document-fragment"`.
    pub fn clone_contents(&self, tree: &mut DomTree) -> Result<NodeId, DomRangeError> {
        let frag = tree.create_element("document-fragment");
        if self.collapsed() {
            return Ok(frag);
        }

        if self.start.container == self.end.container
            && let Some(node) = tree.get_node(self.start.container)
        {
            match &node.data {
                NodeData::Text(s) => {
                    let sub = slice_chars(s, self.start.offset, self.end.offset);
                    let tid = tree.create_text(&sub);
                    tree.append_child(frag, tid)?;
                    return Ok(frag);
                }
                NodeData::Comment(s) => {
                    let sub = slice_chars(s, self.start.offset, self.end.offset);
                    let cid = tree.create_comment(&sub);
                    tree.append_child(frag, cid)?;
                    return Ok(frag);
                }
                _ => {}
            }
        }

        let lca = self
            .common_ancestor_container(tree)
            .ok_or(DomRangeError::WrongDocumentError)?;
        self.clone_branch_into(tree, lca, frag)?;
        Ok(frag)
    }

    fn clone_branch_into(
        &self,
        tree: &mut DomTree,
        node: NodeId,
        dest_parent: NodeId,
    ) -> Result<(), DomRangeError> {
        let children = tree.children(node);
        for child in children {
            if self.contains_node_completely(tree, child) {
                let cloned = clone_dom_subtree(tree, child)?;
                tree.append_child(dest_parent, cloned)?;
                continue;
            }
            if child == self.start.container
                && let Some(n) = tree.get_node(child)
            {
                match &n.data {
                    NodeData::Text(s) => {
                        let sub = slice_chars(s, self.start.offset, char_len(s));
                        let tid = tree.create_text(&sub);
                        tree.append_child(dest_parent, tid)?;
                        continue;
                    }
                    NodeData::Comment(s) => {
                        let sub = slice_chars(s, self.start.offset, char_len(s));
                        let cid = tree.create_comment(&sub);
                        tree.append_child(dest_parent, cid)?;
                        continue;
                    }
                    _ => {}
                }
            }
            if child == self.end.container
                && let Some(n) = tree.get_node(child)
            {
                match &n.data {
                    NodeData::Text(s) => {
                        let sub = slice_chars(s, 0, self.end.offset);
                        let tid = tree.create_text(&sub);
                        tree.append_child(dest_parent, tid)?;
                        continue;
                    }
                    NodeData::Comment(s) => {
                        let sub = slice_chars(s, 0, self.end.offset);
                        let cid = tree.create_comment(&sub);
                        tree.append_child(dest_parent, cid)?;
                        continue;
                    }
                    _ => {}
                }
            }
            if tree.is_inclusive_ancestor(child, self.start.container)
                || tree.is_inclusive_ancestor(child, self.end.container)
            {
                let shallow = clone_single_dom_node(tree, child)?;
                tree.append_child(dest_parent, shallow)?;
                self.clone_branch_into(tree, child, shallow)?;
            }
        }
        Ok(())
    }

    /// `Range.prototype.deleteContents()` (WHATWG DOM §5.5).
    /// Also emits mutation events into `events` if provided so a `RangeRegistry` can
    /// synchronize other live ranges.
    pub fn delete_contents_with_events(
        &mut self,
        tree: &mut DomTree,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<(), DomRangeError> {
        if self.collapsed() {
            return Ok(());
        }
        let start = self.start;
        let end = self.end;

        // Same CharacterData node.
        if start.container == end.container {
            let is_char_data = matches!(
                tree.get_node(start.container).map(|n| &n.data),
                Some(NodeData::Text(_) | NodeData::Comment(_))
            );
            if is_char_data {
                let removed_len = end.offset.saturating_sub(start.offset);
                if let Some(node) = tree.get_node_mut(start.container) {
                    match &mut node.data {
                        NodeData::Text(s) | NodeData::Comment(s) => {
                            splice_out_chars(s, start.offset, end.offset);
                        }
                        _ => {}
                    }
                }
                events.push(RangeMutationEvent::ReplaceData {
                    node: start.container,
                    offset: start.offset,
                    removed_len,
                    inserted_len: 0,
                });
                self.end = self.start;
                return Ok(());
            }
        }

        // Compute new collapsed boundary point per WHATWG DOM §5.5 step 4.
        let new_bp = compute_post_extract_collapse_point(tree, start, end);

        // Trim start text/comment node.
        if matches!(
            tree.get_node(start.container).map(|n| &n.data),
            Some(NodeData::Text(_) | NodeData::Comment(_))
        ) {
            let mut removed_len = 0usize;
            if let Some(node) = tree.get_node_mut(start.container) {
                match &mut node.data {
                    NodeData::Text(s) | NodeData::Comment(s) => {
                        let len = char_len(s);
                        removed_len = len.saturating_sub(start.offset);
                        splice_out_chars(s, start.offset, len);
                    }
                    _ => {}
                }
            }
            if removed_len > 0 {
                events.push(RangeMutationEvent::ReplaceData {
                    node: start.container,
                    offset: start.offset,
                    removed_len,
                    inserted_len: 0,
                });
            }
        }

        // Trim end text/comment node.
        if start.container != end.container
            && matches!(
                tree.get_node(end.container).map(|n| &n.data),
                Some(NodeData::Text(_) | NodeData::Comment(_))
            )
        {
            if let Some(node) = tree.get_node_mut(end.container) {
                match &mut node.data {
                    NodeData::Text(s) | NodeData::Comment(s) => {
                        splice_out_chars(s, 0, end.offset);
                    }
                    _ => {}
                }
            }
            if end.offset > 0 {
                events.push(RangeMutationEvent::ReplaceData {
                    node: end.container,
                    offset: 0,
                    removed_len: end.offset,
                    inserted_len: 0,
                });
            }
        }

        // Remove all top-most contained nodes in reverse order so indices stay accurate.
        if let Some(lca) = self.common_ancestor_container(tree) {
            let mut to_remove = Vec::new();
            self.collect_topmost_contained(tree, lca, &mut to_remove);
            for id in to_remove.into_iter().rev() {
                if let Some(old_parent) = tree.parent(id) {
                    let idx = dom_child_index(tree, id).unwrap_or(0);
                    let _ = tree.detach_node(id);
                    events.push(RangeMutationEvent::RemoveNode {
                        removed: id,
                        old_parent,
                        index: idx,
                    });
                }
            }
        }

        self.start = new_bp;
        self.end = new_bp;
        Ok(())
    }

    /// `Range.prototype.deleteContents()` without external event collection.
    pub fn delete_contents(&mut self, tree: &mut DomTree) -> Result<(), DomRangeError> {
        let mut events = Vec::new();
        self.delete_contents_with_events(tree, &mut events)
    }

    fn collect_topmost_contained(&self, tree: &DomTree, node: NodeId, out: &mut Vec<NodeId>) {
        for child in tree.children(node) {
            if self.contains_node_completely(tree, child) {
                out.push(child);
            } else if tree.is_inclusive_ancestor(child, self.start.container)
                || tree.is_inclusive_ancestor(child, self.end.container)
            {
                self.collect_topmost_contained(tree, child, out);
            }
        }
    }

    /// `Range.prototype.extractContents()` (WHATWG DOM §5.5).
    /// Moves completely contained nodes into the returned fragment container, clones partially
    /// contained element wrappers, splits/trims partial `Text`/`Comment` nodes, and collapses
    /// the range to the extraction point while emitting live-range mutation events.
    pub fn extract_contents_with_events(
        &mut self,
        tree: &mut DomTree,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<NodeId, DomRangeError> {
        let frag = tree.create_element("document-fragment");
        if self.collapsed() {
            return Ok(frag);
        }

        let start = self.start;
        let end = self.end;

        // Case 1: Same Text or Comment node.
        if start.container == end.container
            && let Some(node) = tree.get_node(start.container)
        {
            match &node.data {
                NodeData::Text(s) => {
                    let sub = slice_chars(s, start.offset, end.offset);
                    let tid = tree.create_text(&sub);
                    tree.append_child(frag, tid)?;
                    if let Some(m) = tree.get_node_mut(start.container)
                        && let NodeData::Text(ms) = &mut m.data
                    {
                        splice_out_chars(ms, start.offset, end.offset);
                    }
                    events.push(RangeMutationEvent::ReplaceData {
                        node: start.container,
                        offset: start.offset,
                        removed_len: end.offset.saturating_sub(start.offset),
                        inserted_len: 0,
                    });
                    self.end = self.start;
                    return Ok(frag);
                }
                NodeData::Comment(s) => {
                    let sub = slice_chars(s, start.offset, end.offset);
                    let cid = tree.create_comment(&sub);
                    tree.append_child(frag, cid)?;
                    if let Some(m) = tree.get_node_mut(start.container)
                        && let NodeData::Comment(ms) = &mut m.data
                    {
                        splice_out_chars(ms, start.offset, end.offset);
                    }
                    events.push(RangeMutationEvent::ReplaceData {
                        node: start.container,
                        offset: start.offset,
                        removed_len: end.offset.saturating_sub(start.offset),
                        inserted_len: 0,
                    });
                    self.end = self.start;
                    return Ok(frag);
                }
                _ => {}
            }
        }

        let lca = self
            .common_ancestor_container(tree)
            .ok_or(DomRangeError::WrongDocumentError)?;

        // Compute new collapsed point before mutating tree structure.
        let new_bp = compute_post_extract_collapse_point(tree, start, end);

        // Identify first partially contained child of lca (ancestor of start) and
        // last partially contained child of lca (ancestor of end).
        let first_partial = tree
            .children(lca)
            .into_iter()
            .find(|&c| self.is_partially_contained(tree, c) && tree.is_inclusive_ancestor(c, start.container));
        let last_partial = tree
            .children(lca)
            .into_iter()
            .find(|&c| self.is_partially_contained(tree, c) && tree.is_inclusive_ancestor(c, end.container));

        let contained_children: Vec<NodeId> = tree
            .children(lca)
            .into_iter()
            .filter(|&c| self.contains_node_completely(tree, c))
            .collect();

        // Extract first partial branch into a cloned wrapper.
        if let Some(fp) = first_partial {
            self.extract_partial_start_branch(tree, fp, frag, events)?;
        }

        // Move completely contained direct children of lca into `frag`.
        for child in contained_children {
            if let Some(old_parent) = tree.parent(child) {
                let idx = dom_child_index(tree, child).unwrap_or(0);
                tree.append_child(frag, child)?;
                events.push(RangeMutationEvent::RemoveNode {
                    removed: child,
                    old_parent,
                    index: idx,
                });
            }
        }

        // Extract last partial branch into a cloned wrapper.
        if let Some(lp) = last_partial
            && Some(lp) != first_partial
        {
            self.extract_partial_end_branch(tree, lp, frag, events)?;
        }

        self.start = new_bp;
        self.end = new_bp;
        Ok(frag)
    }

    fn extract_partial_start_branch(
        &self,
        tree: &mut DomTree,
        node: NodeId,
        dest_parent: NodeId,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<(), DomRangeError> {
        if node == self.start.container
            && let Some(n) = tree.get_node(node)
        {
            match &n.data {
                NodeData::Text(s) => {
                    let len = char_len(s);
                    let sub = slice_chars(s, self.start.offset, len);
                    let tid = tree.create_text(&sub);
                    tree.append_child(dest_parent, tid)?;
                    if let Some(m) = tree.get_node_mut(node)
                        && let NodeData::Text(ms) = &mut m.data
                    {
                        splice_out_chars(ms, self.start.offset, len);
                    }
                    let removed_len = len.saturating_sub(self.start.offset);
                    if removed_len > 0 {
                        events.push(RangeMutationEvent::ReplaceData {
                            node,
                            offset: self.start.offset,
                            removed_len,
                            inserted_len: 0,
                        });
                    }
                    return Ok(());
                }
                NodeData::Comment(s) => {
                    let len = char_len(s);
                    let sub = slice_chars(s, self.start.offset, len);
                    let cid = tree.create_comment(&sub);
                    tree.append_child(dest_parent, cid)?;
                    if let Some(m) = tree.get_node_mut(node)
                        && let NodeData::Comment(ms) = &mut m.data
                    {
                        splice_out_chars(ms, self.start.offset, len);
                    }
                    let removed_len = len.saturating_sub(self.start.offset);
                    if removed_len > 0 {
                        events.push(RangeMutationEvent::ReplaceData {
                            node,
                            offset: self.start.offset,
                            removed_len,
                            inserted_len: 0,
                        });
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        let shallow = clone_single_dom_node(tree, node)?;
        tree.append_child(dest_parent, shallow)?;
        let children = tree.children(node);
        for child in children {
            if self.contains_node_completely(tree, child) {
                let idx = dom_child_index(tree, child).unwrap_or(0);
                tree.append_child(shallow, child)?;
                events.push(RangeMutationEvent::RemoveNode {
                    removed: child,
                    old_parent: node,
                    index: idx,
                });
            } else if child == self.start.container
                || tree.is_inclusive_ancestor(child, self.start.container)
            {
                self.extract_partial_start_branch(tree, child, shallow, events)?;
            }
        }
        Ok(())
    }

    fn extract_partial_end_branch(
        &self,
        tree: &mut DomTree,
        node: NodeId,
        dest_parent: NodeId,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<(), DomRangeError> {
        if node == self.end.container
            && let Some(n) = tree.get_node(node)
        {
            match &n.data {
                NodeData::Text(s) => {
                    let sub = slice_chars(s, 0, self.end.offset);
                    let tid = tree.create_text(&sub);
                    tree.append_child(dest_parent, tid)?;
                    if let Some(m) = tree.get_node_mut(node)
                        && let NodeData::Text(ms) = &mut m.data
                    {
                        splice_out_chars(ms, 0, self.end.offset);
                    }
                    if self.end.offset > 0 {
                        events.push(RangeMutationEvent::ReplaceData {
                            node,
                            offset: 0,
                            removed_len: self.end.offset,
                            inserted_len: 0,
                        });
                    }
                    return Ok(());
                }
                NodeData::Comment(s) => {
                    let sub = slice_chars(s, 0, self.end.offset);
                    let cid = tree.create_comment(&sub);
                    tree.append_child(dest_parent, cid)?;
                    if let Some(m) = tree.get_node_mut(node)
                        && let NodeData::Comment(ms) = &mut m.data
                    {
                        splice_out_chars(ms, 0, self.end.offset);
                    }
                    if self.end.offset > 0 {
                        events.push(RangeMutationEvent::ReplaceData {
                            node,
                            offset: 0,
                            removed_len: self.end.offset,
                            inserted_len: 0,
                        });
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        let shallow = clone_single_dom_node(tree, node)?;
        tree.append_child(dest_parent, shallow)?;
        let children = tree.children(node);
        for child in children {
            if self.contains_node_completely(tree, child) {
                let idx = dom_child_index(tree, child).unwrap_or(0);
                tree.append_child(shallow, child)?;
                events.push(RangeMutationEvent::RemoveNode {
                    removed: child,
                    old_parent: node,
                    index: idx,
                });
            } else if child == self.end.container
                || tree.is_inclusive_ancestor(child, self.end.container)
            {
                self.extract_partial_end_branch(tree, child, shallow, events)?;
            }
        }
        Ok(())
    }

    /// `Range.prototype.extractContents()` without external event collection.
    pub fn extract_contents(&mut self, tree: &mut DomTree) -> Result<NodeId, DomRangeError> {
        let mut events = Vec::new();
        self.extract_contents_with_events(tree, &mut events)
    }

    /// `Range.prototype.insertNode(node)` (WHATWG DOM §5.5).
    /// Handles `Document` root rejection, ancestor cycle rejection, `Comment` container rejection,
    /// `Text` container splitting, and `document-fragment` unwrapping.
    pub fn insert_node_with_events(
        &mut self,
        tree: &mut DomTree,
        node: NodeId,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<(), DomRangeError> {
        if tree.node_type(node) == Some(NodeType::Document) {
            return Err(DomRangeError::HierarchyRequestError(
                "cannot insert a Document node".into(),
            ));
        }
        if node == self.start.container || tree.is_inclusive_ancestor(node, self.start.container) {
            return Err(DomRangeError::HierarchyRequestError(
                "cannot insert an ancestor into its own descendant".into(),
            ));
        }

        let start_type = tree
            .node_type(self.start.container)
            .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;

        let (insert_parent, ref_child, insert_idx) = match start_type {
            NodeType::Comment => {
                return Err(DomRangeError::HierarchyRequestError(
                    "cannot insertNode into a Comment container".into(),
                ));
            }
            NodeType::Text => {
                let parent = tree.parent(self.start.container).ok_or_else(|| {
                    DomRangeError::HierarchyRequestError(
                        "Text container has no parent for insertNode".into(),
                    )
                })?;
                let text_len = dom_node_length(tree, self.start.container)?;
                let text_idx = dom_child_index(tree, self.start.container).unwrap_or(0);
                if self.start.offset == 0 {
                    (parent, Some(self.start.container), text_idx)
                } else if self.start.offset >= text_len {
                    let next_sib = tree.get_node(self.start.container).and_then(|n| n.next_sibling);
                    (parent, next_sib, text_idx + 1)
                } else {
                    let split_offset = self.start.offset;
                    let tail = split_dom_text_node(tree, self.start.container, split_offset)?;
                    events.push(RangeMutationEvent::SplitText {
                        old_text: self.start.container,
                        new_text: tail,
                        offset: split_offset,
                    });
                    events.push(RangeMutationEvent::InsertNodes {
                        parent,
                        index: text_idx + 1,
                        count: 1,
                    });
                    let tail_idx = dom_child_index(tree, tail).unwrap_or(text_idx + 1);
                    (parent, Some(tail), tail_idx)
                }
            }
            NodeType::Document | NodeType::Element => {
                let kids = tree.children(self.start.container);
                if self.start.offset > kids.len() {
                    return Err(DomRangeError::IndexSizeError(format!(
                        "insertNode offset {} exceeds child count {}",
                        self.start.offset,
                        kids.len()
                    )));
                }
                let ref_child = kids.get(self.start.offset).copied();
                (self.start.container, ref_child, self.start.offset)
            }
        };

        // Check if `node` is a synthetic `"document-fragment"` wrapper.
        let is_fragment = tree
            .tag_name(node)
            .is_some_and(|t| t.eq_ignore_ascii_case("document-fragment"));

        let nodes_to_insert = if is_fragment {
            tree.children(node)
        } else {
            vec![node]
        };
        let count = nodes_to_insert.len();

        // Validate document child constraints if insert_parent is Document.
        if tree.node_type(insert_parent) == Some(NodeType::Document) {
            for &child in &nodes_to_insert {
                if tree.node_type(child) == Some(NodeType::Text) {
                    return Err(DomRangeError::HierarchyRequestError(
                        "cannot insert a Text node directly under Document".into(),
                    ));
                }
            }
        }

        // Remove from previous parents if any, recording events.
        for &child in &nodes_to_insert {
            if let Some(old_parent) = tree.parent(child) {
                let old_idx = dom_child_index(tree, child).unwrap_or(0);
                tree.detach_node(child)?;
                events.push(RangeMutationEvent::RemoveNode {
                    removed: child,
                    old_parent,
                    index: old_idx,
                });
            }
        }

        for &child in &nodes_to_insert {
            tree.insert_before(insert_parent, child, ref_child)?;
        }

        if count > 0 {
            events.push(RangeMutationEvent::InsertNodes {
                parent: insert_parent,
                index: insert_idx,
                count,
            });
            if self.collapsed() {
                if start_type == NodeType::Text {
                    self.start = DomBoundaryPoint::new(insert_parent, insert_idx);
                }
                self.end = DomBoundaryPoint::new(insert_parent, insert_idx + count);
            } else if self.end.container == insert_parent && self.end.offset >= insert_idx {
                self.end.offset += count;
            }
        }
        Ok(())
    }

    /// `Range.prototype.insertNode(node)` without external event collection.
    pub fn insert_node(&mut self, tree: &mut DomTree, node: NodeId) -> Result<(), DomRangeError> {
        let mut events = Vec::new();
        self.insert_node_with_events(tree, node, &mut events)
    }

    /// `Range.prototype.surroundContents(newParent)` (WHATWG DOM §5.5).
    /// Fails with `InvalidStateError` if a non-Text node is partially selected,
    /// `InvalidNodeTypeError` if `new_parent` is not an Element, or
    /// `HierarchyRequestError` if `new_parent` is a Document or ancestor/invalid parent.
    pub fn surround_contents_with_events(
        &mut self,
        tree: &mut DomTree,
        new_parent: NodeId,
        events: &mut Vec<RangeMutationEvent>,
    ) -> Result<(), DomRangeError> {
        // Step 1: Reject partially selected non-Text nodes.
        let path_start = dom_root_path(tree, self.start.container);
        let path_end = dom_root_path(tree, self.end.container);
        let lca = self
            .common_ancestor_container(tree)
            .ok_or(DomRangeError::WrongDocumentError)?;

        for &anc in path_start.iter().chain(path_end.iter()) {
            if anc == lca || tree.is_inclusive_ancestor(anc, lca) {
                continue;
            }
            if tree.node_type(anc) != Some(NodeType::Text) {
                return Err(DomRangeError::InvalidStateError(
                    "surroundContents cannot split a partially selected non-Text node".into(),
                ));
            }
        }

        // Step 2: Validate newParent node type & hierarchy.
        match tree.node_type(new_parent) {
            None => return Err(DomRangeError::Dom(DomError::NodeNotFound)),
            Some(NodeType::Document) => {
                return Err(DomRangeError::InvalidNodeTypeError(
                    "surroundContents cannot use a Document node as newParent".into(),
                ));
            }
            Some(NodeType::Text | NodeType::Comment) => {
                return Err(DomRangeError::InvalidNodeTypeError(
                    "surroundContents requires an Element as newParent".into(),
                ));
            }
            Some(NodeType::Element) => {}
        }

        if new_parent == self.start.container
            || tree.is_inclusive_ancestor(new_parent, self.start.container)
        {
            return Err(DomRangeError::HierarchyRequestError(
                "surroundContents: newParent cannot be an ancestor of range start".into(),
            ));
        }

        // Step 3: Extract contents.
        let fragment = self.extract_contents_with_events(tree, events)?;

        // Step 4: Clear existing children of newParent.
        for existing in tree.children(new_parent).into_iter().rev() {
            let idx = dom_child_index(tree, existing).unwrap_or(0);
            tree.detach_node(existing)?;
            events.push(RangeMutationEvent::RemoveNode {
                removed: existing,
                old_parent: new_parent,
                index: idx,
            });
        }

        // Step 5: Insert newParent at the collapsed start point.
        self.insert_node_with_events(tree, new_parent, events)?;

        // Step 6: Append fragment's children into newParent.
        let frag_children = tree.children(fragment);
        let moved_count = frag_children.len();
        for child in frag_children {
            tree.append_child(new_parent, child)?;
        }
        if moved_count > 0 {
            events.push(RangeMutationEvent::InsertNodes {
                parent: new_parent,
                index: 0,
                count: moved_count,
            });
        }

        // Step 7: Select newParent.
        self.select_node(tree, new_parent)?;
        Ok(())
    }

    /// `Range.prototype.surroundContents(newParent)` without external event collection.
    pub fn surround_contents(
        &mut self,
        tree: &mut DomTree,
        new_parent: NodeId,
    ) -> Result<(), DomRangeError> {
        let mut events = Vec::new();
        self.surround_contents_with_events(tree, new_parent, &mut events)
    }

    // --- Live Boundary Update Hooks (WHATWG DOM §5.2) ---

    /// Applies a `RangeMutationEvent` to keep this range's boundary points accurate.
    pub fn apply_mutation_event(&mut self, tree: &DomTree, event: &RangeMutationEvent) {
        if self.detached {
            return;
        }
        match *event {
            RangeMutationEvent::InsertNodes {
                parent,
                index,
                count,
            } => self.adjust_for_insert(parent, index, count),
            RangeMutationEvent::RemoveNode {
                removed,
                old_parent,
                index,
            } => self.adjust_for_remove(tree, removed, old_parent, index),
            RangeMutationEvent::SplitText {
                old_text,
                new_text,
                offset,
            } => self.adjust_for_split_text(old_text, new_text, offset),
            RangeMutationEvent::MergeText {
                kept_text,
                removed_text,
                old_kept_len,
            } => self.adjust_for_merge_text(kept_text, removed_text, old_kept_len),
            RangeMutationEvent::ReplaceData {
                node,
                offset,
                removed_len,
                inserted_len,
            } => self.adjust_for_replace_data(node, offset, removed_len, inserted_len),
        }
    }

    /// Adjusts boundary points when `count` children are inserted into `parent` at `index`.
    pub fn adjust_for_insert(&mut self, parent: NodeId, index: usize, count: usize) {
        if self.start.container == parent && self.start.offset > index {
            self.start.offset += count;
        }
        if self.end.container == parent && self.end.offset > index {
            self.end.offset += count;
        }
    }

    /// Adjusts boundary points when `removed` (previously at child `index` of `old_parent`) is removed.
    pub fn adjust_for_remove(
        &mut self,
        tree: &DomTree,
        removed: NodeId,
        old_parent: NodeId,
        index: usize,
    ) {
        if self.start.container == removed || tree.is_inclusive_ancestor(removed, self.start.container) {
            self.start = DomBoundaryPoint::new(old_parent, index);
        } else if self.start.container == old_parent && self.start.offset > index {
            self.start.offset -= 1;
        }

        if self.end.container == removed || tree.is_inclusive_ancestor(removed, self.end.container) {
            self.end = DomBoundaryPoint::new(old_parent, index);
        } else if self.end.container == old_parent && self.end.offset > index {
            self.end.offset -= 1;
        }
    }

    /// Adjusts boundary points when `old_text` is split at `offset`, producing sibling `new_text`.
    pub fn adjust_for_split_text(&mut self, old_text: NodeId, new_text: NodeId, offset: usize) {
        if self.start.container == old_text && self.start.offset > offset {
            self.start = DomBoundaryPoint::new(new_text, self.start.offset - offset);
        }
        if self.end.container == old_text && self.end.offset > offset {
            self.end = DomBoundaryPoint::new(new_text, self.end.offset - offset);
        }
    }

    /// Adjusts boundary points when `removed_text` is merged onto the end of `kept_text`
    /// (which previously had `old_kept_len` characters).
    pub fn adjust_for_merge_text(
        &mut self,
        kept_text: NodeId,
        removed_text: NodeId,
        old_kept_len: usize,
    ) {
        if self.start.container == removed_text {
            self.start = DomBoundaryPoint::new(kept_text, old_kept_len + self.start.offset);
        }
        if self.end.container == removed_text {
            self.end = DomBoundaryPoint::new(kept_text, old_kept_len + self.end.offset);
        }
    }

    /// Adjusts boundary points when character data in `node` replaces `[offset..offset+removed_len)`
    /// with `inserted_len` characters (WHATWG DOM §4.9).
    pub fn adjust_for_replace_data(
        &mut self,
        node: NodeId,
        offset: usize,
        removed_len: usize,
        inserted_len: usize,
    ) {
        for bp in [&mut self.start, &mut self.end] {
            if bp.container == node {
                if bp.offset > offset + removed_len {
                    bp.offset = bp.offset - removed_len + inserted_len;
                } else if bp.offset > offset {
                    bp.offset = offset;
                }
            }
        }
    }
}

/// Computes the collapsed boundary point after `deleteContents` / `extractContents` (WHATWG DOM §5.5).
fn compute_post_extract_collapse_point(
    tree: &DomTree,
    start: DomBoundaryPoint,
    end: DomBoundaryPoint,
) -> DomBoundaryPoint {
    if tree.is_inclusive_ancestor(start.container, end.container) {
        return start;
    }
    let mut ref_node = start.container;
    while let Some(p) = tree.parent(ref_node) {
        if tree.is_inclusive_ancestor(p, end.container) {
            let idx = dom_child_index(tree, ref_node).unwrap_or(0);
            return DomBoundaryPoint::new(p, idx + 1);
        }
        ref_node = p;
    }
    start
}

/// Registry managing all active `LiveDomRange` instances and automatically propagating
/// DOM mutations to every registered range.
#[derive(Debug, Default, Clone)]
pub struct RangeRegistry {
    next_id: u64,
    ranges: BTreeMap<RangeId, LiveDomRange>,
}

impl RangeRegistry {
    /// Creates an empty `RangeRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocates and registers a new collapsed `LiveDomRange` at `(root, 0)`.
    pub fn create_range(&mut self, root: NodeId) -> RangeId {
        self.next_id += 1;
        let id = RangeId(self.next_id);
        self.ranges.insert(id, LiveDomRange::new(id, root));
        id
    }

    /// Allocates and registers a new `LiveDomRange` with explicit `(start, end)` points.
    pub fn create_range_from_points(
        &mut self,
        tree: &DomTree,
        start: DomBoundaryPoint,
        end: DomBoundaryPoint,
    ) -> Result<RangeId, DomRangeError> {
        self.next_id += 1;
        let id = RangeId(self.next_id);
        let range = LiveDomRange::from_points(id, tree, start, end)?;
        self.ranges.insert(id, range);
        Ok(id)
    }

    /// Clones an existing registered range into a new entry in this registry.
    pub fn clone_range(&mut self, id: RangeId) -> Option<RangeId> {
        let existing = self.ranges.get(&id).copied()?;
        self.next_id += 1;
        let new_id = RangeId(self.next_id);
        self.ranges.insert(new_id, existing.clone_with_id(new_id));
        Some(new_id)
    }

    /// Returns an immutable reference to a registered range.
    #[inline]
    pub fn get(&self, id: RangeId) -> Option<&LiveDomRange> {
        self.ranges.get(&id)
    }

    /// Returns a mutable reference to a registered range.
    #[inline]
    pub fn get_mut(&mut self, id: RangeId) -> Option<&mut LiveDomRange> {
        self.ranges.get_mut(&id)
    }

    /// Removes a range from the registry.
    pub fn remove(&mut self, id: RangeId) -> Option<LiveDomRange> {
        self.ranges.remove(&id)
    }

    /// Returns the number of registered ranges.
    #[inline]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Returns `true` if no ranges are registered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Iterates over all `(RangeId, &LiveDomRange)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&RangeId, &LiveDomRange)> {
        self.ranges.iter()
    }

    /// Broadcasts a single `RangeMutationEvent` to every registered range (excluding `skip`).
    pub fn broadcast_event(
        &mut self,
        tree: &DomTree,
        event: &RangeMutationEvent,
        skip: Option<RangeId>,
    ) {
        for (&id, range) in &mut self.ranges {
            if Some(id) == skip {
                continue;
            }
            range.apply_mutation_event(tree, event);
        }
    }

    /// Broadcasts a slice of mutation events to every registered range (excluding `skip`).
    pub fn broadcast_events(
        &mut self,
        tree: &DomTree,
        events: &[RangeMutationEvent],
        skip: Option<RangeId>,
    ) {
        for ev in events {
            self.broadcast_event(tree, ev, skip);
        }
    }

    /// Tracked `DomTree::insert_before`: inserts `new_child` and updates all live ranges.
    pub fn insert_before_tracked(
        &mut self,
        tree: &mut DomTree,
        parent: NodeId,
        new_child: NodeId,
        ref_child: Option<NodeId>,
    ) -> Result<(), DomRangeError> {
        if let Some(old_parent) = tree.parent(new_child) {
            let old_idx = dom_child_index(tree, new_child).unwrap_or(0);
            tree.detach_node(new_child)?;
            self.broadcast_event(
                tree,
                &RangeMutationEvent::RemoveNode {
                    removed: new_child,
                    old_parent,
                    index: old_idx,
                },
                None,
            );
        }
        let insert_idx = if let Some(rc) = ref_child {
            dom_child_index(tree, rc).ok_or(DomRangeError::Dom(DomError::NodeNotFound))?
        } else {
            tree.children(parent).len()
        };
        tree.insert_before(parent, new_child, ref_child)?;
        self.broadcast_event(
            tree,
            &RangeMutationEvent::InsertNodes {
                parent,
                index: insert_idx,
                count: 1,
            },
            None,
        );
        Ok(())
    }

    /// Tracked `DomTree::append_child`.
    pub fn append_child_tracked(
        &mut self,
        tree: &mut DomTree,
        parent: NodeId,
        child: NodeId,
    ) -> Result<(), DomRangeError> {
        self.insert_before_tracked(tree, parent, child, None)
    }

    /// Tracked `DomTree::remove_child`: removes `child` from `parent` and updates all live ranges.
    pub fn remove_child_tracked(
        &mut self,
        tree: &mut DomTree,
        parent: NodeId,
        child: NodeId,
    ) -> Result<(), DomRangeError> {
        if tree.parent(child) != Some(parent) {
            return Err(DomRangeError::Dom(DomError::NodeNotFound));
        }
        let index = dom_child_index(tree, child).unwrap_or(0);
        tree.remove_child(parent, child)?;
        self.broadcast_event(
            tree,
            &RangeMutationEvent::RemoveNode {
                removed: child,
                old_parent: parent,
                index,
            },
            None,
        );
        Ok(())
    }

    /// Tracked `Text` node split: splits `text_id` at `char_offset` and updates all live ranges.
    pub fn split_text_tracked(
        &mut self,
        tree: &mut DomTree,
        text_id: NodeId,
        char_offset: usize,
    ) -> Result<NodeId, DomRangeError> {
        let parent = tree.parent(text_id);
        let old_idx = dom_child_index(tree, text_id);
        let tail = split_dom_text_node(tree, text_id, char_offset)?;
        self.broadcast_event(
            tree,
            &RangeMutationEvent::SplitText {
                old_text: text_id,
                new_text: tail,
                offset: char_offset,
            },
            None,
        );
        if let (Some(p), Some(idx)) = (parent, old_idx) {
            self.broadcast_event(
                tree,
                &RangeMutationEvent::InsertNodes {
                    parent: p,
                    index: idx + 1,
                    count: 1,
                },
                None,
            );
        }
        Ok(tail)
    }

    /// Tracked `Text` character replacement (`replaceData`) updating all live ranges.
    pub fn replace_text_data_tracked(
        &mut self,
        tree: &mut DomTree,
        text_id: NodeId,
        offset: usize,
        removed_len: usize,
        replacement: &str,
    ) -> Result<String, DomRangeError> {
        let removed = {
            let node = tree
                .get_node_mut(text_id)
                .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
            let NodeData::Text(ref mut s) = node.data else {
                return Err(DomRangeError::InvalidNodeTypeError(
                    "replace_text_data_tracked requires a Text node".into(),
                ));
            };
            let total = char_len(s);
            if offset > total {
                return Err(DomRangeError::IndexSizeError(format!(
                    "replaceData offset {offset} exceeds length {total}"
                )));
            }
            let end = (offset + removed_len).min(total);
            let b_start = char_to_byte(s, offset);
            let b_end = char_to_byte(s, end);
            let removed = s[b_start..b_end].to_string();
            s.replace_range(b_start..b_end, replacement);
            removed
        };
        let actual_removed_len = char_len(&removed);
        let inserted_len = char_len(replacement);
        self.broadcast_event(
            tree,
            &RangeMutationEvent::ReplaceData {
                node: text_id,
                offset,
                removed_len: actual_removed_len,
                inserted_len,
            },
            None,
        );
        Ok(removed)
    }

    /// Tracked `Node.normalize()` on `parent`: merges adjacent `Text` siblings and drops empty `Text` nodes,
    /// keeping all registered live ranges pointing to valid offsets!
    pub fn normalize_tracked(
        &mut self,
        tree: &mut DomTree,
        root: NodeId,
    ) -> Result<(), DomRangeError> {
        let children = tree.children(root);
        let mut prev_text: Option<NodeId> = None;

        for child in children {
            match tree.node_type(child) {
                Some(NodeType::Text) => {
                    let child_text = match tree.get_node(child).map(|n| &n.data) {
                        Some(NodeData::Text(s)) => s.clone(),
                        _ => String::new(),
                    };
                    if child_text.is_empty() {
                        if let Some(idx) = dom_child_index(tree, child) {
                            tree.remove_child(root, child)?;
                            self.broadcast_event(
                                tree,
                                &RangeMutationEvent::RemoveNode {
                                    removed: child,
                                    old_parent: root,
                                    index: idx,
                                },
                                None,
                            );
                        }
                        continue;
                    }
                    if let Some(kept) = prev_text {
                        let old_kept_len = match tree.get_node_mut(kept).map(|n| &mut n.data) {
                            Some(NodeData::Text(s)) => {
                                let len = char_len(s);
                                s.push_str(&child_text);
                                len
                            }
                            _ => 0,
                        };
                        self.broadcast_event(
                            tree,
                            &RangeMutationEvent::MergeText {
                                kept_text: kept,
                                removed_text: child,
                                old_kept_len,
                            },
                            None,
                        );
                        if let Some(idx) = dom_child_index(tree, child) {
                            tree.remove_child(root, child)?;
                            self.broadcast_event(
                                tree,
                                &RangeMutationEvent::RemoveNode {
                                    removed: child,
                                    old_parent: root,
                                    index: idx,
                                },
                                None,
                            );
                        }
                    } else {
                        prev_text = Some(child);
                    }
                }
                Some(NodeType::Element) => {
                    prev_text = None;
                    self.normalize_tracked(tree, child)?;
                }
                _ => {
                    prev_text = None;
                }
            }
        }
        Ok(())
    }

    /// Tracked `deleteContents` on range `id`, broadcasting events to all other ranges.
    pub fn delete_range_contents(
        &mut self,
        tree: &mut DomTree,
        id: RangeId,
    ) -> Result<(), DomRangeError> {
        let mut range = self
            .ranges
            .get(&id)
            .copied()
            .ok_or_else(|| DomRangeError::InvalidStateError("unknown RangeId".into()))?;
        let mut events = Vec::new();
        range.delete_contents_with_events(tree, &mut events)?;
        self.ranges.insert(id, range);
        self.broadcast_events(tree, &events, Some(id));
        Ok(())
    }

    /// Tracked `extractContents` on range `id`, broadcasting events to all other ranges.
    pub fn extract_range_contents(
        &mut self,
        tree: &mut DomTree,
        id: RangeId,
    ) -> Result<NodeId, DomRangeError> {
        let mut range = self
            .ranges
            .get(&id)
            .copied()
            .ok_or_else(|| DomRangeError::InvalidStateError("unknown RangeId".into()))?;
        let mut events = Vec::new();
        let frag = range.extract_contents_with_events(tree, &mut events)?;
        self.ranges.insert(id, range);
        self.broadcast_events(tree, &events, Some(id));
        Ok(frag)
    }

    /// Tracked `insertNode` on range `id`, broadcasting events to all other ranges.
    pub fn insert_node_in_range(
        &mut self,
        tree: &mut DomTree,
        id: RangeId,
        node: NodeId,
    ) -> Result<(), DomRangeError> {
        let mut range = self
            .ranges
            .get(&id)
            .copied()
            .ok_or_else(|| DomRangeError::InvalidStateError("unknown RangeId".into()))?;
        let mut events = Vec::new();
        range.insert_node_with_events(tree, node, &mut events)?;
        self.ranges.insert(id, range);
        self.broadcast_events(tree, &events, Some(id));
        Ok(())
    }

    /// Tracked `surroundContents` on range `id`, broadcasting events to all other ranges.
    pub fn surround_range_contents(
        &mut self,
        tree: &mut DomTree,
        id: RangeId,
        new_parent: NodeId,
    ) -> Result<(), DomRangeError> {
        let mut range = self
            .ranges
            .get(&id)
            .copied()
            .ok_or_else(|| DomRangeError::InvalidStateError("unknown RangeId".into()))?;
        let mut events = Vec::new();
        range.surround_contents_with_events(tree, new_parent, &mut events)?;
        self.ranges.insert(id, range);
        self.broadcast_events(tree, &events, Some(id));
        Ok(())
    }
}

// ============================================================================
// 3. Caret Navigation, UAX #9 Bidi Engine & Multi-Range SelectionModel
// ============================================================================

/// Visual affinity of a collapsed caret at a wrapped line boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaretAffinity {
    /// Caret is attached to the end of the preceding visual line.
    Upstream,
    /// Caret is attached to the start of the following visual line.
    #[default]
    Downstream,
}

/// Represents a normalized caret location within the DOM tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretPosition {
    pub node: NodeId,
    pub offset: usize,
    pub affinity: CaretAffinity,
}

impl CaretPosition {
    /// Creates a new downstream `CaretPosition`.
    #[inline]
    pub const fn new(node: NodeId, offset: usize) -> Self {
        Self {
            node,
            offset,
            affinity: CaretAffinity::Downstream,
        }
    }

    /// Creates a `CaretPosition` with explicit line affinity.
    #[inline]
    pub const fn with_affinity(node: NodeId, offset: usize, affinity: CaretAffinity) -> Self {
        Self {
            node,
            offset,
            affinity,
        }
    }

    /// Converts this caret position to a `DomBoundaryPoint`.
    #[inline]
    pub const fn to_boundary_point(self) -> DomBoundaryPoint {
        DomBoundaryPoint::new(self.node, self.offset)
    }

    /// Constructs a `CaretPosition` from a `DomBoundaryPoint`.
    #[inline]
    pub const fn from_boundary_point(bp: DomBoundaryPoint) -> Self {
        Self::new(bp.container, bp.offset)
    }

    /// Validates that `(node, offset)` is within bounds in `tree`.
    pub fn is_valid(&self, tree: &DomTree) -> bool {
        dom_node_length(tree, self.node).is_ok_and(|len| self.offset <= len)
    }

    /// Resolves an element boundary `(elem, child_idx)` into a descendant `Text` node position
    /// when possible, or returns `self` if no adjacent text node exists.
    pub fn normalize_to_text(&self, tree: &DomTree) -> Self {
        let Some(node) = tree.get_node(self.node) else {
            return *self;
        };
        if matches!(node.data, NodeData::Text(_)) {
            return *self;
        }
        let children = tree.children(self.node);
        if let Some(&after) = children.get(self.offset) {
            let first_leaf = deepest_first_descendant(tree, after);
            if tree.node_type(first_leaf) == Some(NodeType::Text) {
                return Self::with_affinity(first_leaf, 0, self.affinity);
            }
        }
        if self.offset > 0
            && let Some(&before) = children.get(self.offset - 1)
        {
            let last_leaf = deepest_last_descendant(tree, before);
            if let Some(NodeData::Text(s)) = tree.get_node(last_leaf).map(|n| &n.data) {
                return Self::with_affinity(last_leaf, char_len(s), CaretAffinity::Upstream);
            }
        }
        *self
    }
}

/// Movement granularity for `SelectionModel::modify` and `BidiCaretNavigator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMoveGranularity {
    Character,
    Word,
    Line,
    LineBoundary,
    Paragraph,
}

/// Caret navigation direction (logical or visual).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretDirection {
    Forward,
    Backward,
    Left,
    Right,
    Up,
    Down,
}

/// Whether caret movement collapses (`Move`) or extends (`Extend`) the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretAlter {
    Move,
    Extend,
}

/// Selection extension direction (`"none"`, `"forward"`, or `"backward"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionDirection {
    #[default]
    None,
    Forward,
    Backward,
}

impl SelectionDirection {
    /// Returns the W3C Selection API direction string.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Forward => "forward",
            Self::Backward => "backward",
        }
    }
}

/// Selection type per W3C Selection API (`"None"`, `"Caret"`, or `"Range"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionType {
    None,
    Caret,
    Range,
}

impl SelectionType {
    /// Returns the W3C Selection API type string.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Caret => "Caret",
            Self::Range => "Range",
        }
    }
}

// --- Unicode Word Boundary Segmentation ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    Whitespace,
    Alnum,
    Connector,
    Punctuation,
    Cjk,
}

fn classify_word_char(c: char) -> WordCharClass {
    if c.is_whitespace() {
        WordCharClass::Whitespace
    } else if c == '_' || c == '\'' || c == '\u{2019}' {
        WordCharClass::Connector
    } else if is_cjk_char(c) {
        WordCharClass::Cjk
    } else if c.is_alphanumeric() {
        WordCharClass::Alnum
    } else {
        WordCharClass::Punctuation
    }
}

#[inline]
fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
    )
}

/// Returns `true` if `c` is a Unicode combining / non-spacing mark attached to a base scalar.
#[inline]
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x200D
            | 0xFE00..=0xFE0F
    )
}

/// Advances `offset` by one grapheme cluster (handling combining marks and ZWJ sequences).
pub fn next_grapheme_offset(chars: &[char], offset: usize) -> usize {
    if offset >= chars.len() {
        return chars.len();
    }
    let mut i = offset + 1;
    while i < chars.len() {
        if chars[i - 1] == '\u{200D}' {
            // ZWJ joins with the next character.
            i += 1;
            continue;
        }
        if is_combining_mark(chars[i]) {
            i += 1;
            continue;
        }
        break;
    }
    i.min(chars.len())
}

/// Steps `offset` backward by one grapheme cluster.
pub fn prev_grapheme_offset(chars: &[char], offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let mut i = offset.min(chars.len()) - 1;
    while i > 0 && is_combining_mark(chars[i]) {
        i -= 1;
    }
    while i >= 2 && chars[i - 1] == '\u{200D}' {
        i -= 2;
        while i > 0 && is_combining_mark(chars[i]) {
            i -= 1;
        }
    }
    i
}

/// Finds the next word boundary from `offset` moving forward in `chars`.
pub fn next_word_offset(chars: &[char], offset: usize) -> usize {
    let len = chars.len();
    let mut i = offset.min(len);
    if i >= len {
        return len;
    }
    while i < len && classify_word_char(chars[i]) == WordCharClass::Whitespace {
        i += 1;
    }
    if i >= len {
        return len;
    }
    match classify_word_char(chars[i]) {
        WordCharClass::Cjk => i + 1,
        WordCharClass::Alnum | WordCharClass::Connector => {
            while i < len {
                let cls = classify_word_char(chars[i]);
                let is_word_cont = cls == WordCharClass::Alnum
                    || (cls == WordCharClass::Connector
                        && i + 1 < len
                        && classify_word_char(chars[i + 1]) == WordCharClass::Alnum);
                if is_word_cont {
                    i += 1;
                } else {
                    break;
                }
            }
            i
        }
        WordCharClass::Punctuation => {
            while i < len && classify_word_char(chars[i]) == WordCharClass::Punctuation {
                i += 1;
            }
            i
        }
        WordCharClass::Whitespace => i,
    }
}

/// Finds the previous word boundary from `offset` moving backward in `chars`.
pub fn prev_word_offset(chars: &[char], offset: usize) -> usize {
    let mut i = offset.min(chars.len());
    if i == 0 {
        return 0;
    }
    while i > 0 && classify_word_char(chars[i - 1]) == WordCharClass::Whitespace {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    match classify_word_char(chars[i - 1]) {
        WordCharClass::Cjk => i - 1,
        WordCharClass::Alnum | WordCharClass::Connector => {
            while i > 0 {
                let cls = classify_word_char(chars[i - 1]);
                let is_word_cont = cls == WordCharClass::Alnum
                    || (cls == WordCharClass::Connector
                        && i >= 2
                        && classify_word_char(chars[i - 2]) == WordCharClass::Alnum);
                if is_word_cont {
                    i -= 1;
                } else {
                    break;
                }
            }
            i
        }
        WordCharClass::Punctuation => {
            while i > 0 && classify_word_char(chars[i - 1]) == WordCharClass::Punctuation {
                i -= 1;
            }
            i
        }
        WordCharClass::Whitespace => i,
    }
}

// --- UAX #9 Bidirectional Algorithm (Bidi) Engine ---

/// Unicode Bidirectional character class (UAX #9 Table 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BidiClass {
    /// Left-to-Right (Latin, Greek, Cyrillic, CJK, etc.)
    L,
    /// Right-to-Left (Hebrew, Syriac, Thaana, NKo)
    R,
    /// Right-to-Left Arabic Letter
    AL,
    /// European Number (ASCII digits 0-9)
    EN,
    /// European Separator (`+`, `-`)
    ES,
    /// European Terminator (`$`, `%`, `#`, degree)
    ET,
    /// Arabic Number (Arabic-Indic digits)
    AN,
    /// Common Separator (`,`, `.`, `:`, `/`)
    CS,
    /// Nonspacing Mark
    NSM,
    /// Boundary Neutral
    BN,
    /// Paragraph Separator (`\n`, `\r`, U+2029)
    B,
    /// Segment Separator (`\t`)
    S,
    /// Whitespace (` `, U+00A0, etc.)
    WS,
    /// Other Neutral (punctuation, symbols)
    ON,
    /// Explicit directional controls
    LRE,
    RLE,
    LRO,
    RLO,
    PDF,
    LRI,
    RLI,
    FSI,
    PDI,
}

/// Paragraph base direction for Bidi layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BaseDirection {
    /// Left-to-Right paragraph base (`dir="ltr"`).
    #[default]
    Ltr,
    /// Right-to-Left paragraph base (`dir="rtl"`).
    Rtl,
    /// First-strong detection (`dir="auto"`, UAX #9 rules P2/P3).
    Auto,
}

/// Classifies a Unicode scalar value into its UAX #9 `BidiClass`.
pub fn classify_bidi_char(c: char) -> BidiClass {
    let cp = c as u32;
    match cp {
        0x202A => BidiClass::LRE,
        0x202B => BidiClass::RLE,
        0x202C => BidiClass::PDF,
        0x202D => BidiClass::LRO,
        0x202E => BidiClass::RLO,
        0x2066 => BidiClass::LRI,
        0x2067 => BidiClass::RLI,
        0x2068 => BidiClass::FSI,
        0x2069 => BidiClass::PDI,
        0x200E => BidiClass::L,
        0x200F => BidiClass::R,
        0x061C => BidiClass::AL,
        0x000A | 0x000D | 0x001C..=0x001E | 0x0085 | 0x2029 => BidiClass::B,
        0x0009 | 0x000B | 0x001F => BidiClass::S,
        0x0020 | 0x000C | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x205F | 0x3000 => BidiClass::WS,
        0x0030..=0x0039 | 0x00B2..=0x00B3 | 0x00B9 | 0x2070 | 0x2074..=0x2079 => BidiClass::EN,
        0x0660..=0x0669 | 0x06F0..=0x06F9 => BidiClass::AN,
        0x002B | 0x002D | 0x2212 => BidiClass::ES,
        0x0023..=0x0025 | 0x00A2..=0x00A5 | 0x00B0 | 0x00B1 | 0x2030..=0x2034 | 0x20AC => {
            BidiClass::ET
        }
        0x002C | 0x002E | 0x002F | 0x003A | 0x00A0 | 0x060C => BidiClass::CS,
        0x200B..=0x200D | 0xFEFF => BidiClass::BN,
        _ if is_combining_mark(c) => BidiClass::NSM,
        // Hebrew, Syriac, Thaana, Samaritan, Mandaic, NKo, Adlam
        0x0590..=0x05FF
        | 0x07C0..=0x07FF
        | 0x0800..=0x085F
        | 0xFB1D..=0xFB4F
        | 0x1E900..=0x1E95F => BidiClass::R,
        // Arabic blocks & Presentation Forms
        0x0600..=0x06FF
        | 0x0750..=0x077F
        | 0x0870..=0x08FF
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF => BidiClass::AL,
        // ASCII & General Punctuation / Symbols
        0x0021..=0x0022
        | 0x0026..=0x002A
        | 0x003B..=0x0040
        | 0x005B..=0x0060
        | 0x007B..=0x007E
        | 0x00A1
        | 0x00A6..=0x00AF
        | 0x00B4..=0x00B8
        | 0x00BB..=0x00BF
        | 0x2010..=0x2027
        | 0x2035..=0x205E
        | 0x2190..=0x2BFF => BidiClass::ON,
        _ => BidiClass::L,
    }
}

/// A single DOM-linked text segment used as input to Bidi line layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiDomSegment {
    pub node: NodeId,
    pub text: String,
    pub dir_override: Option<BaseDirection>,
}

/// A resolved contiguous visual run produced by UAX #9 embedding and L2 reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiRun {
    /// Source DOM text node.
    pub node: NodeId,
    /// Start character offset within `node`.
    pub node_char_start: usize,
    /// End character offset (exclusive) within `node`.
    pub node_char_end: usize,
    /// UAX #9 embedding level (even = LTR, odd = RTL).
    pub level: u8,
    /// Whether characters in this run flow visually right-to-left.
    pub is_rtl: bool,
    /// Logical text slice covered by this run.
    pub text: String,
}

#[derive(Debug, Clone, Copy)]
struct BidiCharEntry {
    node: NodeId,
    node_offset: usize,
    ch: char,
    orig_class: BidiClass,
    resolved_class: BidiClass,
    level: u8,
}

#[derive(Debug, Clone, Copy)]
struct BidiStatus {
    level: u8,
    override_dir: Option<BidiClass>,
    is_isolate: bool,
}

/// Resolved bidirectional layout for a line of DOM text segments, providing exact
/// logical <-> visual caret slot mappings.
#[derive(Debug, Clone)]
pub struct BidiLineLayout {
    paragraph_level: u8,
    entries: Vec<BidiCharEntry>,
    visual_order: Vec<usize>,
    runs: Vec<BidiRun>,
}

impl BidiLineLayout {
    /// Computes UAX #9 embedding levels and L2 visual reordering for `segments`.
    pub fn resolve(segments: &[BidiDomSegment], base_dir: BaseDirection) -> Self {
        let mut entries = Vec::new();
        for seg in segments {
            for (idx, ch) in seg.text.chars().enumerate() {
                let mut cls = classify_bidi_char(ch);
                if let Some(ov) = seg.dir_override {
                    match ov {
                        BaseDirection::Ltr if cls == BidiClass::ON => {}
                        BaseDirection::Rtl if cls == BidiClass::ON => {}
                        _ => {}
                    }
                }
                if cls == BidiClass::B {
                    cls = BidiClass::WS;
                }
                entries.push(BidiCharEntry {
                    node: seg.node,
                    node_offset: idx,
                    ch,
                    orig_class: cls,
                    resolved_class: cls,
                    level: 0,
                });
            }
        }

        // P2/P3: Paragraph level determination.
        let paragraph_level = match base_dir {
            BaseDirection::Ltr => 0u8,
            BaseDirection::Rtl => 1u8,
            BaseDirection::Auto => detect_paragraph_level(&entries),
        };

        if entries.is_empty() {
            return Self {
                paragraph_level,
                entries,
                visual_order: Vec::new(),
                runs: Vec::new(),
            };
        }

        // X1-X8: Explicit embeddings, overrides, and isolates.
        resolve_explicit_levels(&mut entries, paragraph_level);

        // Process each level run (simplified isolating run sequence over contiguous levels).
        let mut idx = 0usize;
        while idx < entries.len() {
            let run_level = entries[idx].level;
            let start = idx;
            while idx < entries.len() && entries[idx].level == run_level {
                idx += 1;
            }
            let end = idx;
            let sos = if start == 0 {
                level_to_dir(paragraph_level)
            } else {
                level_to_dir(entries[start - 1].level.max(run_level))
            };
            let eos = if end == entries.len() {
                level_to_dir(paragraph_level)
            } else {
                level_to_dir(entries[end].level.max(run_level))
            };
            resolve_weak_and_neutral_in_run(&mut entries[start..end], sos, eos, run_level);
        }

        // I1-I2: Implicit levels.
        for entry in &mut entries {
            if entry.level.is_multiple_of(2) {
                match entry.resolved_class {
                    BidiClass::R => entry.level += 1,
                    BidiClass::AN | BidiClass::EN => entry.level += 2,
                    _ => {}
                }
            } else {
                match entry.resolved_class {
                    BidiClass::L | BidiClass::EN | BidiClass::AN => entry.level += 1,
                    _ => {}
                }
            }
        }

        // L1: Reset trailing whitespace/separators to paragraph level.
        for entry in entries.iter_mut().rev() {
            if matches!(
                entry.orig_class,
                BidiClass::WS | BidiClass::S | BidiClass::B | BidiClass::BN
            ) {
                entry.level = paragraph_level;
            } else {
                break;
            }
        }

        // L2: Visual reordering from highest level down to 1.
        let mut visual_order: Vec<usize> = (0..entries.len()).collect();
        let max_level = entries.iter().map(|e| e.level).max().unwrap_or(0);
        for lvl in (1..=max_level).rev() {
            let mut pos = 0usize;
            while pos < visual_order.len() {
                if entries[visual_order[pos]].level >= lvl {
                    let start = pos;
                    while pos < visual_order.len() && entries[visual_order[pos]].level >= lvl {
                        pos += 1;
                    }
                    visual_order[start..pos].reverse();
                } else {
                    pos += 1;
                }
            }
        }

        // Build visual runs grouped by (node, level).
        let mut runs: Vec<BidiRun> = Vec::new();
        let mut v = 0usize;
        while v < visual_order.len() {
            let first_entry = entries[visual_order[v]];
            let run_node = first_entry.node;
            let run_level = first_entry.level;
            let is_rtl = !run_level.is_multiple_of(2);
            let mut min_off = first_entry.node_offset;
            let mut max_off = first_entry.node_offset + 1;
            let mut logical_chars: Vec<(usize, char)> =
                vec![(first_entry.node_offset, first_entry.ch)];

            v += 1;
            while v < visual_order.len() {
                let e = entries[visual_order[v]];
                if e.node != run_node || e.level != run_level {
                    break;
                }
                min_off = min_off.min(e.node_offset);
                max_off = max_off.max(e.node_offset + 1);
                logical_chars.push((e.node_offset, e.ch));
                v += 1;
            }

            logical_chars.sort_by_key(|(off, _)| *off);
            let text: String = logical_chars.into_iter().map(|(_, c)| c).collect();
            runs.push(BidiRun {
                node: run_node,
                node_char_start: min_off,
                node_char_end: max_off,
                level: run_level,
                is_rtl,
                text,
            });
        }

        Self {
            paragraph_level,
            entries,
            visual_order,
            runs,
        }
    }

    /// Returns the resolved paragraph base level (0 = LTR, 1 = RTL).
    #[inline]
    pub const fn paragraph_level(&self) -> u8 {
        self.paragraph_level
    }

    /// Returns the resolved paragraph base direction.
    #[inline]
    pub const fn paragraph_direction(&self) -> BaseDirection {
        if self.paragraph_level.is_multiple_of(2) {
            BaseDirection::Ltr
        } else {
            BaseDirection::Rtl
        }
    }

    /// Returns the visually ordered runs from left to right.
    #[inline]
    pub fn visual_runs(&self) -> &[BidiRun] {
        &self.runs
    }

    /// Returns the embedding level at logical character index `logical_idx`.
    pub fn level_at_logical(&self, logical_idx: usize) -> Option<u8> {
        self.entries.get(logical_idx).map(|e| e.level)
    }

    /// Maps a visual character index `0..len` to its logical `(NodeId, char_offset)` position.
    pub fn visual_index_to_logical(&self, visual_idx: usize) -> Option<(NodeId, usize)> {
        let logical_idx = *self.visual_order.get(visual_idx)?;
        let e = self.entries[logical_idx];
        Some((e.node, e.node_offset))
    }

    /// Maps a DOM `(NodeId, char_offset)` to the visual character index of that character.
    pub fn logical_to_visual_index(&self, node: NodeId, node_offset: usize) -> Option<usize> {
        let logical_idx = self
            .entries
            .iter()
            .position(|e| e.node == node && e.node_offset == node_offset)?;
        self.visual_order.iter().position(|&li| li == logical_idx)
    }

    /// Returns the ordered list of visual caret stops `(NodeId, char_offset)` from left to right.
    pub fn visual_caret_stops(&self) -> Vec<(NodeId, usize)> {
        let mut stops = Vec::new();
        for run in &self.runs {
            if run.is_rtl {
                for off in (run.node_char_start..=run.node_char_end).rev() {
                    let pt = (run.node, off);
                    if stops.last().copied() != Some(pt) {
                        stops.push(pt);
                    }
                }
            } else {
                for off in run.node_char_start..=run.node_char_end {
                    let pt = (run.node, off);
                    if stops.last().copied() != Some(pt) {
                        stops.push(pt);
                    }
                }
            }
        }
        stops
    }

    /// Steps visually left (`delta = -1`) or right (`delta = 1`) from `(node, offset)` within this line.
    pub fn step_visual(&self, node: NodeId, offset: usize, right: bool) -> Option<(NodeId, usize)> {
        let stops = self.visual_caret_stops();
        if stops.is_empty() {
            return None;
        }
        // Prefer matching exact position; if an RTL/LTR run boundary has two entries, pick the one
        // that allows progressing in the requested visual direction.
        let matching_indices: Vec<usize> = stops
            .iter()
            .enumerate()
            .filter_map(|(idx, &pt)| if pt == (node, offset) { Some(idx) } else { None })
            .collect();

        let cur_idx = if right {
            matching_indices
                .iter()
                .copied()
                .find(|&idx| idx + 1 < stops.len())
                .or_else(|| matching_indices.first().copied())?
        } else {
            matching_indices
                .iter()
                .copied()
                .rev()
                .find(|&idx| idx > 0)
                .or_else(|| matching_indices.first().copied())?
        };

        if right {
            stops.get(cur_idx + 1).copied()
        } else if cur_idx > 0 {
            stops.get(cur_idx - 1).copied()
        } else {
            None
        }
    }
}

fn detect_paragraph_level(entries: &[BidiCharEntry]) -> u8 {
    let mut isolate_depth = 0usize;
    for e in entries {
        match e.orig_class {
            BidiClass::LRI | BidiClass::RLI | BidiClass::FSI => isolate_depth += 1,
            BidiClass::PDI => isolate_depth = isolate_depth.saturating_sub(1),
            BidiClass::L if isolate_depth == 0 => return 0,
            BidiClass::R | BidiClass::AL if isolate_depth == 0 => return 1,
            _ => {}
        }
    }
    0
}

fn level_to_dir(level: u8) -> BidiClass {
    if level.is_multiple_of(2) {
        BidiClass::L
    } else {
        BidiClass::R
    }
}

fn resolve_explicit_levels(entries: &mut [BidiCharEntry], paragraph_level: u8) {
    let max_depth = 125u8;
    let mut stack = vec![BidiStatus {
        level: paragraph_level,
        override_dir: None,
        is_isolate: false,
    }];

    for e in entries.iter_mut() {
        let top = *stack.last().unwrap_or(&BidiStatus {
            level: paragraph_level,
            override_dir: None,
            is_isolate: false,
        });
        match e.orig_class {
            BidiClass::RLE | BidiClass::RLO | BidiClass::RLI => {
                let is_iso = e.orig_class == BidiClass::RLI;
                if is_iso {
                    e.level = top.level;
                }
                let next_odd = if top.level.is_multiple_of(2) {
                    top.level + 1
                } else {
                    top.level + 2
                };
                if next_odd <= max_depth {
                    let ov = if e.orig_class == BidiClass::RLO {
                        Some(BidiClass::R)
                    } else {
                        None
                    };
                    stack.push(BidiStatus {
                        level: next_odd,
                        override_dir: ov,
                        is_isolate: is_iso,
                    });
                    if !is_iso {
                        e.level = next_odd;
                    }
                } else {
                    e.level = top.level;
                }
            }
            BidiClass::LRE | BidiClass::LRO | BidiClass::LRI => {
                let is_iso = e.orig_class == BidiClass::LRI;
                if is_iso {
                    e.level = top.level;
                }
                let next_even = if top.level.is_multiple_of(2) {
                    top.level + 2
                } else {
                    top.level + 1
                };
                if next_even <= max_depth {
                    let ov = if e.orig_class == BidiClass::LRO {
                        Some(BidiClass::L)
                    } else {
                        None
                    };
                    stack.push(BidiStatus {
                        level: next_even,
                        override_dir: ov,
                        is_isolate: is_iso,
                    });
                    if !is_iso {
                        e.level = next_even;
                    }
                } else {
                    e.level = top.level;
                }
            }
            BidiClass::PDF => {
                if stack.len() > 1 && !top.is_isolate {
                    stack.pop();
                }
                e.level = stack.last().map_or(paragraph_level, |s| s.level);
            }
            BidiClass::PDI => {
                while stack.len() > 1 {
                    let popped = stack.pop();
                    if popped.is_some_and(|s| s.is_isolate) {
                        break;
                    }
                }
                e.level = stack.last().map_or(paragraph_level, |s| s.level);
            }
            _ => {
                e.level = top.level;
                if let Some(ov) = top.override_dir {
                    e.resolved_class = ov;
                }
            }
        }
    }
}

fn resolve_weak_and_neutral_in_run(
    run: &mut [BidiCharEntry],
    sos: BidiClass,
    eos: BidiClass,
    level: u8,
) {
    // W1: NSM takes previous type or sos.
    let mut prev = sos;
    for e in run.iter_mut() {
        if e.resolved_class == BidiClass::NSM {
            e.resolved_class = prev;
        } else {
            prev = e.resolved_class;
        }
    }

    // W2: EN following AL becomes AN.
    let mut last_strong = sos;
    for e in run.iter_mut() {
        match e.resolved_class {
            BidiClass::L | BidiClass::R | BidiClass::AL => last_strong = e.resolved_class,
            BidiClass::EN if last_strong == BidiClass::AL => e.resolved_class = BidiClass::AN,
            _ => {}
        }
    }

    // W3: AL becomes R.
    for e in run.iter_mut() {
        if e.resolved_class == BidiClass::AL {
            e.resolved_class = BidiClass::R;
        }
    }

    // W4: Single ES between EN/EN, single CS between EN/EN or AN/AN.
    for i in 1..run.len().saturating_sub(1) {
        let prev_c = run[i - 1].resolved_class;
        let next_c = run[i + 1].resolved_class;
        match run[i].resolved_class {
            BidiClass::ES if prev_c == BidiClass::EN && next_c == BidiClass::EN => {
                run[i].resolved_class = BidiClass::EN;
            }
            BidiClass::CS if prev_c == BidiClass::EN && next_c == BidiClass::EN => {
                run[i].resolved_class = BidiClass::EN;
            }
            BidiClass::CS if prev_c == BidiClass::AN && next_c == BidiClass::AN => {
                run[i].resolved_class = BidiClass::AN;
            }
            _ => {}
        }
    }

    // W5: ET adjacent to EN becomes EN.
    for i in 0..run.len() {
        if run[i].resolved_class == BidiClass::ET {
            let left_en = i > 0 && run[i - 1].resolved_class == BidiClass::EN;
            let right_en = i + 1 < run.len() && run[i + 1].resolved_class == BidiClass::EN;
            if left_en || right_en {
                run[i].resolved_class = BidiClass::EN;
            }
        }
    }

    // W6: Remaining separators/terminators become ON.
    for e in run.iter_mut() {
        if matches!(e.resolved_class, BidiClass::ES | BidiClass::ET | BidiClass::CS) {
            e.resolved_class = BidiClass::ON;
        }
    }

    // W7: EN following strong L (or sos=L) becomes L.
    let mut last_l_or_r = sos;
    for e in run.iter_mut() {
        match e.resolved_class {
            BidiClass::L | BidiClass::R => last_l_or_r = e.resolved_class,
            BidiClass::EN if last_l_or_r == BidiClass::L => e.resolved_class = BidiClass::L,
            _ => {}
        }
    }

    // N1-N2: Resolve neutrals based on surrounding strong types (EN/AN count as R for neutrals).
    let embed_dir = level_to_dir(level);
    let mut i = 0usize;
    while i < run.len() {
        if is_neutral_or_ws(run[i].resolved_class) {
            let start = i;
            while i < run.len() && is_neutral_or_ws(run[i].resolved_class) {
                i += 1;
            }
            let left_dir = if start == 0 {
                sos
            } else {
                strong_for_neutral(run[start - 1].resolved_class)
            };
            let right_dir = if i >= run.len() {
                eos
            } else {
                strong_for_neutral(run[i].resolved_class)
            };
            let resolved = if left_dir == right_dir {
                left_dir
            } else {
                embed_dir
            };
            for e in &mut run[start..i] {
                e.resolved_class = resolved;
            }
        } else {
            i += 1;
        }
    }
}

#[inline]
fn is_neutral_or_ws(cls: BidiClass) -> bool {
    matches!(
        cls,
        BidiClass::B | BidiClass::S | BidiClass::WS | BidiClass::ON | BidiClass::BN
    )
}

#[inline]
fn strong_for_neutral(cls: BidiClass) -> BidiClass {
    match cls {
        BidiClass::L => BidiClass::L,
        BidiClass::R | BidiClass::EN | BidiClass::AN => BidiClass::R,
        _ => BidiClass::ON,
    }
}

/// Navigates a `CaretPosition` across DOM text nodes, `<br>` boundaries, blocks, and
/// mixed-directionality Bidi runs.
#[derive(Debug, Clone)]
pub struct BidiCaretNavigator {
    /// Default base direction when an ancestor has no explicit `dir` attribute.
    pub default_direction: BaseDirection,
    /// Soft wrap column width (`None` = lines break only at blocks, `<br>`, or `\n`).
    pub soft_wrap_columns: Option<usize>,
}

impl Default for BidiCaretNavigator {
    fn default() -> Self {
        Self::new()
    }
}

impl BidiCaretNavigator {
    /// Creates a `BidiCaretNavigator` with `BaseDirection::Auto` and no synthetic soft wrapping.
    pub fn new() -> Self {
        Self {
            default_direction: BaseDirection::Auto,
            soft_wrap_columns: None,
        }
    }

    /// Configures an explicit default base direction (`Ltr`, `Rtl`, or `Auto`).
    pub fn with_base_direction(mut self, dir: BaseDirection) -> Self {
        self.default_direction = dir;
        self
    }

    /// Configures a column wrap width for `Line` / `LineBoundary` navigation tests.
    pub fn with_soft_wrap_columns(mut self, cols: Option<usize>) -> Self {
        self.soft_wrap_columns = cols;
        self
    }

    /// Determines the effective `BaseDirection` at `node` by checking nearest `dir` attribute.
    pub fn effective_direction(&self, tree: &DomTree, node: NodeId) -> BaseDirection {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let Some(dir_attr) = tree.get_attribute(id, "dir") {
                let lower = dir_attr.trim().to_ascii_lowercase();
                match lower.as_str() {
                    "ltr" => return BaseDirection::Ltr,
                    "rtl" => return BaseDirection::Rtl,
                    "auto" => return BaseDirection::Auto,
                    _ => {}
                }
            }
            cur = tree.parent(id);
        }
        self.default_direction
    }

    /// Finds the nearest enclosing block element for `node` within `scope_root`.
    pub fn enclosing_block(&self, tree: &DomTree, node: NodeId, scope_root: NodeId) -> NodeId {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if id == scope_root {
                return scope_root;
            }
            if let Some(tag) = tree.tag_name(id)
                && is_block_tag(tag)
            {
                return id;
            }
            cur = tree.parent(id);
        }
        scope_root
    }

    /// Collects logical line segments around `caret` within `scope_root`.
    /// Each line is separated by block boundaries, `<br>` elements, `\n`, or `soft_wrap_columns`.
    pub fn collect_lines_in_scope(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
    ) -> Vec<Vec<BidiDomSegment>> {
        let mut lines: Vec<Vec<BidiDomSegment>> = vec![Vec::new()];
        self.collect_lines_recursive(tree, scope_root, &mut lines);
        // Drop empty trailing line if prior line has content, unless all lines are empty.
        while lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    }

    fn collect_lines_recursive(
        &self,
        tree: &DomTree,
        node: NodeId,
        lines: &mut Vec<Vec<BidiDomSegment>>,
    ) {
        let Some(n) = tree.get_node(node) else {
            return;
        };
        match &n.data {
            NodeData::Text(s) => {
                // Split on explicit '\n' or soft wrap width if configured.
                let mut current = String::new();
                let mut col = lines
                    .last()
                    .map_or(0, |segs| segs.iter().map(|seg| char_len(&seg.text)).sum());
                for ch in s.chars() {
                    if ch == '\n' {
                        if !current.is_empty()
                            && let Some(last_line) = lines.last_mut()
                        {
                            last_line.push(BidiDomSegment {
                                node,
                                text: std::mem::take(&mut current),
                                dir_override: None,
                            });
                        }
                        lines.push(Vec::new());
                        col = 0;
                        continue;
                    }
                    if let Some(max_cols) = self.soft_wrap_columns
                        && max_cols > 0
                        && col >= max_cols
                    {
                        if !current.is_empty()
                            && let Some(last_line) = lines.last_mut()
                        {
                            last_line.push(BidiDomSegment {
                                node,
                                text: std::mem::take(&mut current),
                                dir_override: None,
                            });
                        }
                        lines.push(Vec::new());
                        col = 0;
                    }
                    current.push(ch);
                    col += 1;
                }
                if !current.is_empty()
                    && let Some(last_line) = lines.last_mut()
                {
                    last_line.push(BidiDomSegment {
                        node,
                        text: current,
                        dir_override: None,
                    });
                }
            }
            NodeData::Element(el) => {
                if el.tag_name.eq_ignore_ascii_case("br") {
                    lines.push(Vec::new());
                    return;
                }
                let is_block = is_block_tag(&el.tag_name);
                if is_block && lines.last().is_some_and(|l| !l.is_empty()) {
                    lines.push(Vec::new());
                }
                for child in tree.children(node) {
                    self.collect_lines_recursive(tree, child, lines);
                }
                if is_block && lines.last().is_some_and(|l| !l.is_empty()) {
                    lines.push(Vec::new());
                }
            }
            NodeData::Document => {
                for child in tree.children(node) {
                    self.collect_lines_recursive(tree, child, lines);
                }
            }
            NodeData::Comment(_) => {}
        }
    }

    /// Moves `caret` according to `direction` and `granularity` within `scope_root`.
    pub fn move_caret(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        direction: CaretDirection,
        granularity: CaretMoveGranularity,
    ) -> CaretPosition {
        let norm = caret.normalize_to_text(tree);
        match granularity {
            CaretMoveGranularity::Character => match direction {
                CaretDirection::Forward => self.move_char_logical(tree, scope_root, norm, true),
                CaretDirection::Backward => self.move_char_logical(tree, scope_root, norm, false),
                CaretDirection::Right => self.move_char_visual(tree, scope_root, norm, true),
                CaretDirection::Left => self.move_char_visual(tree, scope_root, norm, false),
                CaretDirection::Up => self.move_line_vertical(tree, scope_root, norm, false),
                CaretDirection::Down => self.move_line_vertical(tree, scope_root, norm, true),
            },
            CaretMoveGranularity::Word => {
                let forward = matches!(
                    direction,
                    CaretDirection::Forward | CaretDirection::Right | CaretDirection::Down
                );
                self.move_word(tree, scope_root, norm, forward)
            }
            CaretMoveGranularity::Line => {
                let down = matches!(
                    direction,
                    CaretDirection::Forward | CaretDirection::Right | CaretDirection::Down
                );
                self.move_line_vertical(tree, scope_root, norm, down)
            }
            CaretMoveGranularity::LineBoundary => {
                let to_end = matches!(
                    direction,
                    CaretDirection::Forward | CaretDirection::Right | CaretDirection::Down
                );
                self.move_line_boundary(tree, scope_root, norm, to_end)
            }
            CaretMoveGranularity::Paragraph => {
                let forward = matches!(
                    direction,
                    CaretDirection::Forward | CaretDirection::Right | CaretDirection::Down
                );
                self.move_paragraph(tree, scope_root, norm, forward)
            }
        }
    }

    fn move_char_logical(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        forward: bool,
    ) -> CaretPosition {
        if let Some(NodeData::Text(s)) = tree.get_node(caret.node).map(|n| &n.data) {
            let chars: Vec<char> = s.chars().collect();
            if forward {
                if caret.offset < chars.len() {
                    let next_off = next_grapheme_offset(&chars, caret.offset);
                    return CaretPosition::new(caret.node, next_off);
                }
                if let Some(next_t) = next_text_node(tree, caret.node, scope_root)
                    && let Some(NodeData::Text(ns)) = tree.get_node(next_t).map(|n| &n.data)
                {
                    let nchars: Vec<char> = ns.chars().collect();
                    if nchars.is_empty() {
                        return CaretPosition::new(next_t, 0);
                    }
                    let off = if same_block(tree, caret.node, next_t, scope_root) {
                        next_grapheme_offset(&nchars, 0)
                    } else {
                        0
                    };
                    return CaretPosition::new(next_t, off);
                }
                return CaretPosition::new(caret.node, chars.len());
            } else {
                if caret.offset > 0 {
                    let prev_off = prev_grapheme_offset(&chars, caret.offset);
                    return CaretPosition::new(caret.node, prev_off);
                }
                if let Some(prev_t) = prev_text_node(tree, caret.node, scope_root)
                    && let Some(NodeData::Text(ps)) = tree.get_node(prev_t).map(|n| &n.data)
                {
                    let pchars: Vec<char> = ps.chars().collect();
                    let off = if same_block(tree, caret.node, prev_t, scope_root) {
                        prev_grapheme_offset(&pchars, pchars.len())
                    } else {
                        pchars.len()
                    };
                    return CaretPosition::new(prev_t, off);
                }
                return CaretPosition::new(caret.node, 0);
            }
        }

        // Element container fallback.
        let len = dom_node_length(tree, caret.node).unwrap_or(0);
        let new_off = if forward {
            (caret.offset + 1).min(len)
        } else {
            caret.offset.saturating_sub(1)
        };
        CaretPosition::new(caret.node, new_off)
    }

    fn move_char_visual(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        right: bool,
    ) -> CaretPosition {
        let lines = self.collect_lines_in_scope(tree, scope_root);
        let Some((line_idx, _)) = locate_caret_in_lines(&lines, caret.node, caret.offset) else {
            return self.move_char_logical(tree, scope_root, caret, right);
        };
        let dir = self.effective_direction(tree, caret.node);
        let layout = BidiLineLayout::resolve(&lines[line_idx], dir);
        if let Some((next_node, next_off)) = layout.step_visual(caret.node, caret.offset, right) {
            return CaretPosition::new(next_node, next_off);
        }
        // Cross line boundary when at extreme edge of current visual line.
        if right && line_idx + 1 < lines.len() {
            let next_dir = self.effective_direction(tree, scope_root);
            let next_layout = BidiLineLayout::resolve(&lines[line_idx + 1], next_dir);
            if let Some(&(n, o)) = next_layout.visual_caret_stops().first() {
                return CaretPosition::new(n, o);
            }
        } else if !right && line_idx > 0 {
            let prev_dir = self.effective_direction(tree, scope_root);
            let prev_layout = BidiLineLayout::resolve(&lines[line_idx - 1], prev_dir);
            if let Some(&(n, o)) = prev_layout.visual_caret_stops().last() {
                return CaretPosition::new(n, o);
            }
        }
        caret
    }

    fn move_word(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        forward: bool,
    ) -> CaretPosition {
        if let Some(NodeData::Text(s)) = tree.get_node(caret.node).map(|n| &n.data) {
            let chars: Vec<char> = s.chars().collect();
            if forward {
                if caret.offset < chars.len() {
                    let next_w = next_word_offset(&chars, caret.offset);
                    if next_w > caret.offset {
                        return CaretPosition::new(caret.node, next_w);
                    }
                }
                if let Some(next_t) = next_text_node(tree, caret.node, scope_root)
                    && let Some(NodeData::Text(ns)) = tree.get_node(next_t).map(|n| &n.data)
                {
                    let nchars: Vec<char> = ns.chars().collect();
                    return CaretPosition::new(next_t, next_word_offset(&nchars, 0));
                }
                return CaretPosition::new(caret.node, chars.len());
            } else {
                if caret.offset > 0 {
                    let prev_w = prev_word_offset(&chars, caret.offset);
                    if prev_w < caret.offset {
                        return CaretPosition::new(caret.node, prev_w);
                    }
                }
                if let Some(prev_t) = prev_text_node(tree, caret.node, scope_root)
                    && let Some(NodeData::Text(ps)) = tree.get_node(prev_t).map(|n| &n.data)
                {
                    let pchars: Vec<char> = ps.chars().collect();
                    return CaretPosition::new(prev_t, prev_word_offset(&pchars, pchars.len()));
                }
                return CaretPosition::new(caret.node, 0);
            }
        }
        self.move_char_logical(tree, scope_root, caret, forward)
    }

    fn move_line_vertical(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        down: bool,
    ) -> CaretPosition {
        let lines = self.collect_lines_in_scope(tree, scope_root);
        let Some((line_idx, col_in_line)) = locate_caret_in_lines(&lines, caret.node, caret.offset)
        else {
            return caret;
        };
        let target_idx = if down {
            if line_idx + 1 >= lines.len() {
                return self.move_line_boundary(tree, scope_root, caret, true);
            }
            line_idx + 1
        } else {
            if line_idx == 0 {
                return self.move_line_boundary(tree, scope_root, caret, false);
            }
            line_idx - 1
        };

        let target_line = &lines[target_idx];
        if target_line.is_empty() {
            return caret;
        }
        let mut remaining = col_in_line;
        for seg in target_line {
            let seg_len = char_len(&seg.text);
            if remaining <= seg_len {
                return CaretPosition::new(seg.node, remaining);
            }
            remaining -= seg_len;
        }
        let last_seg = &target_line[target_line.len() - 1];
        CaretPosition::new(last_seg.node, char_len(&last_seg.text))
    }

    fn move_line_boundary(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        to_end: bool,
    ) -> CaretPosition {
        let lines = self.collect_lines_in_scope(tree, scope_root);
        let Some((line_idx, _)) = locate_caret_in_lines(&lines, caret.node, caret.offset) else {
            return caret;
        };
        let line = &lines[line_idx];
        if line.is_empty() {
            return caret;
        }
        if to_end {
            let last_seg = &line[line.len() - 1];
            CaretPosition::with_affinity(
                last_seg.node,
                char_len(&last_seg.text),
                CaretAffinity::Upstream,
            )
        } else {
            CaretPosition::with_affinity(line[0].node, 0, CaretAffinity::Downstream)
        }
    }

    fn move_paragraph(
        &self,
        tree: &DomTree,
        scope_root: NodeId,
        caret: CaretPosition,
        forward: bool,
    ) -> CaretPosition {
        let cur_block = self.enclosing_block(tree, caret.node, scope_root);
        let texts = collect_text_nodes(tree, scope_root);
        if texts.is_empty() {
            return caret;
        }
        let block_texts: Vec<NodeId> = texts
            .iter()
            .copied()
            .filter(|&t| self.enclosing_block(tree, t, scope_root) == cur_block)
            .collect();

        if forward {
            if let Some(&last_in_block) = block_texts.last() {
                let last_len = dom_node_length(tree, last_in_block).unwrap_or(0);
                if caret.node != last_in_block || caret.offset < last_len {
                    return CaretPosition::new(last_in_block, last_len);
                }
            }
            // Jump to end of next block's first or last text node.
            if let Some(pos) = texts.iter().position(|&t| t == caret.node) {
                for &t in &texts[pos + 1..] {
                    if self.enclosing_block(tree, t, scope_root) != cur_block {
                        let next_block = self.enclosing_block(tree, t, scope_root);
                        let next_block_last = texts
                            .iter()
                            .copied()
                            .rfind(|&x| self.enclosing_block(tree, x, scope_root) == next_block)
                            .unwrap_or(t);
                        let len = dom_node_length(tree, next_block_last).unwrap_or(0);
                        return CaretPosition::new(next_block_last, len);
                    }
                }
            }
            let last = texts[texts.len() - 1];
            CaretPosition::new(last, dom_node_length(tree, last).unwrap_or(0))
        } else {
            if let Some(&first_in_block) = block_texts.first()
                && (caret.node != first_in_block || caret.offset > 0)
            {
                return CaretPosition::new(first_in_block, 0);
            }
            if let Some(pos) = texts.iter().position(|&t| t == caret.node) {
                for &t in texts[..pos].iter().rev() {
                    if self.enclosing_block(tree, t, scope_root) != cur_block {
                        let prev_block = self.enclosing_block(tree, t, scope_root);
                        let prev_block_first = texts
                            .iter()
                            .copied()
                            .find(|&x| self.enclosing_block(tree, x, scope_root) == prev_block)
                            .unwrap_or(t);
                        return CaretPosition::new(prev_block_first, 0);
                    }
                }
            }
            CaretPosition::new(texts[0], 0)
        }
    }
}

fn same_block(tree: &DomTree, a: NodeId, b: NodeId, scope_root: NodeId) -> bool {
    let nav = BidiCaretNavigator::new();
    nav.enclosing_block(tree, a, scope_root) == nav.enclosing_block(tree, b, scope_root)
}

fn locate_caret_in_lines(
    lines: &[Vec<BidiDomSegment>],
    node: NodeId,
    offset: usize,
) -> Option<(usize, usize)> {
    for (line_idx, segs) in lines.iter().enumerate() {
        let mut col = 0usize;
        let mut seg_node_seen_len = 0usize;
        for seg in segs {
            let seg_len = char_len(&seg.text);
            if seg.node == node {
                if offset >= seg_node_seen_len && offset <= seg_node_seen_len + seg_len {
                    return Some((line_idx, col + (offset - seg_node_seen_len)));
                }
                seg_node_seen_len += seg_len;
            }
            col += seg_len;
        }
    }
    None
}

/// Snapshot of a `SelectionModel`'s boundary points for undo/redo state restoration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectionSnapshot {
    pub ranges: Vec<(DomBoundaryPoint, DomBoundaryPoint)>,
    pub direction: SelectionDirection,
    pub active_index: usize,
}

/// Multi-range W3C `Selection` model backed by `RangeRegistry`.
#[derive(Debug, Clone, Default)]
pub struct SelectionModel {
    range_ids: Vec<RangeId>,
    active_index: usize,
    direction: SelectionDirection,
    navigator: BidiCaretNavigator,
}

impl SelectionModel {
    /// Creates an empty `SelectionModel`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `SelectionModel` with a custom `BidiCaretNavigator`.
    pub fn with_navigator(navigator: BidiCaretNavigator) -> Self {
        Self {
            range_ids: Vec::new(),
            active_index: 0,
            direction: SelectionDirection::None,
            navigator,
        }
    }

    /// Returns a reference to the internal `BidiCaretNavigator`.
    #[inline]
    pub fn navigator(&self) -> &BidiCaretNavigator {
        &self.navigator
    }

    /// Returns a mutable reference to the internal `BidiCaretNavigator`.
    #[inline]
    pub fn navigator_mut(&mut self) -> &mut BidiCaretNavigator {
        &mut self.navigator
    }

    /// Number of ranges currently in the selection.
    #[inline]
    pub fn range_count(&self) -> usize {
        self.range_ids.len()
    }

    /// Returns all registered `RangeId`s in this selection.
    #[inline]
    pub fn range_ids(&self) -> &[RangeId] {
        &self.range_ids
    }

    /// Returns the primary (active) `RangeId`, if any.
    pub fn active_range_id(&self) -> Option<RangeId> {
        self.range_ids.get(self.active_index).copied()
    }

    /// Returns `true` if there are no ranges or every range is collapsed.
    pub fn is_collapsed(&self, registry: &RangeRegistry) -> bool {
        if self.range_ids.is_empty() {
            return true;
        }
        self.range_ids
            .iter()
            .all(|&id| registry.get(id).is_none_or(LiveDomRange::collapsed))
    }

    /// Returns `"None"`, `"Caret"`, or `"Range"`.
    pub fn selection_type(&self, registry: &RangeRegistry) -> SelectionType {
        if self.range_ids.is_empty() {
            return SelectionType::None;
        }
        if self.is_collapsed(registry) {
            SelectionType::Caret
        } else {
            SelectionType::Range
        }
    }

    /// Returns the selection direction.
    pub fn direction(&self) -> SelectionDirection {
        if self.range_ids.is_empty() {
            SelectionDirection::None
        } else {
            self.direction
        }
    }

    /// Returns the active range's anchor node.
    pub fn anchor_node(&self, registry: &RangeRegistry) -> Option<NodeId> {
        let id = self.active_range_id()?;
        let r = registry.get(id)?;
        Some(match self.direction {
            SelectionDirection::Backward => r.end_container(),
            _ => r.start_container(),
        })
    }

    /// Returns the active range's anchor offset.
    pub fn anchor_offset(&self, registry: &RangeRegistry) -> usize {
        let Some(id) = self.active_range_id() else {
            return 0;
        };
        let Some(r) = registry.get(id) else {
            return 0;
        };
        match self.direction {
            SelectionDirection::Backward => r.end_offset(),
            _ => r.start_offset(),
        }
    }

    /// Returns the active range's focus node.
    pub fn focus_node(&self, registry: &RangeRegistry) -> Option<NodeId> {
        let id = self.active_range_id()?;
        let r = registry.get(id)?;
        Some(match self.direction {
            SelectionDirection::Backward => r.start_container(),
            _ => r.end_container(),
        })
    }

    /// Returns the active range's focus offset.
    pub fn focus_offset(&self, registry: &RangeRegistry) -> usize {
        let Some(id) = self.active_range_id() else {
            return 0;
        };
        let Some(r) = registry.get(id) else {
            return 0;
        };
        match self.direction {
            SelectionDirection::Backward => r.start_offset(),
            _ => r.end_offset(),
        }
    }

    /// Returns the range at `index` (`0..range_count()`).
    pub fn get_range_at<'a>(
        &self,
        registry: &'a RangeRegistry,
        index: usize,
    ) -> Result<&'a LiveDomRange, DomRangeError> {
        let &id = self.range_ids.get(index).ok_or_else(|| {
            DomRangeError::IndexSizeError(format!(
                "getRangeAt({index}) out of bounds (rangeCount={})",
                self.range_ids.len()
            ))
        })?;
        registry
            .get(id)
            .ok_or_else(|| DomRangeError::InvalidStateError("range missing from registry".into()))
    }

    /// Adds a range to this multi-range selection, sorting ranges in tree order and
    /// avoiding duplicate entries.
    pub fn add_range(
        &mut self,
        tree: &DomTree,
        registry: &RangeRegistry,
        range_id: RangeId,
    ) -> Result<(), DomRangeError> {
        if self.range_ids.contains(&range_id) {
            return Ok(());
        }
        let new_r = registry
            .get(range_id)
            .ok_or_else(|| DomRangeError::InvalidStateError("unknown RangeId".into()))?;

        // Check if new_r overlaps any existing range; if overlapping, replace/merge only if needed,
        // otherwise insert in tree order (supporting true multi-range selections like Gecko/Ctrl+Select).
        self.range_ids.push(range_id);
        self.range_ids.sort_by(|&a, &b| {
            let ra = registry.get(a);
            let rb = registry.get(b);
            match (ra, rb) {
                (Some(ra), Some(rb)) => {
                    compare_dom_boundary_points(tree, ra.start(), rb.start()).unwrap_or(Ordering::Equal)
                }
                _ => Ordering::Equal,
            }
        });
        self.active_index = self
            .range_ids
            .iter()
            .position(|&id| id == range_id)
            .unwrap_or(0);
        if self.range_ids.len() == 1 {
            self.direction = if new_r.collapsed() {
                SelectionDirection::None
            } else {
                SelectionDirection::Forward
            };
        } else {
            self.direction = SelectionDirection::Forward;
        }
        Ok(())
    }

    /// Removes `range_id` from the selection.
    pub fn remove_range(&mut self, range_id: RangeId) -> Result<(), DomRangeError> {
        let pos = self
            .range_ids
            .iter()
            .position(|&id| id == range_id)
            .ok_or_else(|| DomRangeError::NotSupportedError("NotFoundError: range not in selection".into()))?;
        self.range_ids.remove(pos);
        if self.range_ids.is_empty() {
            self.active_index = 0;
            self.direction = SelectionDirection::None;
        } else if self.active_index >= self.range_ids.len() {
            self.active_index = self.range_ids.len() - 1;
        }
        Ok(())
    }

    /// Clears all ranges from the selection.
    pub fn remove_all_ranges(&mut self) {
        self.range_ids.clear();
        self.active_index = 0;
        self.direction = SelectionDirection::None;
    }

    /// Collapses the selection to `(node, offset)` (or clears if `node` is `None`).
    pub fn collapse(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        node: Option<NodeId>,
        offset: usize,
    ) -> Result<(), DomRangeError> {
        let Some(node_id) = node else {
            self.remove_all_ranges();
            return Ok(());
        };
        let bp = DomBoundaryPoint::new(node_id, offset);
        bp.validate(tree)?;
        let id = registry.create_range_from_points(tree, bp, bp)?;
        self.range_ids.clear();
        self.range_ids.push(id);
        self.active_index = 0;
        self.direction = SelectionDirection::None;
        Ok(())
    }

    /// Collapses the selection to the start of the first range.
    pub fn collapse_to_start(&mut self, registry: &mut RangeRegistry) -> Result<(), DomRangeError> {
        let &first_id = self.range_ids.first().ok_or_else(|| {
            DomRangeError::InvalidStateError("collapseToStart: empty selection".into())
        })?;
        if let Some(r) = registry.get_mut(first_id) {
            r.collapse(true);
        }
        self.range_ids.truncate(1);
        self.active_index = 0;
        self.direction = SelectionDirection::None;
        Ok(())
    }

    /// Collapses the selection to the end of the last range.
    pub fn collapse_to_end(&mut self, registry: &mut RangeRegistry) -> Result<(), DomRangeError> {
        let &last_id = self.range_ids.last().ok_or_else(|| {
            DomRangeError::InvalidStateError("collapseToEnd: empty selection".into())
        })?;
        if let Some(r) = registry.get_mut(last_id) {
            r.collapse(false);
        }
        self.range_ids = vec![last_id];
        self.active_index = 0;
        self.direction = SelectionDirection::None;
        Ok(())
    }

    /// Extends the active range's focus to `(node, offset)` while preserving the anchor.
    pub fn extend(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        node: NodeId,
        offset: usize,
    ) -> Result<(), DomRangeError> {
        let anchor_node = self.anchor_node(registry).ok_or_else(|| {
            DomRangeError::InvalidStateError("extend: selection has no anchor".into())
        })?;
        let anchor_offset = self.anchor_offset(registry);
        let anchor = DomBoundaryPoint::new(anchor_node, anchor_offset);
        let focus = DomBoundaryPoint::new(node, offset);
        focus.validate(tree)?;

        let ord = compare_dom_boundary_points(tree, anchor, focus)?;
        let (start, end, dir) = match ord {
            Ordering::Less => (anchor, focus, SelectionDirection::Forward),
            Ordering::Equal => (anchor, anchor, SelectionDirection::None),
            Ordering::Greater => (focus, anchor, SelectionDirection::Backward),
        };
        let id = registry.create_range_from_points(tree, start, end)?;
        self.range_ids = vec![id];
        self.active_index = 0;
        self.direction = dir;
        Ok(())
    }

    /// `Selection.prototype.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset)`.
    pub fn set_base_and_extent(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        anchor_node: NodeId,
        anchor_offset: usize,
        focus_node: NodeId,
        focus_offset: usize,
    ) -> Result<(), DomRangeError> {
        self.collapse(tree, registry, Some(anchor_node), anchor_offset)?;
        self.extend(tree, registry, focus_node, focus_offset)
    }

    /// `Selection.prototype.selectAllChildren(node)`.
    pub fn select_all_children(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        node: NodeId,
    ) -> Result<(), DomRangeError> {
        let id = registry.create_range(node);
        let collapsed = if let Some(r) = registry.get_mut(id) {
            r.select_node_contents(tree, node)?;
            r.collapsed()
        } else {
            true
        };
        self.range_ids = vec![id];
        self.active_index = 0;
        self.direction = if collapsed {
            SelectionDirection::None
        } else {
            SelectionDirection::Forward
        };
        Ok(())
    }

    /// `Selection.prototype.containsNode(node, allowPartialContainment)`.
    pub fn contains_node(
        &self,
        tree: &DomTree,
        registry: &RangeRegistry,
        node: NodeId,
        allow_partial: bool,
    ) -> Result<bool, DomRangeError> {
        for &id in &self.range_ids {
            if let Some(r) = registry.get(id) {
                let matched = if allow_partial {
                    r.intersects_node(tree, node)?
                } else {
                    r.contains_node_completely(tree, node)
                };
                if matched {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// `Selection.prototype.deleteFromDocument()`.
    pub fn delete_from_document(
        &mut self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
    ) -> Result<(), DomRangeError> {
        let ids = self.range_ids.clone();
        for id in ids.into_iter().rev() {
            registry.delete_range_contents(tree, id)?;
        }
        self.direction = SelectionDirection::None;
        Ok(())
    }

    /// Concatenates text across all selected ranges in document order.
    pub fn to_string(&self, tree: &DomTree, registry: &RangeRegistry) -> String {
        let mut out = String::new();
        for &id in &self.range_ids {
            if let Some(r) = registry.get(id) {
                out.push_str(&r.to_string(tree));
            }
        }
        out
    }

    /// `Selection.prototype.modify(alter, direction, granularity)` using `BidiCaretNavigator`.
    pub fn modify(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        scope_root: NodeId,
        alter: CaretAlter,
        direction: CaretDirection,
        granularity: CaretMoveGranularity,
    ) -> Result<(), DomRangeError> {
        let Some(focus_node) = self.focus_node(registry) else {
            return Ok(());
        };
        let focus_offset = self.focus_offset(registry);
        let cur_caret = CaretPosition::new(focus_node, focus_offset);
        let next_caret = self
            .navigator
            .move_caret(tree, scope_root, cur_caret, direction, granularity);

        match alter {
            CaretAlter::Move => {
                self.collapse(tree, registry, Some(next_caret.node), next_caret.offset)
            }
            CaretAlter::Extend => self.extend(tree, registry, next_caret.node, next_caret.offset),
        }
    }

    /// Moves or extends the caret to the start of `scope_root`.
    pub fn move_to_document_start(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        scope_root: NodeId,
        alter: CaretAlter,
    ) -> Result<(), DomRangeError> {
        let first_text = collect_text_nodes(tree, scope_root).into_iter().next();
        let (target, off) = match first_text {
            Some(t) => (t, 0),
            None => (scope_root, 0),
        };
        match alter {
            CaretAlter::Move => self.collapse(tree, registry, Some(target), off),
            CaretAlter::Extend => self.extend(tree, registry, target, off),
        }
    }

    /// Moves or extends the caret to the end of `scope_root`.
    pub fn move_to_document_end(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        scope_root: NodeId,
        alter: CaretAlter,
    ) -> Result<(), DomRangeError> {
        let last_text = collect_text_nodes(tree, scope_root).into_iter().last();
        let (target, off) = match last_text {
            Some(t) => (t, dom_node_length(tree, t)?),
            None => (scope_root, dom_node_length(tree, scope_root)?),
        };
        match alter {
            CaretAlter::Move => self.collapse(tree, registry, Some(target), off),
            CaretAlter::Extend => self.extend(tree, registry, target, off),
        }
    }

    /// Captures the current selection ranges for transactional undo/redo.
    pub fn snapshot(&self, registry: &RangeRegistry) -> SelectionSnapshot {
        let mut ranges = Vec::with_capacity(self.range_ids.len());
        for &id in &self.range_ids {
            if let Some(r) = registry.get(id) {
                ranges.push((r.start(), r.end()));
            }
        }
        SelectionSnapshot {
            ranges,
            direction: self.direction,
            active_index: self.active_index,
        }
    }

    /// Restores the selection from a `SelectionSnapshot`.
    pub fn restore(
        &mut self,
        tree: &DomTree,
        registry: &mut RangeRegistry,
        snap: &SelectionSnapshot,
    ) -> Result<(), DomRangeError> {
        self.range_ids.clear();
        for &(start, end) in &snap.ranges {
            if start.validate(tree).is_ok() && end.validate(tree).is_ok() {
                let id = registry.create_range_from_points(tree, start, end)?;
                self.range_ids.push(id);
            }
        }
        if self.range_ids.is_empty() {
            self.active_index = 0;
            self.direction = SelectionDirection::None;
        } else {
            self.active_index = snap.active_index.min(self.range_ids.len() - 1);
            self.direction = snap.direction;
        }
        Ok(())
    }
}

// ============================================================================
// 4. HTML5 & XML Serializer, Fragment Parser, & XSS Sanitizer
// ============================================================================

/// Configuration options for `DomSerializer` (WHATWG HTML §13.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializeOptions {
    /// Minimize standard HTML boolean attributes (e.g., `disabled=""` -> `disabled`).
    pub minimize_boolean_attributes: bool,
    /// Include `<!DOCTYPE html>` when serializing a `Document` node.
    pub include_doctype: bool,
    /// Format output with indentation and newlines outside whitespace-sensitive tags.
    pub pretty_print: bool,
    /// Number of spaces per indentation level when `pretty_print` is `true`.
    pub indent_width: usize,
    /// Emit `<br>` instead of `<br />` for void elements (WHATWG HTML5 standard).
    pub xml_close_void_elements: bool,
    /// Escape `\u{00A0}` as `&nbsp;` per WHATWG HTML §13.3.
    pub escape_nbsp: bool,
    /// Escape `</script` inside rawtext `<script>` elements to prevent premature closing.
    pub guard_rawtext_close: bool,
}

impl Default for SerializeOptions {
    fn default() -> Self {
        Self {
            minimize_boolean_attributes: true,
            include_doctype: true,
            pretty_print: false,
            indent_width: 2,
            xml_close_void_elements: false,
            escape_nbsp: true,
            guard_rawtext_close: true,
        }
    }
}

/// WHATWG HTML §13.3 serializer for `innerHTML`, `outerHTML`, and full documents.
#[derive(Debug, Clone, Default)]
pub struct DomSerializer;

impl DomSerializer {
    /// Serializes the children of `node` (`element.innerHTML`).
    pub fn serialize_inner_html(
        tree: &DomTree,
        node: NodeId,
        opts: &SerializeOptions,
    ) -> Result<String, ParserError> {
        if tree.get_node(node).is_none() {
            return Err(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)));
        }
        let mut out = String::new();
        let parent_tag = tree.tag_name(node).map(str::to_ascii_lowercase);
        let children = tree.children(node);
        for (idx, child) in children.into_iter().enumerate() {
            // WHATWG HTML §13.3: if first child of <pre>, <textarea>, or <listing> is a Text node
            // beginning with '\n', serialize an extra leading '\n'.
            if idx == 0
                && parent_tag
                    .as_deref()
                    .is_some_and(is_preformatted_tag)
                && let Some(NodeData::Text(s)) = tree.get_node(child).map(|n| &n.data)
                && s.starts_with('\n')
            {
                out.push('\n');
            }
            Self::serialize_node_into(
                tree,
                child,
                opts,
                parent_tag.as_deref(),
                0,
                &mut out,
            )?;
        }
        Ok(out)
    }

    /// Serializes `node` including its own start/end tags (`element.outerHTML`).
    pub fn serialize_outer_html(
        tree: &DomTree,
        node: NodeId,
        opts: &SerializeOptions,
    ) -> Result<String, ParserError> {
        if tree.get_node(node).is_none() {
            return Err(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)));
        }
        let mut out = String::new();
        Self::serialize_node_into(tree, node, opts, None, 0, &mut out)?;
        Ok(out)
    }

    /// Serializes a full `DomTree` starting at `tree.root_id()`.
    pub fn serialize_document(
        tree: &DomTree,
        opts: &SerializeOptions,
    ) -> Result<String, ParserError> {
        let mut out = String::new();
        if opts.include_doctype {
            out.push_str("<!DOCTYPE html>");
            if opts.pretty_print {
                out.push('\n');
            }
        }
        for child in tree.children(tree.root_id()) {
            Self::serialize_node_into(tree, child, opts, None, 0, &mut out)?;
        }
        Ok(out)
    }

    /// Serializes a slice of top-level nodes into an HTML fragment string.
    pub fn serialize_nodes(
        tree: &DomTree,
        nodes: &[NodeId],
        opts: &SerializeOptions,
    ) -> Result<String, ParserError> {
        let mut out = String::new();
        for &n in nodes {
            Self::serialize_node_into(tree, n, opts, None, 0, &mut out)?;
        }
        Ok(out)
    }

    fn serialize_node_into(
        tree: &DomTree,
        node: NodeId,
        opts: &SerializeOptions,
        parent_tag: Option<&str>,
        depth: usize,
        out: &mut String,
    ) -> Result<(), ParserError> {
        let n = tree
            .get_node(node)
            .ok_or(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)))?;

        match &n.data {
            NodeData::Document => {
                for child in tree.children(node) {
                    Self::serialize_node_into(tree, child, opts, None, depth, out)?;
                }
            }
            NodeData::Text(text) => {
                if parent_tag.is_some_and(is_rawtext_html_tag) {
                    if opts.guard_rawtext_close {
                        if let Some(pt) = parent_tag {
                            let needle = format!("</{pt}");
                            if let Some(pos) = find_ascii_case_insensitive(text, &needle) {
                                out.push_str(&text[..pos]);
                                out.push_str("<\\/");
                                out.push_str(&text[pos + 2..]);
                            } else {
                                out.push_str(text);
                            }
                        } else {
                            out.push_str(text);
                        }
                    } else {
                        out.push_str(text);
                    }
                } else {
                    escape_html_text_into(text, opts.escape_nbsp, out);
                }
            }
            NodeData::Comment(comment) => {
                if opts.pretty_print && depth > 0 {
                    push_indent(out, depth, opts.indent_width);
                }
                out.push_str("<!--");
                out.push_str(comment);
                out.push_str("-->");
                if opts.pretty_print {
                    out.push('\n');
                }
            }
            NodeData::Element(el) => {
                if el.tag_name.eq_ignore_ascii_case("document-fragment") {
                    for child in tree.children(node) {
                        Self::serialize_node_into(tree, child, opts, parent_tag, depth, out)?;
                    }
                    return Ok(());
                }

                let tag = canonical_html_tag_name(el);
                let is_void = el.namespace == Namespace::Html && is_void_html_tag(&tag);
                let is_pre = is_preformatted_tag(&tag) || is_rawtext_html_tag(&tag);

                if opts.pretty_print && is_block_tag(&tag) && !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                if opts.pretty_print && is_block_tag(&tag) && depth > 0 {
                    push_indent(out, depth, opts.indent_width);
                }

                out.push('<');
                out.push_str(&tag);

                for (name, val) in &el.attributes {
                    let attr_name = canonical_attr_name(name, el.namespace);
                    out.push(' ');
                    out.push_str(&attr_name);
                    let can_minimize = opts.minimize_boolean_attributes
                        && el.namespace == Namespace::Html
                        && is_boolean_html_attr(&attr_name)
                        && (val.is_empty() || val.eq_ignore_ascii_case(&attr_name));
                    if !can_minimize {
                        out.push_str("=\"");
                        escape_html_attr_into(val, opts.escape_nbsp, out);
                        out.push('"');
                    }
                }

                if is_void {
                    if opts.xml_close_void_elements {
                        out.push_str(" />");
                    } else {
                        out.push('>');
                    }
                    if opts.pretty_print && is_block_tag(&tag) {
                        out.push('\n');
                    }
                    return Ok(());
                }

                // Foreign elements in SVG/MathML with no children serialize with explicit close tag
                // in HTML5 (except inside XMLSerializer).
                out.push('>');

                let children = tree.children(node);
                let has_block_child = children.iter().any(|&cid| {
                    tree.tag_name(cid).is_some_and(is_block_tag)
                });
                if opts.pretty_print && !is_pre && has_block_child {
                    out.push('\n');
                }

                for (idx, child) in children.into_iter().enumerate() {
                    if idx == 0
                        && is_preformatted_tag(&tag)
                        && let Some(NodeData::Text(s)) = tree.get_node(child).map(|n| &n.data)
                        && s.starts_with('\n')
                    {
                        out.push('\n');
                    }
                    Self::serialize_node_into(tree, child, opts, Some(&tag), depth + 1, out)?;
                }

                if opts.pretty_print && !is_pre && has_block_child {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    push_indent(out, depth, opts.indent_width);
                }

                out.push_str("</");
                out.push_str(&tag);
                out.push('>');

                if opts.pretty_print && is_block_tag(&tag) {
                    out.push('\n');
                }
            }
        }
        Ok(())
    }
}

fn push_indent(out: &mut String, depth: usize, width: usize) {
    for _ in 0..(depth * width) {
        out.push(' ');
    }
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let h_bytes = haystack.as_bytes();
    let n_bytes = needle.as_bytes();
    for i in 0..=(h_bytes.len() - n_bytes.len()) {
        if h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes) {
            return Some(i);
        }
    }
    None
}

fn canonical_html_tag_name(el: &ElementData) -> String {
    if el.namespace == Namespace::Svg {
        canonical_svg_tag_name(&el.tag_name).to_string()
    } else {
        el.tag_name.to_ascii_lowercase()
    }
}

fn canonical_attr_name(name: &str, ns: Namespace) -> String {
    if ns == Namespace::Svg {
        canonical_svg_attr_name(name).to_string()
    } else {
        name.to_ascii_lowercase()
    }
}

fn escape_html_text_into(s: &str, escape_nbsp: bool, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{00A0}' if escape_nbsp => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
}

fn escape_html_attr_into(s: &str, escape_nbsp: bool, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{00A0}' if escape_nbsp => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
}

// --- XMLSerializer with Namespace Prefix Synthesis ---

/// Namespace URIs used by `XmlSerializer` and `DomParser`.
pub const NS_URI_HTML: &str = "http://www.w3.org/1999/xhtml";
pub const NS_URI_SVG: &str = "http://www.w3.org/2000/svg";
pub const NS_URI_MATHML: &str = "http://www.w3.org/1998/Math/MathML";
pub const NS_URI_XLINK: &str = "http://www.w3.org/1999/xlink";
pub const NS_URI_XML: &str = "http://www.w3.org/XML/1998/namespace";
pub const NS_URI_XMLNS: &str = "http://www.w3.org/2000/xmlns/";

/// Options for well-formed XML serialization via `XmlSerializer`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XmlSerializeOptions {
    /// Prepend `<?xml version="1.0" encoding="UTF-8"?>` declaration.
    pub include_xml_declaration: bool,
    /// Reject comments containing `--` or trailing `-` instead of normalizing them.
    pub strict_comment_validation: bool,
}

#[derive(Debug, Clone)]
struct NamespaceScope {
    default_ns: Option<String>,
    prefix_to_uri: BTreeMap<String, String>,
    uri_to_prefix: BTreeMap<String, String>,
}

impl NamespaceScope {
    fn root() -> Self {
        let mut prefix_to_uri = BTreeMap::new();
        let mut uri_to_prefix = BTreeMap::new();
        prefix_to_uri.insert("xml".into(), NS_URI_XML.into());
        uri_to_prefix.insert(NS_URI_XML.into(), "xml".into());
        Self {
            default_ns: None,
            prefix_to_uri,
            uri_to_prefix,
        }
    }

    fn bind(&mut self, prefix: Option<&str>, uri: &str) {
        if let Some(pfx) = prefix {
            self.prefix_to_uri.insert(pfx.to_string(), uri.to_string());
            self.uri_to_prefix
                .entry(uri.to_string())
                .or_insert_with(|| pfx.to_string());
        } else {
            self.default_ns = if uri.is_empty() {
                None
            } else {
                Some(uri.to_string())
            };
        }
    }
}

/// W3C `XMLSerializer` producing well-formed XML 1.0 with automatic `xmlns` and
/// `ns1`/`ns2` prefix synthesis when namespaces diverge or conflict.
#[derive(Debug, Clone, Default)]
pub struct XmlSerializer;

impl XmlSerializer {
    /// Serializes `node` and its subtree as well-formed XML (`XMLSerializer.serializeToString`).
    pub fn serialize_to_string(
        tree: &DomTree,
        node: NodeId,
        opts: &XmlSerializeOptions,
    ) -> Result<String, ParserError> {
        if tree.get_node(node).is_none() {
            return Err(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)));
        }
        let mut out = String::new();
        if opts.include_xml_declaration {
            out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
        }
        let mut scope = NamespaceScope::root();
        let mut synth_counter = 1usize;
        Self::serialize_node_xml(tree, node, opts, &mut scope, &mut synth_counter, &mut out)?;
        Ok(out)
    }

    fn serialize_node_xml(
        tree: &DomTree,
        node: NodeId,
        opts: &XmlSerializeOptions,
        parent_scope: &mut NamespaceScope,
        synth_counter: &mut usize,
        out: &mut String,
    ) -> Result<(), ParserError> {
        let n = tree
            .get_node(node)
            .ok_or(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)))?;

        match &n.data {
            NodeData::Document => {
                for child in tree.children(node) {
                    Self::serialize_node_xml(
                        tree,
                        child,
                        opts,
                        parent_scope,
                        synth_counter,
                        out,
                    )?;
                }
            }
            NodeData::Text(s) => {
                escape_xml_text_into(s, out);
            }
            NodeData::Comment(c) => {
                if opts.strict_comment_validation && (c.contains("--") || c.ends_with('-')) {
                    return Err(ParserError::WellFormednessError(
                        "XML comment cannot contain '--' or end with '-'".into(),
                    ));
                }
                let safe = sanitize_xml_comment(c);
                out.push_str("<!--");
                out.push_str(&safe);
                out.push_str("-->");
            }
            NodeData::Element(el) => {
                if el.tag_name.eq_ignore_ascii_case("document-fragment") {
                    for child in tree.children(node) {
                        Self::serialize_node_xml(
                            tree,
                            child,
                            opts,
                            parent_scope,
                            synth_counter,
                            out,
                        )?;
                    }
                    return Ok(());
                }

                let mut scope = parent_scope.clone();
                let target_uri = namespace_to_uri(el.namespace);

                // Collect explicit xmlns declarations already on the element.
                let mut explicit_xmlns_default: Option<String> = None;
                let mut explicit_xmlns_prefixes: Vec<(String, String)> = Vec::new();
                let mut regular_attrs: Vec<(String, String)> = Vec::new();

                for (k, v) in &el.attributes {
                    if k == "xmlns" {
                        explicit_xmlns_default = Some(v.clone());
                        scope.bind(None, v);
                    } else if let Some(pfx) = k.strip_prefix("xmlns:") {
                        explicit_xmlns_prefixes.push((pfx.to_string(), v.clone()));
                        scope.bind(Some(pfx), v);
                    } else {
                        regular_attrs.push((k.clone(), v.clone()));
                    }
                }

                // Determine qualified tag name and synthesized xmlns attributes if needed.
                let local_name = canonical_html_tag_name(el);
                let (raw_prefix, local_only) = match local_name.split_once(':') {
                    Some((p, l)) => (Some(p.to_string()), l.to_string()),
                    None => (None, local_name),
                };

                let mut synthesized_xmlns: Vec<(String, String)> = Vec::new();
                let qualified_name = match raw_prefix {
                    Some(pfx) => {
                        let bound = scope.prefix_to_uri.get(&pfx).map(String::as_str);
                        if bound != Some(target_uri) {
                            // If explicit prefix collides or is unbound, bind or synthesize.
                            if bound.is_none() {
                                scope.bind(Some(&pfx), target_uri);
                                synthesized_xmlns
                                    .push((format!("xmlns:{pfx}"), target_uri.to_string()));
                                format!("{pfx}:{local_only}")
                            } else {
                                let synth = next_unused_prefix(&scope, synth_counter);
                                scope.bind(Some(&synth), target_uri);
                                synthesized_xmlns
                                    .push((format!("xmlns:{synth}"), target_uri.to_string()));
                                format!("{synth}:{local_only}")
                            }
                        } else {
                            format!("{pfx}:{local_only}")
                        }
                    }
                    None => {
                        if scope.default_ns.as_deref() == Some(target_uri) {
                            local_only
                        } else if explicit_xmlns_default.is_none()
                            && scope.default_ns.is_none()
                        {
                            scope.bind(None, target_uri);
                            synthesized_xmlns.push(("xmlns".into(), target_uri.to_string()));
                            local_only
                        } else if let Some(existing_pfx) =
                            scope.uri_to_prefix.get(target_uri).cloned()
                        {
                            format!("{existing_pfx}:{local_only}")
                        } else {
                            // Parent already has a different default xmlns (e.g., SVG inside HTML or HTML inside SVG):
                            // either redeclare default xmlns or synthesize `ns1` prefix when an attribute needs it.
                            if el.namespace == Namespace::Html
                                || el.namespace == Namespace::Svg
                                || el.namespace == Namespace::MathMl
                            {
                                let synth = next_unused_prefix(&scope, synth_counter);
                                scope.bind(Some(&synth), target_uri);
                                synthesized_xmlns
                                    .push((format!("xmlns:{synth}"), target_uri.to_string()));
                                format!("{synth}:{local_only}")
                            } else {
                                local_only
                            }
                        }
                    }
                };

                out.push('<');
                out.push_str(&qualified_name);

                // Emit explicit xmlns bindings first.
                if let Some(def_uri) = explicit_xmlns_default {
                    out.push_str(" xmlns=\"");
                    escape_xml_attr_into(&def_uri, out);
                    out.push('"');
                }
                for (pfx, uri) in explicit_xmlns_prefixes {
                    out.push_str(" xmlns:");
                    out.push_str(&pfx);
                    out.push_str("=\"");
                    escape_xml_attr_into(&uri, out);
                    out.push('"');
                }
                for (k, v) in synthesized_xmlns {
                    out.push(' ');
                    out.push_str(&k);
                    out.push_str("=\"");
                    escape_xml_attr_into(&v, out);
                    out.push('"');
                }

                // Emit regular attributes, synthesizing xlink prefix if needed.
                let mut seen_attrs = HashSet::new();
                for (attr_k, attr_v) in regular_attrs {
                    let final_k = if let Some(rest) = attr_k.strip_prefix("xlink:") {
                        if !scope.prefix_to_uri.contains_key("xlink") {
                            scope.bind(Some("xlink"), NS_URI_XLINK);
                            out.push_str(" xmlns:xlink=\"");
                            out.push_str(NS_URI_XLINK);
                            out.push('"');
                        }
                        format!("xlink:{rest}")
                    } else if let Some((pfx, rest)) = attr_k.split_once(':') {
                        if !scope.prefix_to_uri.contains_key(pfx) && pfx != "xml" {
                            let synth = next_unused_prefix(&scope, synth_counter);
                            let uri = format!("urn:nirvana-ns:{pfx}");
                            scope.bind(Some(&synth), &uri);
                            out.push_str(" xmlns:");
                            out.push_str(&synth);
                            out.push_str("=\"");
                            escape_xml_attr_into(&uri, out);
                            out.push('"');
                            format!("{synth}:{rest}")
                        } else {
                            attr_k
                        }
                    } else {
                        canonical_attr_name(&attr_k, el.namespace)
                    };

                    if !seen_attrs.insert(final_k.clone()) {
                        continue;
                    }
                    out.push(' ');
                    out.push_str(&final_k);
                    out.push_str("=\"");
                    escape_xml_attr_into(&attr_v, out);
                    out.push('"');
                }

                let children = tree.children(node);
                if children.is_empty() {
                    if el.namespace == Namespace::Html && is_void_html_tag(&qualified_name) {
                        out.push_str(" />");
                    } else {
                        out.push_str("/>");
                    }
                } else {
                    out.push('>');
                    for child in children {
                        Self::serialize_node_xml(
                            tree,
                            child,
                            opts,
                            &mut scope,
                            synth_counter,
                            out,
                        )?;
                    }
                    out.push_str("</");
                    out.push_str(&qualified_name);
                    out.push('>');
                }
            }
        }
        Ok(())
    }
}

fn next_unused_prefix(scope: &NamespaceScope, counter: &mut usize) -> String {
    loop {
        let candidate = format!("ns{}", *counter);
        *counter += 1;
        if !scope.prefix_to_uri.contains_key(&candidate) {
            return candidate;
        }
    }
}

fn namespace_to_uri(ns: Namespace) -> &'static str {
    match ns {
        Namespace::Html => NS_URI_HTML,
        Namespace::Svg => NS_URI_SVG,
        Namespace::MathMl => NS_URI_MATHML,
    }
}

fn escape_xml_text_into(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_xml_attr_into(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(ch),
        }
    }
}

fn sanitize_xml_comment(s: &str) -> String {
    let mut out = s.replace("--", "- -");
    if out.ends_with('-') {
        out.push(' ');
    }
    out
}

// --- HTML & XML DOMParser + Range.createContextualFragment ---

/// Supported MIME types for `DomParser::parse_from_string`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMimeType {
    TextHtml,
    ApplicationXhtmlXml,
    ImageSvgXml,
    ApplicationXml,
    TextXml,
}

impl ParseMimeType {
    /// Parses a MIME string (case-insensitive, stripping parameters like `; charset=utf-8`).
    pub fn from_mime(mime: &str) -> Result<Self, ParserError> {
        let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match base.as_str() {
            "text/html" => Ok(Self::TextHtml),
            "application/xhtml+xml" => Ok(Self::ApplicationXhtmlXml),
            "image/svg+xml" => Ok(Self::ImageSvgXml),
            "application/xml" => Ok(Self::ApplicationXml),
            "text/xml" => Ok(Self::TextXml),
            _ => Err(ParserError::UnsupportedMimeType(mime.to_string())),
        }
    }

    /// Returns `true` for XML-mode MIME types.
    #[inline]
    pub const fn is_xml(self) -> bool {
        !matches!(self, Self::TextHtml)
    }
}

/// HTML5 & XML `DOMParser` (`text/html`, `application/xhtml+xml`, `image/svg+xml`, `text/xml`).
#[derive(Debug, Clone, Default)]
pub struct DomParser;

impl DomParser {
    /// Parses `input` according to `mime`, returning a fresh `DomTree`.
    pub fn parse_from_string(input: &str, mime: ParseMimeType) -> Result<DomTree, ParserError> {
        let mut tree = DomTree::new();
        let root_id = tree.root_id();
        match mime {
            ParseMimeType::TextHtml => {
                parse_html_document_into(&mut tree, input)?;
            }
            ParseMimeType::ApplicationXhtmlXml => {
                parse_xml_into(&mut tree, root_id, input, Namespace::Html)?;
            }
            ParseMimeType::ImageSvgXml => {
                parse_xml_into(&mut tree, root_id, input, Namespace::Svg)?;
            }
            ParseMimeType::ApplicationXml | ParseMimeType::TextXml => {
                parse_xml_into(&mut tree, root_id, input, Namespace::Html)?;
            }
        }
        Ok(tree)
    }

    /// Parses an HTML or XML fragment into detached child nodes appended under a newly created
    /// `"document-fragment"` element in `tree`.
    pub fn parse_fragment_into(
        tree: &mut DomTree,
        markup: &str,
        context_ns: Namespace,
        context_tag: Option<&str>,
        mime: ParseMimeType,
    ) -> Result<NodeId, ParserError> {
        let frag = tree.create_element("document-fragment");
        if mime.is_xml() {
            parse_xml_into(tree, frag, markup, context_ns)?;
        } else {
            parse_html_fragment_into(tree, frag, markup, context_ns, context_tag)?;
        }
        Ok(frag)
    }
}

/// Implements `Range.prototype.createContextualFragment(fragment)` (W3C DOM Parsing §4.2).
#[derive(Debug, Clone, Default)]
pub struct RangeContextualFragment;

impl RangeContextualFragment {
    /// Parses `fragment_markup` in the context of `range.start_container()` and returns a
    /// detached `"document-fragment"` container `NodeId`.
    pub fn create_contextual_fragment(
        tree: &mut DomTree,
        range: &LiveDomRange,
        fragment_markup: &str,
    ) -> Result<NodeId, ParserError> {
        let start = range.start_container();
        if tree.get_node(start).is_none() {
            return Err(ParserError::Range(DomRangeError::Dom(DomError::NodeNotFound)));
        }
        // Walk up to nearest Element if start is Text/Comment/Document.
        let mut context_el = None;
        let mut cur = Some(start);
        while let Some(id) = cur {
            if tree.node_type(id) == Some(NodeType::Element) {
                context_el = Some(id);
                break;
            }
            cur = tree.parent(id);
        }

        let (ns, ctx_tag) = if let Some(el_id) = context_el {
            let ns = tree.namespace(el_id).unwrap_or(Namespace::Html);
            let tag = tree.tag_name(el_id).map(str::to_string);
            (ns, tag)
        } else {
            (Namespace::Html, Some("body".to_string()))
        };

        DomParser::parse_fragment_into(
            tree,
            fragment_markup,
            ns,
            ctx_tag.as_deref(),
            ParseMimeType::TextHtml,
        )
    }
}

// --- HTML Entity Decoder (WHATWG §13.2.5.73) ---

/// Decodes HTML named and numeric character references (`&amp;`, `&#38;`, `&#x26;`, etc.).
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &input[i + 1..];
        if let Some(semi_rel) = rest.find(';')
            && semi_rel > 0
            && semi_rel <= 32
        {
            let entity = &rest[..semi_rel];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push_str(&decoded);
                i += 1 + semi_rel + 1;
                continue;
            }
        }
        out.push('&');
        i += 1;
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(hex_str) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        if !hex_str.is_empty() && hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            let cp = u32::from_str_radix(hex_str, 16).ok()?;
            return Some(decode_numeric_codepoint(cp).to_string());
        }
        return None;
    }
    if let Some(dec_str) = entity.strip_prefix('#') {
        if !dec_str.is_empty() && dec_str.bytes().all(|b| b.is_ascii_digit()) {
            let cp = dec_str.parse::<u32>().ok()?;
            return Some(decode_numeric_codepoint(cp).to_string());
        }
        return None;
    }
    named_html_entity(entity).map(str::to_string)
}

fn decode_numeric_codepoint(cp: u32) -> char {
    match cp {
        0x00 => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0xD800..=0xDFFF | 0x110000.. => '\u{FFFD}',
        _ => char::from_u32(cp).unwrap_or('\u{FFFD}'),
    }
}

fn named_html_entity(name: &str) -> Option<&'static str> {
    match name {
        "amp" | "AMP" => Some("&"),
        "lt" | "LT" => Some("<"),
        "gt" | "GT" => Some(">"),
        "quot" | "QUOT" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some("\u{00A0}"),
        "ensp" => Some("\u{2002}"),
        "emsp" => Some("\u{2003}"),
        "thinsp" => Some("\u{2009}"),
        "zwnj" => Some("\u{200C}"),
        "zwj" => Some("\u{200D}"),
        "lrm" => Some("\u{200E}"),
        "rlm" => Some("\u{200F}"),
        "ndash" => Some("\u{2013}"),
        "mdash" => Some("\u{2014}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "ldquo" => Some("\u{201C}"),
        "rdquo" => Some("\u{201D}"),
        "bull" => Some("\u{2022}"),
        "hellip" => Some("\u{2026}"),
        "copy" | "COPY" => Some("\u{00A9}"),
        "reg" | "REG" => Some("\u{00AE}"),
        "trade" => Some("\u{2122}"),
        "times" => Some("\u{00D7}"),
        "divide" => Some("\u{00F7}"),
        "plusmn" => Some("\u{00B1}"),
        "deg" => Some("\u{00B0}"),
        "laquo" => Some("\u{00AB}"),
        "raquo" => Some("\u{00BB}"),
        "euro" => Some("\u{20AC}"),
        "pound" => Some("\u{00A3}"),
        "yen" => Some("\u{00A5}"),
        "cent" => Some("\u{00A2}"),
        "sect" => Some("\u{00A7}"),
        "para" => Some("\u{00B6}"),
        "middot" => Some("\u{00B7}"),
        "frac12" => Some("\u{00BD}"),
        "frac14" => Some("\u{00BC}"),
        "frac34" => Some("\u{00BE}"),
        "larr" => Some("\u{2190}"),
        "uarr" => Some("\u{2191}"),
        "rarr" => Some("\u{2192}"),
        "darr" => Some("\u{2193}"),
        "harr" => Some("\u{2194}"),
        "le" => Some("<="),
        "ge" => Some(">="),
        "ne" => Some("\u{2260}"),
        "infin" => Some("\u{221E}"),
        _ => None,
    }
}

// --- HTML Tokenizer & Tree Builder ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum HtmlToken {
    Doctype,
    StartTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Comment(String),
    Text(String),
}

fn tokenize_html(input: &str) -> Vec<HtmlToken> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next_lt = input[i..].find('<').map_or(bytes.len(), |p| i + p);
            let raw = &input[i..next_lt];
            if !raw.is_empty() {
                tokens.push(HtmlToken::Text(decode_html_entities(raw)));
            }
            i = next_lt;
            continue;
        }

        // Comment: <!-- ... -->
        if input[i..].starts_with("<!--") {
            let after = i + 4;
            if let Some(end_rel) = input[after..].find("-->") {
                tokens.push(HtmlToken::Comment(input[after..after + end_rel].to_string()));
                i = after + end_rel + 3;
            } else {
                tokens.push(HtmlToken::Comment(input[after..].to_string()));
                i = bytes.len();
            }
            continue;
        }

        // DOCTYPE
        if input[i..].len() >= 9 && input[i..i + 9].eq_ignore_ascii_case("<!doctype") {
            let end = input[i..].find('>').map_or(bytes.len(), |p| i + p + 1);
            tokens.push(HtmlToken::Doctype);
            i = end;
            continue;
        }

        // End tag </name>
        if input[i..].starts_with("</") {
            let after = i + 2;
            if let Some(gt_rel) = input[after..].find('>') {
                let raw_name = input[after..after + gt_rel].trim();
                let name = raw_name
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !name.is_empty() {
                    tokens.push(HtmlToken::EndTag { name });
                }
                i = after + gt_rel + 1;
                continue;
            }
        }

        // Start tag <name ...>
        if i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
            && let Some((tag_tok, next_pos)) = parse_html_start_tag(input, i + 1)
        {
                let rawtext_tag = match &tag_tok {
                    HtmlToken::StartTag {
                        name,
                        self_closing: false,
                        ..
                    } if is_rawtext_html_tag(name) || name == "textarea" || name == "title" => {
                        Some(name.clone())
                    }
                    _ => None,
                };
                tokens.push(tag_tok);
                i = next_pos;

                // Switch immediately to rawtext/RCDATA scanning until </tag>.
                if let Some(rt) = rawtext_tag {
                    let close_needle = format!("</{rt}");
                    if let Some(close_rel) = find_ascii_case_insensitive(&input[i..], &close_needle)
                    {
                        let raw_content = &input[i..i + close_rel];
                        let text = if rt == "textarea" || rt == "title" {
                            decode_html_entities(raw_content)
                        } else {
                            raw_content.to_string()
                        };
                        if !text.is_empty() {
                            tokens.push(HtmlToken::Text(text));
                        }
                        let after_close_name = i + close_rel + close_needle.len();
                        let gt_end = input[after_close_name..]
                            .find('>')
                            .map_or(bytes.len(), |p| after_close_name + p + 1);
                        tokens.push(HtmlToken::EndTag { name: rt });
                        i = gt_end;
                    } else {
                        let raw_content = &input[i..];
                        if !raw_content.is_empty() {
                            tokens.push(HtmlToken::Text(raw_content.to_string()));
                        }
                        i = bytes.len();
                    }
                }
                continue;
            }

        // Stray '<' treated as literal text.
        tokens.push(HtmlToken::Text("<".to_string()));
        i += 1;
    }

    tokens
}

fn parse_html_start_tag(input: &str, start_after_lt: usize) -> Option<(HtmlToken, usize)> {
    let bytes = input.as_bytes();
    let mut i = start_after_lt;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }
    let name = input[start_after_lt..i].to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }

    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut self_closing = false;

    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Some((
                HtmlToken::StartTag {
                    name,
                    attrs,
                    self_closing,
                },
                i,
            ));
        }
        if bytes[i] == b'>' {
            i += 1;
            break;
        }
        if bytes[i] == b'/' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                self_closing = true;
                i += 2;
                break;
            }
            i += 1;
            continue;
        }

        // Attribute name.
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let attr_name = input[attr_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let attr_val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let raw_v = &input[v_start..i];
                if i < bytes.len() && bytes[i] == quote {
                    i += 1;
                }
                decode_html_entities(raw_v)
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                decode_html_entities(&input[v_start..i])
            }
        } else {
            String::new()
        };

        if !attr_name.is_empty() && !attrs.iter().any(|(k, _)| k == &attr_name) {
            attrs.push((attr_name, attr_val));
        }
    }

    Some((
        HtmlToken::StartTag {
            name,
            attrs,
            self_closing,
        },
        i,
    ))
}

fn parse_html_document_into(tree: &mut DomTree, input: &str) -> Result<(), ParserError> {
    let tokens = tokenize_html(input);
    let has_html_root = tokens.iter().any(|t| {
        matches!(t, HtmlToken::StartTag { name, .. } if name == "html")
    });
    if has_html_root {
        build_html_tree_from_tokens(tree, tree.root_id(), &tokens, Namespace::Html, None)
    } else {
        let html = tree.create_element("html");
        let head = tree.create_element("head");
        let body = tree.create_element("body");
        tree.append_child(tree.root_id(), html)?;
        tree.append_child(html, head)?;
        tree.append_child(html, body)?;
        build_html_tree_from_tokens(tree, body, &tokens, Namespace::Html, Some("body"))
    }
}

fn parse_html_fragment_into(
    tree: &mut DomTree,
    container: NodeId,
    input: &str,
    context_ns: Namespace,
    context_tag: Option<&str>,
) -> Result<(), ParserError> {
    let tokens = tokenize_html(input);
    build_html_tree_from_tokens(tree, container, &tokens, context_ns, context_tag)
}

fn build_html_tree_from_tokens(
    tree: &mut DomTree,
    root_container: NodeId,
    tokens: &[HtmlToken],
    base_ns: Namespace,
    _context_tag: Option<&str>,
) -> Result<(), ParserError> {
    let mut stack: Vec<(NodeId, String, Namespace)> =
        vec![(root_container, String::new(), base_ns)];

    for tok in tokens {
        match tok {
            HtmlToken::Doctype => {}
            HtmlToken::Text(txt) => {
                let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), base_ns));
                // Strip single leading '\n' immediately after <pre>/<textarea>/<listing> per HTML5 §13.2.6.4.
                let adjusted = if let Some((_, parent_tag, _)) = stack.last() {
                    if is_preformatted_tag(parent_tag)
                        && tree.children(parent).is_empty()
                        && txt.starts_with('\n')
                    {
                        &txt[1..]
                    } else {
                        txt.as_str()
                    }
                } else {
                    txt.as_str()
                };
                if adjusted.is_empty() {
                    continue;
                }
                // Merge into trailing Text sibling if present.
                if let Some(last_child) = tree.get_node(parent).and_then(|n| n.last_child)
                    && let Some(NodeData::Text(existing)) =
                        tree.get_node_mut(last_child).map(|n| &mut n.data)
                {
                    existing.push_str(adjusted);
                    continue;
                }
                let tid = tree.create_text(adjusted);
                tree.append_child(parent, tid)?;
            }
            HtmlToken::Comment(c) => {
                let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), base_ns));
                let cid = tree.create_comment(c);
                tree.append_child(parent, cid)?;
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                // Implicit HTML5 closing of <p>, <li>, <dt>/<dd>, <td>/<th>/<tr>.
                maybe_close_implicit_open_elements(&mut stack, name);

                let current_ns = stack.last().map_or(base_ns, |&(_, _, ns)| ns);
                let elem_ns = if name == "svg" {
                    Namespace::Svg
                } else if name == "math" {
                    Namespace::MathMl
                } else if current_ns == Namespace::Svg && is_svg_html_integration_point(stack.last()) {
                    Namespace::Html
                } else {
                    current_ns
                };

                let canonical_tag = if elem_ns == Namespace::Svg {
                    canonical_svg_tag_name(name).to_string()
                } else {
                    name.clone()
                };
                let el = tree.create_element_ns(&canonical_tag, elem_ns);
                for (k, v) in attrs {
                    let attr_k = if elem_ns == Namespace::Svg {
                        canonical_svg_attr_name(k)
                    } else {
                        k.as_str()
                    };
                    tree.set_attribute(el, attr_k, v)?;
                }

                let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), base_ns));
                tree.append_child(parent, el)?;

                let is_void = elem_ns == Namespace::Html && is_void_html_tag(name);
                if !is_void && !(*self_closing && elem_ns != Namespace::Html) {
                    stack.push((el, canonical_tag, elem_ns));
                }
            }
            HtmlToken::EndTag { name } => {
                // Walk up stack to matching tag (staying above root_container at index 0).
                if let Some(pos) = stack[1..]
                    .iter()
                    .rposition(|(_, tag, _)| tag.eq_ignore_ascii_case(name))
                {
                    stack.truncate(pos + 1);
                }
            }
        }
    }
    Ok(())
}

fn is_svg_html_integration_point(top: Option<&(NodeId, String, Namespace)>) -> bool {
    matches!(
        top,
        Some((_, tag, Namespace::Svg))
            if tag.eq_ignore_ascii_case("foreignObject")
                || tag.eq_ignore_ascii_case("desc")
                || tag.eq_ignore_ascii_case("title")
    )
}

fn maybe_close_implicit_open_elements(
    stack: &mut Vec<(NodeId, String, Namespace)>,
    incoming: &str,
) {
    if stack.len() <= 1 {
        return;
    }
    let top_tag = stack.last().map(|(_, t, _)| t.as_str()).unwrap_or("");
    let should_close_p = top_tag == "p"
        && matches!(
            incoming,
            "address"
                | "article"
                | "aside"
                | "blockquote"
                | "div"
                | "dl"
                | "fieldset"
                | "figcaption"
                | "figure"
                | "footer"
                | "form"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "header"
                | "hr"
                | "main"
                | "nav"
                | "ol"
                | "p"
                | "pre"
                | "section"
                | "table"
                | "ul"
        );
    if should_close_p {
        stack.pop();
        return;
    }
    if top_tag == "li" && incoming == "li" {
        stack.pop();
        return;
    }
    if (top_tag == "dt" || top_tag == "dd") && (incoming == "dt" || incoming == "dd") {
        stack.pop();
        return;
    }
    if (top_tag == "td" || top_tag == "th")
        && (incoming == "td" || incoming == "th" || incoming == "tr")
    {
        stack.pop();
    }
}

fn canonical_svg_tag_name(lower: &str) -> &str {
    match lower {
        "foreignobject" => "foreignObject",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "clippath" => "clipPath",
        "textpath" => "textPath",
        "fegaussianblur" => "feGaussianBlur",
        "fecolormatrix" => "feColorMatrix",
        "feoffset" => "feOffset",
        "feblend" => "feBlend",
        "fecomposite" => "feComposite",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "glyphref" => "glyphRef",
        "altglyph" => "altGlyph",
        "animatecolor" => "animateColor",
        "animatemotion" => "animateMotion",
        "animatetransform" => "animateTransform",
        _ => lower,
    }
}

fn canonical_svg_attr_name(lower: &str) -> &str {
    match lower {
        "viewbox" => "viewBox",
        "preserveaspectratio" => "preserveAspectRatio",
        "gradientunits" => "gradientUnits",
        "gradienttransform" => "gradientTransform",
        "patternunits" => "patternUnits",
        "patterntransform" => "patternTransform",
        "clippathunits" => "clipPathUnits",
        "markerwidth" => "markerWidth",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "refx" => "refX",
        "refy" => "refY",
        "spreadmethod" => "spreadMethod",
        "stddeviation" => "stdDeviation",
        "basefrequency" => "baseFrequency",
        "pathlength" => "pathLength",
        _ => lower,
    }
}

// --- Strict XML Parser (for application/xhtml+xml, image/svg+xml, text/xml) ---

fn parse_xml_into(
    tree: &mut DomTree,
    root_container: NodeId,
    input: &str,
    default_ns: Namespace,
) -> Result<(), ParserError> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<(NodeId, String, Namespace)> =
        vec![(root_container, String::new(), default_ns)];

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next_lt = input[i..].find('<').map_or(bytes.len(), |p| i + p);
            let raw = &input[i..next_lt];
            if !raw.is_empty() {
                let text = decode_xml_entities(raw)?;
                let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), default_ns));
                // In XML Document root, only whitespace is allowed outside root element.
                if tree.node_type(parent) == Some(NodeType::Document) {
                    if !text.trim().is_empty() {
                        return Err(ParserError::WellFormednessError(
                            "non-whitespace text outside XML root element".into(),
                        ));
                    }
                } else {
                    let tid = tree.create_text(&text);
                    tree.append_child(parent, tid)?;
                }
            }
            i = next_lt;
            continue;
        }

        // Processing instruction <?...?>
        if input[i..].starts_with("<?") {
            let Some(end_rel) = input[i + 2..].find("?>") else {
                return Err(ParserError::WellFormednessError(
                    "unterminated XML processing instruction".into(),
                ));
            };
            i = i + 2 + end_rel + 2;
            continue;
        }

        // Comment <!-- ... -->
        if input[i..].starts_with("<!--") {
            let after = i + 4;
            let Some(end_rel) = input[after..].find("-->") else {
                return Err(ParserError::WellFormednessError(
                    "unterminated XML comment".into(),
                ));
            };
            let body = &input[after..after + end_rel];
            if body.contains("--") || body.ends_with('-') {
                return Err(ParserError::WellFormednessError(
                    "XML comment contains '--' or ends with '-'".into(),
                ));
            }
            let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), default_ns));
            let cid = tree.create_comment(body);
            tree.append_child(parent, cid)?;
            i = after + end_rel + 3;
            continue;
        }

        // CDATA <![CDATA[ ... ]]>
        if input[i..].starts_with("<![CDATA[") {
            let after = i + 9;
            let Some(end_rel) = input[after..].find("]]>") else {
                return Err(ParserError::WellFormednessError(
                    "unterminated CDATA section".into(),
                ));
            };
            let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), default_ns));
            if tree.node_type(parent) == Some(NodeType::Document) {
                return Err(ParserError::WellFormednessError(
                    "CDATA section outside XML root element".into(),
                ));
            }
            let tid = tree.create_text(&input[after..after + end_rel]);
            tree.append_child(parent, tid)?;
            i = after + end_rel + 3;
            continue;
        }

        // DOCTYPE
        if input[i..].starts_with("<!DOCTYPE") {
            let Some(gt_rel) = input[i..].find('>') else {
                return Err(ParserError::WellFormednessError(
                    "unterminated DOCTYPE".into(),
                ));
            };
            i += gt_rel + 1;
            continue;
        }

        // End tag </name>
        if input[i..].starts_with("</") {
            let after = i + 2;
            let Some(gt_rel) = input[after..].find('>') else {
                return Err(ParserError::WellFormednessError(
                    "unterminated XML end tag".into(),
                ));
            };
            let close_name = input[after..after + gt_rel].trim();
            if stack.len() <= 1 {
                return Err(ParserError::WellFormednessError(format!(
                    "unexpected XML end tag </{close_name}>"
                )));
            }
            let (_, open_name, _) = stack.pop().unwrap();
            if open_name != close_name {
                return Err(ParserError::WellFormednessError(format!(
                    "mismatched XML end tag </{close_name}> for <{open_name}>"
                )));
            }
            i = after + gt_rel + 1;
            continue;
        }

        // Start tag <name ...>
        let (tag_name, attrs, self_closing, next_pos) = parse_xml_start_tag(input, i + 1)?;
        let parent_ns = stack.last().map_or(default_ns, |&(_, _, ns)| ns);
        let elem_ns = determine_xml_namespace(&tag_name, &attrs, parent_ns);
        let el = tree.create_element_ns(&tag_name, elem_ns);
        for (k, v) in attrs {
            tree.set_attribute(el, &k, &v)?;
        }
        let &(parent, _, _) = stack.last().unwrap_or(&(root_container, String::new(), default_ns));
        tree.append_child(parent, el)?;
        if !self_closing {
            stack.push((el, tag_name, elem_ns));
        }
        i = next_pos;
    }

    if stack.len() > 1 {
        let unclosed: Vec<&str> = stack[1..].iter().map(|(_, t, _)| t.as_str()).collect();
        return Err(ParserError::WellFormednessError(format!(
            "unclosed XML elements: {}",
            unclosed.join(", ")
        )));
    }
    Ok(())
}

fn determine_xml_namespace(
    tag_name: &str,
    attrs: &[(String, String)],
    parent_ns: Namespace,
) -> Namespace {
    for (k, v) in attrs {
        if k == "xmlns" {
            return match v.as_str() {
                NS_URI_SVG => Namespace::Svg,
                NS_URI_MATHML => Namespace::MathMl,
                _ => Namespace::Html,
            };
        }
    }
    if tag_name == "svg" {
        Namespace::Svg
    } else if tag_name == "math" {
        Namespace::MathMl
    } else {
        parent_ns
    }
}

type XmlStartTagParsed = (String, Vec<(String, String)>, bool, usize);

fn parse_xml_start_tag(
    input: &str,
    start_after_lt: usize,
) -> Result<XmlStartTagParsed, ParserError> {
    let bytes = input.as_bytes();
    let mut i = start_after_lt;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }
    let tag_name = input[start_after_lt..i].to_string();
    if tag_name.is_empty() || !is_valid_xml_name(&tag_name) {
        return Err(ParserError::WellFormednessError(format!(
            "invalid XML element name '{tag_name}'"
        )));
    }

    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut seen_names = HashSet::new();
    let mut self_closing = false;

    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(ParserError::WellFormednessError(format!(
                "unterminated XML start tag <{tag_name}>"
            )));
        }
        if bytes[i] == b'>' {
            i += 1;
            break;
        }
        if input[i..].starts_with("/>") {
            self_closing = true;
            i += 2;
            break;
        }

        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let attr_name = input[attr_start..i].to_string();
        if attr_name.is_empty() || !is_valid_xml_name(&attr_name) {
            return Err(ParserError::WellFormednessError(format!(
                "invalid XML attribute name '{attr_name}'"
            )));
        }
        if !seen_names.insert(attr_name.clone()) {
            return Err(ParserError::WellFormednessError(format!(
                "duplicate XML attribute '{attr_name}' on <{tag_name}>"
            )));
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(ParserError::WellFormednessError(format!(
                "XML attribute '{attr_name}' missing '=' on <{tag_name}>"
            )));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            return Err(ParserError::WellFormednessError(format!(
                "XML attribute '{attr_name}' value must be quoted"
            )));
        }
        let quote = bytes[i];
        i += 1;
        let v_start = i;
        while i < bytes.len() && bytes[i] != quote {
            if bytes[i] == b'<' {
                return Err(ParserError::WellFormednessError(
                    "unescaped '<' inside XML attribute value".into(),
                ));
            }
            i += 1;
        }
        if i >= bytes.len() {
            return Err(ParserError::WellFormednessError(format!(
                "unterminated XML attribute '{attr_name}' value"
            )));
        }
        let val = decode_xml_entities(&input[v_start..i])?;
        i += 1;
        attrs.push((attr_name, val));
    }

    Ok((tag_name, attrs, self_closing, i))
}

fn is_valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let valid_start = first.is_alphabetic() || first == '_' || first == ':';
    if !valid_start {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '-' | '.'))
}

fn decode_xml_entities(input: &str) -> Result<String, ParserError> {
    if !input.contains('&') {
        return Ok(input.to_string());
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &input[i + 1..];
        let Some(semi) = rest.find(';') else {
            return Err(ParserError::WellFormednessError(
                "unterminated XML entity reference".into(),
            ));
        };
        let entity = &rest[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                if let Some(decoded) = decode_single_entity(entity) {
                    out.push_str(&decoded);
                } else {
                    return Err(ParserError::WellFormednessError(format!(
                        "unknown XML entity '&{entity};'"
                    )));
                }
            }
        }
        i += 1 + semi + 1;
    }
    Ok(out)
}

// --- XSS HtmlSanitizer for Rich Paste & DataTransfer ---

/// Configuration controlling allowlisted tags, attributes, URI schemes, and inline styles
/// during `HtmlSanitizer::sanitize`.
#[derive(Debug, Clone)]
pub struct SanitizerConfig {
    pub allowed_tags: BTreeSet<String>,
    pub drop_subtree_tags: BTreeSet<String>,
    pub allowed_attrs: BTreeSet<String>,
    pub url_attrs: BTreeSet<String>,
    pub allowed_uri_schemes: BTreeSet<String>,
    pub allow_safe_data_image_uris: bool,
    pub allowed_style_props: BTreeSet<String>,
    pub enforce_rel_noopener: bool,
}

impl Default for SanitizerConfig {
    fn default() -> Self {
        let allowed_tags = [
            "a", "abbr", "address", "article", "b", "blockquote", "br", "caption", "cite",
            "code", "col", "colgroup", "dd", "del", "div", "dl", "dt", "em", "figcaption",
            "figure", "font", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "ins",
            "kbd", "li", "mark", "ol", "p", "pre", "q", "s", "samp", "section", "small",
            "span", "strike", "strong", "sub", "sup", "table", "tbody", "td", "tfoot", "th",
            "thead", "tr", "tt", "u", "ul", "var", "wbr",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let drop_subtree_tags = [
            "script", "style", "iframe", "object", "embed", "applet", "frame", "frameset",
            "base", "meta", "link", "noscript", "template", "form", "input", "button",
            "select", "textarea", "svg", "math",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let allowed_attrs = [
            "href", "src", "alt", "title", "colspan", "rowspan", "dir", "lang", "align",
            "start", "type", "width", "height", "class", "style", "rel", "target", "cite",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let url_attrs = ["href", "src", "cite", "poster", "action", "formaction", "xlink:href"]
            .into_iter()
            .map(str::to_string)
            .collect();

        let allowed_uri_schemes = ["http", "https", "mailto", "tel"]
            .into_iter()
            .map(str::to_string)
            .collect();

        let allowed_style_props = [
            "color",
            "background-color",
            "font-weight",
            "font-style",
            "font-size",
            "font-family",
            "text-decoration",
            "text-align",
            "margin-left",
            "margin-right",
            "padding-left",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        Self {
            allowed_tags,
            drop_subtree_tags,
            allowed_attrs,
            url_attrs,
            allowed_uri_schemes,
            allow_safe_data_image_uris: true,
            allowed_style_props,
            enforce_rel_noopener: true,
        }
    }
}

/// Sanitizes untrusted HTML fragments and URLs against XSS vectors (`<script>`, `on*` handlers,
/// `javascript:`/`vbscript:`/`data:text/html` URIs, CSS `expression()`/`url()`).
#[derive(Debug, Clone, Default)]
pub struct HtmlSanitizer {
    pub config: SanitizerConfig,
}

impl HtmlSanitizer {
    /// Creates an `HtmlSanitizer` with the default allowlist policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an `HtmlSanitizer` with a custom `SanitizerConfig`.
    pub fn with_config(config: SanitizerConfig) -> Self {
        Self { config }
    }

    /// Validates and normalizes a URL for `createLink` or `<a href>` / `<img src>` attributes.
    /// Rejects `javascript:`, `vbscript:`, control-char obfuscation, and unsafe `data:` URIs.
    pub fn is_safe_url(&self, raw_url: &str) -> bool {
        let decoded = decode_html_entities(raw_url);
        let stripped: String = decoded
            .chars()
            .filter(|c| !c.is_control() && !c.is_whitespace())
            .collect();
        if stripped.is_empty() {
            return false;
        }
        // Relative URLs (#anchor, /path, ./path, ../path, ?query) are safe if they don't carry a scheme.
        if stripped.starts_with('#')
            || stripped.starts_with('/')
            || stripped.starts_with("./")
            || stripped.starts_with("../")
            || stripped.starts_with('?')
        {
            return !stripped.starts_with("//");
        }
        let lower = stripped.to_ascii_lowercase();
        if let Some(colon) = lower.find(':') {
            let before_colon = &lower[..colon];
            if before_colon.contains('/') || before_colon.contains('?') || before_colon.contains('#') {
                return true;
            }
            if before_colon == "data" {
                return self.config.allow_safe_data_image_uris
                    && (lower.starts_with("data:image/png;")
                        || lower.starts_with("data:image/jpeg;")
                        || lower.starts_with("data:image/gif;")
                        || lower.starts_with("data:image/webp;"));
            }
            return self.config.allowed_uri_schemes.contains(before_colon);
        }
        true
    }

    /// Filters CSS declarations in an inline `style="..."` attribute to safe formatting properties.
    pub fn sanitize_inline_style(&self, raw_style: &str) -> String {
        let mut kept = Vec::new();
        for decl in raw_style.split(';') {
            let Some((prop_raw, val_raw)) = decl.split_once(':') else {
                continue;
            };
            let prop = prop_raw.trim().to_ascii_lowercase();
            let val = val_raw.trim();
            if !self.config.allowed_style_props.contains(&prop) {
                continue;
            }
            let val_lower = val.to_ascii_lowercase();
            if val_lower.contains("expression(")
                || val_lower.contains("url(")
                || val_lower.contains("javascript:")
                || val_lower.contains("-moz-binding")
                || val_lower.contains("behavior:")
                || val_lower.contains("@import")
            {
                continue;
            }
            kept.push(format!("{prop}: {val}"));
        }
        kept.join("; ")
    }

    /// Parses `html` into a temporary sanitized `"document-fragment"` in `tree`.
    pub fn sanitize_to_fragment(
        &self,
        tree: &mut DomTree,
        html: &str,
    ) -> Result<NodeId, ParserError> {
        let raw_frag =
            DomParser::parse_fragment_into(tree, html, Namespace::Html, Some("body"), ParseMimeType::TextHtml)?;
        let out_frag = tree.create_element("document-fragment");
        self.sanitize_children_into(tree, raw_frag, out_frag)?;
        Ok(out_frag)
    }

    /// Sanitizes `html` and serializes the clean DOM fragment back to HTML string.
    pub fn sanitize_html(&self, html: &str) -> Result<String, ParserError> {
        let mut tree = DomTree::new();
        let frag = self.sanitize_to_fragment(&mut tree, html)?;
        DomSerializer::serialize_inner_html(&tree, frag, &SerializeOptions::default())
    }

    fn sanitize_children_into(
        &self,
        tree: &mut DomTree,
        src_parent: NodeId,
        dst_parent: NodeId,
    ) -> Result<(), ParserError> {
        for child in tree.children(src_parent) {
            let Some(node_data) = tree.get_node(child).map(|n| n.data.clone()) else {
                continue;
            };
            match node_data {
                NodeData::Text(s) => {
                    let tid = tree.create_text(&s);
                    tree.append_child(dst_parent, tid)?;
                }
                NodeData::Comment(_) | NodeData::Document => {}
                NodeData::Element(el) => {
                    let tag = el.tag_name.to_ascii_lowercase();
                    if self.config.drop_subtree_tags.contains(&tag) {
                        continue;
                    }
                    if !self.config.allowed_tags.contains(&tag) {
                        // Unwrap disallowed non-dangerous container (e.g., unknown custom tag)
                        // while preserving safe inner text/children.
                        self.sanitize_children_into(tree, child, dst_parent)?;
                        continue;
                    }

                    let clean_el = tree.create_element(&tag);
                    let mut has_href = false;
                    for (k, v) in &el.attributes {
                        let attr_lower = k.trim().to_ascii_lowercase();
                        // Strip all event handlers (on*) and disallowed attributes.
                        if attr_lower.starts_with("on") {
                            continue;
                        }
                        if !self.config.allowed_attrs.contains(&attr_lower) {
                            continue;
                        }
                        if self.config.url_attrs.contains(&attr_lower) {
                            if !self.is_safe_url(v) {
                                continue;
                            }
                            if attr_lower == "href" {
                                has_href = true;
                            }
                        }
                        if attr_lower == "style" {
                            let clean_style = self.sanitize_inline_style(v);
                            if !clean_style.is_empty() {
                                tree.set_attribute(clean_el, "style", &clean_style)?;
                            }
                            continue;
                        }
                        tree.set_attribute(clean_el, &attr_lower, v)?;
                    }
                    if tag == "a" && has_href && self.config.enforce_rel_noopener {
                        tree.set_attribute(clean_el, "rel", "noopener noreferrer")?;
                    }

                    tree.append_child(dst_parent, clean_el)?;
                    self.sanitize_children_into(tree, child, clean_el)?;
                }
            }
        }
        Ok(())
    }
}

// ============================================================================
// 5. Rich-Text Editing & Transactional Undo/Redo Engine
// ============================================================================

/// HTML `contenteditable` mode per HTML Living Standard §6.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentEditableMode {
    /// Full rich-text editing (`contenteditable="true"` or `contenteditable=""`).
    True,
    /// Non-editable (`contenteditable="false"` or uninherited default).
    #[default]
    False,
    /// Plain-text editing only (`contenteditable="plaintext-only"`).
    PlaintextOnly,
}

/// Resolves the effective `ContentEditableMode` of `node` by checking `contenteditable`
/// up the ancestor chain.
pub fn resolve_content_editable_mode(tree: &DomTree, node: NodeId) -> ContentEditableMode {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if let Some(val) = tree.get_attribute(id, "contenteditable") {
            let trimmed = val.trim().to_ascii_lowercase();
            match trimmed.as_str() {
                "" | "true" => return ContentEditableMode::True,
                "plaintext-only" => return ContentEditableMode::PlaintextOnly,
                "false" => return ContentEditableMode::False,
                _ => {}
            }
        }
        cur = tree.parent(id);
    }
    ContentEditableMode::False
}

/// Finds the editing host element for `node` (the highest contiguous editable ancestor),
/// or `None` if `node` is not editable.
pub fn find_editing_host(tree: &DomTree, node: NodeId) -> Option<NodeId> {
    if resolve_content_editable_mode(tree, node) == ContentEditableMode::False {
        return None;
    }
    let mut cur = node;
    // If starting on Text/Comment, step up to parent Element.
    if tree.node_type(cur) != Some(NodeType::Element) {
        cur = tree.parent(cur)?;
    }
    let mut host = cur;
    while let Some(parent) = tree.parent(cur) {
        if tree.node_type(parent) != Some(NodeType::Element) {
            break;
        }
        if resolve_content_editable_mode(tree, parent) == ContentEditableMode::False {
            break;
        }
        host = parent;
        cur = parent;
    }
    Some(host)
}

/// W3C Input Events Level 2 `inputType` classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputType {
    InsertText,
    InsertParagraph,
    InsertLineBreak,
    InsertFromPaste,
    InsertOrderedList,
    InsertUnorderedList,
    DeleteContentBackward,
    DeleteContentForward,
    DeleteByCut,
    FormatBold,
    FormatItalic,
    FormatUnderline,
    FormatStrikeThrough,
    FormatSubscript,
    FormatSuperscript,
    FormatBlock,
    FormatIndent,
    FormatOutdent,
    FormatSetBlockTextDirection,
    CreateLink,
    Unlink,
    FormatRemove,
    HistoryUndo,
    HistoryRedo,
}

impl InputType {
    /// Returns the W3C Input Events specification string for this `inputType`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InsertText => "insertText",
            Self::InsertParagraph => "insertParagraph",
            Self::InsertLineBreak => "insertLineBreak",
            Self::InsertFromPaste => "insertFromPaste",
            Self::InsertOrderedList => "insertOrderedList",
            Self::InsertUnorderedList => "insertUnorderedList",
            Self::DeleteContentBackward => "deleteContentBackward",
            Self::DeleteContentForward => "deleteContentForward",
            Self::DeleteByCut => "deleteByCut",
            Self::FormatBold => "formatBold",
            Self::FormatItalic => "formatItalic",
            Self::FormatUnderline => "formatUnderline",
            Self::FormatStrikeThrough => "formatStrikeThrough",
            Self::FormatSubscript => "formatSubscript",
            Self::FormatSuperscript => "formatSuperscript",
            Self::FormatBlock => "formatBlock",
            Self::FormatIndent => "formatIndent",
            Self::FormatOutdent => "formatOutdent",
            Self::FormatSetBlockTextDirection => "formatSetBlockTextDirection",
            Self::CreateLink => "createLink",
            Self::Unlink => "unlink",
            Self::FormatRemove => "formatRemove",
            Self::HistoryUndo => "historyUndo",
            Self::HistoryRedo => "historyRedo",
        }
    }
}

/// Payload dispatched for `beforeinput` events (W3C Input Events Level 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeforeInputPayload {
    pub input_type: InputType,
    pub data: Option<String>,
    pub data_html: Option<String>,
    pub target_ranges: Vec<(DomBoundaryPoint, DomBoundaryPoint)>,
    pub is_composing: bool,
    pub cancelable: bool,
    pub canceled: bool,
}

impl BeforeInputPayload {
    /// Marks this `beforeinput` event as canceled (`event.preventDefault()`).
    pub fn prevent_default(&mut self) {
        if self.cancelable {
            self.canceled = true;
        }
    }
}

/// Payload recorded after a mutation completes (`input` event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEventRecord {
    pub input_type: InputType,
    pub data: Option<String>,
    pub is_composing: bool,
}

/// Editing command executed by `RichEditor` (matching `document.execCommand` & Input Events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditCommand {
    InsertText(String),
    InsertParagraph,
    InsertLineBreak,
    DeleteBackward,
    DeleteForward,
    FormatBlock(String),
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Subscript,
    Superscript,
    Indent,
    Outdent,
    InsertOrderedList,
    InsertUnorderedList,
    CreateLink { url: String, title: Option<String> },
    Unlink,
    RemoveFormat,
    PasteHtml(String),
    PasteText(String),
    Undo,
    Redo,
}

impl EditCommand {
    /// Maps a command to its W3C `InputType`.
    pub const fn input_type(&self) -> InputType {
        match self {
            Self::InsertText(_) => InputType::InsertText,
            Self::InsertParagraph => InputType::InsertParagraph,
            Self::InsertLineBreak => InputType::InsertLineBreak,
            Self::DeleteBackward => InputType::DeleteContentBackward,
            Self::DeleteForward => InputType::DeleteContentForward,
            Self::FormatBlock(_) => InputType::FormatBlock,
            Self::Bold => InputType::FormatBold,
            Self::Italic => InputType::FormatItalic,
            Self::Underline => InputType::FormatUnderline,
            Self::Strikethrough => InputType::FormatStrikeThrough,
            Self::Subscript => InputType::FormatSubscript,
            Self::Superscript => InputType::FormatSuperscript,
            Self::Indent => InputType::FormatIndent,
            Self::Outdent => InputType::FormatOutdent,
            Self::InsertOrderedList => InputType::InsertOrderedList,
            Self::InsertUnorderedList => InputType::InsertUnorderedList,
            Self::CreateLink { .. } => InputType::CreateLink,
            Self::Unlink => InputType::Unlink,
            Self::RemoveFormat => InputType::FormatRemove,
            Self::PasteHtml(_) | Self::PasteText(_) => InputType::InsertFromPaste,
            Self::Undo => InputType::HistoryUndo,
            Self::Redo => InputType::HistoryRedo,
        }
    }

    /// Parses a W3C `execCommand(commandId, showUI, value)` name + optional value.
    pub fn from_exec_command_name(name: &str, value: Option<&str>) -> Result<Self, EditorError> {
        let lower = name.trim().to_ascii_lowercase();
        match lower.as_str() {
            "inserttext" => Ok(Self::InsertText(value.unwrap_or("").to_string())),
            "insertparagraph" => Ok(Self::InsertParagraph),
            "insertlinebreak" => Ok(Self::InsertLineBreak),
            "delete" => Ok(Self::DeleteBackward),
            "forwarddelete" => Ok(Self::DeleteForward),
            "formatblock" => Ok(Self::FormatBlock(value.unwrap_or("p").to_string())),
            "bold" => Ok(Self::Bold),
            "italic" => Ok(Self::Italic),
            "underline" => Ok(Self::Underline),
            "strikethrough" => Ok(Self::Strikethrough),
            "subscript" => Ok(Self::Subscript),
            "superscript" => Ok(Self::Superscript),
            "indent" => Ok(Self::Indent),
            "outdent" => Ok(Self::Outdent),
            "insertorderedlist" => Ok(Self::InsertOrderedList),
            "insertunorderedlist" => Ok(Self::InsertUnorderedList),
            "createlink" => {
                let url = value.ok_or_else(|| {
                    EditorError::InvalidCommandArgument("createLink requires a URL".into())
                })?;
                Ok(Self::CreateLink {
                    url: url.to_string(),
                    title: None,
                })
            }
            "unlink" => Ok(Self::Unlink),
            "removeformat" => Ok(Self::RemoveFormat),
            "inserthtml" => Ok(Self::PasteHtml(value.unwrap_or("").to_string())),
            "undo" => Ok(Self::Undo),
            "redo" => Ok(Self::Redo),
            _ => Err(EditorError::InvalidCommandArgument(format!(
                "unsupported execCommand '{name}'"
            ))),
        }
    }
}

/// Active inline formatting & block state queried at the current selection
/// (`queryCommandState` / `queryCommandValue`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveFormattingState {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub subscript: bool,
    pub superscript: bool,
    pub ordered_list: bool,
    pub unordered_list: bool,
    pub link_href: Option<String>,
    pub block_tag: Option<String>,
}

// --- Transactional DOM Mutation Log & UndoStack ---

/// A single reversible DOM mutation step inside an `EditTransaction`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomMutationOp {
    /// Inserted `text` into `Text` node at `offset`.
    InsertTextData {
        node: NodeId,
        offset: usize,
        text: String,
    },
    /// Deleted `deleted` from `Text` node starting at `offset`.
    DeleteTextData {
        node: NodeId,
        offset: usize,
        deleted: String,
    },
    /// Inserted `child` into `parent` before `next_sibling`.
    InsertChild {
        parent: NodeId,
        child: NodeId,
        next_sibling: Option<NodeId>,
    },
    /// Detached `child` from `parent` (where it previously preceded `next_sibling`).
    DetachChild {
        parent: NodeId,
        child: NodeId,
        next_sibling: Option<NodeId>,
    },
    /// Changed attribute `name` on `node` from `old_value` to `new_value`.
    SetAttribute {
        node: NodeId,
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    /// Changed element tag name from `old_tag` to `new_tag`.
    ChangeTagName {
        node: NodeId,
        old_tag: String,
        new_tag: String,
    },
    /// Split `left_node` at `offset`, inserting `right_node` right after `left_node`.
    SplitText {
        left_node: NodeId,
        right_node: NodeId,
        offset: usize,
    },
}

impl DomMutationOp {
    fn apply_forward(
        &self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
    ) -> Result<(), DomRangeError> {
        match self {
            Self::InsertTextData { node, offset, text } => {
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Text(s) = &mut n.data
                {
                    insert_str_at_char(s, *offset, text);
                }
                registry.broadcast_event(
                    tree,
                    &RangeMutationEvent::ReplaceData {
                        node: *node,
                        offset: *offset,
                        removed_len: 0,
                        inserted_len: char_len(text),
                    },
                    None,
                );
            }
            Self::DeleteTextData {
                node,
                offset,
                deleted,
            } => {
                let del_len = char_len(deleted);
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Text(s) = &mut n.data
                {
                    splice_out_chars(s, *offset, *offset + del_len);
                }
                registry.broadcast_event(
                    tree,
                    &RangeMutationEvent::ReplaceData {
                        node: *node,
                        offset: *offset,
                        removed_len: del_len,
                        inserted_len: 0,
                    },
                    None,
                );
            }
            Self::InsertChild {
                parent,
                child,
                next_sibling,
            } => {
                let ref_child = next_sibling.filter(|&sib| tree.parent(sib) == Some(*parent));
                registry.insert_before_tracked(tree, *parent, *child, ref_child)?;
            }
            Self::DetachChild { parent, child, .. } => {
                if tree.parent(*child) == Some(*parent) {
                    registry.remove_child_tracked(tree, *parent, *child)?;
                }
            }
            Self::SetAttribute {
                node,
                name,
                new_value,
                ..
            } => match new_value {
                Some(v) => tree.set_attribute(*node, name, v)?,
                None => {
                    let _ = tree.remove_attribute(*node, name)?;
                }
            },
            Self::ChangeTagName { node, new_tag, .. } => {
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Element(el) = &mut n.data
                {
                    el.tag_name = new_tag.clone();
                }
            }
            Self::SplitText {
                left_node,
                right_node,
                offset,
            } => {
                let parent = tree.parent(*left_node);
                let next_sib = tree.get_node(*left_node).and_then(|n| n.next_sibling);
                let tail_text = {
                    let n = tree
                        .get_node_mut(*left_node)
                        .ok_or(DomRangeError::Dom(DomError::NodeNotFound))?;
                    let NodeData::Text(ref mut s) = n.data else {
                        return Err(DomRangeError::InvalidNodeTypeError(
                            "SplitText left_node is not Text".into(),
                        ));
                    };
                    let b = char_to_byte(s, *offset);
                    let tail = s[b..].to_string();
                    s.truncate(b);
                    tail
                };
                if let Some(rn) = tree.get_node_mut(*right_node) {
                    rn.data = NodeData::Text(tail_text);
                }
                if let Some(p) = parent {
                    let left_idx = dom_child_index(tree, *left_node).unwrap_or(0);
                    tree.insert_before(p, *right_node, next_sib)?;
                    registry.broadcast_event(
                        tree,
                        &RangeMutationEvent::SplitText {
                            old_text: *left_node,
                            new_text: *right_node,
                            offset: *offset,
                        },
                        None,
                    );
                    registry.broadcast_event(
                        tree,
                        &RangeMutationEvent::InsertNodes {
                            parent: p,
                            index: left_idx + 1,
                            count: 1,
                        },
                        None,
                    );
                }
            }
        }
        Ok(())
    }

    fn apply_inverse(
        &self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
    ) -> Result<(), DomRangeError> {
        match self {
            Self::InsertTextData { node, offset, text } => {
                let len = char_len(text);
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Text(s) = &mut n.data
                {
                    splice_out_chars(s, *offset, *offset + len);
                }
                registry.broadcast_event(
                    tree,
                    &RangeMutationEvent::ReplaceData {
                        node: *node,
                        offset: *offset,
                        removed_len: len,
                        inserted_len: 0,
                    },
                    None,
                );
            }
            Self::DeleteTextData {
                node,
                offset,
                deleted,
            } => {
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Text(s) = &mut n.data
                {
                    insert_str_at_char(s, *offset, deleted);
                }
                registry.broadcast_event(
                    tree,
                    &RangeMutationEvent::ReplaceData {
                        node: *node,
                        offset: *offset,
                        removed_len: 0,
                        inserted_len: char_len(deleted),
                    },
                    None,
                );
            }
            Self::InsertChild { parent, child, .. } => {
                if tree.parent(*child) == Some(*parent) {
                    registry.remove_child_tracked(tree, *parent, *child)?;
                }
            }
            Self::DetachChild {
                parent,
                child,
                next_sibling,
            } => {
                let ref_child = next_sibling.filter(|&sib| tree.parent(sib) == Some(*parent));
                registry.insert_before_tracked(tree, *parent, *child, ref_child)?;
            }
            Self::SetAttribute {
                node,
                name,
                old_value,
                ..
            } => match old_value {
                Some(v) => tree.set_attribute(*node, name, v)?,
                None => {
                    let _ = tree.remove_attribute(*node, name)?;
                }
            },
            Self::ChangeTagName { node, old_tag, .. } => {
                if let Some(n) = tree.get_node_mut(*node)
                    && let NodeData::Element(el) = &mut n.data
                {
                    el.tag_name = old_tag.clone();
                }
            }
            Self::SplitText {
                left_node,
                right_node,
                ..
            } => {
                let right_str = match tree.get_node(*right_node).map(|n| &n.data) {
                    Some(NodeData::Text(s)) => s.clone(),
                    _ => String::new(),
                };
                let old_left_len = match tree.get_node_mut(*left_node).map(|n| &mut n.data) {
                    Some(NodeData::Text(s)) => {
                        let len = char_len(s);
                        s.push_str(&right_str);
                        len
                    }
                    _ => 0,
                };
                registry.broadcast_event(
                    tree,
                    &RangeMutationEvent::MergeText {
                        kept_text: *left_node,
                        removed_text: *right_node,
                        old_kept_len: old_left_len,
                    },
                    None,
                );
                if let Some(p) = tree.parent(*right_node) {
                    registry.remove_child_tracked(tree, p, *right_node)?;
                }
            }
        }
        Ok(())
    }
}

/// A reversible editing transaction containing an ordered sequence of `DomMutationOp`s
/// plus pre- and post-edit `SelectionSnapshot`s.
#[derive(Debug, Clone)]
pub struct EditTransaction {
    pub label: String,
    pub ops: Vec<DomMutationOp>,
    pub before_selection: SelectionSnapshot,
    pub after_selection: SelectionSnapshot,
    pub coalescible_typing: bool,
}

impl EditTransaction {
    /// Creates an empty `EditTransaction` with `label` and `before_selection`.
    pub fn new(label: impl Into<String>, before_selection: SelectionSnapshot) -> Self {
        Self {
            label: label.into(),
            ops: Vec::new(),
            before_selection,
            after_selection: SelectionSnapshot::default(),
            coalescible_typing: false,
        }
    }

    /// Returns `true` if no DOM mutations occurred during this transaction.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Transactional undo/redo history stack supporting arbitrary grouped transactions
/// and optional consecutive typing coalescing.
#[derive(Debug, Clone)]
pub struct UndoStack {
    undo_entries: Vec<EditTransaction>,
    redo_entries: Vec<EditTransaction>,
    max_history: usize,
    coalesce_typing: bool,
    typing_open: bool,
    active_group: Option<EditTransaction>,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new(256)
    }
}

impl UndoStack {
    /// Creates an `UndoStack` retaining up to `max_history` undo steps.
    pub fn new(max_history: usize) -> Self {
        Self {
            undo_entries: Vec::new(),
            redo_entries: Vec::new(),
            max_history: max_history.max(1),
            coalesce_typing: false,
            typing_open: false,
            active_group: None,
        }
    }

    /// Enables or disables automatic coalescing of consecutive single-character typing edits.
    pub fn set_coalesce_typing(&mut self, enabled: bool) {
        self.coalesce_typing = enabled;
        if !enabled {
            self.typing_open = false;
        }
    }

    /// Prevents the next typing transaction from merging with the previous undo entry.
    pub fn break_typing_coalescing(&mut self) {
        self.typing_open = false;
    }

    /// Returns `true` if an undo step is available.
    #[inline]
    pub fn can_undo(&self) -> bool {
        !self.undo_entries.is_empty()
    }

    /// Returns `true` if a redo step is available.
    #[inline]
    pub fn can_redo(&self) -> bool {
        !self.redo_entries.is_empty()
    }

    /// Number of stored undo transactions.
    #[inline]
    pub fn undo_count(&self) -> usize {
        self.undo_entries.len()
    }

    /// Number of stored redo transactions.
    #[inline]
    pub fn redo_count(&self) -> usize {
        self.redo_entries.len()
    }

    /// Returns the label of the next transaction that would be undone.
    pub fn peek_undo_label(&self) -> Option<&str> {
        self.undo_entries.last().map(|tx| tx.label.as_str())
    }

    /// Returns the label of the next transaction that would be redone.
    pub fn peek_redo_label(&self) -> Option<&str> {
        self.redo_entries.last().map(|tx| tx.label.as_str())
    }

    /// Begins an explicit grouped transaction that aggregates subsequent operations until
    /// `commit_group` or `rollback_group` is called.
    pub fn begin_group(
        &mut self,
        label: impl Into<String>,
        before_selection: SelectionSnapshot,
    ) -> Result<(), EditorError> {
        if self.active_group.is_some() {
            return Err(EditorError::TransactionError(
                "nested explicit transaction group already active".into(),
            ));
        }
        self.typing_open = false;
        self.active_group = Some(EditTransaction::new(label, before_selection));
        Ok(())
    }

    /// Commits the active transaction group into the undo stack.
    pub fn commit_group(&mut self, after_selection: SelectionSnapshot) -> Result<(), EditorError> {
        let mut group = self.active_group.take().ok_or_else(|| {
            EditorError::TransactionError("commit_group called with no active group".into())
        })?;
        group.after_selection = after_selection;
        if !group.is_empty() {
            self.push_completed(group);
        }
        Ok(())
    }

    /// Rolls back the active transaction group, undoing all its DOM mutations immediately.
    pub fn rollback_group(
        &mut self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
        selection: &mut SelectionModel,
    ) -> Result<(), EditorError> {
        let group = self.active_group.take().ok_or_else(|| {
            EditorError::TransactionError("rollback_group called with no active group".into())
        })?;
        for op in group.ops.iter().rev() {
            op.apply_inverse(tree, registry)?;
        }
        selection.restore(tree, registry, &group.before_selection)?;
        Ok(())
    }

    /// Pushes a completed transaction (or merges it into an active group / coalesced typing entry).
    pub fn push_completed(&mut self, mut tx: EditTransaction) {
        if tx.is_empty() {
            return;
        }
        if let Some(ref mut group) = self.active_group {
            group.ops.extend(tx.ops);
            group.after_selection = tx.after_selection;
            return;
        }
        self.redo_entries.clear();

        if self.coalesce_typing
            && self.typing_open
            && tx.coalescible_typing
            && let Some(last) = self.undo_entries.last_mut()
            && can_coalesce_typing(last, &tx)
        {
            merge_typing_tx(last, tx);
            return;
        }

        self.typing_open = self.coalesce_typing && tx.coalescible_typing;
        if self.undo_entries.len() >= self.max_history {
            let overflow = self.undo_entries.len() - self.max_history + 1;
            self.undo_entries.drain(0..overflow);
        }
        tx.coalescible_typing = self.typing_open;
        self.undo_entries.push(tx);
    }

    /// Undoes the most recent transaction, restoring the DOM tree and `selection`.
    pub fn undo(
        &mut self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
        selection: &mut SelectionModel,
    ) -> Result<bool, EditorError> {
        self.typing_open = false;
        let Some(tx) = self.undo_entries.pop() else {
            return Ok(false);
        };
        for op in tx.ops.iter().rev() {
            op.apply_inverse(tree, registry)?;
        }
        selection.restore(tree, registry, &tx.before_selection)?;
        self.redo_entries.push(tx);
        Ok(true)
    }

    /// Redoes the most recently undone transaction, re-applying DOM mutations and restoring `selection`.
    pub fn redo(
        &mut self,
        tree: &mut DomTree,
        registry: &mut RangeRegistry,
        selection: &mut SelectionModel,
    ) -> Result<bool, EditorError> {
        self.typing_open = false;
        let Some(tx) = self.redo_entries.pop() else {
            return Ok(false);
        };
        for op in &tx.ops {
            op.apply_forward(tree, registry)?;
        }
        selection.restore(tree, registry, &tx.after_selection)?;
        self.undo_entries.push(tx);
        Ok(true)
    }

    /// Clears all undo and redo history.
    pub fn clear(&mut self) {
        self.undo_entries.clear();
        self.redo_entries.clear();
        self.typing_open = false;
        self.active_group = None;
    }
}

fn can_coalesce_typing(prev: &EditTransaction, next: &EditTransaction) -> bool {
    if prev.ops.len() != 1 || next.ops.len() != 1 {
        return false;
    }
    match (&prev.ops[0], &next.ops[0]) {
        (
            DomMutationOp::InsertTextData {
                node: n1,
                offset: o1,
                text: t1,
            },
            DomMutationOp::InsertTextData {
                node: n2,
                offset: o2,
                text: t2,
            },
        ) => {
            *n1 == *n2
                && *o2 == *o1 + char_len(t1)
                && !t1.ends_with('\n')
                && !t2.contains('\n')
                && !t2.contains(' ')
        }
        _ => false,
    }
}

fn merge_typing_tx(prev: &mut EditTransaction, next: EditTransaction) {
    if let (
        Some(DomMutationOp::InsertTextData { text: t1, .. }),
        Some(DomMutationOp::InsertTextData { text: t2, .. }),
    ) = (prev.ops.first_mut(), next.ops.first())
    {
        t1.push_str(t2);
        prev.after_selection = next.after_selection;
    }
}

// --- Transaction Recorder Helper ---

struct TxRecorder<'a> {
    tree: &'a mut DomTree,
    registry: &'a mut RangeRegistry,
    ops: Vec<DomMutationOp>,
}

impl<'a> TxRecorder<'a> {
    fn new(tree: &'a mut DomTree, registry: &'a mut RangeRegistry) -> Self {
        Self {
            tree,
            registry,
            ops: Vec::new(),
        }
    }

    fn insert_text_data(
        &mut self,
        node: NodeId,
        offset: usize,
        text: &str,
    ) -> Result<(), EditorError> {
        if text.is_empty() {
            return Ok(());
        }
        self.registry
            .replace_text_data_tracked(self.tree, node, offset, 0, text)?;
        self.ops.push(DomMutationOp::InsertTextData {
            node,
            offset,
            text: text.to_string(),
        });
        Ok(())
    }

    fn delete_text_data(
        &mut self,
        node: NodeId,
        offset: usize,
        len: usize,
    ) -> Result<String, EditorError> {
        if len == 0 {
            return Ok(String::new());
        }
        let deleted = self
            .registry
            .replace_text_data_tracked(self.tree, node, offset, len, "")?;
        if !deleted.is_empty() {
            self.ops.push(DomMutationOp::DeleteTextData {
                node,
                offset,
                deleted: deleted.clone(),
            });
        }
        Ok(deleted)
    }

    fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        ref_child: Option<NodeId>,
    ) -> Result<(), EditorError> {
        if let Some(old_parent) = self.tree.parent(child) {
            let old_next = self.tree.get_node(child).and_then(|n| n.next_sibling);
            self.registry.remove_child_tracked(self.tree, old_parent, child)?;
            self.ops.push(DomMutationOp::DetachChild {
                parent: old_parent,
                child,
                next_sibling: old_next,
            });
        }
        self.registry
            .insert_before_tracked(self.tree, parent, child, ref_child)?;
        self.ops.push(DomMutationOp::InsertChild {
            parent,
            child,
            next_sibling: ref_child,
        });
        Ok(())
    }

    fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), EditorError> {
        self.insert_before(parent, child, None)
    }

    fn detach_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), EditorError> {
        if self.tree.parent(child) != Some(parent) {
            return Ok(());
        }
        let next_sib = self.tree.get_node(child).and_then(|n| n.next_sibling);
        self.registry.remove_child_tracked(self.tree, parent, child)?;
        self.ops.push(DomMutationOp::DetachChild {
            parent,
            child,
            next_sibling: next_sib,
        });
        Ok(())
    }

    fn set_attribute(
        &mut self,
        node: NodeId,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), EditorError> {
        let old_value = self.tree.get_attribute(node, name).map(str::to_string);
        match value {
            Some(v) => self.tree.set_attribute(node, name, v)?,
            None => {
                let _ = self.tree.remove_attribute(node, name)?;
            }
        }
        self.ops.push(DomMutationOp::SetAttribute {
            node,
            name: name.to_string(),
            old_value,
            new_value: value.map(str::to_string),
        });
        Ok(())
    }

    fn change_tag_name(&mut self, node: NodeId, new_tag: &str) -> Result<(), EditorError> {
        let old_tag = self
            .tree
            .tag_name(node)
            .ok_or(EditorError::Dom(DomError::NotAnElement))?
            .to_string();
        let lower = new_tag.to_ascii_lowercase();
        if old_tag == lower {
            return Ok(());
        }
        if let Some(n) = self.tree.get_node_mut(node)
            && let NodeData::Element(el) = &mut n.data
        {
            el.tag_name = lower.clone();
        }
        self.ops.push(DomMutationOp::ChangeTagName {
            node,
            old_tag,
            new_tag: lower,
        });
        Ok(())
    }

    fn split_text(&mut self, text_node: NodeId, offset: usize) -> Result<NodeId, EditorError> {
        let right = self
            .registry
            .split_text_tracked(self.tree, text_node, offset)?;
        self.ops.push(DomMutationOp::SplitText {
            left_node: text_node,
            right_node: right,
            offset,
        });
        Ok(right)
    }

    /// Unwraps `wrapper` by moving all its children into `wrapper`'s parent right before `wrapper`,
    /// then detaching `wrapper`.
    fn unwrap_element(&mut self, wrapper: NodeId) -> Result<Vec<NodeId>, EditorError> {
        let Some(parent) = self.tree.parent(wrapper) else {
            return Ok(Vec::new());
        };
        let children = self.tree.children(wrapper);
        for &child in &children {
            self.insert_before(parent, child, Some(wrapper))?;
        }
        self.detach_child(parent, wrapper)?;
        Ok(children)
    }
}

/// Inline formatting style kind tracked for collapsed carets and toggling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InlineFormatKind {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Subscript,
    Superscript,
}

impl InlineFormatKind {
    fn primary_tag(self) -> &'static str {
        match self {
            Self::Bold => "b",
            Self::Italic => "i",
            Self::Underline => "u",
            Self::Strikethrough => "s",
            Self::Subscript => "sub",
            Self::Superscript => "sup",
        }
    }

    fn matches_tag(self, tag: &str) -> bool {
        let lower = tag.to_ascii_lowercase();
        match self {
            Self::Bold => lower == "b" || lower == "strong",
            Self::Italic => lower == "i" || lower == "em",
            Self::Underline => lower == "u" || lower == "ins",
            Self::Strikethrough => lower == "s" || lower == "strike" || lower == "del",
            Self::Subscript => lower == "sub",
            Self::Superscript => lower == "sup",
        }
    }
}

/// Full Rich-Text Editing engine coordinating `DomTree`, `RangeRegistry`, `SelectionModel`,
/// `UndoStack`, `HtmlSanitizer`, and `BeforeInputPayload` dispatch.
#[derive(Debug)]
pub struct RichEditor {
    pub tree: DomTree,
    pub registry: RangeRegistry,
    pub selection: SelectionModel,
    pub undo_stack: UndoStack,
    pub sanitizer: HtmlSanitizer,
    pending_formats: BTreeMap<InlineFormatKind, bool>,
    before_input_history: Vec<BeforeInputPayload>,
    input_history: Vec<InputEventRecord>,
    cancel_next_before_input: bool,
    is_composing: bool,
}

impl Default for RichEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl RichEditor {
    /// Creates a new `RichEditor` with an empty `DomTree`.
    pub fn new() -> Self {
        Self {
            tree: DomTree::new(),
            registry: RangeRegistry::new(),
            selection: SelectionModel::new(),
            undo_stack: UndoStack::default(),
            sanitizer: HtmlSanitizer::new(),
            pending_formats: BTreeMap::new(),
            before_input_history: Vec::new(),
            input_history: Vec::new(),
            cancel_next_before_input: false,
            is_composing: false,
        }
    }

    /// Wraps an existing `DomTree` into a `RichEditor`.
    pub fn from_tree(tree: DomTree) -> Self {
        Self {
            tree,
            registry: RangeRegistry::new(),
            selection: SelectionModel::new(),
            undo_stack: UndoStack::default(),
            sanitizer: HtmlSanitizer::new(),
            pending_formats: BTreeMap::new(),
            before_input_history: Vec::new(),
            input_history: Vec::new(),
            cancel_next_before_input: false,
            is_composing: false,
        }
    }

    /// Sets IME composition state (`InputEvent.isComposing`).
    pub fn set_composing(&mut self, composing: bool) {
        self.is_composing = composing;
    }

    /// Cancels the next `beforeinput` event (simulating `preventDefault()`).
    pub fn set_cancel_next_before_input(&mut self, cancel: bool) {
        self.cancel_next_before_input = cancel;
    }

    /// Returns all dispatched `BeforeInputPayload` records.
    #[inline]
    pub fn before_input_history(&self) -> &[BeforeInputPayload] {
        &self.before_input_history
    }

    /// Returns all committed `InputEventRecord` entries.
    #[inline]
    pub fn input_history(&self) -> &[InputEventRecord] {
        &self.input_history
    }

    /// Begins an explicit transaction group so multiple `exec_command` calls undo together.
    pub fn begin_transaction(&mut self, label: impl Into<String>) -> Result<(), EditorError> {
        let snap = self.selection.snapshot(&self.registry);
        self.undo_stack.begin_group(label, snap)
    }

    /// Commits the current explicit transaction group.
    pub fn commit_transaction(&mut self) -> Result<(), EditorError> {
        let snap = self.selection.snapshot(&self.registry);
        self.undo_stack.commit_group(snap)
    }

    /// Rolls back the current explicit transaction group.
    pub fn rollback_transaction(&mut self) -> Result<(), EditorError> {
        self.undo_stack
            .rollback_group(&mut self.tree, &mut self.registry, &mut self.selection)
    }

    /// Executes an editing command with a synchronous `beforeinput` inspector closure that can
    /// observe or cancel the edit before any DOM mutation occurs.
    pub fn exec_command_with_hook<F>(
        &mut self,
        cmd: EditCommand,
        mut before_input_hook: F,
    ) -> Result<(), EditorError>
    where
        F: FnMut(&mut BeforeInputPayload),
    {
        if matches!(cmd, EditCommand::Undo | EditCommand::Redo) {
            return self.execute_undo_redo(cmd, &mut before_input_hook);
        }

        let (host, mode) = self.require_editable_context()?;
        if mode == ContentEditableMode::PlaintextOnly && is_rich_only_command(&cmd) {
            return Err(EditorError::DisallowedInPlaintextOnly(format!(
                "{:?} requires contenteditable=\"true\"",
                cmd.input_type()
            )));
        }

        let mut payload = self.build_before_input_payload(&cmd);
        if self.cancel_next_before_input {
            self.cancel_next_before_input = false;
            payload.prevent_default();
        }
        before_input_hook(&mut payload);
        self.before_input_history.push(payload.clone());
        if payload.canceled {
            return Err(EditorError::CanceledByBeforeInput);
        }

        let before_sel = self.selection.snapshot(&self.registry);
        let label = cmd.input_type().as_str().to_string();
        let is_single_char_insert = matches!(&cmd, EditCommand::InsertText(s) if char_len(s) == 1);

        let mut rec = TxRecorder::new(&mut self.tree, &mut self.registry);
        let new_sel_snap = Self::apply_command_core(
            &mut rec,
            &mut self.selection,
            &mut self.pending_formats,
            &self.sanitizer,
            host,
            mode,
            cmd.clone(),
        )?;

        self.selection
            .restore(rec.tree, rec.registry, &new_sel_snap)?;

        let mut tx = EditTransaction::new(label, before_sel);
        tx.ops = rec.ops;
        tx.after_selection = self.selection.snapshot(&self.registry);
        tx.coalescible_typing = is_single_char_insert;
        self.undo_stack.push_completed(tx);

        self.input_history.push(InputEventRecord {
            input_type: payload.input_type,
            data: payload.data,
            is_composing: self.is_composing,
        });

        Ok(())
    }

    /// Executes an `EditCommand`.
    pub fn exec_command(&mut self, cmd: EditCommand) -> Result<(), EditorError> {
        self.exec_command_with_hook(cmd, |_| {})
    }

    /// Executes a command by W3C string name (`document.execCommand`).
    pub fn exec_command_by_name(
        &mut self,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), EditorError> {
        let cmd = EditCommand::from_exec_command_name(name, value)?;
        self.exec_command(cmd)
    }

    // --- Ergonomic Command Methods ---

    pub fn insert_text(&mut self, text: &str) -> Result<(), EditorError> {
        self.exec_command(EditCommand::InsertText(text.to_string()))
    }

    pub fn insert_paragraph(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::InsertParagraph)
    }

    pub fn insert_line_break(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::InsertLineBreak)
    }

    pub fn delete_backward(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::DeleteBackward)
    }

    pub fn delete_forward(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::DeleteForward)
    }

    pub fn format_block(&mut self, tag: &str) -> Result<(), EditorError> {
        self.exec_command(EditCommand::FormatBlock(tag.to_string()))
    }

    pub fn bold(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Bold)
    }

    pub fn italic(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Italic)
    }

    pub fn underline(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Underline)
    }

    pub fn strikethrough(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Strikethrough)
    }

    pub fn indent(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Indent)
    }

    pub fn outdent(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Outdent)
    }

    pub fn insert_ordered_list(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::InsertOrderedList)
    }

    pub fn insert_unordered_list(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::InsertUnorderedList)
    }

    pub fn create_link(&mut self, url: &str, title: Option<&str>) -> Result<(), EditorError> {
        self.exec_command(EditCommand::CreateLink {
            url: url.to_string(),
            title: title.map(str::to_string),
        })
    }

    pub fn unlink(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::Unlink)
    }

    pub fn remove_format(&mut self) -> Result<(), EditorError> {
        self.exec_command(EditCommand::RemoveFormat)
    }

    pub fn paste_html(&mut self, html: &str) -> Result<(), EditorError> {
        self.exec_command(EditCommand::PasteHtml(html.to_string()))
    }

    pub fn undo(&mut self) -> Result<bool, EditorError> {
        let before_count = self.undo_stack.undo_count();
        self.exec_command(EditCommand::Undo)?;
        Ok(self.undo_stack.undo_count() < before_count)
    }

    pub fn redo(&mut self) -> Result<bool, EditorError> {
        let before_count = self.undo_stack.redo_count();
        self.exec_command(EditCommand::Redo)?;
        Ok(self.undo_stack.redo_count() < before_count)
    }

    /// Queries active formatting states and block tag at the current selection.
    pub fn query_formatting_state(&self) -> ActiveFormattingState {
        let mut state = ActiveFormattingState::default();
        let Some(range_id) = self.selection.active_range_id() else {
            return state;
        };
        let Some(range) = self.registry.get(range_id) else {
            return state;
        };
        let start_node = range.start_container();
        let Some(host) = find_editing_host(&self.tree, start_node) else {
            return state;
        };

        let formats = [
            (InlineFormatKind::Bold, &mut state.bold),
            (InlineFormatKind::Italic, &mut state.italic),
            (InlineFormatKind::Underline, &mut state.underline),
            (InlineFormatKind::Strikethrough, &mut state.strikethrough),
            (InlineFormatKind::Subscript, &mut state.subscript),
            (InlineFormatKind::Superscript, &mut state.superscript),
        ];

        for (kind, slot) in formats {
            if range.collapsed() {
                if let Some(&pending) = self.pending_formats.get(&kind) {
                    *slot = pending;
                } else {
                    *slot = find_ancestor_matching(&self.tree, start_node, host, |t| {
                        kind.matches_tag(t)
                    })
                    .is_some();
                }
            } else {
                *slot = is_range_fully_formatted(&self.tree, range, host, kind);
            }
        }

        state.ordered_list = find_ancestor_matching(&self.tree, start_node, host, |t| {
            t.eq_ignore_ascii_case("ol")
        })
        .is_some();
        state.unordered_list = find_ancestor_matching(&self.tree, start_node, host, |t| {
            t.eq_ignore_ascii_case("ul")
        })
        .is_some();

        if let Some(a_node) = find_ancestor_matching(&self.tree, start_node, host, |t| {
            t.eq_ignore_ascii_case("a")
        }) {
            state.link_href = self.tree.get_attribute(a_node, "href").map(str::to_string);
        }

        if let Some(blk) = find_enclosing_block_in_host(&self.tree, start_node, host) {
            state.block_tag = self.tree.tag_name(blk).map(str::to_string);
        }

        state
    }

    fn require_editable_context(&self) -> Result<(NodeId, ContentEditableMode), EditorError> {
        let anchor = self
            .selection
            .anchor_node(&self.registry)
            .ok_or(EditorError::NoSelection)?;
        let focus = self
            .selection
            .focus_node(&self.registry)
            .ok_or(EditorError::NoSelection)?;
        let mode_a = resolve_content_editable_mode(&self.tree, anchor);
        let mode_f = resolve_content_editable_mode(&self.tree, focus);
        if mode_a == ContentEditableMode::False || mode_f == ContentEditableMode::False {
            return Err(EditorError::NotEditable(
                "selection endpoint is not inside a contenteditable element".into(),
            ));
        }
        let host_a = find_editing_host(&self.tree, anchor)
            .ok_or_else(|| EditorError::NotEditable("no editing host for anchor".into()))?;
        let host_f = find_editing_host(&self.tree, focus)
            .ok_or_else(|| EditorError::NotEditable("no editing host for focus".into()))?;
        if host_a != host_f {
            return Err(EditorError::NotEditable(
                "selection spans across distinct editing hosts".into(),
            ));
        }
        Ok((host_a, mode_a))
    }

    fn build_before_input_payload(&self, cmd: &EditCommand) -> BeforeInputPayload {
        let mut target_ranges = Vec::new();
        for &id in self.selection.range_ids() {
            if let Some(r) = self.registry.get(id) {
                target_ranges.push((r.start(), r.end()));
            }
        }
        let (data, data_html) = match cmd {
            EditCommand::InsertText(s) | EditCommand::PasteText(s) => (Some(s.clone()), None),
            EditCommand::PasteHtml(h) => (None, Some(h.clone())),
            EditCommand::FormatBlock(t) => (Some(t.clone()), None),
            EditCommand::CreateLink { url, .. } => (Some(url.clone()), None),
            _ => (None, None),
        };
        BeforeInputPayload {
            input_type: cmd.input_type(),
            data,
            data_html,
            target_ranges,
            is_composing: self.is_composing,
            cancelable: true,
            canceled: false,
        }
    }

    fn execute_undo_redo<F>(
        &mut self,
        cmd: EditCommand,
        before_input_hook: &mut F,
    ) -> Result<(), EditorError>
    where
        F: FnMut(&mut BeforeInputPayload),
    {
        let mut payload = self.build_before_input_payload(&cmd);
        if self.cancel_next_before_input {
            self.cancel_next_before_input = false;
            payload.prevent_default();
        }
        before_input_hook(&mut payload);
        self.before_input_history.push(payload.clone());
        if payload.canceled {
            return Err(EditorError::CanceledByBeforeInput);
        }

        let changed = match cmd {
            EditCommand::Undo => {
                self.undo_stack
                    .undo(&mut self.tree, &mut self.registry, &mut self.selection)?
            }
            EditCommand::Redo => {
                self.undo_stack
                    .redo(&mut self.tree, &mut self.registry, &mut self.selection)?
            }
            _ => false,
        };
        if changed {
            self.pending_formats.clear();
            self.input_history.push(InputEventRecord {
                input_type: payload.input_type,
                data: payload.data,
                is_composing: self.is_composing,
            });
        }
        Ok(())
    }

    fn apply_command_core(
        rec: &mut TxRecorder<'_>,
        selection: &mut SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        sanitizer: &HtmlSanitizer,
        host: NodeId,
        mode: ContentEditableMode,
        cmd: EditCommand,
    ) -> Result<SelectionSnapshot, EditorError> {
        match cmd {
            EditCommand::InsertText(text) => {
                Self::cmd_insert_text(rec, selection, pending_formats, host, &text)
            }
            EditCommand::PasteText(text) => {
                Self::cmd_insert_text(rec, selection, pending_formats, host, &text)
            }
            EditCommand::InsertLineBreak => {
                Self::cmd_insert_line_break(rec, selection, pending_formats, host, mode)
            }
            EditCommand::InsertParagraph => {
                Self::cmd_insert_paragraph(rec, selection, pending_formats, host, mode)
            }
            EditCommand::DeleteBackward => {
                Self::cmd_delete_direction(rec, selection, pending_formats, host, false)
            }
            EditCommand::DeleteForward => {
                Self::cmd_delete_direction(rec, selection, pending_formats, host, true)
            }
            EditCommand::FormatBlock(tag) => Self::cmd_format_block(rec, selection, host, &tag),
            EditCommand::Bold => {
                Self::cmd_toggle_inline_format(rec, selection, pending_formats, host, InlineFormatKind::Bold)
            }
            EditCommand::Italic => {
                Self::cmd_toggle_inline_format(rec, selection, pending_formats, host, InlineFormatKind::Italic)
            }
            EditCommand::Underline => Self::cmd_toggle_inline_format(
                rec,
                selection,
                pending_formats,
                host,
                InlineFormatKind::Underline,
            ),
            EditCommand::Strikethrough => Self::cmd_toggle_inline_format(
                rec,
                selection,
                pending_formats,
                host,
                InlineFormatKind::Strikethrough,
            ),
            EditCommand::Subscript => Self::cmd_toggle_inline_format(
                rec,
                selection,
                pending_formats,
                host,
                InlineFormatKind::Subscript,
            ),
            EditCommand::Superscript => Self::cmd_toggle_inline_format(
                rec,
                selection,
                pending_formats,
                host,
                InlineFormatKind::Superscript,
            ),
            EditCommand::Indent => Self::cmd_indent(rec, selection, host),
            EditCommand::Outdent => Self::cmd_outdent(rec, selection, host),
            EditCommand::InsertOrderedList => Self::cmd_toggle_list(rec, selection, host, "ol"),
            EditCommand::InsertUnorderedList => Self::cmd_toggle_list(rec, selection, host, "ul"),
            EditCommand::CreateLink { url, title } => {
                Self::cmd_create_link(rec, selection, sanitizer, host, &url, title.as_deref())
            }
            EditCommand::Unlink => Self::cmd_unlink(rec, selection, host),
            EditCommand::RemoveFormat => {
                pending_formats.clear();
                Self::cmd_remove_format(rec, selection, host)
            }
            EditCommand::PasteHtml(html) => {
                Self::cmd_paste_html(rec, selection, pending_formats, sanitizer, host, &html)
            }
            EditCommand::Undo | EditCommand::Redo => Ok(selection.snapshot(rec.registry)),
        }
    }

    // --- Core Command Implementations ---

    fn delete_active_selection_if_non_collapsed(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
    ) -> Result<DomBoundaryPoint, EditorError> {
        let range_id = selection
            .active_range_id()
            .ok_or(EditorError::NoSelection)?;
        let range = *rec
            .registry
            .get(range_id)
            .ok_or(EditorError::NoSelection)?;
        if range.collapsed() {
            return Ok(range.start());
        }

        let start = range.start();
        let end = range.end();
        let start_block = find_enclosing_block_in_host(rec.tree, start.container, host);
        let end_block = find_enclosing_block_in_host(rec.tree, end.container, host);

        let collapse_pt = Self::delete_range_via_recorder(rec, &range)?;

        // If selection spanned across two distinct blocks, merge end_block into start_block.
        if let (Some(sb), Some(eb)) = (start_block, end_block)
            && sb != eb
            && rec.tree.parent(eb).is_some()
            && !rec.tree.is_inclusive_ancestor(eb, sb)
        {
            let trailing_children = rec.tree.children(eb);
            for child in trailing_children {
                rec.append_child(sb, child)?;
            }
            if let Some(eb_parent) = rec.tree.parent(eb) {
                rec.detach_child(eb_parent, eb)?;
            }
        }

        Ok(collapse_pt)
    }

    fn delete_range_via_recorder(
        rec: &mut TxRecorder<'_>,
        range: &LiveDomRange,
    ) -> Result<DomBoundaryPoint, EditorError> {
        let start = range.start();
        let end = range.end();
        if start == end {
            return Ok(start);
        }

        if start.container == end.container {
            if rec.tree.node_type(start.container) == Some(NodeType::Text) {
                rec.delete_text_data(start.container, start.offset, end.offset - start.offset)?;
                return Ok(start);
            }
            let children = rec.tree.children(start.container);
            let slice_end = end.offset.min(children.len());
            for &child in children[start.offset.min(slice_end)..slice_end].iter().rev() {
                rec.detach_child(start.container, child)?;
            }
            return Ok(start);
        }

        let collapse_pt = compute_post_extract_collapse_point(rec.tree, start, end);
        let lca = range
            .common_ancestor_container(rec.tree)
            .ok_or(DomRangeError::WrongDocumentError)?;

        let mut topmost = Vec::new();
        range.collect_topmost_contained(rec.tree, lca, &mut topmost);

        if rec.tree.node_type(start.container) == Some(NodeType::Text) {
            let len = dom_node_length(rec.tree, start.container)?;
            if start.offset < len {
                rec.delete_text_data(start.container, start.offset, len - start.offset)?;
            }
        }
        if rec.tree.node_type(end.container) == Some(NodeType::Text) && end.offset > 0 {
            rec.delete_text_data(end.container, 0, end.offset)?;
        }

        for id in topmost.into_iter().rev() {
            if let Some(p) = rec.tree.parent(id) {
                rec.detach_child(p, id)?;
            }
        }

        // Prune empty text node & empty inline formatting wrappers on the trailing boundary.
        if end.container != collapse_pt.container
            && rec.tree.node_type(end.container) == Some(NodeType::Text)
            && dom_node_length(rec.tree, end.container).unwrap_or(1) == 0
        {
            let mut cur = rec.tree.parent(end.container);
            if let Some(p) = cur {
                rec.detach_child(p, end.container)?;
            }
            while let Some(anc) = cur {
                if anc == lca || !rec.tree.children(anc).is_empty() {
                    break;
                }
                let is_inline = rec
                    .tree
                    .tag_name(anc)
                    .is_some_and(|t| is_inline_formatting_tag(t) || t.eq_ignore_ascii_case("a"));
                if !is_inline {
                    break;
                }
                let next_parent = rec.tree.parent(anc);
                if let Some(np) = next_parent {
                    rec.detach_child(np, anc)?;
                }
                cur = next_parent;
            }
        }

        Ok(collapse_pt)
    }

    fn cmd_insert_text(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        host: NodeId,
        text: &str,
    ) -> Result<SelectionSnapshot, EditorError> {
        let mut caret = Self::delete_active_selection_if_non_collapsed(rec, selection, host)?;

        // Check if we have pending inline format toggles on a collapsed caret.
        let pending_enable: Vec<InlineFormatKind> = pending_formats
            .iter()
            .filter_map(|(&k, &on)| if on { Some(k) } else { None })
            .collect();

        if !pending_enable.is_empty() && !text.is_empty() {
            // Split text if inside middle of existing text node, then build nested wrappers.
            let (insert_parent, ref_child) = ensure_element_insertion_point(rec, caret)?;
            let mut inner_text = rec.tree.create_text(text);
            let mut top_node = inner_text;
            for &fmt in pending_enable.iter().rev() {
                let wrap = rec.tree.create_element(fmt.primary_tag());
                rec.append_child(wrap, top_node)?;
                top_node = wrap;
            }
            rec.insert_before(insert_parent, top_node, ref_child)?;
            // `inner_text` keeps its NodeId.
            let _ = &mut inner_text;
            pending_formats.clear();
            let bp = DomBoundaryPoint::new(inner_text, char_len(text));
            return Ok(collapsed_snapshot(bp));
        }

        if rec.tree.node_type(caret.container) == Some(NodeType::Text) {
            rec.insert_text_data(caret.container, caret.offset, text)?;
            caret.offset += char_len(text);
            return Ok(collapsed_snapshot(caret));
        }

        // Caret is in an Element: reuse adjacent text node or create a new one.
        let children = rec.tree.children(caret.container);
        if caret.offset > 0
            && let Some(&prev) = children.get(caret.offset - 1)
            && rec.tree.node_type(prev) == Some(NodeType::Text)
        {
            let prev_len = dom_node_length(rec.tree, prev)?;
            rec.insert_text_data(prev, prev_len, text)?;
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(
                prev,
                prev_len + char_len(text),
            )));
        }
        if let Some(&next) = children.get(caret.offset)
            && rec.tree.node_type(next) == Some(NodeType::Text)
        {
            rec.insert_text_data(next, 0, text)?;
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(
                next,
                char_len(text),
            )));
        }

        let ref_child = children.get(caret.offset).copied();
        let tid = rec.tree.create_text(text);
        rec.insert_before(caret.container, tid, ref_child)?;
        Ok(collapsed_snapshot(DomBoundaryPoint::new(
            tid,
            char_len(text),
        )))
    }

    fn cmd_insert_line_break(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        host: NodeId,
        mode: ContentEditableMode,
    ) -> Result<SelectionSnapshot, EditorError> {
        let caret = Self::delete_active_selection_if_non_collapsed(rec, selection, host)?;
        if mode == ContentEditableMode::PlaintextOnly
            || find_ancestor_matching(rec.tree, caret.container, host, is_preformatted_tag).is_some()
        {
            return Self::cmd_insert_text_at(rec, pending_formats, caret, "\n");
        }

        let (parent, ref_child) = ensure_element_insertion_point(rec, caret)?;
        let br = rec.tree.create_element("br");
        rec.insert_before(parent, br, ref_child)?;
        let br_idx = dom_child_index(rec.tree, br).unwrap_or(0);
        Ok(collapsed_snapshot(DomBoundaryPoint::new(parent, br_idx + 1)))
    }

    fn cmd_insert_text_at(
        rec: &mut TxRecorder<'_>,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        caret: DomBoundaryPoint,
        text: &str,
    ) -> Result<SelectionSnapshot, EditorError> {
        pending_formats.clear();
        if rec.tree.node_type(caret.container) == Some(NodeType::Text) {
            rec.insert_text_data(caret.container, caret.offset, text)?;
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(
                caret.container,
                caret.offset + char_len(text),
            )));
        }
        let children = rec.tree.children(caret.container);
        let ref_child = children.get(caret.offset).copied();
        let tid = rec.tree.create_text(text);
        rec.insert_before(caret.container, tid, ref_child)?;
        Ok(collapsed_snapshot(DomBoundaryPoint::new(
            tid,
            char_len(text),
        )))
    }

    fn cmd_insert_paragraph(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        host: NodeId,
        mode: ContentEditableMode,
    ) -> Result<SelectionSnapshot, EditorError> {
        let caret = Self::delete_active_selection_if_non_collapsed(rec, selection, host)?;
        if mode == ContentEditableMode::PlaintextOnly {
            return Self::cmd_insert_text_at(rec, pending_formats, caret, "\n");
        }
        pending_formats.clear();

        // Find enclosing block inside host (excluding host itself).
        let block = find_enclosing_block_in_host(rec.tree, caret.container, host);
        let Some(block_id) = block else {
            // Directly inside host: wrap inline nodes before caret in <p> and remaining in second <p>.
            return Self::split_host_inline_into_paragraphs(rec, host, caret);
        };

        let block_tag = rec
            .tree
            .tag_name(block_id)
            .unwrap_or("p")
            .to_ascii_lowercase();

        // Special case: empty <li> exits the list into a <p>.
        if block_tag == "li"
            && collect_text_content(rec.tree, block_id).is_empty()
            && let Some(list_el) = rec.tree.parent(block_id)
            && let Some(list_parent) = rec.tree.parent(list_el)
        {
            let new_p = rec.tree.create_element("p");
            let next_of_list = rec.tree.get_node(list_el).and_then(|n| n.next_sibling);
            // Split list if there are following <li> items.
            let siblings = rec.tree.children(list_el);
            let pos = siblings.iter().position(|&c| c == block_id).unwrap_or(0);
            let trailing_lis: Vec<NodeId> = siblings[pos + 1..].to_vec();
            rec.detach_child(list_el, block_id)?;
            rec.insert_before(list_parent, new_p, next_of_list)?;
            if !trailing_lis.is_empty() {
                let list_tag = rec.tree.tag_name(list_el).unwrap_or("ul").to_string();
                let new_list = rec.tree.create_element(&list_tag);
                let after_p = rec.tree.get_node(new_p).and_then(|n| n.next_sibling);
                rec.insert_before(list_parent, new_list, after_p)?;
                for li in trailing_lis {
                    rec.append_child(new_list, li)?;
                }
            }
            if rec.tree.children(list_el).is_empty() {
                rec.detach_child(list_parent, list_el)?;
            }
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(new_p, 0)));
        }

        // Check if caret is at end of heading (h1..h6): create <p> instead of another heading.
        let at_end_of_heading = is_heading_tag(&block_tag) && is_point_at_end_of_node(rec.tree, caret, block_id);
        if at_end_of_heading
            && let Some(parent) = rec.tree.parent(block_id)
        {
            let next_sib = rec.tree.get_node(block_id).and_then(|n| n.next_sibling);
            let new_p = rec.tree.create_element("p");
            rec.insert_before(parent, new_p, next_sib)?;
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(new_p, 0)));
        }

        // General block split at `caret`.
        let new_block_tag = if block_tag == "li" {
            "li"
        } else if is_heading_tag(&block_tag) || block_tag == "div" || block_tag == "p" {
            block_tag.as_str()
        } else {
            "p"
        };

        let new_block = rec.tree.create_element(new_block_tag);
        let block_parent = rec.tree.parent(block_id).unwrap_or(host);
        let after_block = rec.tree.get_node(block_id).and_then(|n| n.next_sibling);
        rec.insert_before(block_parent, new_block, after_block)?;

        // Split inline chain from caret up to block_id, moving trailing content into new_block.
        let new_caret = split_node_chain_at_point(rec, caret, block_id, new_block)?;
        Ok(collapsed_snapshot(new_caret))
    }

    fn split_host_inline_into_paragraphs(
        rec: &mut TxRecorder<'_>,
        host: NodeId,
        caret: DomBoundaryPoint,
    ) -> Result<SelectionSnapshot, EditorError> {
        let p1 = rec.tree.create_element("p");
        let p2 = rec.tree.create_element("p");

        let (split_parent, ref_after_caret) = ensure_element_insertion_point(rec, caret)?;
        // Move existing children of host into p1 / p2 around split point.
        let kids = rec.tree.children(host);
        let split_pos = if split_parent == host {
            ref_after_caret
                .and_then(|rc| kids.iter().position(|&c| c == rc))
                .unwrap_or(kids.len())
        } else {
            kids.iter()
                .position(|&c| rec.tree.is_inclusive_ancestor(c, split_parent))
                .map_or(kids.len(), |i| i + 1)
        };

        rec.append_child(host, p1)?;
        rec.append_child(host, p2)?;
        for &k in &kids[..split_pos] {
            if !rec.tree.tag_name(k).is_some_and(is_block_tag) {
                rec.append_child(p1, k)?;
            }
        }
        for &k in &kids[split_pos..] {
            if !rec.tree.tag_name(k).is_some_and(is_block_tag) {
                rec.append_child(p2, k)?;
            }
        }
        let target = collect_text_nodes(rec.tree, p2)
            .into_iter()
            .next()
            .map_or(DomBoundaryPoint::new(p2, 0), |t| DomBoundaryPoint::new(t, 0));
        Ok(collapsed_snapshot(target))
    }

    fn cmd_delete_direction(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        host: NodeId,
        forward: bool,
    ) -> Result<SelectionSnapshot, EditorError> {
        pending_formats.clear();
        let range_id = selection
            .active_range_id()
            .ok_or(EditorError::NoSelection)?;
        let range = *rec
            .registry
            .get(range_id)
            .ok_or(EditorError::NoSelection)?;

        if !range.collapsed() {
            let bp = Self::delete_active_selection_if_non_collapsed(rec, selection, host)?;
            return Ok(collapsed_snapshot(bp));
        }

        let caret = range.start();

        // Case A: Collapsed inside Text node with room to delete in the requested direction.
        if let Some(NodeData::Text(s)) = rec.tree.get_node(caret.container).map(|n| &n.data) {
            let chars: Vec<char> = s.chars().collect();
            if !forward && caret.offset > 0 {
                let prev = prev_grapheme_offset(&chars, caret.offset);
                rec.delete_text_data(caret.container, prev, caret.offset - prev)?;
                return Ok(collapsed_snapshot(DomBoundaryPoint::new(
                    caret.container,
                    prev,
                )));
            }
            if forward && caret.offset < chars.len() {
                let next = next_grapheme_offset(&chars, caret.offset);
                rec.delete_text_data(caret.container, caret.offset, next - caret.offset)?;
                return Ok(collapsed_snapshot(caret));
            }
        }

        // Case B: Collapsed inside an Element or at the boundary of a Text node.
        if !forward {
            // Check preceding sibling/node in same block first.
            if let Some(prev_target) = find_adjacent_leaf_in_same_block(rec.tree, caret, host, false)
            {
                match prev_target {
                    AdjacentLeaf::Br(br_id) => {
                        if let Some(p) = rec.tree.parent(br_id) {
                            let idx = dom_child_index(rec.tree, br_id).unwrap_or(0);
                            rec.detach_child(p, br_id)?;
                            return Ok(collapsed_snapshot(DomBoundaryPoint::new(p, idx)));
                        }
                    }
                    AdjacentLeaf::TextEnd(tid, len) if len > 0 => {
                        let chars: Vec<char> = match rec.tree.get_node(tid).map(|n| &n.data) {
                            Some(NodeData::Text(s)) => s.chars().collect(),
                            _ => Vec::new(),
                        };
                        let prev = prev_grapheme_offset(&chars, chars.len());
                        rec.delete_text_data(tid, prev, chars.len() - prev)?;
                        return Ok(collapsed_snapshot(DomBoundaryPoint::new(tid, prev)));
                    }
                    _ => {}
                }
            }

            // At start of a block: check outdenting <li> or merging with previous sibling block.
            if let Some(cur_block) = find_enclosing_block_in_host(rec.tree, caret.container, host) {
                if rec
                    .tree
                    .tag_name(cur_block)
                    .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                    && let Some(list_el) = rec.tree.parent(cur_block)
                    && rec.tree.children(list_el).first() == Some(&cur_block)
                {
                    rec.change_tag_name(cur_block, "p")?;
                    if let Some(list_parent) = rec.tree.parent(list_el) {
                        rec.insert_before(list_parent, cur_block, Some(list_el))?;
                        if rec.tree.children(list_el).is_empty() {
                            rec.detach_child(list_parent, list_el)?;
                        }
                        return Ok(collapsed_snapshot(caret));
                    }
                }
                if let Some(prev_block) = find_previous_block_in_host(rec.tree, cur_block, host) {
                    let merge_pt = merge_blocks(rec, prev_block, cur_block)?;
                    return Ok(collapsed_snapshot(merge_pt));
                }
            }
        } else {
            if let Some(next_target) = find_adjacent_leaf_in_same_block(rec.tree, caret, host, true)
            {
                match next_target {
                    AdjacentLeaf::Br(br_id) => {
                        if let Some(p) = rec.tree.parent(br_id) {
                            let idx = dom_child_index(rec.tree, br_id).unwrap_or(0);
                            rec.detach_child(p, br_id)?;
                            return Ok(collapsed_snapshot(DomBoundaryPoint::new(p, idx)));
                        }
                    }
                    AdjacentLeaf::TextStart(tid, len) if len > 0 => {
                        let chars: Vec<char> = match rec.tree.get_node(tid).map(|n| &n.data) {
                            Some(NodeData::Text(s)) => s.chars().collect(),
                            _ => Vec::new(),
                        };
                        let next = next_grapheme_offset(&chars, 0);
                        rec.delete_text_data(tid, 0, next)?;
                        return Ok(collapsed_snapshot(DomBoundaryPoint::new(tid, 0)));
                    }
                    _ => {}
                }
            }

            if let Some(cur_block) = find_enclosing_block_in_host(rec.tree, caret.container, host)
                && let Some(next_block) = find_next_block_in_host(rec.tree, cur_block, host)
            {
                let merge_pt = merge_blocks(rec, cur_block, next_block)?;
                return Ok(collapsed_snapshot(merge_pt));
            }
        }

        Ok(collapsed_snapshot(caret))
    }

    fn cmd_format_block(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
        raw_tag: &str,
    ) -> Result<SelectionSnapshot, EditorError> {
        let tag = raw_tag
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_ascii_lowercase();
        let allowed = matches!(
            tag.as_str(),
            "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre" | "address"
        );
        if !allowed {
            return Err(EditorError::InvalidCommandArgument(format!(
                "unsupported formatBlock tag '{raw_tag}'"
            )));
        }

        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;
        let before_snap = selection.snapshot(rec.registry);

        let blocks = collect_blocks_in_range(rec.tree, &range, host);
        if blocks.is_empty() {
            // Wrap inline children of host in `<tag>`.
            let wrapper = rec.tree.create_element(&tag);
            let kids = rec.tree.children(host);
            rec.append_child(host, wrapper)?;
            for k in kids {
                if !rec.tree.tag_name(k).is_some_and(is_block_tag) {
                    rec.append_child(wrapper, k)?;
                }
            }
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(wrapper, 0)));
        }

        if tag == "blockquote" {
            let first_block = blocks[0];
            let already_quoted = find_ancestor_matching(rec.tree, first_block, host, |t| {
                t.eq_ignore_ascii_case("blockquote")
            });
            if already_quoted.is_none() {
                let parent = rec.tree.parent(first_block).unwrap_or(host);
                let quote = rec.tree.create_element("blockquote");
                rec.insert_before(parent, quote, Some(first_block))?;
                for blk in blocks {
                    rec.append_child(quote, blk)?;
                }
            }
        } else {
            for blk in blocks {
                rec.change_tag_name(blk, &tag)?;
            }
        }

        Ok(before_snap)
    }

    fn cmd_toggle_inline_format(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        host: NodeId,
        kind: InlineFormatKind,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;

        if range.collapsed() {
            let currently_on = pending_formats.get(&kind).copied().unwrap_or_else(|| {
                find_ancestor_matching(rec.tree, range.start_container(), host, |t| {
                    kind.matches_tag(t)
                })
                .is_some()
            });
            pending_formats.insert(kind, !currently_on);
            return Ok(selection.snapshot(rec.registry));
        }

        let is_currently_formatted = is_range_fully_formatted(rec.tree, &range, host, kind);
        let text_slices = isolate_selected_text_nodes(rec, &range)?;
        if text_slices.is_empty() {
            return Ok(selection.snapshot(rec.registry));
        }

        if is_currently_formatted {
            // Unwrap/split formatting wrappers around each selected text node.
            for &tid in &text_slices {
                unwrap_inline_format_around_text(rec, tid, host, kind)?;
            }
        } else {
            // Wrap each selected text node not already inside `kind` with `<tag>`.
            for &tid in &text_slices {
                let already =
                    find_ancestor_matching(rec.tree, tid, host, |t| kind.matches_tag(t)).is_some();
                if !already
                    && let Some(parent) = rec.tree.parent(tid)
                {
                    let wrapper = rec.tree.create_element(kind.primary_tag());
                    rec.insert_before(parent, wrapper, Some(tid))?;
                    rec.append_child(wrapper, tid)?;
                }
            }
        }

        let first = text_slices[0];
        let last = text_slices[text_slices.len() - 1];
        let last_len = dom_node_length(rec.tree, last)?;
        Ok(range_snapshot(
            DomBoundaryPoint::new(first, 0),
            DomBoundaryPoint::new(last, last_len),
        ))
    }

    fn cmd_toggle_list(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
        target_list_tag: &str,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;
        let before_snap = selection.snapshot(rec.registry);

        let blocks = collect_blocks_in_range(rec.tree, &range, host);
        if blocks.is_empty() {
            // Wrap host's inline children in <ol|ul><li>...</li></ol|ul>.
            let list = rec.tree.create_element(target_list_tag);
            let li = rec.tree.create_element("li");
            let kids = rec.tree.children(host);
            rec.append_child(host, list)?;
            rec.append_child(list, li)?;
            for k in kids {
                if !rec.tree.tag_name(k).is_some_and(is_block_tag) {
                    rec.append_child(li, k)?;
                }
            }
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(li, 0)));
        }

        // Check if blocks are already <li> inside lists.
        let all_lis = blocks
            .iter()
            .all(|&b| rec.tree.tag_name(b).is_some_and(|t| t.eq_ignore_ascii_case("li")));

        if all_lis {
            let enclosing_lists: Vec<NodeId> = blocks
                .iter()
                .filter_map(|&b| rec.tree.parent(b))
                .filter(|&p| rec.tree.tag_name(p).is_some_and(is_list_container_tag))
                .collect();
            let all_same_type = !enclosing_lists.is_empty()
                && enclosing_lists.iter().all(|&l| {
                    rec.tree
                        .tag_name(l)
                        .is_some_and(|t| t.eq_ignore_ascii_case(target_list_tag))
                });

            if all_same_type {
                // Unwrap <li>s back to <p>s (splitting list if partial).
                for li in blocks {
                    let Some(list_el) = rec.tree.parent(li) else {
                        continue;
                    };
                    let Some(list_parent) = rec.tree.parent(list_el) else {
                        continue;
                    };
                    let all_children = rec.tree.children(list_el);
                    let pos = all_children.iter().position(|&c| c == li).unwrap_or(0);
                    let trailing: Vec<NodeId> = all_children[pos + 1..].to_vec();
                    let next_of_list = rec.tree.get_node(list_el).and_then(|n| n.next_sibling);

                    rec.change_tag_name(li, "p")?;
                    rec.insert_before(list_parent, li, next_of_list)?;

                    if !trailing.is_empty() {
                        let list_tag = rec
                            .tree
                            .tag_name(list_el)
                            .unwrap_or(target_list_tag)
                            .to_string();
                        let new_list = rec.tree.create_element(&list_tag);
                        let after_p = rec.tree.get_node(li).and_then(|n| n.next_sibling);
                        rec.insert_before(list_parent, new_list, after_p)?;
                        for t_li in trailing {
                            rec.append_child(new_list, t_li)?;
                        }
                    }
                    if rec.tree.children(list_el).is_empty() {
                        rec.detach_child(list_parent, list_el)?;
                    }
                }
                return Ok(before_snap);
            } else {
                // Convert list container tag (<ol> <-> <ul>).
                let mut seen = HashSet::new();
                for list_el in enclosing_lists {
                    if seen.insert(list_el) {
                        rec.change_tag_name(list_el, target_list_tag)?;
                    }
                }
                return Ok(before_snap);
            }
        }

        // Convert selected non-list blocks into a single <ol|ul> with <li> items.
        let first_block = blocks[0];
        let parent = rec.tree.parent(first_block).unwrap_or(host);
        let list_el = rec.tree.create_element(target_list_tag);
        rec.insert_before(parent, list_el, Some(first_block))?;
        for blk in blocks {
            rec.change_tag_name(blk, "li")?;
            rec.append_child(list_el, blk)?;
        }

        Ok(before_snap)
    }

    fn cmd_indent(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;
        let before_snap = selection.snapshot(rec.registry);
        let blocks = collect_blocks_in_range(rec.tree, &range, host);
        if blocks.is_empty() {
            return Ok(before_snap);
        }

        let all_lis = blocks
            .iter()
            .all(|&b| rec.tree.tag_name(b).is_some_and(|t| t.eq_ignore_ascii_case("li")));

        if all_lis {
            for li in blocks {
                let Some(parent_list) = rec.tree.parent(li) else {
                    continue;
                };
                let Some(prev_li) = rec.tree.get_node(li).and_then(|n| n.prev_sibling) else {
                    continue;
                };
                if !rec
                    .tree
                    .tag_name(prev_li)
                    .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                {
                    continue;
                }
                let list_tag = rec
                    .tree
                    .tag_name(parent_list)
                    .unwrap_or("ul")
                    .to_string();
                let sub_list = match rec
                    .tree
                    .children(prev_li)
                    .into_iter()
                    .rfind(|&c| rec.tree.tag_name(c).is_some_and(is_list_container_tag))
                {
                    Some(existing) => existing,
                    None => {
                        let created = rec.tree.create_element(&list_tag);
                        rec.append_child(prev_li, created)?;
                        created
                    }
                };
                rec.append_child(sub_list, li)?;
            }
            return Ok(before_snap);
        }

        let first = blocks[0];
        let parent = rec.tree.parent(first).unwrap_or(host);
        let bq = rec.tree.create_element("blockquote");
        rec.insert_before(parent, bq, Some(first))?;
        for blk in blocks {
            rec.append_child(bq, blk)?;
        }
        Ok(before_snap)
    }

    fn cmd_outdent(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;
        let before_snap = selection.snapshot(rec.registry);
        let blocks = collect_blocks_in_range(rec.tree, &range, host);

        for blk in blocks {
            if rec
                .tree
                .tag_name(blk)
                .is_some_and(|t| t.eq_ignore_ascii_case("li"))
            {
                let Some(list_el) = rec.tree.parent(blk) else {
                    continue;
                };
                let Some(list_parent) = rec.tree.parent(list_el) else {
                    continue;
                };
                if rec
                    .tree
                    .tag_name(list_parent)
                    .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                {
                    // Nested list inside an <li>: lift blk right after list_parent in outer list.
                    if let Some(outer_list) = rec.tree.parent(list_parent) {
                        let after_parent_li =
                            rec.tree.get_node(list_parent).and_then(|n| n.next_sibling);
                        rec.insert_before(outer_list, blk, after_parent_li)?;
                        if rec.tree.children(list_el).is_empty() {
                            rec.detach_child(list_parent, list_el)?;
                        }
                    }
                } else {
                    // Top-level list item: convert to <p> out of list.
                    let next_of_list = rec.tree.get_node(list_el).and_then(|n| n.next_sibling);
                    rec.change_tag_name(blk, "p")?;
                    rec.insert_before(list_parent, blk, next_of_list)?;
                    if rec.tree.children(list_el).is_empty() {
                        rec.detach_child(list_parent, list_el)?;
                    }
                }
            } else if let Some(bq) = find_ancestor_matching(rec.tree, blk, host, |t| {
                t.eq_ignore_ascii_case("blockquote")
            }) && let Some(bq_parent) = rec.tree.parent(bq)
            {
                let next_of_bq = rec.tree.get_node(bq).and_then(|n| n.next_sibling);
                rec.insert_before(bq_parent, blk, next_of_bq)?;
                if rec.tree.children(bq).is_empty() {
                    rec.detach_child(bq_parent, bq)?;
                }
            }
        }

        Ok(before_snap)
    }

    fn cmd_create_link(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        sanitizer: &HtmlSanitizer,
        host: NodeId,
        url: &str,
        title: Option<&str>,
    ) -> Result<SelectionSnapshot, EditorError> {
        if !sanitizer.is_safe_url(url) {
            return Err(EditorError::InvalidCommandArgument(format!(
                "unsafe link URL rejected: '{url}'"
            )));
        }
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;

        if range.collapsed() {
            if let Some(existing_a) = find_ancestor_matching(rec.tree, range.start_container(), host, |t| {
                t.eq_ignore_ascii_case("a")
            }) {
                rec.set_attribute(existing_a, "href", Some(url))?;
                if let Some(t) = title {
                    rec.set_attribute(existing_a, "title", Some(t))?;
                }
                return Ok(selection.snapshot(rec.registry));
            }
            let (parent, ref_child) = ensure_element_insertion_point(rec, range.start())?;
            let a = rec.tree.create_element("a");
            rec.set_attribute(a, "href", Some(url))?;
            if let Some(t) = title {
                rec.set_attribute(a, "title", Some(t))?;
            }
            let txt = rec.tree.create_text(url);
            rec.append_child(a, txt)?;
            rec.insert_before(parent, a, ref_child)?;
            return Ok(collapsed_snapshot(DomBoundaryPoint::new(txt, char_len(url))));
        }

        let text_slices = isolate_selected_text_nodes(rec, &range)?;
        if text_slices.is_empty() {
            return Ok(selection.snapshot(rec.registry));
        }

        for &tid in &text_slices {
            unwrap_tag_around_text(rec, tid, host, "a")?;
            if let Some(parent) = rec.tree.parent(tid) {
                let a = rec.tree.create_element("a");
                rec.set_attribute(a, "href", Some(url))?;
                if let Some(t) = title {
                    rec.set_attribute(a, "title", Some(t))?;
                }
                rec.insert_before(parent, a, Some(tid))?;
                rec.append_child(a, tid)?;
            }
        }

        let first = text_slices[0];
        let last = text_slices[text_slices.len() - 1];
        let last_len = dom_node_length(rec.tree, last)?;
        Ok(range_snapshot(
            DomBoundaryPoint::new(first, 0),
            DomBoundaryPoint::new(last, last_len),
        ))
    }

    fn cmd_unlink(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;

        if range.collapsed() {
            if let Some(a_node) = find_ancestor_matching(rec.tree, range.start_container(), host, |t| {
                t.eq_ignore_ascii_case("a")
            }) {
                let snap = selection.snapshot(rec.registry);
                rec.unwrap_element(a_node)?;
                return Ok(snap);
            }
            return Ok(selection.snapshot(rec.registry));
        }

        let text_slices = isolate_selected_text_nodes(rec, &range)?;
        if text_slices.is_empty() {
            return Ok(selection.snapshot(rec.registry));
        }
        for &tid in &text_slices {
            unwrap_tag_around_text(rec, tid, host, "a")?;
        }
        let first = text_slices[0];
        let last = text_slices[text_slices.len() - 1];
        let last_len = dom_node_length(rec.tree, last)?;
        Ok(range_snapshot(
            DomBoundaryPoint::new(first, 0),
            DomBoundaryPoint::new(last, last_len),
        ))
    }

    fn cmd_remove_format(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        host: NodeId,
    ) -> Result<SelectionSnapshot, EditorError> {
        let range = *rec
            .registry
            .get(selection.active_range_id().ok_or(EditorError::NoSelection)?)
            .ok_or(EditorError::NoSelection)?;
        if range.collapsed() {
            return Ok(selection.snapshot(rec.registry));
        }
        let text_slices = isolate_selected_text_nodes(rec, &range)?;
        if text_slices.is_empty() {
            return Ok(selection.snapshot(rec.registry));
        }
        for &tid in &text_slices {
            unwrap_all_inline_formats_around_text(rec, tid, host)?;
        }
        let first = text_slices[0];
        let last = text_slices[text_slices.len() - 1];
        let last_len = dom_node_length(rec.tree, last)?;
        Ok(range_snapshot(
            DomBoundaryPoint::new(first, 0),
            DomBoundaryPoint::new(last, last_len),
        ))
    }

    fn cmd_paste_html(
        rec: &mut TxRecorder<'_>,
        selection: &SelectionModel,
        pending_formats: &mut BTreeMap<InlineFormatKind, bool>,
        sanitizer: &HtmlSanitizer,
        host: NodeId,
        html: &str,
    ) -> Result<SelectionSnapshot, EditorError> {
        pending_formats.clear();
        let caret = Self::delete_active_selection_if_non_collapsed(rec, selection, host)?;
        let frag = sanitizer
            .sanitize_to_fragment(rec.tree, html)
            .map_err(|e| EditorError::InvalidCommandArgument(format!("invalid pasted HTML: {e}")))?;

        let children = rec.tree.children(frag);
        if children.is_empty() {
            return Ok(collapsed_snapshot(caret));
        }

        let (insert_parent, ref_child) = ensure_element_insertion_point(rec, caret)?;
        let mut last_inserted = None;
        for child in children {
            rec.insert_before(insert_parent, child, ref_child)?;
            last_inserted = Some(child);
        }

        let end_pt = if let Some(last) = last_inserted {
            let leaf = deepest_last_descendant(rec.tree, last);
            if rec.tree.node_type(leaf) == Some(NodeType::Text) {
                DomBoundaryPoint::new(leaf, dom_node_length(rec.tree, leaf)?)
            } else if let Some(p) = rec.tree.parent(last) {
                let idx = dom_child_index(rec.tree, last).unwrap_or(0);
                DomBoundaryPoint::new(p, idx + 1)
            } else {
                caret
            }
        } else {
            caret
        };
        Ok(collapsed_snapshot(end_pt))
    }
}

// --- Editing Structural Helpers ---

fn is_rich_only_command(cmd: &EditCommand) -> bool {
    matches!(
        cmd,
        EditCommand::FormatBlock(_)
            | EditCommand::Bold
            | EditCommand::Italic
            | EditCommand::Underline
            | EditCommand::Strikethrough
            | EditCommand::Subscript
            | EditCommand::Superscript
            | EditCommand::Indent
            | EditCommand::Outdent
            | EditCommand::InsertOrderedList
            | EditCommand::InsertUnorderedList
            | EditCommand::CreateLink { .. }
            | EditCommand::Unlink
            | EditCommand::RemoveFormat
            | EditCommand::PasteHtml(_)
    )
}

fn collapsed_snapshot(bp: DomBoundaryPoint) -> SelectionSnapshot {
    SelectionSnapshot {
        ranges: vec![(bp, bp)],
        direction: SelectionDirection::None,
        active_index: 0,
    }
}

fn range_snapshot(start: DomBoundaryPoint, end: DomBoundaryPoint) -> SelectionSnapshot {
    SelectionSnapshot {
        ranges: vec![(start, end)],
        direction: SelectionDirection::Forward,
        active_index: 0,
    }
}

fn find_ancestor_matching<F>(
    tree: &DomTree,
    start: NodeId,
    stop_at_exclusive: NodeId,
    pred: F,
) -> Option<NodeId>
where
    F: Fn(&str) -> bool,
{
    let mut cur = Some(start);
    while let Some(id) = cur {
        if id == stop_at_exclusive {
            break;
        }
        if let Some(tag) = tree.tag_name(id)
            && pred(tag)
        {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

fn find_enclosing_block_in_host(tree: &DomTree, node: NodeId, host: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if id == host {
            return None;
        }
        if let Some(tag) = tree.tag_name(id)
            && is_block_tag(tag)
            && !is_list_container_tag(tag)
        {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

fn collect_blocks_in_range(tree: &DomTree, range: &LiveDomRange, host: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if range.collapsed() {
        if let Some(blk) = find_enclosing_block_in_host(tree, range.start_container(), host) {
            out.push(blk);
        }
        return out;
    }

    let texts = collect_text_nodes(tree, host);
    for tid in texts {
        if range.intersects_node(tree, tid).unwrap_or(false)
            && let Some(blk) = find_enclosing_block_in_host(tree, tid, host)
            && seen.insert(blk)
        {
            out.push(blk);
        }
    }

    if out.is_empty()
        && let Some(blk) = find_enclosing_block_in_host(tree, range.start_container(), host)
    {
        out.push(blk);
    }
    out
}

fn is_point_at_end_of_node(tree: &DomTree, pt: DomBoundaryPoint, ancestor: NodeId) -> bool {
    let last = deepest_last_descendant(tree, ancestor);
    if pt.container == ancestor {
        return pt.offset >= tree.children(ancestor).len();
    }
    if pt.container == last {
        let len = dom_node_length(tree, last).unwrap_or(0);
        return pt.offset >= len;
    }
    false
}

/// Ensures an Element insertion point `(parent, ref_child)` at `caret` by splitting a `Text`
/// node if `caret` sits strictly inside it.
fn ensure_element_insertion_point(
    rec: &mut TxRecorder<'_>,
    caret: DomBoundaryPoint,
) -> Result<(NodeId, Option<NodeId>), EditorError> {
    match rec.tree.node_type(caret.container) {
        Some(NodeType::Text) => {
            let parent = rec.tree.parent(caret.container).ok_or_else(|| {
                EditorError::Range(DomRangeError::HierarchyRequestError(
                    "Text node has no parent".into(),
                ))
            })?;
            let len = dom_node_length(rec.tree, caret.container)?;
            if caret.offset == 0 {
                Ok((parent, Some(caret.container)))
            } else if caret.offset >= len {
                let next_sib = rec.tree.get_node(caret.container).and_then(|n| n.next_sibling);
                Ok((parent, next_sib))
            } else {
                let tail = rec.split_text(caret.container, caret.offset)?;
                Ok((parent, Some(tail)))
            }
        }
        Some(NodeType::Element | NodeType::Document) => {
            let kids = rec.tree.children(caret.container);
            let ref_child = kids.get(caret.offset).copied();
            Ok((caret.container, ref_child))
        }
        _ => Err(EditorError::Range(DomRangeError::InvalidNodeTypeError(
            "invalid caret container".into(),
        ))),
    }
}

/// Splits nodes along the ancestor path from `caret` up to `left_block` (exclusive),
/// moving the right half into `right_block` and returning the caret at the start of `right_block`.
fn split_node_chain_at_point(
    rec: &mut TxRecorder<'_>,
    caret: DomBoundaryPoint,
    left_block: NodeId,
    right_block: NodeId,
) -> Result<DomBoundaryPoint, EditorError> {
    let (mut cur_parent, mut move_from_child) = ensure_element_insertion_point(rec, caret)?;

    // Build path from cur_parent up to left_block.
    let mut chain = Vec::new();
    let mut walk = Some(cur_parent);
    while let Some(id) = walk {
        chain.push(id);
        if id == left_block {
            break;
        }
        walk = rec.tree.parent(id);
    }

    let mut right_target_first: Option<NodeId> = None;

    for &ancestor in &chain {
        let kids = rec.tree.children(ancestor);
        let split_idx = match move_from_child {
            Some(c) => kids.iter().position(|&k| k == c).unwrap_or(kids.len()),
            None => kids.len(),
        };
        let trailing: Vec<NodeId> = kids[split_idx..].to_vec();

        if ancestor == left_block {
            for k in trailing {
                rec.append_child(right_block, k)?;
            }
            if let Some(first_moved) = right_target_first {
                let leaf = deepest_first_descendant(rec.tree, first_moved);
                if rec.tree.node_type(leaf) == Some(NodeType::Text) {
                    return Ok(DomBoundaryPoint::new(leaf, 0));
                }
                return Ok(DomBoundaryPoint::new(first_moved, 0));
            }
            if let Some(first_child) = rec.tree.children(right_block).into_iter().next() {
                let leaf = deepest_first_descendant(rec.tree, first_child);
                if rec.tree.node_type(leaf) == Some(NodeType::Text) {
                    return Ok(DomBoundaryPoint::new(leaf, 0));
                }
            }
            return Ok(DomBoundaryPoint::new(right_block, 0));
        } else {
            // Inline ancestor inside left_block: clone shallow wrapper and move trailing children into it.
            let shallow_right = clone_single_dom_node(rec.tree, ancestor)?;
            let parent_of_anc = rec.tree.parent(ancestor).unwrap_or(left_block);
            let after_anc = rec.tree.get_node(ancestor).and_then(|n| n.next_sibling);
            rec.insert_before(parent_of_anc, shallow_right, after_anc)?;
            for k in trailing {
                rec.append_child(shallow_right, k)?;
            }
            if right_target_first.is_none() {
                right_target_first = Some(shallow_right);
            }
            cur_parent = parent_of_anc;
            move_from_child = Some(shallow_right);
            let _ = cur_parent;
        }
    }

    Ok(DomBoundaryPoint::new(right_block, 0))
}

enum AdjacentLeaf {
    Br(NodeId),
    TextStart(NodeId, usize),
    TextEnd(NodeId, usize),
}

fn find_adjacent_leaf_in_same_block(
    tree: &DomTree,
    caret: DomBoundaryPoint,
    host: NodeId,
    forward: bool,
) -> Option<AdjacentLeaf> {
    let cur_block = find_enclosing_block_in_host(tree, caret.container, host);
    let mut node = caret.container;

    if tree.node_type(node) == Some(NodeType::Element) {
        let kids = tree.children(node);
        if forward {
            if let Some(&child) = kids.get(caret.offset) {
                let leaf = deepest_first_descendant(tree, child);
                if tree.tag_name(leaf).is_some_and(|t| t.eq_ignore_ascii_case("br")) {
                    return Some(AdjacentLeaf::Br(leaf));
                }
                if tree.node_type(leaf) == Some(NodeType::Text) {
                    let len = dom_node_length(tree, leaf).ok()?;
                    return Some(AdjacentLeaf::TextStart(leaf, len));
                }
            }
        } else if caret.offset > 0
            && let Some(&child) = kids.get(caret.offset - 1)
        {
            let leaf = deepest_last_descendant(tree, child);
            if tree.tag_name(leaf).is_some_and(|t| t.eq_ignore_ascii_case("br")) {
                return Some(AdjacentLeaf::Br(leaf));
            }
            if tree.node_type(leaf) == Some(NodeType::Text) {
                let len = dom_node_length(tree, leaf).ok()?;
                return Some(AdjacentLeaf::TextEnd(leaf, len));
            }
        }
    }

    loop {
        let candidate = if forward {
            preorder_next(tree, node, host)?
        } else {
            preorder_prev(tree, node, host)?
        };
        if find_enclosing_block_in_host(tree, candidate, host) != cur_block {
            return None;
        }
        if tree
            .tag_name(candidate)
            .is_some_and(|t| t.eq_ignore_ascii_case("br"))
        {
            return Some(AdjacentLeaf::Br(candidate));
        }
        if tree.node_type(candidate) == Some(NodeType::Text) {
            let len = dom_node_length(tree, candidate).ok()?;
            if len > 0 {
                return Some(if forward {
                    AdjacentLeaf::TextStart(candidate, len)
                } else {
                    AdjacentLeaf::TextEnd(candidate, len)
                });
            }
        }
        node = candidate;
    }
}

fn find_previous_block_in_host(
    tree: &DomTree,
    cur_block: NodeId,
    host: NodeId,
) -> Option<NodeId> {
    let mut blocks = Vec::new();
    collect_blocks_pre_order(tree, host, host, &mut blocks);
    let pos = blocks.iter().position(|&b| b == cur_block)?;
    if pos > 0 {
        Some(blocks[pos - 1])
    } else {
        None
    }
}

fn find_next_block_in_host(tree: &DomTree, cur_block: NodeId, host: NodeId) -> Option<NodeId> {
    let mut blocks = Vec::new();
    collect_blocks_pre_order(tree, host, host, &mut blocks);
    let pos = blocks.iter().position(|&b| b == cur_block)?;
    blocks.get(pos + 1).copied()
}

fn collect_blocks_pre_order(
    tree: &DomTree,
    node: NodeId,
    host: NodeId,
    out: &mut Vec<NodeId>,
) {
    for child in tree.children(node) {
        if let Some(tag) = tree.tag_name(child)
            && is_block_tag(tag)
            && !is_list_container_tag(tag)
            && child != host
        {
            out.push(child);
        }
        collect_blocks_pre_order(tree, child, host, out);
    }
}

fn merge_blocks(
    rec: &mut TxRecorder<'_>,
    keep_block: NodeId,
    drop_block: NodeId,
) -> Result<DomBoundaryPoint, EditorError> {
    let keep_last = rec.tree.get_node(keep_block).and_then(|n| n.last_child);
    let merge_caret = match keep_last {
        Some(last_child) => {
            let leaf = deepest_last_descendant(rec.tree, last_child);
            if rec.tree.node_type(leaf) == Some(NodeType::Text) {
                DomBoundaryPoint::new(leaf, dom_node_length(rec.tree, leaf)?)
            } else {
                DomBoundaryPoint::new(keep_block, rec.tree.children(keep_block).len())
            }
        }
        None => DomBoundaryPoint::new(keep_block, 0),
    };

    let trailing = rec.tree.children(drop_block);
    for child in trailing {
        rec.append_child(keep_block, child)?;
    }
    if let Some(p) = rec.tree.parent(drop_block) {
        rec.detach_child(p, drop_block)?;
    }
    Ok(merge_caret)
}

fn is_range_fully_formatted(
    tree: &DomTree,
    range: &LiveDomRange,
    host: NodeId,
    kind: InlineFormatKind,
) -> bool {
    let texts = collect_text_nodes(tree, host);
    let mut saw_any = false;
    for tid in texts {
        if range.intersects_node(tree, tid).unwrap_or(false) {
            let text_len = dom_node_length(tree, tid).unwrap_or(0);
            if text_len == 0 {
                continue;
            }
            // Skip zero-length boundary intersections at end of start node or start of end node.
            if tid == range.start_container() && range.start_offset() >= text_len {
                continue;
            }
            if tid == range.end_container() && range.end_offset() == 0 {
                continue;
            }
            saw_any = true;
            if find_ancestor_matching(tree, tid, host, |t| kind.matches_tag(t)).is_none() {
                return false;
            }
        }
    }
    saw_any
}

/// Splits boundary `Text` nodes at `range.start` and `range.end` so every returned `NodeId`
/// is a `Text` node completely inside the selection.
fn isolate_selected_text_nodes(
    rec: &mut TxRecorder<'_>,
    range: &LiveDomRange,
) -> Result<Vec<NodeId>, EditorError> {
    if range.collapsed() {
        return Ok(Vec::new());
    }
    let start = range.start();
    let end = range.end();

    if start.container == end.container
        && rec.tree.node_type(start.container) == Some(NodeType::Text)
    {
        let len = dom_node_length(rec.tree, start.container)?;
        let mut target = start.container;
        if end.offset < len {
            let _tail = rec.split_text(target, end.offset)?;
        }
        if start.offset > 0 {
            target = rec.split_text(target, start.offset)?;
        }
        return Ok(vec![target]);
    }

    let lca = range
        .common_ancestor_container(rec.tree)
        .ok_or(DomRangeError::WrongDocumentError)?;
    let all_texts = collect_text_nodes(rec.tree, lca);
    let mut intersected: Vec<NodeId> = all_texts
        .into_iter()
        .filter(|&t| range.intersects_node(rec.tree, t).unwrap_or(false))
        .collect();

    if intersected.is_empty() {
        return Ok(Vec::new());
    }

    // Handle start boundary text split.
    if start.container == intersected[0] && start.offset > 0 {
        let len = dom_node_length(rec.tree, start.container)?;
        if start.offset < len {
            let right = rec.split_text(start.container, start.offset)?;
            intersected[0] = right;
        } else {
            intersected.remove(0);
        }
    }

    if intersected.is_empty() {
        return Ok(Vec::new());
    }

    // Handle end boundary text split.
    let last_idx = intersected.len() - 1;
    if end.container == intersected[last_idx] {
        if end.offset == 0 {
            intersected.pop();
        } else {
            let len = dom_node_length(rec.tree, end.container)?;
            if end.offset < len {
                let _tail = rec.split_text(end.container, end.offset)?;
            }
        }
    }

    Ok(intersected)
}

/// Removes an ancestor inline formatting element around `text_id` without altering sibling text
/// inside that formatting element (splitting the formatting wrapper into prefix/suffix clones).
fn unwrap_inline_format_around_text(
    rec: &mut TxRecorder<'_>,
    text_id: NodeId,
    host: NodeId,
    kind: InlineFormatKind,
) -> Result<(), EditorError> {
    while let Some(fmt_el) = find_ancestor_matching(rec.tree, text_id, host, |t| kind.matches_tag(t))
    {
        split_wrapper_around_descendant_node(rec, fmt_el, text_id)?;
        rec.unwrap_element(fmt_el)?;
    }
    Ok(())
}

fn unwrap_tag_around_text(
    rec: &mut TxRecorder<'_>,
    text_id: NodeId,
    host: NodeId,
    tag: &str,
) -> Result<(), EditorError> {
    while let Some(el) = find_ancestor_matching(rec.tree, text_id, host, |t| {
        t.eq_ignore_ascii_case(tag)
    }) {
        split_wrapper_around_descendant_node(rec, el, text_id)?;
        rec.unwrap_element(el)?;
    }
    Ok(())
}

fn unwrap_all_inline_formats_around_text(
    rec: &mut TxRecorder<'_>,
    text_id: NodeId,
    host: NodeId,
) -> Result<(), EditorError> {
    while let Some(el) = find_ancestor_matching(rec.tree, text_id, host, is_inline_formatting_tag) {
        split_wrapper_around_descendant_node(rec, el, text_id)?;
        rec.unwrap_element(el)?;
    }
    Ok(())
}

/// Splits `wrapper` at the child branch containing `target_descendant` so that siblings before
/// `target_descendant` stay wrapped in a prefix clone of `wrapper`, and siblings after stay
/// wrapped in a suffix clone of `wrapper`, leaving `wrapper` containing only the single branch.
fn split_wrapper_around_descendant_node(
    rec: &mut TxRecorder<'_>,
    wrapper: NodeId,
    target_descendant: NodeId,
) -> Result<(), EditorError> {
    // First ensure intermediate wrappers between wrapper and target_descendant are split if needed.
    let mut cur = target_descendant;
    while let Some(p) = rec.tree.parent(cur) {
        if p == wrapper {
            break;
        }
        split_single_parent_around_child(rec, p, cur)?;
        cur = p;
    }
    split_single_parent_around_child(rec, wrapper, cur)
}

fn split_single_parent_around_child(
    rec: &mut TxRecorder<'_>,
    parent: NodeId,
    target_child: NodeId,
) -> Result<(), EditorError> {
    let kids = rec.tree.children(parent);
    let Some(pos) = kids.iter().position(|&c| c == target_child) else {
        return Ok(());
    };
    let Some(grandparent) = rec.tree.parent(parent) else {
        return Ok(());
    };

    if pos > 0 {
        let prefix_clone = clone_single_dom_node(rec.tree, parent)?;
        rec.insert_before(grandparent, prefix_clone, Some(parent))?;
        for &k in &kids[..pos] {
            rec.append_child(prefix_clone, k)?;
        }
    }
    if pos + 1 < kids.len() {
        let suffix_clone = clone_single_dom_node(rec.tree, parent)?;
        let after_parent = rec.tree.get_node(parent).and_then(|n| n.next_sibling);
        rec.insert_before(grandparent, suffix_clone, after_parent)?;
        for &k in &kids[pos + 1..] {
            rec.append_child(suffix_clone, k)?;
        }
    }
    Ok(())
}

// ============================================================================
// 6. Clipboard & Drag-and-Drop DataTransfer Engine (WHATWG HTML §6.10)
// ============================================================================

/// Access mode of the drag data store (WHATWG HTML §6.10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DataTransferMode {
    /// Scripts may read and write data (`dragstart`, `copy`, `cut`).
    ReadWrite,
    /// Scripts may read data, but cannot mutate (`drop`, `paste`).
    ReadOnly,
    /// Scripts may inspect `types` and item metadata, but cannot read payloads or mutate
    /// (`dragenter`, `dragover`, `dragleave`, `drag`, `dragend`).
    #[default]
    Protected,
}

/// Effective drag-and-drop operation (`DataTransfer.dropEffect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DropEffect {
    #[default]
    None,
    Copy,
    Link,
    Move,
}

impl DropEffect {
    /// Parses `dropEffect` string (`"none"`, `"copy"`, `"link"`, `"move"`).
    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "copy" => Some(Self::Copy),
            "link" => Some(Self::Link),
            "move" => Some(Self::Move),
            _ => None,
        }
    }

    /// Returns the W3C string value for `dropEffect`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Copy => "copy",
            Self::Link => "link",
            Self::Move => "move",
        }
    }
}

/// Allowed drag operations (`DataTransfer.effectAllowed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EffectAllowed {
    None,
    Copy,
    CopyLink,
    CopyMove,
    Link,
    LinkMove,
    Move,
    All,
    #[default]
    Uninitialized,
}

impl EffectAllowed {
    /// Returns `true` if `drop_effect` is permitted by `self` per WHATWG HTML §6.10.3.
    pub const fn allows(self, drop_effect: DropEffect) -> bool {
        match drop_effect {
            DropEffect::None => true,
            DropEffect::Copy => matches!(
                self,
                Self::Copy | Self::CopyLink | Self::CopyMove | Self::All | Self::Uninitialized
            ),
            DropEffect::Link => matches!(
                self,
                Self::Link | Self::CopyLink | Self::LinkMove | Self::All | Self::Uninitialized
            ),
            DropEffect::Move => matches!(
                self,
                Self::Move | Self::CopyMove | Self::LinkMove | Self::All | Self::Uninitialized
            ),
        }
    }

    /// Returns the default `DropEffect` for an initialized `EffectAllowed`.
    pub const fn default_drop_effect(self) -> DropEffect {
        match self {
            Self::None => DropEffect::None,
            Self::Copy | Self::CopyLink | Self::CopyMove | Self::All | Self::Uninitialized => {
                DropEffect::Copy
            }
            Self::Link | Self::LinkMove => DropEffect::Link,
            Self::Move => DropEffect::Move,
        }
    }
}

/// Kind of entry in `DataTransferItemList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataTransferItemKind {
    String,
    File,
}

/// Metadata + payload item exposed by `DataTransferStore::items()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTransferItem {
    pub kind: DataTransferItemKind,
    pub item_type: String,
    pub data: String,
    pub file_name: Option<String>,
    pub byte_size: usize,
}

/// Virtual file metadata attached to a `DataTransferStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTransferFile {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Custom drag feedback image specification (`DataTransfer.setDragImage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragImageSpec {
    pub element: NodeId,
    pub offset_x: i32,
    pub offset_y: i32,
}

/// Normalizes `DataTransfer` format strings per HTML Living Standard §6.10.2:
/// - Trims whitespace and ASCII-lowercases.
/// - `"text"` -> `"text/plain"`.
/// - `"url"` -> `"text/uri-list"`.
pub fn normalize_data_transfer_format(format: &str) -> String {
    let lower = format.trim().to_ascii_lowercase();
    match lower.as_str() {
        "text" => "text/plain".to_string(),
        "url" => "text/uri-list".to_string(),
        _ => lower,
    }
}

/// Spec-compliant `DataTransfer` store enforcing `ReadWrite`, `ReadOnly`, and `Protected` modes,
/// MIME normalization, and XSS-safe `"text/html"` normalization.
#[derive(Debug, Clone)]
pub struct DataTransferStore {
    mode: DataTransferMode,
    pub drop_effect: DropEffect,
    pub effect_allowed: EffectAllowed,
    entries: BTreeMap<String, String>,
    files: Vec<DataTransferFile>,
    drag_image: Option<DragImageSpec>,
    sanitizer: HtmlSanitizer,
}

impl Default for DataTransferStore {
    fn default() -> Self {
        Self::new()
    }
}

impl DataTransferStore {
    /// Creates an empty `DataTransferStore` in `ReadWrite` mode.
    pub fn new() -> Self {
        Self {
            mode: DataTransferMode::ReadWrite,
            drop_effect: DropEffect::None,
            effect_allowed: EffectAllowed::Uninitialized,
            entries: BTreeMap::new(),
            files: Vec::new(),
            drag_image: None,
            sanitizer: HtmlSanitizer::new(),
        }
    }

    /// Creates a `DataTransferStore` initialized in `mode`.
    pub fn with_mode(mode: DataTransferMode) -> Self {
        let mut store = Self::new();
        store.mode = mode;
        store
    }

    /// Returns the current `DataTransferMode`.
    #[inline]
    pub const fn mode(&self) -> DataTransferMode {
        self.mode
    }

    /// Transitions the `DataTransferMode`.
    pub fn set_mode(&mut self, mode: DataTransferMode) {
        self.mode = mode;
    }

    /// `DataTransfer.prototype.setData(format, data)`.
    /// Only permitted in `DataTransferMode::ReadWrite`.
    /// Normalizes `"text"` -> `"text/plain"`, `"url"` -> `"text/uri-list"`, and sanitizes `"text/html"`.
    pub fn set_data(&mut self, format: &str, data: &str) -> Result<(), DataTransferError> {
        if self.mode != DataTransferMode::ReadWrite {
            return Err(DataTransferError::ModeViolation(format!(
                "setData disallowed in {:?} mode",
                self.mode
            )));
        }
        let norm = normalize_data_transfer_format(format);
        if norm.is_empty() {
            return Err(DataTransferError::InvalidFormat(
                "DataTransfer format cannot be empty".into(),
            ));
        }
        let stored = if norm == "text/html" {
            self.sanitizer
                .sanitize_html(data)
                .unwrap_or_else(|_| String::new())
        } else {
            data.to_string()
        };
        self.entries.insert(norm, stored);
        Ok(())
    }

    /// Stores raw unsanitized HTML directly for internal testing of read-time sanitization.
    pub fn set_raw_html_unchecked(&mut self, html: &str) -> Result<(), DataTransferError> {
        if self.mode != DataTransferMode::ReadWrite {
            return Err(DataTransferError::ModeViolation(format!(
                "set_raw_html_unchecked disallowed in {:?} mode",
                self.mode
            )));
        }
        self.entries.insert("text/html".to_string(), html.to_string());
        Ok(())
    }

    /// `DataTransfer.prototype.getData(format)`.
    /// Returns `""` when in `Protected` mode (per HTML §6.10.2).
    pub fn get_data(&self, format: &str) -> String {
        self.get_data_checked(format).unwrap_or_default()
    }

    /// Checked variant of `getData(format)` that returns `Err(ModeViolation)` in `Protected` mode.
    pub fn get_data_checked(&self, format: &str) -> Result<String, DataTransferError> {
        if self.mode == DataTransferMode::Protected {
            return Err(DataTransferError::ModeViolation(
                "getData disallowed in Protected mode".into(),
            ));
        }
        let raw_trimmed = format.trim().to_ascii_lowercase();
        let norm = normalize_data_transfer_format(format);
        let Some(val) = self.entries.get(&norm) else {
            return Ok(String::new());
        };
        if norm == "text/html" {
            return Ok(self
                .sanitizer
                .sanitize_html(val)
                .unwrap_or_else(|_| String::new()));
        }
        // Per WHATWG HTML §6.10.2: if format was "url", return only the first non-comment URL line.
        if raw_trimmed == "url" {
            for line in val.lines() {
                let t = line.trim();
                if !t.is_empty() && !t.starts_with('#') {
                    return Ok(t.to_string());
                }
            }
            return Ok(String::new());
        }
        Ok(val.clone())
    }

    /// `DataTransfer.prototype.clearData([format])`.
    /// Only permitted in `DataTransferMode::ReadWrite`.
    pub fn clear_data(&mut self, format: Option<&str>) -> Result<(), DataTransferError> {
        if self.mode != DataTransferMode::ReadWrite {
            return Err(DataTransferError::ModeViolation(format!(
                "clearData disallowed in {:?} mode",
                self.mode
            )));
        }
        match format {
            None => self.entries.clear(),
            Some(fmt) => {
                let norm = normalize_data_transfer_format(fmt);
                self.entries.remove(&norm);
            }
        }
        Ok(())
    }

    /// `DataTransfer.prototype.types` — readable in ALL modes including `Protected`.
    pub fn types(&self) -> Vec<String> {
        let mut out: Vec<String> = self.entries.keys().cloned().collect();
        if !self.files.is_empty() {
            out.push("Files".to_string());
        }
        out
    }

    /// `DataTransfer.prototype.items` — metadata visible in all modes, payloads redacted in `Protected`.
    pub fn items(&self) -> Vec<DataTransferItem> {
        let mut items = Vec::new();
        for (k, v) in &self.entries {
            items.push(DataTransferItem {
                kind: DataTransferItemKind::String,
                item_type: k.clone(),
                data: if self.mode == DataTransferMode::Protected {
                    String::new()
                } else {
                    v.clone()
                },
                file_name: None,
                byte_size: v.len(),
            });
        }
        for f in &self.files {
            items.push(DataTransferItem {
                kind: DataTransferItemKind::File,
                item_type: f.mime_type.clone(),
                data: String::new(),
                file_name: Some(f.name.clone()),
                byte_size: f.bytes.len(),
            });
        }
        items
    }

    /// Adds a file entry when in `ReadWrite` mode.
    pub fn add_file(
        &mut self,
        name: impl Into<String>,
        mime_type: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<(), DataTransferError> {
        if self.mode != DataTransferMode::ReadWrite {
            return Err(DataTransferError::ModeViolation(format!(
                "add_file disallowed in {:?} mode",
                self.mode
            )));
        }
        self.files.push(DataTransferFile {
            name: name.into(),
            mime_type: mime_type.into(),
            bytes,
        });
        Ok(())
    }

    /// Returns attached files (empty slice in `Protected` mode per HTML §6.10.2).
    pub fn files(&self) -> &[DataTransferFile] {
        if self.mode == DataTransferMode::Protected {
            &[]
        } else {
            &self.files
        }
    }

    /// `DataTransfer.prototype.setDragImage(element, x, y)`.
    pub fn set_drag_image(
        &mut self,
        element: NodeId,
        offset_x: i32,
        offset_y: i32,
    ) -> Result<(), DataTransferError> {
        if self.mode != DataTransferMode::ReadWrite {
            return Err(DataTransferError::ModeViolation(format!(
                "setDragImage disallowed in {:?} mode",
                self.mode
            )));
        }
        self.drag_image = Some(DragImageSpec {
            element,
            offset_x,
            offset_y,
        });
        Ok(())
    }

    /// Returns the configured drag image specification, if any.
    #[inline]
    pub const fn drag_image(&self) -> Option<DragImageSpec> {
        self.drag_image
    }
}

/// Kind of clipboard operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardOperationKind {
    Copy,
    Cut,
    Paste,
}

/// Structured clipboard payload wrapping normalized `"text/plain"`, sanitized `"text/html"`,
/// and a `DataTransferStore`.
#[derive(Debug, Clone)]
pub struct ClipboardPayload {
    pub operation: ClipboardOperationKind,
    pub plain_text: String,
    pub html: Option<String>,
    pub store: DataTransferStore,
}

impl ClipboardPayload {
    /// Extracts a `ClipboardPayload` from `editor`'s active selection (`Copy` or `Cut`),
    /// leaving `store` in `ReadWrite` mode for event inspection, then transitioning to `ReadOnly`
    /// via `into_paste_payload`.
    pub fn capture_from_selection(
        editor: &RichEditor,
        operation: ClipboardOperationKind,
    ) -> Result<Self, EditorError> {
        let range_id = editor
            .selection
            .active_range_id()
            .ok_or(EditorError::NoSelection)?;
        let range = *editor
            .registry
            .get(range_id)
            .ok_or(EditorError::NoSelection)?;
        let plain_text = editor.selection.to_string(&editor.tree, &editor.registry);

        let mut scratch_tree = editor.tree.clone();
        let frag = range.clone_contents(&mut scratch_tree)?;
        let raw_html =
            DomSerializer::serialize_inner_html(&scratch_tree, frag, &SerializeOptions::default())
                .unwrap_or_default();
        let sanitized_html = editor
            .sanitizer
            .sanitize_html(&raw_html)
            .unwrap_or_else(|_| raw_html.clone());

        let mut store = DataTransferStore::with_mode(DataTransferMode::ReadWrite);
        let _ = store.set_data("text/plain", &plain_text);
        if !sanitized_html.is_empty() {
            let _ = store.set_data("text/html", &sanitized_html);
        }

        Ok(Self {
            operation,
            plain_text,
            html: if sanitized_html.is_empty() {
                None
            } else {
                Some(sanitized_html)
            },
            store,
        })
    }

    /// Executes a `copy` operation on `editor`.
    pub fn copy(editor: &RichEditor) -> Result<Self, EditorError> {
        Self::capture_from_selection(editor, ClipboardOperationKind::Copy)
    }

    /// Executes a `cut` operation on `editor`, deleting the selected contents transactionally.
    pub fn cut(editor: &mut RichEditor) -> Result<Self, EditorError> {
        let payload = Self::capture_from_selection(editor, ClipboardOperationKind::Cut)?;
        if !editor.selection.is_collapsed(&editor.registry) {
            editor.delete_backward()?;
        }
        Ok(payload)
    }

    /// Converts a copy/cut payload into a `Paste` payload with `DataTransferMode::ReadOnly`.
    pub fn into_paste_payload(mut self) -> Self {
        self.operation = ClipboardOperationKind::Paste;
        self.store.set_mode(DataTransferMode::ReadOnly);
        self
    }

    /// Builds a `Paste` payload from an existing `DataTransferStore` (normalizing and sanitizing).
    pub fn from_data_transfer(mut store: DataTransferStore) -> Result<Self, DataTransferError> {
        if store.mode() == DataTransferMode::Protected {
            return Err(DataTransferError::ModeViolation(
                "cannot read ClipboardPayload from Protected DataTransferStore".into(),
            ));
        }
        store.set_mode(DataTransferMode::ReadOnly);
        let plain_text = store.get_data("text/plain");
        let html_raw = store.get_data("text/html");
        let html = if html_raw.is_empty() {
            None
        } else {
            Some(html_raw)
        };
        Ok(Self {
            operation: ClipboardOperationKind::Paste,
            plain_text,
            html,
            store,
        })
    }

    /// Pastes this payload into `editor` at the current selection (sanitized HTML preferred,
    /// falling back to normalized plain text).
    pub fn paste_into(&self, editor: &mut RichEditor) -> Result<(), EditorError> {
        let mode = editor
            .selection
            .anchor_node(&editor.registry)
            .map_or(ContentEditableMode::False, |n| {
                resolve_content_editable_mode(&editor.tree, n)
            });
        if mode == ContentEditableMode::PlaintextOnly {
            let text = if !self.plain_text.is_empty() {
                self.plain_text.clone()
            } else if let Some(ref html) = self.html {
                let mut tmp = DomTree::new();
                if let Ok(frag) = DomParser::parse_fragment_into(
                    &mut tmp,
                    html,
                    Namespace::Html,
                    Some("body"),
                    ParseMimeType::TextHtml,
                ) {
                    collect_text_content(&tmp, frag)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            return editor.insert_text(&text);
        }

        if let Some(ref html) = self.html {
            editor.paste_html(html)
        } else {
            editor.insert_text(&self.plain_text)
        }
    }
}

/// Phase of the HTML Drag-and-Drop lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragPhase {
    #[default]
    Idle,
    DragStart,
    DragOver,
    Dropped,
    Ended,
}

/// State machine enforcing the WHATWG HTML §6.10 Drag-and-Drop lifecycle and
/// `DataTransferMode` transitions (`ReadWrite` -> `Protected` -> `ReadOnly` -> `Protected`).
#[derive(Debug, Clone)]
pub struct DragDropStateMachine {
    phase: DragPhase,
    source_node: Option<NodeId>,
    source_range: Option<(DomBoundaryPoint, DomBoundaryPoint)>,
    target_node: Option<NodeId>,
    pub data_transfer: DataTransferStore,
    drop_allowed: bool,
}

impl Default for DragDropStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl DragDropStateMachine {
    /// Creates an `Idle` drag-and-drop state machine.
    pub fn new() -> Self {
        Self {
            phase: DragPhase::Idle,
            source_node: None,
            source_range: None,
            target_node: None,
            data_transfer: DataTransferStore::with_mode(DataTransferMode::Protected),
            drop_allowed: false,
        }
    }

    /// Returns the current `DragPhase`.
    #[inline]
    pub const fn phase(&self) -> DragPhase {
        self.phase
    }

    /// Returns the current drag source node, if any.
    #[inline]
    pub const fn source_node(&self) -> Option<NodeId> {
        self.source_node
    }

    /// Returns the current drag-over target node, if any.
    #[inline]
    pub const fn target_node(&self) -> Option<NodeId> {
        self.target_node
    }

    /// Begins a drag operation (`dragstart`), setting `DataTransferMode::ReadWrite`.
    pub fn drag_start(
        &mut self,
        source_node: NodeId,
        source_range: Option<(DomBoundaryPoint, DomBoundaryPoint)>,
        effect_allowed: EffectAllowed,
        plain_text: &str,
        html: Option<&str>,
    ) -> Result<(), DataTransferError> {
        if !matches!(self.phase, DragPhase::Idle | DragPhase::Ended) {
            return Err(DataTransferError::InvalidTransition(format!(
                "cannot start drag from phase {:?}",
                self.phase
            )));
        }
        self.phase = DragPhase::DragStart;
        self.source_node = Some(source_node);
        self.source_range = source_range;
        self.target_node = None;
        self.drop_allowed = false;

        self.data_transfer = DataTransferStore::with_mode(DataTransferMode::ReadWrite);
        self.data_transfer.effect_allowed = effect_allowed;
        self.data_transfer.drop_effect = DropEffect::None;
        self.data_transfer.set_data("text/plain", plain_text)?;
        if let Some(h) = html {
            self.data_transfer.set_data("text/html", h)?;
        }
        Ok(())
    }

    /// Transitions into `dragenter` on `target_node` and locks `DataTransferStore` into
    /// `DataTransferMode::Protected`.
    pub fn drag_enter(&mut self, target_node: NodeId) -> Result<(), DataTransferError> {
        if !matches!(self.phase, DragPhase::DragStart | DragPhase::DragOver) {
            return Err(DataTransferError::InvalidTransition(format!(
                "dragenter invalid in phase {:?}",
                self.phase
            )));
        }
        self.phase = DragPhase::DragOver;
        self.target_node = Some(target_node);
        self.drop_allowed = false;
        self.data_transfer.set_mode(DataTransferMode::Protected);
        self.data_transfer.drop_effect = DropEffect::None;
        Ok(())
    }

    /// Handles `dragover` on `target_node` in `Protected` mode, negotiating `drop_effect`
    /// against `effect_allowed`.
    pub fn drag_over(
        &mut self,
        target_node: NodeId,
        allow_drop: bool,
        desired_effect: DropEffect,
    ) -> Result<DropEffect, DataTransferError> {
        if self.phase == DragPhase::DragStart {
            self.drag_enter(target_node)?;
        }
        if self.phase != DragPhase::DragOver {
            return Err(DataTransferError::InvalidTransition(format!(
                "dragover invalid in phase {:?}",
                self.phase
            )));
        }
        self.data_transfer.set_mode(DataTransferMode::Protected);
        self.target_node = Some(target_node);

        if !allow_drop {
            self.drop_allowed = false;
            self.data_transfer.drop_effect = DropEffect::None;
            return Ok(DropEffect::None);
        }

        let effective = if self.data_transfer.effect_allowed.allows(desired_effect)
            && desired_effect != DropEffect::None
        {
            desired_effect
        } else {
            self.data_transfer.effect_allowed.default_drop_effect()
        };
        self.drop_allowed = effective != DropEffect::None;
        self.data_transfer.drop_effect = effective;
        Ok(effective)
    }

    /// Handles `dragleave` from `target_node`, keeping `DataTransferMode::Protected`.
    pub fn drag_leave(&mut self, target_node: NodeId) -> Result<(), DataTransferError> {
        if self.phase != DragPhase::DragOver {
            return Err(DataTransferError::InvalidTransition(format!(
                "dragleave invalid in phase {:?}",
                self.phase
            )));
        }
        self.data_transfer.set_mode(DataTransferMode::Protected);
        if self.target_node == Some(target_node) {
            self.target_node = None;
            self.drop_allowed = false;
            self.data_transfer.drop_effect = DropEffect::None;
        }
        Ok(())
    }

    /// Executes `drop`, transitioning `DataTransferMode` to `ReadOnly` and returning the
    /// resolved `DropEffect`. Does not mutate any `RichEditor` directly.
    pub fn drop_data(&mut self, target_node: NodeId) -> Result<DropEffect, DataTransferError> {
        if self.phase != DragPhase::DragOver {
            return Err(DataTransferError::InvalidTransition(format!(
                "drop invalid in phase {:?}",
                self.phase
            )));
        }
        if !self.drop_allowed || self.data_transfer.drop_effect == DropEffect::None {
            self.drag_end();
            return Err(DataTransferError::InvalidTransition(
                "drop rejected: target did not allow drop".into(),
            ));
        }
        self.target_node = Some(target_node);
        self.data_transfer.set_mode(DataTransferMode::ReadOnly);
        self.phase = DragPhase::Dropped;
        Ok(self.data_transfer.drop_effect)
    }

    /// Executes `drop` directly into a `RichEditor` at `drop_caret`, handling sanitized HTML /
    /// plain-text insertion and transactional move cleanup when `drop_effect == DropEffect::Move`.
    pub fn drop_on_editor(
        &mut self,
        editor: &mut RichEditor,
        target_node: NodeId,
        drop_caret: CaretPosition,
    ) -> Result<DropEffect, DataTransferError> {
        let effect = self.drop_data(target_node)?;
        let payload = ClipboardPayload::from_data_transfer(self.data_transfer.clone())?;

        editor.begin_transaction("drop")?;
        let op_res = (|| -> Result<(), EditorError> {
            if effect == DropEffect::Move
                && let Some((src_start, src_end)) = self.source_range
                && src_start.validate(&editor.tree).is_ok()
                && src_end.validate(&editor.tree).is_ok()
                && src_start != src_end
            {
                let r_id = editor.registry.create_range_from_points(
                    &editor.tree,
                    src_start,
                    src_end,
                )?;
                editor.selection.remove_all_ranges();
                editor.selection.add_range(&editor.tree, &editor.registry, r_id)?;
                editor.delete_backward()?;
            }
            editor.selection.collapse(
                &editor.tree,
                &mut editor.registry,
                Some(drop_caret.node),
                drop_caret.offset,
            )?;
            payload.paste_into(editor)?;
            Ok(())
        })();

        match op_res {
            Ok(()) => editor.commit_transaction()?,
            Err(err) => {
                let _ = editor.rollback_transaction();
                return Err(DataTransferError::Editor(err));
            }
        }

        self.drag_end();
        Ok(effect)
    }

    /// Completes the drag lifecycle (`dragend`), locking `DataTransferStore` back to `Protected`.
    pub fn drag_end(&mut self) -> DragPhase {
        self.data_transfer.set_mode(DataTransferMode::Protected);
        self.phase = DragPhase::Ended;
        self.phase
    }

    /// Resets the state machine to `Idle`.
    pub fn reset(&mut self) {
        self.phase = DragPhase::Idle;
        self.source_node = None;
        self.source_range = None;
        self.target_node = None;
        self.drop_allowed = false;
        self.data_transfer = DataTransferStore::with_mode(DataTransferMode::Protected);
    }
}
