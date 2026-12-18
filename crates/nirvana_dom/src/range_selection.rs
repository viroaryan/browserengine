//! W3C DOM `Range`, `StaticRange`, `Selection`, HTML Custom Elements v1
//! (`CustomElementRegistry` + `CustomElementReactionQueue`), and Declarative Shadow DOM.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) conforming to WHATWG DOM §5 (Ranges),
//! W3C Selection API, HTML Living Standard §4.13 (Custom Elements), and WHATWG DOM §4.8
//! (Shadow Trees & Declarative Shadow DOM).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::node::{Namespace, NodeData, NodeId, NodeType};
use crate::tree::{DomError, DomTree};

// ============================================================================
// 1. W3C DOM Boundary Points, StaticRange & Live Range (§5)
// ============================================================================

/// Error returned by DOM `Range` and `Selection` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeError {
    /// Offset out of bounds for the container node.
    IndexSizeError(String),
    /// Container or reference node has an invalid `NodeType` for the operation.
    InvalidNodeTypeError(String),
    /// Boundary points belong to different disconnected trees/documents.
    WrongDocumentError,
    /// Unsupported comparison mode or operation.
    NotSupportedError(String),
    /// Range state violates operation preconditions (e.g. `surroundContents` with partial element).
    InvalidStateError(String),
    /// Mutation would violate DOM tree hierarchy constraints.
    HierarchyRequestError(String),
    /// Underlying `DomTree` mutation error.
    Dom(DomError),
}

impl From<DomError> for RangeError {
    fn from(err: DomError) -> Self {
        Self::Dom(err)
    }
}

impl std::fmt::Display for RangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexSizeError(m) => write!(f, "IndexSizeError: {m}"),
            Self::InvalidNodeTypeError(m) => write!(f, "InvalidNodeTypeError: {m}"),
            Self::WrongDocumentError => write!(f, "WrongDocumentError: nodes are in different trees"),
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
            Self::HierarchyRequestError(m) => write!(f, "HierarchyRequestError: {m}"),
            Self::Dom(e) => write!(f, "DomError: {e}"),
        }
    }
}

impl std::error::Error for RangeError {}

/// Comparison mode for `Range::compare_boundary_points` (WHATWG DOM §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum BoundaryComparison {
    StartToStart = 0,
    StartToEnd = 1,
    EndToEnd = 2,
    EndToStart = 3,
}

impl BoundaryComparison {
    pub fn from_u16(v: u16) -> Result<Self, RangeError> {
        match v {
            0 => Ok(Self::StartToStart),
            1 => Ok(Self::StartToEnd),
            2 => Ok(Self::EndToEnd),
            3 => Ok(Self::EndToStart),
            _ => Err(RangeError::NotSupportedError(format!(
                "invalid compareBoundaryPoints how value: {v}"
            ))),
        }
    }
}

/// A DOM boundary point `(container, offset)` (WHATWG DOM §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundaryPoint {
    pub container: NodeId,
    pub offset: usize,
}

impl BoundaryPoint {
    pub const fn new(container: NodeId, offset: usize) -> Self {
        Self { container, offset }
    }
}

