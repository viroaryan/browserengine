//! Named access on the `Window` object (HTML "named properties"): an element with
//! `id="menu"` (or an `<img>`, `<form>`, `<embed>`, `<object>` or `<iframe>` with
//! `name="menu"`) is reachable as the global `menu`, as in every browser. Many older
//! sites and a large share of tests write `menu.style...` without `getElementById`.
//!
//! The spec puts these names on a "WindowProperties" object between `window` and
//! `Object.prototype`, so the page's own globals (`var`, functions, assignments) shadow
//! them. Nirvana keeps a plain object in that place (`dom_prelude.js` installs it) and
//! updates it from the DOM tree before page script runs, whenever the tree changed. The
//! update sends only the names that were added, removed or now point to another element.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use nirvana_dom::{DomTree, Namespace, NodeData, NodeId};
use priti12::{Value, Vm};

use super::DomHandle;
use crate::host::{array, global_get, js_str};

/// Upper bound on the names kept. A page with more distinct ids than this still gets the
/// first ones in tree order; the rest are left to `getElementById`.
const MAX_NAMES: usize = 100_000;

/// The named-property state of one realm.
#[derive(Default)]
pub struct NamedProps {
    /// `DomTree::version()` at the last sync, 0 before the first.
    synced_version: Cell<u64>,
    /// Name → element currently exposed on the WindowProperties object.
    exposed: RefCell<HashMap<String, NodeId>>,
    /// Set once the prelude reports that it could not install the object.
    disabled: Cell<bool>,
}

/// Elements whose `name` attribute also creates a named property (HTML §7.2.2.3).
fn name_exposes(tag: &str) -> bool {
    matches!(tag, "embed" | "form" | "iframe" | "img" | "object")
}

/// Collects the supported property names of the document, each mapped to the first
/// element in tree order that carries it.
pub fn collect_names(dom: &DomTree) -> HashMap<String, NodeId> {
    let mut out: HashMap<String, NodeId> = HashMap::new();
    let root = dom.root_id();
    // Iterative pre-order walk over first_child / next_sibling links (no allocation per node).
    let mut stack: Vec<NodeId> = Vec::new();
    if let Some(first) = dom.get_node(root).and_then(|n| n.first_child) {
        stack.push(first);
    }
    while let Some(id) = stack.pop() {
        let Some(node) = dom.get_node(id) else { continue };
        if let Some(next) = node.next_sibling {
            stack.push(next);
        }
        if dom.is_shadow_node(id) {
            // Shadow trees are not part of the document's named properties.
            continue;
        }
        if let NodeData::Element(el) = &node.data {
            if out.len() < MAX_NAMES {
                if let Some(v) = el.get_attribute("id")
                    && !v.is_empty()
                {
                    out.entry(v.to_string()).or_insert(id);
                }
                if el.namespace == Namespace::Html
                    && name_exposes(&el.tag_name.to_ascii_lowercase())
                    && let Some(v) = el.get_attribute("name")
                    && !v.is_empty()
                {
                    out.entry(v.to_string()).or_insert(id);
                }
            }
            if let Some(child) = node.first_child {
                stack.push(child);
            }
        }
    }
    // Tree order matters for "first element wins"; the walk above is pre-order, but an
    // entry inserted by a later sibling's subtree must not beat an earlier one. The stack
    // pops the first child before the next sibling, so pre-order holds.
    out
}

/// Brings the realm's WindowProperties object up to date with the DOM tree.
pub fn sync(vm: &mut Vm, handle: &DomHandle) {
    let state = &handle.named;
    if state.disabled.get() {
        return;
    }
    let (version, names) = {
        let Ok(dom) = handle.dom.try_borrow() else { return };
        let version = dom.version();
        if version == state.synced_version.get() {
            return;
        }
        (version, collect_names(&dom))
    };
    state.synced_version.set(version);

    let apply = global_get(vm, "__nirvanaNamedApply");
    if !vm.is_callable(&apply) {
        state.disabled.set(true);
        return;
    }

    let mut removes: Vec<Value> = Vec::new();
    let mut adds: Vec<(String, NodeId)> = Vec::new();
    {
        let exposed = state.exposed.borrow();
        for (name, id) in exposed.iter() {
            match names.get(name) {
                Some(new_id) if new_id == id => {}
                Some(_) => {}
                None => removes.push(js_str(name)),
            }
        }
        for (name, id) in names.iter() {
            if exposed.get(name) != Some(id) {
                adds.push((name.clone(), *id));
            }
        }
    }
    if removes.is_empty() && adds.is_empty() {
        return;
    }

    let mut add_vals: Vec<Value> = Vec::with_capacity(adds.len() * 2);
    let mut applied: Vec<(String, NodeId)> = Vec::with_capacity(adds.len());
    for (name, id) in adds {
        match super::element::wrap(vm, handle, Some(id)) {
            Ok(v) => {
                add_vals.push(js_str(&name));
                add_vals.push(v);
                applied.push((name, id));
            }
            Err(_) => continue,
        }
    }
    let removes_arr = array(vm, removes);
    let adds_arr = array(vm, add_vals);
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.call_toplevel(&apply, Value::Undefined, &[removes_arr, adds_arr]).is_ok()
    }))
    .unwrap_or(false);
    if !ok {
        state.disabled.set(true);
        return;
    }
    let mut exposed = state.exposed.borrow_mut();
    exposed.retain(|name, _| names.contains_key(name));
    for (name, id) in applied {
        exposed.insert(name, id);
    }
}
