//! CSS selector matching for `querySelector`, `querySelectorAll`, `matches`, and `closest`.
//!
//! Selectors are checked with the CSSOM grammar (an invalid one throws `SyntaxError`) and
//! matched with the same matcher the style engine uses, so script and CSS agree.

use nirvana_css::ast::Selector;
use nirvana_dom::{DomTree, NodeId, NodeType};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Visits every descendant of `root_id` in pre-order document order without per-node allocations.
/// Stops early if `visit` returns `false`.
pub(crate) fn visit_descendants(
    dom: &DomTree,
    root_id: NodeId,
    mut visit: impl FnMut(NodeId) -> bool,
) {
    let mut stack = Vec::with_capacity(16);
    if let Some(first) = dom.get_node(root_id).and_then(|n| n.first_child) {
        stack.push(first);
    }
    while let Some(nid) = stack.pop() {
        if let Some(next) = dom.get_node(nid).and_then(|n| n.next_sibling) {
            stack.push(next);
        }
        if !visit(nid) {
            return;
        }
        if let Some(first) = dom.get_node(nid).and_then(|n| n.first_child) {
            stack.push(first);
        }
    }
}

/// Returns the first descendant of `root_id` matching `pred` in pre-order document order.
pub(crate) fn find_descendant(
    dom: &DomTree,
    root_id: NodeId,
    mut pred: impl FnMut(NodeId) -> bool,
) -> Option<NodeId> {
    let mut hit = None;
    visit_descendants(dom, root_id, |nid| {
        if pred(nid) {
            hit = Some(nid);
            false
        } else {
            true
        }
    });
    hit
}

/// Collects all descendants of `root_id` matching `pred` in pre-order document order.
pub(crate) fn collect_matching_descendants(
    dom: &DomTree,
    root_id: NodeId,
    mut pred: impl FnMut(NodeId) -> bool,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    visit_descendants(dom, root_id, |nid| {
        if pred(nid) {
            out.push(nid);
        }
        true
    });
    out
}

/// A parsed selector list, matched against elements without re-parsing.
pub(crate) struct CompiledSelector {
    list: Rc<Vec<Selector>>,
}

/// Parsed selector lists by their text: pages call `querySelector` with the same few
/// selectors over and over, often in loops.
const PARSE_CACHE_MAX: usize = 128;

thread_local! {
    static PARSE_CACHE: RefCell<HashMap<String, Option<Rc<Vec<Selector>>>>> = RefCell::new(HashMap::new());
}

impl CompiledSelector {
    /// Parses `sel`; `None` when it is not a valid selector list (the caller throws
    /// `SyntaxError`, DOM §4.2.6 "scope-match a selectors string").
    pub(crate) fn parse(sel: &str) -> Option<Self> {
        if let Some(hit) = PARSE_CACHE.with(|c| c.borrow().get(sel).cloned()) {
            return hit.map(|list| Self { list });
        }
        let ns = nirvana_css::cssom::selectors::Namespaces::default();
        let valid = nirvana_css::cssom::selectors::parse_selector_list(sel, &ns).is_some();
        let list = valid
            .then(|| nirvana_css::parser::parse_selector_list(sel))
            .filter(|l| !l.is_empty())
            .map(Rc::new);
        PARSE_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= PARSE_CACHE_MAX {
                c.clear();
            }
            c.insert(sel.to_string(), list.clone());
        });
        list.map(|list| Self { list })
    }

    /// Whether the element `node_id` matches, with `:scope` standing for `scope` (the
    /// element the method was called on; `None` for the document).
    pub(crate) fn matches_in(&self, dom: &DomTree, node_id: NodeId, scope: Option<NodeId>) -> bool {
        if dom.node_type(node_id) != Some(NodeType::Element) {
            return false;
        }
        nirvana_style::matcher::with_scope_root(scope, || {
            self.list.iter().any(|s| nirvana_style::matcher::matches_selector(node_id, s, dom))
        })
    }
}

/// Parses the selectors string in a method's first argument, throwing `SyntaxError` for an
/// invalid one as browsers do.
pub(crate) fn compile_selector(vm: &mut priti12::Vm, args: &[priti12::Value]) -> Result<CompiledSelector, priti12::Value> {
    let sel = crate::host::arg_str(vm, args, 0)?;
    CompiledSelector::parse(&sel).ok_or_else(|| {
        crate::host::dom_exception(vm, "SyntaxError", &format!("'{sel}' is not a valid selector"))
    })
}

/// The element `:scope` stands for when a method is called on `node`: the node itself
/// when it is an element; a document or fragment has none.
pub(crate) fn scope_element(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    (dom.node_type(node) == Some(NodeType::Element)).then_some(node)
}