/// Returns the DOM length of `node` (WHATWG DOM §4.2.1):
/// - For `Text` and `Comment`, the number of Unicode scalar values (`chars().count()`).
/// - For `Document` and `Element`, the number of direct child nodes.
pub fn node_length(tree: &DomTree, node: NodeId) -> Result<usize, RangeError> {
    let n = tree.get_node(node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
    Ok(match &n.data {
        NodeData::Text(s) | NodeData::Comment(s) => s.chars().count(),
        NodeData::Document | NodeData::Element(_) => tree.children(node).len(),
    })
}

/// Returns the 0-based index of `node` among its parent's children, or `None` if detached.
pub fn child_index(tree: &DomTree, node: NodeId) -> Option<usize> {
    let parent = tree.parent(node)?;
    tree.children(parent).iter().position(|&c| c == node)
}

/// Returns the inclusive ancestor chain `[root, ..., node]` from the tree root down to `node`.
pub fn root_path(tree: &DomTree, node: NodeId) -> Vec<NodeId> {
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

/// Returns the root node of the tree containing `node`.
pub fn root_of(tree: &DomTree, node: NodeId) -> NodeId {
    let mut cur = node;
    let mut guard = 0usize;
    while let Some(p) = tree.parent(cur) {
        cur = p;
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
    cur
}

/// `Node.DOCUMENT_POSITION_*` bits (WHATWG DOM §4.4).
pub mod document_position {
    pub const DISCONNECTED: u16 = 1;
    pub const PRECEDING: u16 = 2;
    pub const FOLLOWING: u16 = 4;
    pub const CONTAINS: u16 = 8;
    pub const CONTAINED_BY: u16 = 16;
    pub const IMPLEMENTATION_SPECIFIC: u16 = 32;
}

/// `reference.compareDocumentPosition(other)` for two tree nodes (WHATWG DOM §4.4):
/// where `other` sits relative to `reference`. Nodes in different trees are ordered by
/// node id, so the answer is consistent and flips when the arguments swap.
pub fn compare_document_position(tree: &DomTree, reference: NodeId, other: NodeId) -> u16 {
    use document_position::*;
    if reference == other {
        return 0;
    }
    let path_ref = root_path(tree, reference);
    let path_other = root_path(tree, other);
    if path_ref.first() != path_other.first() {
        let other_first = other.raw() < reference.raw();
        return DISCONNECTED | IMPLEMENTATION_SPECIFIC | if other_first { PRECEDING } else { FOLLOWING };
    }
    // `other` is an ancestor of `reference`: it contains it and comes first.
    if path_ref.contains(&other) {
        return CONTAINS | PRECEDING;
    }
    if path_other.contains(&reference) {
        return CONTAINED_BY | FOLLOWING;
    }
    let mut lca = 0;
    while lca + 1 < path_ref.len() && lca + 1 < path_other.len() && path_ref[lca + 1] == path_other[lca + 1] {
        lca += 1;
    }
    let idx_ref = child_index(tree, path_ref[lca + 1]).unwrap_or(0);
    let idx_other = child_index(tree, path_other[lca + 1]).unwrap_or(0);
    if idx_other < idx_ref { PRECEDING } else { FOLLOWING }
}

/// Compares two boundary points `a` and `b` in tree order (WHATWG DOM §5.2).
/// Returns `Err(WrongDocumentError)` if `a` and `b` do not share the same tree root.
pub fn compare_boundary_points_raw(
    tree: &DomTree,
    a: BoundaryPoint,
    b: BoundaryPoint,
) -> Result<Ordering, RangeError> {
    if a.container == b.container {
        return Ok(a.offset.cmp(&b.offset));
    }

    let path_a = root_path(tree, a.container);
    let path_b = root_path(tree, b.container);
    if path_a.first() != path_b.first() {
        return Err(RangeError::WrongDocumentError);
    }

    // Find lowest common ancestor index in path_a and path_b.
    let mut lca_idx = 0;
    while lca_idx + 1 < path_a.len()
        && lca_idx + 1 < path_b.len()
        && path_a[lca_idx + 1] == path_b[lca_idx + 1]
    {
        lca_idx += 1;
    }

    // Case 1: a.container is an ancestor of b.container.
    if lca_idx + 1 == path_a.len() {
        let child_towards_b = path_b[lca_idx + 1];
        let idx = child_index(tree, child_towards_b).unwrap_or(0);
        return Ok(if a.offset <= idx {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }

    // Case 2: b.container is an ancestor of a.container.
    if lca_idx + 1 == path_b.len() {
        let child_towards_a = path_a[lca_idx + 1];
        let idx = child_index(tree, child_towards_a).unwrap_or(0);
        return Ok(if idx < b.offset {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }

    // Case 3: Diverging subtrees under `lca = path_a[lca_idx]`.
    let child_a = path_a[lca_idx + 1];
    let child_b = path_b[lca_idx + 1];
    let idx_a = child_index(tree, child_a).unwrap_or(0);
    let idx_b = child_index(tree, child_b).unwrap_or(0);
    Ok(idx_a.cmp(&idx_b))
}

/// Converts a character offset in `s` into a UTF-8 byte index (clamped to `s.len()`).
fn char_offset_to_byte(s: &str, char_offset: usize) -> usize {
    s.char_indices()
        .nth(char_offset)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

/// Returns a substring of `s` from `start_char` to `end_char`.
fn slice_chars(s: &str, start_char: usize, end_char: usize) -> String {
    if start_char >= end_char {
        return String::new();
    }
    let start_b = char_offset_to_byte(s, start_char);
    let end_b = char_offset_to_byte(s, end_char);
    s[start_b..end_b].to_string()
}

/// Removes characters `[start_char..end_char)` from `s` in place and returns the removed text.
fn splice_out_chars(s: &mut String, start_char: usize, end_char: usize) -> String {
    if start_char >= end_char {
        return String::new();
    }
    let start_b = char_offset_to_byte(s, start_char);
    let end_b = char_offset_to_byte(s, end_char);
    let extracted = s[start_b..end_b].to_string();
    s.replace_range(start_b..end_b, "");
    extracted
}

/// Splits a `Text` node at `char_offset`, inserting the trailing half as its next sibling
/// and returning the new trailing `Text` node's `NodeId`.
pub fn split_text_node(
    tree: &mut DomTree,
    text_id: NodeId,
    char_offset: usize,
) -> Result<NodeId, RangeError> {
    let (tail, parent, next_sib) = {
        let node = tree
            .get_node_mut(text_id)
            .ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        let parent = node.parent;
        let next_sib = node.next_sibling;
        let tail = match &mut node.data {
            NodeData::Text(s) => {
                let len = s.chars().count();
                if char_offset > len {
                    return Err(RangeError::IndexSizeError(format!(
                        "splitText offset {char_offset} exceeds text length {len}"
                    )));
                }
                let byte_idx = char_offset_to_byte(s, char_offset);
                s.split_off(byte_idx)
            }
            _ => {
                return Err(RangeError::InvalidNodeTypeError(
                    "splitText requires a Text node".into(),
                ))
            }
        };
        (tail, parent, next_sib)
    };
    let new_text = tree.create_text(&tail);
    if let Some(p) = parent {
        tree.insert_before(p, new_text, next_sib)?;
    }
    Ok(new_text)
}

/// Shallowly clones a single node (`Element`, `Text`, or `Comment`) into `tree`.
fn clone_single_node(tree: &mut DomTree, src: NodeId) -> Result<NodeId, RangeError> {
    let data = tree
        .get_node(src)
        .ok_or(RangeError::Dom(DomError::NodeNotFound))?
        .data
        .clone();
    match data {
        NodeData::Element(el) => {
            let id = tree.create_element_ns(&el.tag_name, el.namespace);
            for (k, v) in el.attributes {
                let _ = tree.set_attribute(id, &k, &v);
            }
            Ok(id)
        }
        NodeData::Text(t) => Ok(tree.create_text(&t)),
        NodeData::Comment(c) => Ok(tree.create_comment(&c)),
        NodeData::Document => Err(RangeError::NotSupportedError(
            "cannot clone Document node".into(),
        )),
    }
}

/// Deeply clones a node and all its descendants into `tree`.
pub fn clone_subtree(tree: &mut DomTree, src: NodeId) -> Result<NodeId, RangeError> {
    let cloned = clone_single_node(tree, src)?;
    let children = tree.children(src);
    for child in children {
        let cloned_child = clone_subtree(tree, child)?;
        tree.append_child(cloned, cloned_child)?;
    }
    Ok(cloned)
}

/// Immutable lightweight W3C DOM `StaticRange` (WHATWG DOM §5.4).
/// Does not update when the DOM mutates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticRange {
    pub start_container: NodeId,
    pub start_offset: usize,
    pub end_container: NodeId,
    pub end_offset: usize,
}

impl StaticRange {
    pub fn new(
        start_container: NodeId,
        start_offset: usize,
        end_container: NodeId,
        end_offset: usize,
    ) -> Self {
        Self {
            start_container,
            start_offset,
            end_container,
            end_offset,
        }
    }

    pub fn start(&self) -> BoundaryPoint {
        BoundaryPoint::new(self.start_container, self.start_offset)
    }

    pub fn end(&self) -> BoundaryPoint {
        BoundaryPoint::new(self.end_container, self.end_offset)
    }

    pub fn collapsed(&self) -> bool {
        self.start_container == self.end_container && self.start_offset == self.end_offset
    }

    /// Validates that both endpoints exist in `tree`, offsets are in bounds, and `start <= end`.
    pub fn is_valid(&self, tree: &DomTree) -> bool {
        let Ok(start_len) = node_length(tree, self.start_container) else {
            return false;
        };
        let Ok(end_len) = node_length(tree, self.end_container) else {
            return false;
        };
        if self.start_offset > start_len || self.end_offset > end_len {
            return false;
        }
        matches!(
            compare_boundary_points_raw(tree, self.start(), self.end()),
            Ok(Ordering::Less | Ordering::Equal)
        )
    }

    /// Upgrades this `StaticRange` to a live `Range`, validating endpoints against `tree`.
    pub fn to_range(&self, tree: &DomTree) -> Result<Range, RangeError> {
        let mut r = Range::new(self.start_container);
        r.set_start(tree, self.start_container, self.start_offset)?;
        r.set_end(tree, self.end_container, self.end_offset)?;
        Ok(r)
    }
}

/// Live W3C DOM `Range` (WHATWG DOM §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    start: BoundaryPoint,
    end: BoundaryPoint,
}

impl Range {
    /// Creates a collapsed `Range` positioned at `(root, 0)`.
    pub fn new(root: NodeId) -> Self {
        let bp = BoundaryPoint::new(root, 0);
        Self { start: bp, end: bp }
    }

    /// A range with the given boundary points, as an algorithm that has already
    /// validated them sets both at once.
    pub fn from_points(start: BoundaryPoint, end: BoundaryPoint) -> Self {
        Self { start, end }
    }

    pub fn start_container(&self) -> NodeId {
        self.start.container
    }

    pub fn start_offset(&self) -> usize {
        self.start.offset
    }

    pub fn end_container(&self) -> NodeId {
        self.end.container
    }

    pub fn end_offset(&self) -> usize {
        self.end.offset
    }

    pub fn start(&self) -> BoundaryPoint {
        self.start
    }

    pub fn end(&self) -> BoundaryPoint {
        self.end
    }

    pub fn collapsed(&self) -> bool {
        self.start == self.end
    }

    pub fn to_static_range(&self) -> StaticRange {
        StaticRange::new(
            self.start.container,
            self.start.offset,
            self.end.container,
            self.end.offset,
        )
    }

    pub fn clone_range(&self) -> Self {
        *self
    }

    /// Returns the deepest node that is an inclusive ancestor of both `start_container` and `end_container`.
    pub fn common_ancestor_container(&self, tree: &DomTree) -> Option<NodeId> {
        let mut cur = Some(self.start.container);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if tree.is_inclusive_ancestor(id, self.end.container) {
                return Some(id);
            }
            guard += 1;
            if guard > 100_000 {
                return None;
            }
            cur = tree.parent(id);
        }
        None
    }

    /// `Range.prototype.setStart(node, offset)` (WHATWG DOM §5.5).
    pub fn set_start(
        &mut self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<(), RangeError> {
        let len = node_length(tree, node)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "setStart offset {offset} exceeds node length {len}"
            )));
        }
        let bp = BoundaryPoint::new(node, offset);
        let collapse_end = matches!(
            compare_boundary_points_raw(tree, bp, self.end),
            Ok(Ordering::Greater) | Err(RangeError::WrongDocumentError)
        );
        self.start = bp;
        if collapse_end {
            self.end = bp;
        }
        Ok(())
    }

    /// `Range.prototype.setEnd(node, offset)` (WHATWG DOM §5.5).
    pub fn set_end(
        &mut self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<(), RangeError> {
        let len = node_length(tree, node)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "setEnd offset {offset} exceeds node length {len}"
            )));
        }
        let bp = BoundaryPoint::new(node, offset);
        let collapse_start = matches!(
            compare_boundary_points_raw(tree, bp, self.start),
            Ok(Ordering::Less) | Err(RangeError::WrongDocumentError)
        );
        self.end = bp;
        if collapse_start {
            self.start = bp;
        }
        Ok(())
    }

    /// `Range.prototype.setStartBefore(node)`.
    pub fn set_start_before(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            RangeError::InvalidNodeTypeError("setStartBefore: node has no parent".into())
        })?;
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        self.set_start(tree, parent, idx)
    }

    /// `Range.prototype.setStartAfter(node)`.
    pub fn set_start_after(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            RangeError::InvalidNodeTypeError("setStartAfter: node has no parent".into())
        })?;
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        self.set_start(tree, parent, idx + 1)
    }

    /// `Range.prototype.setEndBefore(node)`.
    pub fn set_end_before(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            RangeError::InvalidNodeTypeError("setEndBefore: node has no parent".into())
        })?;
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        self.set_end(tree, parent, idx)
    }

    /// `Range.prototype.setEndAfter(node)`.
    pub fn set_end_after(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            RangeError::InvalidNodeTypeError("setEndAfter: node has no parent".into())
        })?;
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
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
    pub fn select_node(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let parent = tree.parent(node).ok_or_else(|| {
            RangeError::InvalidNodeTypeError("selectNode: node has no parent".into())
        })?;
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        self.start = BoundaryPoint::new(parent, idx);
        self.end = BoundaryPoint::new(parent, idx + 1);
        Ok(())
    }

    /// `Range.prototype.selectNodeContents(node)`.
    pub fn select_node_contents(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let len = node_length(tree, node)?;
        self.start = BoundaryPoint::new(node, 0);
        self.end = BoundaryPoint::new(node, len);
        Ok(())
    }

    /// `Range.prototype.compareBoundaryPoints(how, sourceRange)`.
    /// Returns `-1`, `0`, or `1`.
    pub fn compare_boundary_points(
        &self,
        tree: &DomTree,
        how: BoundaryComparison,
        source: &Range,
    ) -> Result<i32, RangeError> {
        let (this_bp, src_bp) = match how {
            BoundaryComparison::StartToStart => (self.start, source.start),
            BoundaryComparison::StartToEnd => (self.end, source.start),
            BoundaryComparison::EndToEnd => (self.end, source.end),
            BoundaryComparison::EndToStart => (self.start, source.end),
        };
        Ok(match compare_boundary_points_raw(tree, this_bp, src_bp)? {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        })
    }

    /// `Range.prototype.comparePoint(node, offset)`.
    /// Returns `-1` if point is before range, `0` if inside/at boundary, `1` if after range.
    pub fn compare_point(
        &self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<i32, RangeError> {
        if root_of(tree, node) != root_of(tree, self.start.container) {
            return Err(RangeError::WrongDocumentError);
        }
        let len = node_length(tree, node)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "comparePoint offset {offset} exceeds node length {len}"
            )));
        }
        let pt = BoundaryPoint::new(node, offset);
        if compare_boundary_points_raw(tree, pt, self.start)? == Ordering::Less {
            return Ok(-1);
        }
        if compare_boundary_points_raw(tree, pt, self.end)? == Ordering::Greater {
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
    ) -> Result<bool, RangeError> {
        if root_of(tree, node) != root_of(tree, self.start.container) {
            return Ok(false);
        }
        let len = node_length(tree, node)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "isPointInRange offset {offset} exceeds node length {len}"
            )));
        }
        let pt = BoundaryPoint::new(node, offset);
        let after_start = compare_boundary_points_raw(tree, pt, self.start)? != Ordering::Less;
        let before_end = compare_boundary_points_raw(tree, pt, self.end)? != Ordering::Greater;
        Ok(after_start && before_end)
    }

    /// `Range.prototype.intersectsNode(node)` (WHATWG DOM §5.5).
    pub fn intersects_node(&self, tree: &DomTree, node: NodeId) -> Result<bool, RangeError> {
        if root_of(tree, node) != root_of(tree, self.start.container) {
            return Ok(false);
        }
        let Some(parent) = tree.parent(node) else {
            return Ok(true);
        };
        let idx = child_index(tree, node).ok_or(RangeError::Dom(DomError::NodeNotFound))?;
        let before_node = BoundaryPoint::new(parent, idx);
        let after_node = BoundaryPoint::new(parent, idx + 1);
        let before_end = compare_boundary_points_raw(tree, before_node, self.end)? == Ordering::Less;
        let after_start =
            compare_boundary_points_raw(tree, after_node, self.start)? == Ordering::Greater;
        Ok(before_end && after_start)
    }

    /// Returns `true` if `node` is completely contained within `[start, end]`.
    pub fn contains_node_completely(&self, tree: &DomTree, node: NodeId) -> bool {
        let Some(parent) = tree.parent(node) else {
            return false;
        };
        let Some(idx) = child_index(tree, node) else {
            return false;
        };
        let before = BoundaryPoint::new(parent, idx);
        let after = BoundaryPoint::new(parent, idx + 1);
        matches!(
            compare_boundary_points_raw(tree, before, self.start),
            Ok(Ordering::Greater | Ordering::Equal)
        ) && matches!(
            compare_boundary_points_raw(tree, after, self.end),
            Ok(Ordering::Less | Ordering::Equal)
        )
    }

    /// `Range.prototype.toString()` — concatenates all selected text in tree order.
    pub fn to_string(&self, tree: &DomTree) -> String {
        if self.collapsed() {
            return String::new();
        }
        if self.start.container == self.end.container
            && let Some(node) = tree.get_node(self.start.container)
                && let NodeData::Text(ref s) = node.data {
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
            && let NodeData::Text(ref s) = n.data {
                let len = s.chars().count();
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

    /// `Range.prototype.deleteContents()` (WHATWG DOM §5.5).
    pub fn delete_contents(&mut self, tree: &mut DomTree) -> Result<(), RangeError> {
        if self.collapsed() {
            return Ok(());
        }
        let start = self.start;
        let end = self.end;

        // Fast path: same Text or Comment node.
        if start.container == end.container {
            let is_char_data = matches!(
                tree.get_node(start.container).map(|n| &n.data),
                Some(NodeData::Text(_) | NodeData::Comment(_))
            );
            if is_char_data {
                if let Some(node) = tree.get_node_mut(start.container) {
                    match &mut node.data {
                        NodeData::Text(s) | NodeData::Comment(s) => {
                            splice_out_chars(s, start.offset, end.offset);
                        }
                        _ => {}
                    }
                }
                self.end = self.start;
                return Ok(());
            }
        }

        // Compute new collapsed boundary point per WHATWG DOM §5.5 step 4.
        let new_bp = if tree.is_inclusive_ancestor(start.container, end.container) {
            start
        } else {
            let mut ref_node = start.container;
            while let Some(p) = tree.parent(ref_node) {
                if tree.is_inclusive_ancestor(p, end.container) {
                    break;
                }
                ref_node = p;
            }
            if let Some(p) = tree.parent(ref_node) {
                let idx = child_index(tree, ref_node).unwrap_or(0);
                BoundaryPoint::new(p, idx + 1)
            } else {
                start
            }
        };

        // Trim start text node if partially selected.
        if matches!(
            tree.get_node(start.container).map(|n| &n.data),
            Some(NodeData::Text(_) | NodeData::Comment(_))
        )
            && let Some(node) = tree.get_node_mut(start.container) {
                match &mut node.data {
                    NodeData::Text(s) | NodeData::Comment(s) => {
                        let len = s.chars().count();
                        splice_out_chars(s, start.offset, len);
                    }
                    _ => {}
                }
            }

        // Trim end text node if partially selected.
        if start.container != end.container
            && matches!(
                tree.get_node(end.container).map(|n| &n.data),
                Some(NodeData::Text(_) | NodeData::Comment(_))
            )
            && let Some(node) = tree.get_node_mut(end.container) {
                match &mut node.data {
                    NodeData::Text(s) | NodeData::Comment(s) => {
                        splice_out_chars(s, 0, end.offset);
                    }
                    _ => {}
                }
            }

        // Remove all top-most nodes completely contained in the range.
        if let Some(lca) = self.common_ancestor_container(tree) {
            let mut to_remove = Vec::new();
            self.collect_topmost_contained(tree, lca, &mut to_remove);
            for id in to_remove {
                let _ = tree.detach_node(id);
            }
        }

        self.start = new_bp;
        self.end = new_bp;
        Ok(())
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

    /// `Range.prototype.cloneContents()` (WHATWG DOM §5.5).
    /// Returns a newly created detached fragment container (`<fragment>`) holding the cloned nodes.
    pub fn clone_contents(&self, tree: &mut DomTree) -> Result<NodeId, RangeError> {
        let frag = tree.create_element("document-fragment");
        if self.collapsed() {
            return Ok(frag);
        }

        // Fast path: same Text or Comment node.
        if self.start.container == self.end.container
            && let Some(node) = tree.get_node(self.start.container) {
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
            .ok_or(RangeError::WrongDocumentError)?;
        self.clone_range_branch(tree, lca, frag)?;
        Ok(frag)
    }

    fn clone_range_branch(
        &self,
        tree: &mut DomTree,
        node: NodeId,
        dest_parent: NodeId,
    ) -> Result<(), RangeError> {
        let children = tree.children(node);
        for child in children {
            if self.contains_node_completely(tree, child) {
                let cloned = clone_subtree(tree, child)?;
                tree.append_child(dest_parent, cloned)?;
                continue;
            }
            if child == self.start.container
                && let Some(n) = tree.get_node(child) {
                    match &n.data {
                        NodeData::Text(s) => {
                            let len = s.chars().count();
                            let sub = slice_chars(s, self.start.offset, len);
                            let tid = tree.create_text(&sub);
                            tree.append_child(dest_parent, tid)?;
                            continue;
                        }
                        NodeData::Comment(s) => {
                            let len = s.chars().count();
                            let sub = slice_chars(s, self.start.offset, len);
                            let cid = tree.create_comment(&sub);
                            tree.append_child(dest_parent, cid)?;
                            continue;
                        }
                        _ => {}
                    }
                }
            if child == self.end.container
                && let Some(n) = tree.get_node(child) {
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
                let shallow = clone_single_node(tree, child)?;
                tree.append_child(dest_parent, shallow)?;
                self.clone_range_branch(tree, child, shallow)?;
            }
        }
        Ok(())
    }

    /// `Range.prototype.extractContents()` (WHATWG DOM §5.5).
    /// Removes the selected contents from `tree`, returns them in a detached fragment container,
    /// and collapses the range to the extraction point.
    pub fn extract_contents(&mut self, tree: &mut DomTree) -> Result<NodeId, RangeError> {
        let frag = self.clone_contents(tree)?;
        self.delete_contents(tree)?;
        Ok(frag)
    }

    /// `Range.prototype.insertNode(node)` (WHATWG DOM §5.5).
    /// Inserts `node` at the start boundary point, splitting a `Text` node if needed.
    pub fn insert_node(&mut self, tree: &mut DomTree, node: NodeId) -> Result<(), RangeError> {
        if node == self.start.container || tree.is_inclusive_ancestor(node, self.start.container) {
            return Err(RangeError::HierarchyRequestError(
                "cannot insert an ancestor into its own descendant".into(),
            ));
        }

        let start_type = tree
            .node_type(self.start.container)
            .ok_or(RangeError::Dom(DomError::NodeNotFound))?;

        match start_type {
            NodeType::Comment => {
                return Err(RangeError::HierarchyRequestError(
                    "cannot insertNode into a Comment container".into(),
                ));
            }
            NodeType::Text => {
                let parent = tree.parent(self.start.container).ok_or_else(|| {
                    RangeError::HierarchyRequestError(
                        "Text container has no parent for insertNode".into(),
                    )
                })?;
                let tail = split_text_node(tree, self.start.container, self.start.offset)?;
                tree.insert_before(parent, node, Some(tail))?;
                if self.collapsed()
                    && let Some(idx) = child_index(tree, tail) {
                        self.end = BoundaryPoint::new(parent, idx);
                    }
            }
            NodeType::Document | NodeType::Element => {
                let kids = tree.children(self.start.container);
                let ref_child = kids.get(self.start.offset).copied();
                tree.insert_before(self.start.container, node, ref_child)?;
                if self.collapsed() {
                    self.end = BoundaryPoint::new(self.start.container, self.start.offset + 1);
                }
            }
        }
        Ok(())
    }

    /// `Range.prototype.surroundContents(newParent)` (WHATWG DOM §5.5).
    /// Fails with `InvalidStateError` if a non-`Text` node is partially selected.
    pub fn surround_contents(
        &mut self,
        tree: &mut DomTree,
        new_parent: NodeId,
    ) -> Result<(), RangeError> {
        // Step 1: Check for any partially-selected non-Text node.
        let path_start = root_path(tree, self.start.container);
        let path_end = root_path(tree, self.end.container);
        let lca = self
            .common_ancestor_container(tree)
            .ok_or(RangeError::WrongDocumentError)?;

        for &anc in path_start.iter().chain(path_end.iter()) {
            if anc == lca || tree.is_inclusive_ancestor(anc, lca) {
                continue;
            }
            if tree.node_type(anc) != Some(NodeType::Text) {
                return Err(RangeError::InvalidStateError(
                    "surroundContents cannot split a partially selected non-Text node".into(),
                ));
            }
        }

        // Step 2: Validate newParent is an Element.
        if tree.node_type(new_parent) != Some(NodeType::Element) {
            return Err(RangeError::InvalidNodeTypeError(
                "surroundContents requires an Element as newParent".into(),
            ));
        }

        // Step 3: Extract contents.
        let fragment = self.extract_contents(tree)?;

        // Step 4: Clear existing children of newParent.
        for existing in tree.children(new_parent) {
            let _ = tree.detach_node(existing);
        }

        // Step 5: Insert newParent at the collapsed start point.
        self.insert_node(tree, new_parent)?;

        // Step 6: Move extracted fragment children into newParent.
        for child in tree.children(fragment) {
            tree.append_child(new_parent, child)?;
        }

        // Step 7: Select newParent.
        self.select_node(tree, new_parent)?;
        Ok(())
    }

    // --- Live Range mutation adjustment hooks (WHATWG DOM §5.2) ---

    /// Adjusts boundary points when `count` children are inserted into `parent` at `index`.
    pub fn adjust_for_insert(&mut self, parent: NodeId, index: usize, count: usize) {
        if self.start.container == parent && self.start.offset > index {
            self.start.offset += count;
        }
        if self.end.container == parent && self.end.offset > index {
            self.end.offset += count;
        }
    }

    /// Adjusts boundary points when `removed` (child `index` of `old_parent`) is removed.
    pub fn adjust_for_remove(
        &mut self,
        tree: &DomTree,
        removed: NodeId,
        old_parent: NodeId,
        index: usize,
    ) {
        if tree.is_inclusive_ancestor(removed, self.start.container) {
            self.start = BoundaryPoint::new(old_parent, index);
        } else if self.start.container == old_parent && self.start.offset > index {
            self.start.offset -= 1;
        }

        if tree.is_inclusive_ancestor(removed, self.end.container) {
            self.end = BoundaryPoint::new(old_parent, index);
        } else if self.end.container == old_parent && self.end.offset > index {
            self.end.offset -= 1;
        }
    }

    /// Adjusts boundary points when `old_text` is split at `offset` producing `new_text`.
    pub fn adjust_for_split_text(&mut self, old_text: NodeId, new_text: NodeId, offset: usize) {
        if self.start.container == old_text && self.start.offset > offset {
            self.start = BoundaryPoint::new(new_text, self.start.offset - offset);
        }
        if self.end.container == old_text && self.end.offset > offset {
            self.end = BoundaryPoint::new(new_text, self.end.offset - offset);
        }
    }

    /// After a split: a boundary point in `parent` just past the split node (offset
    /// `index + 1`) moves past the new node too (WHATWG DOM "split a Text node", 7.4-7.5).
    pub fn adjust_for_split_parent(&mut self, parent: NodeId, index: usize) {
        for bp in [&mut self.start, &mut self.end] {
            if bp.container == parent && bp.offset == index + 1 {
                bp.offset += 1;
            }
        }
    }

    /// `normalize()` merged `merged` (child `index` of `parent`) into `into` at character
    /// offset `at`: points in it or just before it follow its data.
    pub fn adjust_for_merge_text(&mut self, merged: NodeId, parent: Option<NodeId>, index: usize, into: NodeId, at: usize) {
        for bp in [&mut self.start, &mut self.end] {
            if bp.container == merged {
                *bp = BoundaryPoint::new(into, at + bp.offset);
            } else if Some(bp.container) == parent && bp.offset == index {
                *bp = BoundaryPoint::new(into, at);
            }
        }
    }

    /// Adjusts boundary points when character data in `node` replaces `[offset..offset+removed_len)`
    /// with `inserted_len` characters.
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

/// Tracks live `Range` instances for a document so DOM mutations keep all live ranges valid.
#[derive(Debug, Default, Clone)]
pub struct LiveRangeRegistry {
    next_id: u64,
    ranges: HashMap<u64, Range>,
}

impl LiveRangeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create(&mut self, root: NodeId) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.ranges.insert(id, Range::new(root));
        id
    }

    pub fn insert(&mut self, range: Range) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.ranges.insert(id, range);
        id
    }

    pub fn get(&self, id: u64) -> Option<&Range> {
        self.ranges.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Range> {
        self.ranges.get_mut(&id)
    }

    pub fn remove(&mut self, id: u64) -> Option<Range> {
        self.ranges.remove(&id)
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn notify_insert(&mut self, parent: NodeId, index: usize, count: usize) {
        for r in self.ranges.values_mut() {
            r.adjust_for_insert(parent, index, count);
        }
    }

    pub fn notify_remove(&mut self, tree: &DomTree, removed: NodeId, old_parent: NodeId, index: usize) {
        if self.ranges.is_empty() {
            return;
        }
        // Many ranges share containers: ask "is this container inside the removed
        // subtree?" once per container. A removed leaf contains only itself.
        let leaf = tree.get_node(removed).is_none_or(|n| n.first_child.is_none());
        let mut inside: HashMap<NodeId, bool> = HashMap::new();
        let mut within = |c: NodeId| -> bool {
            if c == removed {
                return true;
            }
            if leaf {
                return false;
            }
            *inside.entry(c).or_insert_with(|| tree.is_inclusive_ancestor(removed, c))
        };
        for r in self.ranges.values_mut() {
            if within(r.start.container) {
                r.start = BoundaryPoint::new(old_parent, index);
            } else if r.start.container == old_parent && r.start.offset > index {
                r.start.offset -= 1;
            }
            if within(r.end.container) {
                r.end = BoundaryPoint::new(old_parent, index);
            } else if r.end.container == old_parent && r.end.offset > index {
                r.end.offset -= 1;
            }
        }
    }

    pub fn notify_split_text(&mut self, old_text: NodeId, new_text: NodeId, offset: usize) {
        for r in self.ranges.values_mut() {
            r.adjust_for_split_text(old_text, new_text, offset);
        }
    }

    pub fn notify_split_parent(&mut self, parent: NodeId, index: usize) {
        for r in self.ranges.values_mut() {
            r.adjust_for_split_parent(parent, index);
        }
    }

    pub fn notify_merge_text(&mut self, merged: NodeId, parent: Option<NodeId>, index: usize, into: NodeId, at: usize) {
        for r in self.ranges.values_mut() {
            r.adjust_for_merge_text(merged, parent, index, into, at);
        }
    }

    pub fn notify_replace_data(
        &mut self,
        node: NodeId,
        offset: usize,
        removed_len: usize,
        inserted_len: usize,
    ) {
        for r in self.ranges.values_mut() {
            r.adjust_for_replace_data(node, offset, removed_len, inserted_len);
        }
    }
}

// ============================================================================
// 2. W3C Selection API
// ============================================================================

/// `Selection.prototype.type` (`"None"`, `"Caret"`, or `"Range"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionType {
    None,
    Caret,
    Range,
}

impl SelectionType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Caret => "Caret",
            Self::Range => "Range",
        }
    }
}

/// Direction of a `Selection` (`"none"`, `"forward"`, or `"backward"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Default)]
pub enum SelectionDirection {
    #[default]
    None,
    Forward,
    Backward,
}

impl SelectionDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Forward => "forward",
            Self::Backward => "backward",
        }
    }
}

/// Alter mode for `Selection.prototype.modify(alter, direction, granularity)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionAlter {
    Move,
    Extend,
}

/// Movement granularity for `Selection.prototype.modify(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionGranularity {
    Character,
    Word,
    LineBoundary,
    DocumentBoundary,
}

/// Live W3C `Selection` representing the user's or script's active text selection.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    range: Option<Range>,
    direction: SelectionDirection,
}


impl Selection {
    pub fn new() -> Self {
        Self {
            range: None,
            direction: SelectionDirection::None,
        }
    }

    pub fn range_count(&self) -> usize {
        usize::from(self.range.is_some())
    }

    pub fn is_collapsed(&self) -> bool {
        self.range.is_none_or(|r| r.collapsed())
    }

    pub fn selection_type(&self) -> SelectionType {
        match self.range {
            None => SelectionType::None,
            Some(r) if r.collapsed() => SelectionType::Caret,
            Some(_) => SelectionType::Range,
        }
    }

    pub fn direction(&self) -> SelectionDirection {
        if self.range.is_none() {
            SelectionDirection::None
        } else {
            self.direction
        }
    }

    pub fn anchor_node(&self) -> Option<NodeId> {
        let r = self.range?;
        Some(match self.direction {
            SelectionDirection::Backward => r.end_container(),
            _ => r.start_container(),
        })
    }

    pub fn anchor_offset(&self) -> usize {
        let Some(r) = self.range else {
            return 0;
        };
        match self.direction {
            SelectionDirection::Backward => r.end_offset(),
            _ => r.start_offset(),
        }
    }

    pub fn focus_node(&self) -> Option<NodeId> {
        let r = self.range?;
        Some(match self.direction {
            SelectionDirection::Backward => r.start_container(),
            _ => r.end_container(),
        })
    }

    pub fn focus_offset(&self) -> usize {
        let Some(r) = self.range else {
            return 0;
        };
        match self.direction {
            SelectionDirection::Backward => r.start_offset(),
            _ => r.end_offset(),
        }
    }

    pub fn get_range_at(&self, index: usize) -> Result<Range, RangeError> {
        if index != 0 {
            return Err(RangeError::IndexSizeError(format!(
                "getRangeAt({index}) out of bounds (rangeCount={})",
                self.range_count()
            )));
        }
        self.range.ok_or_else(|| {
            RangeError::IndexSizeError("getRangeAt(0) called on empty selection".into())
        })
    }

    pub fn add_range(&mut self, range: Range) {
        if self.range.is_none() {
            self.range = Some(range);
            self.direction = if range.collapsed() {
                SelectionDirection::None
            } else {
                SelectionDirection::Forward
            };
        }
    }

    pub fn remove_range(&mut self, range: &Range) -> Result<(), RangeError> {
        if self.range.as_ref() == Some(range) {
            self.range = None;
            self.direction = SelectionDirection::None;
            Ok(())
        } else {
            Err(RangeError::NotSupportedError(
                "NotFoundError: range is not in selection".into(),
            ))
        }
    }

    pub fn remove_all_ranges(&mut self) {
        self.range = None;
        self.direction = SelectionDirection::None;
    }

    pub fn empty(&mut self) {
        self.remove_all_ranges();
    }

    pub fn collapse(
        &mut self,
        tree: &DomTree,
        node: Option<NodeId>,
        offset: usize,
    ) -> Result<(), RangeError> {
        let Some(node_id) = node else {
            self.remove_all_ranges();
            return Ok(());
        };
        let len = node_length(tree, node_id)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "Selection.collapse offset {offset} exceeds length {len}"
            )));
        }
        let mut r = Range::new(node_id);
        r.set_start(tree, node_id, offset)?;
        r.collapse(true);
        self.range = Some(r);
        self.direction = SelectionDirection::None;
        Ok(())
    }

    pub fn set_position(
        &mut self,
        tree: &DomTree,
        node: Option<NodeId>,
        offset: usize,
    ) -> Result<(), RangeError> {
        self.collapse(tree, node, offset)
    }

    pub fn collapse_to_start(&mut self) -> Result<(), RangeError> {
        let r = self.range.as_mut().ok_or_else(|| {
            RangeError::InvalidStateError("collapseToStart: selection has no range".into())
        })?;
        r.collapse(true);
        self.direction = SelectionDirection::None;
        Ok(())
    }

    pub fn collapse_to_end(&mut self) -> Result<(), RangeError> {
        let r = self.range.as_mut().ok_or_else(|| {
            RangeError::InvalidStateError("collapseToEnd: selection has no range".into())
        })?;
        r.collapse(false);
        self.direction = SelectionDirection::None;
        Ok(())
    }

    /// `Selection.prototype.extend(node, offset)` — moves focus to `(node, offset)` while
    /// keeping the anchor fixed (supporting both forward and backward selections).
    pub fn extend(
        &mut self,
        tree: &DomTree,
        node: NodeId,
        offset: usize,
    ) -> Result<(), RangeError> {
        let anchor_node = self.anchor_node().ok_or_else(|| {
            RangeError::InvalidStateError("extend: selection has no anchor".into())
        })?;
        let anchor_offset = self.anchor_offset();
        let len = node_length(tree, node)?;
        if offset > len {
            return Err(RangeError::IndexSizeError(format!(
                "extend offset {offset} exceeds length {len}"
            )));
        }
        let anchor = BoundaryPoint::new(anchor_node, anchor_offset);
        let focus = BoundaryPoint::new(node, offset);

        let ord = compare_boundary_points_raw(tree, anchor, focus)?;
        let mut new_range = Range::new(anchor_node);
        match ord {
            Ordering::Less | Ordering::Equal => {
                new_range.set_start(tree, anchor.container, anchor.offset)?;
                new_range.set_end(tree, focus.container, focus.offset)?;
                self.direction = if ord == Ordering::Equal {
                    SelectionDirection::None
                } else {
                    SelectionDirection::Forward
                };
            }
            Ordering::Greater => {
                new_range.set_start(tree, focus.container, focus.offset)?;
                new_range.set_end(tree, anchor.container, anchor.offset)?;
                self.direction = SelectionDirection::Backward;
            }
        }
        self.range = Some(new_range);
        Ok(())
    }

    /// `Selection.prototype.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset)`.
    pub fn set_base_and_extent(
        &mut self,
        tree: &DomTree,
        anchor_node: NodeId,
        anchor_offset: usize,
        focus_node: NodeId,
        focus_offset: usize,
    ) -> Result<(), RangeError> {
        self.collapse(tree, Some(anchor_node), anchor_offset)?;
        self.extend(tree, focus_node, focus_offset)
    }

    /// `Selection.prototype.selectAllChildren(node)`.
    pub fn select_all_children(&mut self, tree: &DomTree, node: NodeId) -> Result<(), RangeError> {
        let mut r = Range::new(node);
        r.select_node_contents(tree, node)?;
        self.range = Some(r);
        self.direction = if r.collapsed() {
            SelectionDirection::None
        } else {
            SelectionDirection::Forward
        };
        Ok(())
    }

    /// `Selection.prototype.deleteFromDocument()`.
    pub fn delete_from_document(&mut self, tree: &mut DomTree) -> Result<(), RangeError> {
        if let Some(ref mut r) = self.range {
            r.delete_contents(tree)?;
            self.direction = SelectionDirection::None;
        }
        Ok(())
    }

    /// `Selection.prototype.containsNode(node, allowPartialContainment)`.
    pub fn contains_node(
        &self,
        tree: &DomTree,
        node: NodeId,
        allow_partial: bool,
    ) -> Result<bool, RangeError> {
        let Some(r) = self.range else {
            return Ok(false);
        };
        if allow_partial {
            r.intersects_node(tree, node)
        } else {
            Ok(r.contains_node_completely(tree, node))
        }
    }

    /// `Selection.prototype.toString()`.
    pub fn to_string(&self, tree: &DomTree) -> String {
        self.range.map(|r| r.to_string(tree)).unwrap_or_default()
    }

    /// `Selection.prototype.modify(alter, direction, granularity)` for caret/word/boundary navigation.
    pub fn modify(
        &mut self,
        tree: &DomTree,
        alter: SelectionAlter,
        direction: SelectionDirection,
        granularity: SelectionGranularity,
    ) -> Result<(), RangeError> {
        let Some(focus_node) = self.focus_node() else {
            return Ok(());
        };
        let focus_offset = self.focus_offset();
        let forward = !matches!(direction, SelectionDirection::Backward);

        let new_offset = if let Some(NodeData::Text(s)) = tree.get_node(focus_node).map(|n| &n.data) {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len();
            match granularity {
                SelectionGranularity::Character => {
                    if forward {
                        (focus_offset + 1).min(len)
                    } else {
                        focus_offset.saturating_sub(1)
                    }
                }
                SelectionGranularity::Word => {
                    if forward {
                        let mut i = focus_offset.min(len);
                        while i < len && !chars[i].is_alphanumeric() {
                            i += 1;
                        }
                        while i < len && chars[i].is_alphanumeric() {
                            i += 1;
                        }
                        i
                    } else {
                        let mut i = focus_offset.min(len);
                        while i > 0 && !chars[i - 1].is_alphanumeric() {
                            i -= 1;
                        }
                        while i > 0 && chars[i - 1].is_alphanumeric() {
                            i -= 1;
                        }
                        i
                    }
                }
                SelectionGranularity::LineBoundary | SelectionGranularity::DocumentBoundary => {
                    if forward { len } else { 0 }
                }
            }
        } else {
            let len = node_length(tree, focus_node)?;
            if forward {
                (focus_offset + 1).min(len)
            } else {
                focus_offset.saturating_sub(1)
            }
        };

        match alter {
            SelectionAlter::Move => self.collapse(tree, Some(focus_node), new_offset),
            SelectionAlter::Extend => self.extend(tree, focus_node, new_offset),
        }
    }
}

// ============================================================================
// 3. HTML Custom Elements v1 (HTML Living Standard §4.13)
// ============================================================================

/// Reserved hyphenated names forbidden by HTML Living Standard §4.13.2.
const FORBIDDEN_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// Checks whether a character is a valid `PCENChar` per HTML Living Standard §4.13.2.
fn is_pcen_char(c: char) -> bool {
    matches!(
        c as u32,
        0x2D | 0x2E | 0x30..=0x39 | 0x5F | 0x61..=0x7A | 0xB7
            | 0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x37D | 0x37F..=0x1FFF
            | 0x200C..=0x200D | 0x203F..=0x2040 | 0x2070..=0x218F
            | 0x2C00..=0x2FEF | 0x3001..=0xD7FF | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD | 0x10000..=0xEFFFF
    )
}

/// Validates a Potential Custom Element Name per HTML Living Standard §4.13.2.
/// Must start with an ASCII lowercase letter, contain at least one `-`, contain only
/// valid `PCENChar`s (no ASCII uppercase), and not be one of the 8 reserved SVG/MathML names.
pub fn is_valid_custom_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    if !name.contains('-') {
        return false;
    }
    if !chars.all(is_pcen_char) {
        return false;
    }
    !FORBIDDEN_CUSTOM_ELEMENT_NAMES.contains(&name)
}

/// Errors returned by `CustomElementRegistry` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomElementError {
    SyntaxError(String),
    NotSupportedError(String),
    NotFoundError(String),
    InvalidStateError(String),
}

impl std::fmt::Display for CustomElementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SyntaxError(m) => write!(f, "SyntaxError: {m}"),
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::NotFoundError(m) => write!(f, "NotFoundError: {m}"),
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
        }
    }
}

impl std::error::Error for CustomElementError {}

/// Lifecycle state of an element with respect to Custom Elements v1 (§4.13.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CustomElementState {
    #[default]
    Uncustomized,
    Undefined,
    Failed,
    Precustomized,
    Custom,
}

/// Definition registered via `customElements.define(name, constructor, options)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomElementDefinition {
    /// Custom element name (e.g. `"my-card"`).
    pub name: String,
    /// Local tag name (`name` for autonomous custom elements, or built-in tag for `extends`).
    pub local_name: String,
    /// Optional built-in tag name for customized built-in elements (`{ extends: "button" }`).
    pub extends: Option<String>,
    /// Opaque constructor token/id (for JS realm binding).
    pub constructor_id: u64,
    /// `observedAttributes` list that triggers `attributeChangedCallback`.
    pub observed_attributes: Vec<String>,
    /// `static formAssociated = true`.
    pub form_associated: bool,
    /// `static disabledFeatures = ['internals']`.
    pub disable_internals: bool,
    /// `static disabledFeatures = ['shadow']`.
    pub disable_shadow: bool,
    /// Callback presence flags.
    pub has_connected_callback: bool,
    pub has_disconnected_callback: bool,
    pub has_connected_move_callback: bool,
    pub has_adopted_callback: bool,
    pub has_attribute_changed_callback: bool,
    pub has_form_associated_callback: bool,
    pub has_form_disabled_callback: bool,
    pub has_form_reset_callback: bool,
    pub has_form_state_restore_callback: bool,
}

impl CustomElementDefinition {
    /// Creates an autonomous custom element definition with all standard lifecycle callbacks enabled.
    pub fn autonomous(name: &str, constructor_id: u64) -> Self {
        Self {
            name: name.to_string(),
            local_name: name.to_string(),
            extends: None,
            constructor_id,
            observed_attributes: Vec::new(),
            form_associated: false,
            disable_internals: false,
            disable_shadow: false,
            has_connected_callback: true,
            has_disconnected_callback: true,
            has_connected_move_callback: false,
            has_adopted_callback: true,
            has_attribute_changed_callback: true,
            has_form_associated_callback: false,
            has_form_disabled_callback: false,
            has_form_reset_callback: false,
            has_form_state_restore_callback: false,
        }
    }

    pub fn with_observed_attributes(mut self, attrs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.observed_attributes = attrs.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_form_associated(mut self, form_associated: bool) -> Self {
        self.form_associated = form_associated;
        if form_associated {
            self.has_form_associated_callback = true;
            self.has_form_disabled_callback = true;
            self.has_form_reset_callback = true;
            self.has_form_state_restore_callback = true;
        }
        self
    }

    pub fn with_extends(mut self, built_in: &str) -> Self {
        self.extends = Some(built_in.to_ascii_lowercase());
        self.local_name = built_in.to_ascii_lowercase();
        self
    }

    pub fn observes_attribute(&self, name: &str) -> bool {
        self.observed_attributes.iter().any(|a| a == name)
    }
}

/// A single queued custom element reaction (§4.13.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomElementReaction {
    Upgrade {
        element: NodeId,
        definition_name: String,
    },
    Connected {
        element: NodeId,
        definition_name: String,
    },
    Disconnected {
        element: NodeId,
        definition_name: String,
    },
    ConnectedMove {
        element: NodeId,
        definition_name: String,
    },
    Adopted {
        element: NodeId,
        definition_name: String,
        old_document_id: u64,
        new_document_id: u64,
    },
    AttributeChanged {
        element: NodeId,
        definition_name: String,
        local_name: String,
        old_value: Option<String>,
        new_value: Option<String>,
        namespace: Option<String>,
    },
    FormAssociated {
        element: NodeId,
        definition_name: String,
        form: Option<NodeId>,
    },
    FormDisabled {
        element: NodeId,
        definition_name: String,
        disabled: bool,
    },
    FormReset {
        element: NodeId,
        definition_name: String,
    },
    FormStateRestore {
        element: NodeId,
        definition_name: String,
        state: String,
        mode: String,
    },
}

impl CustomElementReaction {
    pub fn element(&self) -> NodeId {
        match self {
            Self::Upgrade { element, .. }
            | Self::Connected { element, .. }
            | Self::Disconnected { element, .. }
            | Self::ConnectedMove { element, .. }
            | Self::Adopted { element, .. }
            | Self::AttributeChanged { element, .. }
            | Self::FormAssociated { element, .. }
            | Self::FormDisabled { element, .. }
            | Self::FormReset { element, .. }
            | Self::FormStateRestore { element, .. } => *element,
        }
    }
}

/// WHATWG HTML §4.13.5 Custom Element Reactions Stack & Queue.
/// Supports nested `[CEReactions]` scopes plus the backup element queue for microtask delivery.
#[derive(Debug, Clone, Default)]
pub struct CustomElementReactionQueue {
    /// Stack of element reaction queues for active `[CEReactions]` scopes.
    ce_stack: Vec<VecDeque<CustomElementReaction>>,
    /// Backup queue used when reactions are enqueued outside any `[CEReactions]` scope.
    backup_queue: VecDeque<CustomElementReaction>,
    /// True when a microtask to flush `backup_queue` is pending.
    processing_backup: bool,
}

impl CustomElementReactionQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enters a `[CEReactions]` scope by pushing a fresh element queue onto the stack.
    pub fn enter_ce_reactions(&mut self) {
        self.ce_stack.push(VecDeque::new());
    }

    /// Leaves a `[CEReactions]` scope, popping and returning all reactions enqueued inside it
    /// in exact FIFO order for immediate invocation.
    pub fn leave_ce_reactions(&mut self) -> Vec<CustomElementReaction> {
        self.ce_stack
            .pop()
            .map(|q| q.into_iter().collect())
            .unwrap_or_default()
    }

    /// Enqueues a reaction into the top `[CEReactions]` queue, or the backup queue if empty.
    pub fn enqueue(&mut self, reaction: CustomElementReaction) {
        if let Some(top) = self.ce_stack.last_mut() {
            top.push_back(reaction);
        } else {
            self.backup_queue.push_back(reaction);
            self.processing_backup = true;
        }
    }

    /// True if there are reactions waiting in the backup queue.
    pub fn has_backup_reactions(&self) -> bool {
        !self.backup_queue.is_empty()
    }

    /// Drains the backup element queue (typically at the microtask checkpoint).
    pub fn drain_backup(&mut self) -> Vec<CustomElementReaction> {
        self.processing_backup = false;
        self.backup_queue.drain(..).collect()
    }

    /// Drains all queued reactions across active scopes and backup queue.
    pub fn drain_all(&mut self) -> Vec<CustomElementReaction> {
        let mut out = Vec::new();
        for scope in &mut self.ce_stack {
            out.extend(scope.drain(..));
        }
        out.extend(self.backup_queue.drain(..));
        self.processing_backup = false;
        out
    }

    pub fn scope_depth(&self) -> usize {
        self.ce_stack.len()
    }

    pub fn pending_count(&self) -> usize {
        let scoped: usize = self.ce_stack.iter().map(VecDeque::len).sum();
        scoped + self.backup_queue.len()
    }
}

/// Validity flags exposed via `ElementInternals.validity`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidityStateFlags {
    pub value_missing: bool,
    pub type_mismatch: bool,
    pub pattern_mismatch: bool,
    pub too_long: bool,
    pub too_short: bool,
    pub range_underflow: bool,
    pub range_overflow: bool,
    pub step_mismatch: bool,
    pub bad_input: bool,
    pub custom_error: bool,
}

impl ValidityStateFlags {
    pub fn is_valid(&self) -> bool {
        !(self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error)
    }
}

/// Per-element `ElementInternals` state for form-associated and stateful custom elements (§4.13.4).
#[derive(Debug, Clone, Default)]
pub struct ElementInternals {
    pub form: Option<NodeId>,
    pub form_value: Option<String>,
    pub form_state: Option<String>,
    pub validity: ValidityStateFlags,
    pub validation_message: String,
    pub aria_role: Option<String>,
    pub aria_label: Option<String>,
    pub aria_disabled: Option<String>,
    /// `ElementInternals.states` (`CustomStateSet`, matched by CSS `:state(...)`).
    pub states: HashSet<String>,
}

impl ElementInternals {
    pub fn set_form_value(&mut self, value: Option<String>, state: Option<String>) {
        self.form_value = value;
        self.form_state = state.or_else(|| self.form_value.clone());
    }

    pub fn set_validity(&mut self, flags: ValidityStateFlags, message: impl Into<String>) {
        let msg = message.into();
        self.validity = flags;
        self.validation_message = if self.validity.is_valid() {
            String::new()
        } else {
            msg
        };
    }

    pub fn check_validity(&self) -> bool {
        self.validity.is_valid()
    }

    pub fn add_state(&mut self, state: &str) {
        self.states.insert(state.to_string());
    }

    pub fn remove_state(&mut self, state: &str) -> bool {
        self.states.remove(state)
    }

    pub fn has_state(&self, state: &str) -> bool {
        self.states.contains(state)
    }
}

/// Full HTML Custom Elements v1 `CustomElementRegistry` (§4.13.4).
#[derive(Debug, Clone, Default)]
pub struct CustomElementRegistry {
    definitions_by_name: HashMap<String, CustomElementDefinition>,
    name_by_constructor: HashMap<u64, String>,
    element_states: HashMap<NodeId, CustomElementState>,
    element_definitions: HashMap<NodeId, String>,
    internals: HashMap<NodeId, ElementInternals>,
    /// Pending `whenDefined(name)` waiter IDs resolved as soon as `name` is defined.
    when_defined_waiters: HashMap<String, Vec<u64>>,
    resolved_waiters: VecDeque<(u64, String)>,
    next_waiter_id: u64,
    /// Associated reaction queue.
    pub reactions: CustomElementReactionQueue,
}

impl CustomElementRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// `customElements.define(name, constructor, options)` (§4.13.4).
    /// Validates the custom element name, registers the definition, marks the tag as
    /// defined in `DomTree` (for `:defined`), resolves any `whenDefined` waiters,
    /// and upgrades all matching shadow-including descendants in `tree`!
    pub fn define(
        &mut self,
        tree: &mut DomTree,
        def: CustomElementDefinition,
    ) -> Result<(), CustomElementError> {
        if !is_valid_custom_element_name(&def.name) {
            return Err(CustomElementError::SyntaxError(format!(
                "'{}' is not a valid custom element name",
                def.name
            )));
        }
        if self.definitions_by_name.contains_key(&def.name) {
            return Err(CustomElementError::NotSupportedError(format!(
                "custom element '{}' has already been defined",
                def.name
            )));
        }
        if self.name_by_constructor.contains_key(&def.constructor_id) {
            return Err(CustomElementError::NotSupportedError(
                "constructor has already been used to define a custom element".into(),
            ));
        }
        if let Some(ref ext) = def.extends
            && is_valid_custom_element_name(ext) {
                return Err(CustomElementError::NotSupportedError(format!(
                    "cannot extend another custom element '{ext}'"
                )));
            }

        let name = def.name.clone();
        self.name_by_constructor
            .insert(def.constructor_id, name.clone());
        self.definitions_by_name.insert(name.clone(), def);
        tree.define_custom_element(&name);

        // Resolve any pending `whenDefined(name)` promises.
        if let Some(waiters) = self.when_defined_waiters.remove(&name) {
            for wid in waiters {
                self.resolved_waiters.push_back((wid, name.clone()));
            }
        }

        // Upgrade all matching connected elements in tree order.
        let root = tree.root_id();
        self.upgrade(tree, root);
        Ok(())
    }

    /// `customElements.get(name)` — returns the registered definition if any.
    pub fn get(&self, name: &str) -> Option<&CustomElementDefinition> {
        self.definitions_by_name.get(name)
    }

    /// `customElements.getName(constructor)` — returns the registered custom element name.
    pub fn get_name(&self, constructor_id: u64) -> Option<&str> {
        self.name_by_constructor.get(&constructor_id).map(String::as_str)
    }

    /// Returns the custom element state of `node`.
    pub fn state_of(&self, tree: &DomTree, node: NodeId) -> CustomElementState {
        if let Some(&st) = self.element_states.get(&node) {
            return st;
        }
        if let Some(tag) = tree.tag_name(node)
            && tree.namespace(node) == Some(Namespace::Html) && is_valid_custom_element_name(tag) {
                return CustomElementState::Undefined;
            }
        CustomElementState::Uncustomized
    }

    /// `customElements.whenDefined(name)` — validates `name` and returns either
    /// `Ok(None)` if already defined, or `Ok(Some(waiter_id))` if pending.
    pub fn when_defined(&mut self, name: &str) -> Result<Option<u64>, CustomElementError> {
        if !is_valid_custom_element_name(name) {
            return Err(CustomElementError::SyntaxError(format!(
                "'{name}' is not a valid custom element name"
            )));
        }
        if self.definitions_by_name.contains_key(name) {
            return Ok(None);
        }
        self.next_waiter_id += 1;
        let wid = self.next_waiter_id;
        self.when_defined_waiters
            .entry(name.to_string())
            .or_default()
            .push(wid);
        Ok(Some(wid))
    }

    /// Drains `(waiter_id, name)` pairs resolved by recent `define()` calls.
    pub fn drain_resolved_when_defined(&mut self) -> Vec<(u64, String)> {
        self.resolved_waiters.drain(..).collect()
    }

    /// Matches a DOM element against registered custom element definitions
    /// (autonomous `<my-el>` or customized built-in `<button is="my-btn">`).
    fn matching_definition_name(&self, tree: &DomTree, node: NodeId) -> Option<String> {
        if tree.namespace(node) != Some(Namespace::Html) {
            return None;
        }
        let tag = tree.tag_name(node)?;
        if let Some(def) = self.definitions_by_name.get(tag)
            && def.extends.is_none() {
                return Some(def.name.clone());
            }
        if let Some(is_attr) = tree.get_attribute(node, "is")
            && let Some(def) = self.definitions_by_name.get(is_attr)
                && def.extends.as_deref() == Some(tag) {
                    return Some(def.name.clone());
                }
        None
    }

    /// `customElements.upgrade(root)` (§4.13.4) — traverses `root` and its descendants in
    /// tree order and enqueues upgrade + initial `attributeChangedCallback` + `connectedCallback`
    /// reactions for every un-upgraded matching candidate.
    pub fn upgrade(&mut self, tree: &DomTree, root: NodeId) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.node_type(id) == Some(NodeType::Element) {
                self.try_upgrade_element(tree, id);
            }
            let children = tree.children(id);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }

    /// Upgrades a single element if it matches a registered definition and is not yet `Custom`.
    pub fn try_upgrade_element(&mut self, tree: &DomTree, element: NodeId) -> bool {
        if matches!(
            self.element_states.get(&element),
            Some(CustomElementState::Custom | CustomElementState::Failed)
        ) {
            return false;
        }
        let Some(def_name) = self.matching_definition_name(tree, element) else {
            return false;
        };
        let Some(def) = self.definitions_by_name.get(&def_name).cloned() else {
            return false;
        };

        self.element_states.insert(element, CustomElementState::Custom);
        self.element_definitions.insert(element, def_name.clone());

        // Per HTML §4.13.6 upgrade algorithm:
        // 1. Enqueue Upgrade reaction (constructor invocation).
        self.reactions.enqueue(CustomElementReaction::Upgrade {
            element,
            definition_name: def_name.clone(),
        });

        // 2. For every existing attribute in observedAttributes, enqueue attributeChangedCallback.
        if def.has_attribute_changed_callback && !def.observed_attributes.is_empty()
            && let Some(node) = tree.get_node(element)
                && let NodeData::Element(ref el) = node.data {
                    for (attr_name, attr_val) in &el.attributes {
                        if def.observes_attribute(attr_name) {
                            self.reactions.enqueue(CustomElementReaction::AttributeChanged {
                                element,
                                definition_name: def_name.clone(),
                                local_name: attr_name.clone(),
                                old_value: None,
                                new_value: Some(attr_val.clone()),
                                namespace: None,
                            });
                        }
                    }
                }

        // 3. If element is connected to the document root, enqueue connectedCallback.
        if tree.is_inclusive_ancestor(tree.root_id(), element) && def.has_connected_callback {
            self.reactions.enqueue(CustomElementReaction::Connected {
                element,
                definition_name: def_name.clone(),
            });
        }

        // 4. If form-associated and inside a `<form>`, enqueue formAssociatedCallback.
        if def.form_associated && def.has_form_associated_callback
            && let Some(form_id) = find_ancestor_form(tree, element) {
                self.internals
                    .entry(element)
                    .or_default()
                    .form = Some(form_id);
                self.reactions.enqueue(CustomElementReaction::FormAssociated {
                    element,
                    definition_name: def_name,
                    form: Some(form_id),
                });
            }

        true
    }

    /// Marks an element's upgrade as `Failed` (e.g. constructor threw an exception).
    pub fn mark_upgrade_failed(&mut self, element: NodeId) {
        self.element_states.insert(element, CustomElementState::Failed);
    }

    /// Notifies the registry that `element` was inserted into a connected document tree.
    pub fn notify_connected(&mut self, tree: &DomTree, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            // Upgrade handles initial connectedCallback if defined.
            self.try_upgrade_element(tree, element);
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name) {
                if def.has_connected_callback {
                    self.reactions.enqueue(CustomElementReaction::Connected {
                        element,
                        definition_name: def_name.clone(),
                    });
                }
                if def.form_associated && def.has_form_associated_callback {
                    let form = find_ancestor_form(tree, element);
                    self.internals.entry(element).or_default().form = form;
                    self.reactions.enqueue(CustomElementReaction::FormAssociated {
                        element,
                        definition_name: def_name,
                        form,
                    });
                }
            }
    }

    /// Notifies the registry that `element` was removed from a connected document tree.
    pub fn notify_disconnected(&mut self, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
                && def.has_disconnected_callback {
                    self.reactions.enqueue(CustomElementReaction::Disconnected {
                        element,
                        definition_name: def_name,
                    });
                }
    }

    /// Notifies the registry that `element` was adopted into a new document.
    pub fn notify_adopted(&mut self, element: NodeId, old_document_id: u64, new_document_id: u64) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
                && def.has_adopted_callback {
                    self.reactions.enqueue(CustomElementReaction::Adopted {
                        element,
                        definition_name: def_name,
                        old_document_id,
                        new_document_id,
                    });
                }
    }

    /// Notifies the registry that an attribute changed on `element`.
    /// Only enqueues `attributeChangedCallback` if the attribute is in `observedAttributes`.
    pub fn notify_attribute_changed(
        &mut self,
        element: NodeId,
        local_name: &str,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
                && def.has_attribute_changed_callback && def.observes_attribute(local_name) {
                    self.reactions.enqueue(CustomElementReaction::AttributeChanged {
                        element,
                        definition_name: def_name,
                        local_name: local_name.to_string(),
                        old_value,
                        new_value,
                        namespace: None,
                    });
                }
    }

    /// Notifies a form-associated custom element that its disabled state changed.
    pub fn notify_form_disabled(&mut self, element: NodeId, disabled: bool) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
                && def.form_associated && def.has_form_disabled_callback {
                    self.reactions.enqueue(CustomElementReaction::FormDisabled {
                        element,
                        definition_name: def_name,
                        disabled,
                    });
                }
    }

    /// Notifies a form-associated custom element that its owning `<form>` was reset.
    pub fn notify_form_reset(&mut self, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
                && def.form_associated && def.has_form_reset_callback {
                    self.reactions.enqueue(CustomElementReaction::FormReset {
                        element,
                        definition_name: def_name,
                    });
                }
    }

    /// `HTMLElement.prototype.attachInternals()` (§4.13.4).
    pub fn attach_internals(
        &mut self,
        element: NodeId,
    ) -> Result<&mut ElementInternals, CustomElementError> {
        if let Some(def_name) = self.element_definitions.get(&element)
            && let Some(def) = self.definitions_by_name.get(def_name)
                && def.disable_internals {
                    return Err(CustomElementError::NotSupportedError(
                        "attachInternals is disabled for this custom element".into(),
                    ));
                }
        if self.internals.contains_key(&element) {
            return Err(CustomElementError::NotSupportedError(
                "ElementInternals already attached to this element".into(),
            ));
        }
        Ok(self.internals.entry(element).or_default())
    }

    pub fn internals(&self, element: NodeId) -> Option<&ElementInternals> {
        self.internals.get(&element)
    }

    pub fn internals_mut(&mut self, element: NodeId) -> Option<&mut ElementInternals> {
        self.internals.get_mut(&element)
    }

    /// Drains all queued custom element reactions.
    pub fn drain_reactions(&mut self) -> Vec<CustomElementReaction> {
        self.reactions.drain_all()
    }
}

fn find_ancestor_form(tree: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = tree.parent(node);
    while let Some(id) = cur {
        if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

// ============================================================================
// 4. Declarative Shadow DOM & Slot Assignment Helper (WHATWG DOM §4.8)
// ============================================================================

/// Shadow root encapsulation mode (`"open"` or `"closed"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

impl ShadowRootMode {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("open") {
            Some(Self::Open)
        } else if s.eq_ignore_ascii_case("closed") {
            Some(Self::Closed)
        } else {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

/// Slot assignment mode (`"named"` or `"manual"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotAssignmentMode {
    #[default]
    Named,
    Manual,
}

impl SlotAssignmentMode {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("manual") {
            Some(Self::Manual)
        } else if s.eq_ignore_ascii_case("named") {
            Some(Self::Named)
        } else {
            None
        }
    }
}

/// Options for `Element.prototype.attachShadow(init)` or declarative `<template shadowrootmode=...>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowRootInit {
    pub mode: ShadowRootMode,
    pub delegates_focus: bool,
    pub slot_assignment: SlotAssignmentMode,
    pub clonable: bool,
    pub serializable: bool,
}

impl ShadowRootInit {
    pub fn open() -> Self {
        Self {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        }
    }

    pub fn closed() -> Self {
        Self {
            mode: ShadowRootMode::Closed,
            ..Self::open()
        }
    }
}

/// Built-in HTML elements permitted to host a ShadowRoot per WHATWG DOM §4.8.
const ALLOWED_SHADOW_HOST_TAGS: &[&str] = &[
    "article", "aside", "blockquote", "body", "div", "footer", "h1", "h2", "h3", "h4", "h5", "h6",
    "header", "main", "nav", "p", "section", "span",
];

/// Returns `true` if an HTML element with `tag_name` is permitted to host a ShadowRoot
/// (WHATWG DOM §4.8: any valid custom element name or one of the 18 safe built-in tags).
pub fn is_valid_shadow_host_tag(tag_name: &str) -> bool {
    let lower = tag_name.to_ascii_lowercase();
    is_valid_custom_element_name(&lower) || ALLOWED_SHADOW_HOST_TAGS.contains(&lower.as_str())
}

/// Errors returned by Shadow DOM / Declarative Shadow DOM operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowDomError {
    NotSupportedError(String),
    NotFoundError(String),
}

impl std::fmt::Display for ShadowDomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::NotFoundError(m) => write!(f, "NotFoundError: {m}"),
        }
    }
}

impl std::error::Error for ShadowDomError {}

/// Metadata record for a ShadowRoot attached to a host `NodeId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRootRecord {
    pub host: NodeId,
    pub mode: ShadowRootMode,
    pub delegates_focus: bool,
    pub slot_assignment: SlotAssignmentMode,
    pub clonable: bool,
    pub serializable: bool,
    pub declarative: bool,
    /// Top-level shadow child nodes attached directly under `host`.
    pub shadow_children: Vec<NodeId>,
}

/// Manages Declarative Shadow DOM `<template shadowrootmode="open|closed">` attachment,
/// imperative `attachShadow`, named/manual `<slot>` distribution, and `getHTML()` serialization.
#[derive(Debug, Clone, Default)]
pub struct ShadowRootManager {
    roots: HashMap<NodeId, ShadowRootRecord>,
    /// Manual slot assignments: `slot_node -> assigned_nodes`.
    manual_slots: HashMap<NodeId, Vec<NodeId>>,
}

impl ShadowRootManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Imperatively attaches a ShadowRoot to `host` (`Element.prototype.attachShadow(init)`).
    pub fn attach_shadow(
        &mut self,
        tree: &mut DomTree,
        host: NodeId,
        init: ShadowRootInit,
    ) -> Result<&ShadowRootRecord, ShadowDomError> {
        let tag = tree
            .tag_name(host)
            .ok_or_else(|| ShadowDomError::NotFoundError("host is not an Element".into()))?
            .to_string();
        if tree.namespace(host) != Some(Namespace::Html) || !is_valid_shadow_host_tag(&tag) {
            return Err(ShadowDomError::NotSupportedError(format!(
                "element <{tag}> cannot host a shadow root"
            )));
        }
        if self.roots.contains_key(&host) || tree.is_shadow_host(host) {
            return Err(ShadowDomError::NotSupportedError(
                "ShadowRoot already attached to this host".into(),
            ));
        }

        tree.mark_shadow_host(host);
        let record = ShadowRootRecord {
            host,
            mode: init.mode,
            delegates_focus: init.delegates_focus,
            slot_assignment: init.slot_assignment,
            clonable: init.clonable,
            serializable: init.serializable,
            declarative: false,
            shadow_children: Vec::new(),
        };
        self.roots.insert(host, record);
        Ok(&self.roots[&host])
    }

    /// Scans `tree` for Declarative Shadow DOM `<template shadowrootmode="open|closed">`
    /// elements (supporting `shadowrootdelegatesfocus`, `shadowrootclonable`,
    /// `shadowrootserializable`, and `shadowrootslotassignment`), attaches each valid
    /// shadow root to its parent host, promotes its children into shadow nodes, removes the
    /// `<template>` element, and returns the list of attached host `NodeId`s.
    pub fn process_declarative_shadow_dom(&mut self, tree: &mut DomTree) -> Vec<NodeId> {
        let candidates: Vec<(NodeId, ShadowRootInit)> = tree
            .nodes()
            .filter_map(|id| {
                if !tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("template")) {
                    return None;
                }
                let mode_str = tree
                    .get_attribute(id, "shadowrootmode")
                    .or_else(|| tree.get_attribute(id, "shadowroot"))?;
                let mode = ShadowRootMode::parse(mode_str)?;
                let delegates_focus = tree.get_attribute(id, "shadowrootdelegatesfocus").is_some();
                let clonable = tree.get_attribute(id, "shadowrootclonable").is_some();
                let serializable = tree.get_attribute(id, "shadowrootserializable").is_some();
                let slot_assignment = tree
                    .get_attribute(id, "shadowrootslotassignment")
                    .and_then(SlotAssignmentMode::parse)
                    .unwrap_or(SlotAssignmentMode::Named);
                Some((
                    id,
                    ShadowRootInit {
                        mode,
                        delegates_focus,
                        slot_assignment,
                        clonable,
                        serializable,
                    },
                ))
            })
            .collect();

        let mut attached_hosts = Vec::new();
        for (tpl_id, init) in candidates {
            let Some(host_id) = tree.parent(tpl_id) else {
                continue;
            };
            let Some(host_tag) = tree.tag_name(host_id).map(str::to_string) else {
                continue;
            };
            if !is_valid_shadow_host_tag(&host_tag) {
                continue;
            }
            if self.roots.contains_key(&host_id) || tree.is_shadow_host(host_id) {
                continue;
            }

            let children = tree.children(tpl_id);
            let mut shadow_children = Vec::with_capacity(children.len());
            for child in children {
                if tree.append_child(host_id, child).is_ok() {
                    tree.mark_shadow_node(child);
                    shadow_children.push(child);
                }
            }
            let _ = tree.remove_child(host_id, tpl_id);
            tree.mark_shadow_host(host_id);

            self.roots.insert(
                host_id,
                ShadowRootRecord {
                    host: host_id,
                    mode: init.mode,
                    delegates_focus: init.delegates_focus,
                    slot_assignment: init.slot_assignment,
                    clonable: init.clonable,
                    serializable: init.serializable,
                    declarative: true,
                    shadow_children,
                },
            );
            attached_hosts.push(host_id);
        }

        attached_hosts
    }

    /// Returns the public `Element.prototype.shadowRoot` record (`None` for closed shadow roots).
    pub fn shadow_root(&self, host: NodeId) -> Option<&ShadowRootRecord> {
        self.roots
            .get(&host)
            .filter(|r| r.mode == ShadowRootMode::Open)
    }

    /// Returns the internal shadow root record regardless of open/closed mode (for engine/internals).
    pub fn shadow_root_internal(&self, host: NodeId) -> Option<&ShadowRootRecord> {
        self.roots.get(&host)
    }

    /// Manually assigns light DOM nodes to a `<slot>` when `slot_assignment == Manual`
    /// (`HTMLSlotElement.prototype.assign(...nodes)`).
    pub fn assign_manual_slot(&mut self, slot: NodeId, nodes: Vec<NodeId>) {
        self.manual_slots.insert(slot, nodes);
    }

    /// Returns the nodes assigned to `<slot>` (`HTMLSlotElement.prototype.assignedNodes()`).
    pub fn assigned_nodes(&self, tree: &DomTree, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        if !tree.tag_name(slot).is_some_and(|t| t.eq_ignore_ascii_case("slot")) {
            return Vec::new();
        }
        let Some(host) = self.find_shadow_host(tree, slot) else {
            return Vec::new();
        };
        let mode = self
            .roots
            .get(&host)
            .map(|r| r.slot_assignment)
            .unwrap_or(SlotAssignmentMode::Named);

        let direct: Vec<NodeId> = match mode {
            SlotAssignmentMode::Manual => self
                .manual_slots
                .get(&slot)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|&n| tree.parent(n) == Some(host) && !tree.is_shadow_node(n))
                .collect(),
            SlotAssignmentMode::Named => {
                let slot_name = tree.get_attribute(slot, "name").unwrap_or("").trim();
                tree.light_children(host)
                    .into_iter()
                    .filter(|&child| match tree.node_type(child) {
                        Some(NodeType::Element) => {
                            tree.get_attribute(child, "slot").unwrap_or("").trim() == slot_name
                        }
                        Some(NodeType::Text) => slot_name.is_empty(),
                        _ => false,
                    })
                    .collect()
            }
        };

        if !flatten {
            return direct;
        }
        if direct.is_empty() {
            // Fallback content of the `<slot>` when nothing is assigned.
            return tree.children(slot);
        }
        let mut flattened = Vec::new();
        for node in direct {
            if tree.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("slot")) {
                flattened.extend(self.assigned_nodes(tree, node, true));
            } else {
                flattened.push(node);
            }
        }
        flattened
    }

    /// Returns only `Element` nodes assigned to `<slot>` (`HTMLSlotElement.prototype.assignedElements()`).
    pub fn assigned_elements(&self, tree: &DomTree, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        self.assigned_nodes(tree, slot, flatten)
            .into_iter()
            .filter(|&id| tree.node_type(id) == Some(NodeType::Element))
            .collect()
    }

    fn find_shadow_host(&self, tree: &DomTree, node: NodeId) -> Option<NodeId> {
        let mut cur = node;
        while let Some(parent) = tree.parent(cur) {
            if tree.is_shadow_node(cur) && tree.is_shadow_host(parent) {
                return Some(parent);
            }
            cur = parent;
        }
        None
    }

    /// Serializes `root` to HTML, emitting `<template shadowrootmode="...">` for any
    /// shadow root marked `serializable` (WHATWG HTML `Element.prototype.getHTML({ serializableShadowRoots: true })`).
    pub fn serialize_declarative_shadow_dom(
        &self,
        tree: &DomTree,
        root: NodeId,
        include_serializable_shadow_roots: bool,
    ) -> String {
        let mut out = String::new();
        for child in tree.light_children(root) {
            self.serialize_node(tree, child, include_serializable_shadow_roots, &mut out);
        }
        out
    }

    fn serialize_node(
        &self,
        tree: &DomTree,
        node: NodeId,
        include_shadow: bool,
        out: &mut String,
    ) {
        let Some(n) = tree.get_node(node) else {
            return;
        };
        match &n.data {
            NodeData::Text(s) => {
                for ch in s.chars() {
                    match ch {
                        '&' => out.push_str("&amp;"),
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        other => out.push(other),
                    }
                }
            }
            NodeData::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeData::Document => {
                for child in tree.children(node) {
                    self.serialize_node(tree, child, include_shadow, out);
                }
            }
            NodeData::Element(el) => {
                out.push('<');
                out.push_str(&el.tag_name);
                for (k, v) in &el.attributes {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    for ch in v.chars() {
                        match ch {
                            '&' => out.push_str("&amp;"),
                            '"' => out.push_str("&quot;"),
                            other => out.push(other),
                        }
                    }
                    out.push('"');
                }
                out.push('>');

                if include_shadow
                    && let Some(rec) = self.roots.get(&node)
                        && rec.serializable {
                            out.push_str("<template shadowrootmode=\"");
                            out.push_str(rec.mode.as_str());
                            out.push('"');
                            if rec.delegates_focus {
                                out.push_str(" shadowrootdelegatesfocus=\"\"");
                            }
                            if rec.clonable {
                                out.push_str(" shadowrootclonable=\"\"");
                            }
                            if rec.serializable {
                                out.push_str(" shadowrootserializable=\"\"");
                            }
                            out.push('>');
                            for &sc in &rec.shadow_children {
                                self.serialize_node(tree, sc, include_shadow, out);
                            }
                            out.push_str("</template>");
                        }

                for child in tree.light_children(node) {
                    self.serialize_node(tree, child, include_shadow, out);
                }
                out.push_str("</");
                out.push_str(&el.tag_name);
                out.push('>');
            }
        }
    }
}
