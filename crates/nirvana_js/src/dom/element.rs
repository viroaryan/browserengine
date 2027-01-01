//! Identity-cached DOM `Node` / `Element` JS wrapper bindings.
//!
//! Every wrapper is a priti12 host object whose host id is the node's raw id, so the
//! native methods find their node in O(1). The native methods and accessors are built
//! once per realm ([`NodeNatives`]) and shared by every wrapper.

use std::rc::Rc;

use nirvana_dom::{DomTree, NodeId, NodeType};
use priti12::{HostProp, ObjRef, Value, Vm};

use crate::dom::helpers::{
    clone_node_with_templates, collect_text_content, get_style_property,
    serialize_inner_html_with_templates, serialize_outer_html, set_inner_html_with_templates,
    set_style_property, set_text_content,
};
use crate::dom::selector::{
    collect_matching_descendants, compile_selector, find_descendant, scope_element, visit_descendants,
};
use crate::dom::{parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;
use crate::host::{
    arg, arg_str, array, call_global, dom_exception, global_get, host_fn, js_str, node_id, plain_object, R,
};

/// Native functions shared by every node wrapper of one realm.
pub struct NodeNatives {
    methods: Vec<(&'static str, ObjRef)>,
    accessors: Vec<(&'static str, Option<ObjRef>, Option<ObjRef>)>,
    /// `data` / `nodeValue` for text and comment nodes.
    char_data: (ObjRef, ObjRef),
    /// `nodeValue` for every other node: always `null`, writes ignored.
    null_value: (ObjRef, ObjRef),
    style: Vec<(&'static str, ObjRef)>,
    class_list: Vec<(&'static str, ObjRef)>,
    class_list_len: ObjRef,
    /// `classList.value` getter and setter (the raw `class` attribute).
    class_list_value: (ObjRef, ObjRef),
    /// Getters (and setters) that build an element's `style`, `classList` and `dataset`
    /// the first time a script reads them.
    lazy_style: (ObjRef, ObjRef),
    lazy_class_list: (ObjRef, ObjRef),
    lazy_dataset: ObjRef,
    /// Whether the methods and accessors were installed on `Node.prototype` (the normal
    /// case). If the DOM prelude is missing they are copied onto every wrapper instead.
    adopted: std::cell::Cell<bool>,
}

impl NodeNatives {
    /// Every function object, for the GC root set.
    pub(crate) fn all(&self) -> Vec<ObjRef> {
        let mut out: Vec<ObjRef> = self.methods.iter().map(|m| m.1).collect();
        for (_, g, s) in &self.accessors {
            out.extend(g.iter().chain(s.iter()).copied());
        }
        out.extend([
            self.char_data.0,
            self.char_data.1,
            self.null_value.0,
            self.null_value.1,
            self.class_list_len,
            self.class_list_value.0,
            self.class_list_value.1,
            self.lazy_style.0,
            self.lazy_style.1,
            self.lazy_class_list.0,
            self.lazy_class_list.1,
            self.lazy_dataset,
        ]);
        out.extend(self.style.iter().map(|m| m.1));
        out.extend(self.class_list.iter().map(|m| m.1));
        out
    }
}

/// Returns the wrapper for `node_id`, or `null` when there is none.
pub(crate) fn wrap(vm: &mut Vm, handle: &DomHandle, node: Option<NodeId>) -> R {
    match node {
        Some(n) => create_element_object(vm, handle.clone(), n).map(Value::Object),
        None => Ok(Value::Null),
    }
}

/// Wraps every node of `ids` into a JS array.
pub(crate) fn wrap_all(vm: &mut Vm, handle: &DomHandle, ids: Vec<NodeId>) -> R {
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        items.push(Value::Object(create_element_object(vm, handle.clone(), id)?));
    }
    Ok(array(vm, items))
}

fn node_type_num(handle: &DomHandle, node_id: NodeId) -> i32 {
    let dom = handle.dom.borrow();
    if dom.tag_name(node_id) == Some("__fragment__") {
        return 11;
    }
    match dom.char_kind(node_id) {
        Some(nirvana_dom::CharKind::CData) => return 4,
        Some(nirvana_dom::CharKind::ProcessingInstruction(_)) => return 7,
        None => {}
    }
    match dom.node_type(node_id) {
        Some(NodeType::Element) | None => 1,
        Some(NodeType::Text) => 3,
        Some(NodeType::Comment) => 8,
        Some(NodeType::Document) => 9,
    }
}

/// Returns the canonical JS wrapper object for `node_id` in this realm.
/// Repeated calls for the same `node_id` return the exact same object (`===`),
/// preserving JS framework expandos such as React `__reactFiber$...` and `__reactProps$...`.
pub fn create_element_object(vm: &mut Vm, handle: DomHandle, node_id: NodeId) -> Result<ObjRef, Value> {
    if let Some(existing) = handle.node_wrappers.borrow().get(&node_id).copied() {
        return Ok(existing);
    }
    let natives = natives(vm, &handle);
    let raw_id = node_id.raw();
    let kind = node_type_num(&handle, node_id);

    let owner_doc = global_get(vm, "document");
    let mut props = vec![
        ("__nodeId", HostProp::Hidden(Value::Number(raw_id as f64))),
        ("nodeType", HostProp::Hidden(Value::Number(kind as f64))),
        ("ownerDocument", HostProp::Hidden(owner_doc)),
    ];
    // `style`, `classList` and `dataset` exist on elements only, and are built on first
    // use: most nodes a page creates never have them read, and building them eagerly
    // made every createElement call several times slower.
    if kind == 1 {
        props.extend([
            ("style", HostProp::Accessor(Some(natives.lazy_style.0), Some(natives.lazy_style.1))),
            ("classList", HostProp::Accessor(Some(natives.lazy_class_list.0), Some(natives.lazy_class_list.1))),
            ("dataset", HostProp::Accessor(Some(natives.lazy_dataset), None)),
        ]);
    }
    // One step with a shared layout per kind of node (see `Vm::new_host_object_with`).
    let template = if kind == 1 { "nirvana:element" } else { "nirvana:node" };
    let element = vm.new_host_object_with(raw_id, None, template, props);
    // Cache first: the helpers below call back into JS, which may ask for this node again.
    handle.node_wrappers.borrow_mut().insert(node_id, element);

    if !natives.adopted.get() {
        for (name, f) in &natives.methods {
            vm.define_hidden(element, name, Value::Object(*f));
        }
        for (name, g, s) in &natives.accessors {
            vm.define_host_accessor(element, name, *g, *s);
        }
        // Per WHATWG DOM §4.4 / §4.10, `data` and writable `nodeValue` belong ONLY on
        // CharacterData (`Text` / `Comment`), NEVER on `Element` (where Polymer/YouTube/Web
        // Components store JS data models on `el.data = {...}`!).
        if kind == 3 || kind == 8 {
            vm.define_host_accessor(element, "data", Some(natives.char_data.0), Some(natives.char_data.1));
            vm.define_host_accessor(element, "nodeValue", Some(natives.char_data.0), Some(natives.char_data.1));
        } else {
            vm.define_host_accessor(element, "nodeValue", Some(natives.null_value.0), Some(natives.null_value.1));
        }
    }

    let tag = handle.dom.borrow().tag_name(node_id).map(str::to_string);
    // A parsed `<template>`'s children are its contents, not children that scripts walk
    // (`firstElementChild`, `childNodes`): they move into its content fragment as soon
    // as scripts can reach the template, so a framework walking the page (Alpine, Vue's
    // in-DOM templates) doesn't set up the template's inner elements as live ones. A
    // declarative shadow root template keeps its children for the renderer.
    if tag.as_deref() == Some("template") && handle.dom.borrow().declarative_shadow_mode(node_id).is_none() {
        crate::dom::helpers::ensure_template_content(&mut handle.dom.borrow_mut(), &mut handle.template_contents.borrow_mut(), node_id);
    }
    crate::dom::extras::assign_prototype(vm, element, kind, tag.as_deref());
    Ok(element)
}

/// Builds an element's `style` proxy. The prelude's `__createStyleProxy` replaces the
/// lazy `style` accessor with the real one (whose setter writes `cssText`).
fn build_style(vm: &mut Vm, natives: &NodeNatives, element: ObjRef, raw_id: u32) -> Value {
    let raw_style = vm.new_object();
    if let Value::Object(rs) = raw_style {
        vm.define_hidden(rs, "__nodeId", Value::Number(f64::from(raw_id)));
        for (name, f) in &natives.style {
            vm.define_hidden(rs, name, Value::Object(*f));
        }
    }
    let style = call_global(vm, "__createStyleProxy", &[raw_style.clone(), Value::Object(element)])
        .and_then(Result::ok)
        .unwrap_or(Value::Undefined);
    if !matches!(style, Value::Object(_)) {
        // Without the prelude the raw object stands in for the proxy.
        vm.define(element, Rc::from("style"), raw_style.clone());
        return raw_style;
    }
    style
}

/// The element's `classList`, built and kept on a hidden property the first time it is
/// read. `classList` itself stays an accessor so assigning to it sets the class
/// attribute ([PutForwards=value]) however often it was read before.
fn build_class_list_object(vm: &mut Vm, natives: &NodeNatives, element: ObjRef, raw_id: u32) -> Value {
    if let Ok(existing @ Value::Object(_)) = vm.get(&Value::Object(element), CLASS_LIST_SLOT) {
        return existing;
    }
    let class_list = vm.new_object();
    if let Value::Object(cl) = class_list {
        vm.define_hidden(cl, "__nodeId", Value::Number(f64::from(raw_id)));
        for (name, f) in &natives.class_list {
            vm.define_hidden(cl, name, Value::Object(*f));
        }
        vm.define_host_accessor(cl, "length", Some(natives.class_list_len), None);
        vm.define_host_accessor(cl, "value", Some(natives.class_list_value.0), Some(natives.class_list_value.1));
        // Inherit `values` / `entries` / `@@iterator` from `DOMTokenList.prototype`, so
        // `for (c of el.classList)`, spread and `Array.from` work.
        let ctor = crate::host::global_get(vm, "DOMTokenList");
        if matches!(ctor, Value::Object(_))
            && let Ok(Value::Object(proto)) = vm.get(&ctor, "prototype")
        {
            let _ = vm.set_proto_of(cl, Some(proto));
        }
    }
    vm.define_hidden(element, CLASS_LIST_SLOT, class_list.clone());
    class_list
}

/// Hidden own property that holds a built `classList`.
const CLASS_LIST_SLOT: &str = "__classList";

/// The element and node id behind `this` in a lazy member accessor.
fn lazy_target(vm: &mut Vm, this: &Value) -> Option<(ObjRef, u32)> {
    let Value::Object(o) = this else { return None };
    let id = node_id(vm, this)?;
    Some((*o, id.raw()))
}

/// The lazy `style`, `classList` and `dataset` accessors shared by every element.
fn build_lazy_members(vm: &mut Vm, handle: &DomHandle) -> ((ObjRef, ObjRef), (ObjRef, ObjRef), ObjRef) {
    let h = handle.clone();
    let style_get = host_fn(vm, "get style", 0, move |vm, this, _args, _| {
        let Some((el, raw)) = lazy_target(vm, &this) else { return Ok(Value::Undefined) };
        let n = natives(vm, &h);
        Ok(build_style(vm, &n, el, raw))
    });
    let h = handle.clone();
    let style_set = host_fn(vm, "set style", 1, move |vm, this, args, _| {
        let Some((el, raw)) = lazy_target(vm, &this) else { return Ok(Value::Undefined) };
        let n = natives(vm, &h);
        let style = build_style(vm, &n, el, raw);
        let v = arg(args, 0);
        let text = if matches!(v, Value::Null | Value::Undefined) { js_str("") } else { Value::str(&vm.to_string(&v)?) };
        vm.set(&style, Rc::from("cssText"), text, false)?;
        Ok(Value::Undefined)
    });
    let h = handle.clone();
    let class_get = host_fn(vm, "get classList", 0, move |vm, this, _args, _| {
        let Some((el, raw)) = lazy_target(vm, &this) else { return Ok(Value::Undefined) };
        let n = natives(vm, &h);
        Ok(build_class_list_object(vm, &n, el, raw))
    });
    let h = handle.clone();
    let class_set = host_fn(vm, "set classList", 1, move |vm, this, args, _| {
        // [PutForwards=value]
        let Some((el, raw)) = lazy_target(vm, &this) else { return Ok(Value::Undefined) };
        let n = natives(vm, &h);
        let list = build_class_list_object(vm, &n, el, raw);
        let v = Value::str(&vm.to_string(&arg(args, 0))?);
        vm.set(&list, Rc::from("value"), v, false)?;
        Ok(Value::Undefined)
    });
    let dataset_get = host_fn(vm, "get dataset", 0, move |vm, this, _args, _| {
        let Some((el, _)) = lazy_target(vm, &this) else { return Ok(Value::Undefined) };
        match call_global(vm, "__createDatasetProxy", &[Value::Object(el)]) {
            Some(Ok(ds)) => {
                vm.define(el, Rc::from("dataset"), ds.clone());
                Ok(ds)
            }
            _ => Ok(Value::Undefined),
        }
    });
    ((style_get, style_set), (class_get, class_set), dataset_get)
}

/// Puts the shared node natives on the prototypes now, so `Node.prototype.appendChild`
/// and friends exist before the first node wrapper is made.
pub(crate) fn adopt_natives_now(vm: &mut Vm, handle: &DomHandle) {
    let _ = natives(vm, handle);
}

fn natives(vm: &mut Vm, handle: &DomHandle) -> Rc<NodeNatives> {
    if let Some(n) = handle.natives.borrow().as_ref() {
        return n.clone();
    }
    let n = Rc::new(build_natives(vm, handle));
    *handle.natives.borrow_mut() = Some(n.clone());
    adopt_on_prototypes(vm, &n);
    n
}

/// Installs the shared natives on `Node.prototype` / `CharacterData.prototype` through the
/// DOM prelude's `__nirvanaAdoptNatives`, once per realm.
fn adopt_on_prototypes(vm: &mut Vm, n: &NodeNatives) {
    let methods: Vec<Value> = n
        .methods
        .iter()
        .map(|(name, f)| array(vm, vec![js_str(name), Value::Object(*f)]))
        .collect();
    let accessors: Vec<Value> = n
        .accessors
        .iter()
        .map(|(name, g, s)| {
            let g = g.map_or(Value::Undefined, Value::Object);
            let s = s.map_or(Value::Undefined, Value::Object);
            array(vm, vec![js_str(name), g, s])
        })
        .collect();
    let methods = array(vm, methods);
    let accessors = array(vm, accessors);
    let char_data = array(vm, vec![Value::Object(n.char_data.0), Value::Object(n.char_data.1)]);
    let null_value = array(vm, vec![Value::Object(n.null_value.0), Value::Object(n.null_value.1)]);
    if let Some(Ok(Value::Bool(true))) = call_global(vm, "__nirvanaAdoptNatives", &[methods, accessors, char_data, null_value]) {
        n.adopted.set(true);
    }
}

/// A Node argument of a tree mutation method: `Ok(Some(id))` for a node, `Ok(None)` for a
/// script object standing in for a node this tree does not model (the doctype), and a
/// TypeError for anything else.
fn node_arg(vm: &mut Vm, v: &Value, method: &str, index: u32) -> Result<Option<NodeId>, Value> {
    if let Some(id) = node_id(vm, v) {
        return Ok(Some(id));
    }
    if matches!(v, Value::Object(_)) {
        return Ok(None);
    }
    Err(vm.type_error(&format!("Failed to execute '{method}' on 'Node': parameter {index} is not of type 'Node'.")))
}

/// Throws the DOMException that DOM §4.2.3 names when `node` may not go into `parent`.
fn check_insert(vm: &mut Vm, h: &DomHandle, parent: NodeId, node: NodeId, child: Option<NodeId>, replacing: Option<NodeId>) -> Result<(), Value> {
    let verdict = h.dom.borrow().check_pre_insert(parent, node, child, replacing);
    match verdict {
        Ok(()) => Ok(()),
        Err(name) => {
            let msg = match name {
                "NotFoundError" => "The node before which the new node is to be inserted is not a child of this node.",
                _ => "The new child cannot be inserted here.",
            };
            Err(dom_exception(vm, name, msg))
        }
    }
}

pub(crate) fn mark(handle: &DomHandle) {
    *handle.mutated.borrow_mut() = true;
    handle.dom_version.set(handle.dom_version.get().wrapping_add(1));
}

/// Defines a native method that needs the node behind `this`; it returns `$none` when
/// `this` is not a node.
macro_rules! node_method {
    ($vm:expr, $out:expr, $handle:expr, $name:literal, $len:expr, $none:expr, |$v:ident, $this:ident, $args:ident, $h:ident, $id:ident| $body:block) => {{
        let $h = $handle.clone();
        let f = host_fn($vm, $name, $len, move |$v, $this, $args, _| {
            let Some($id) = node_id($v, &$this) else { return Ok($none) };
            let $h = &$h;
            $body
        });
        $out.push(($name, f));
    }};
}

/// Like `node_method!`, but the global `document` also stands for the document node, so
/// tree mutations called on `document` reach the tree.
macro_rules! tree_method {
    ($vm:expr, $out:expr, $handle:expr, $name:literal, $len:expr, $none:expr, |$v:ident, $this:ident, $args:ident, $h:ident, $id:ident| $body:block) => {{
        let $h = $handle.clone();
        let f = host_fn($vm, $name, $len, move |$v, $this, $args, _| {
            let Some($id) = node_or_document($v, &$h, &$this) else { return Ok($none) };
            let $h = &$h;
            $body
        });
        $out.push(($name, f));
    }};
}

/// The tree node behind `v`, with the global `document` standing for the document node.
fn node_or_document(vm: &mut Vm, h: &DomHandle, v: &Value) -> Option<NodeId> {
    if let Some(id) = node_id(vm, v) {
        return Some(id);
    }
    let doc = global_get(vm, "document");
    match (v, &doc) {
        (Value::Object(a), Value::Object(b)) if a == b => Some(h.dom.borrow().root_id()),
        _ => None,
    }
}

fn build_natives(vm: &mut Vm, handle: &DomHandle) -> NodeNatives {
    let mut m: Vec<(&'static str, ObjRef)> = Vec::new();
    let mut a: Vec<(&'static str, Option<ObjRef>, Option<ObjRef>)> = Vec::new();

    node_method!(vm, m, handle, "getAttribute", 1, Value::Null, |vm, _this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        Ok(h.dom.borrow().get_attribute(id, &name).map(js_str).unwrap_or(Value::Null))
    });
    node_method!(vm, m, handle, "setAttribute", 2, Value::Undefined, |vm, this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        if !nirvana_dom::names::is_valid_attribute_local_name(&name) {
            return Err(dom_exception(vm, "InvalidCharacterError", &format!("'{name}' is not a valid attribute name.")));
        }
        let val = arg_str(vm, args, 1)?;
        let (old_val, notify_ce) = {
            let mut dom = h.dom.borrow_mut();
            let ce = dom.has_defined_custom_elements()
                && h.node_wrappers.borrow().contains_key(&id)
                && dom.tag_name(id).is_some_and(|t| dom.is_custom_element_defined(t));
            let old = if ce { dom.get_attribute(id, &name).map(str::to_string) } else { None };
            let _ = dom.set_attribute(id, &name, &val);
            (old, ce)
        };
        mark(h);
        if notify_ce {
            let old_v = old_val.as_deref().map(js_str).unwrap_or(Value::Null);
            let _ = call_global(vm, "__nirvanaAttrChanged", &[this.clone(), js_str(&name), old_v, js_str(&val)]);
        }
        emit_dom_mutation(vm, "attributes", &this, Some(&name), None, None);
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "removeAttribute", 1, Value::Undefined, |vm, this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        let (old_val, notify_ce) = {
            let mut dom = h.dom.borrow_mut();
            let ce = dom.has_defined_custom_elements()
                && h.node_wrappers.borrow().contains_key(&id)
                && dom.tag_name(id).is_some_and(|t| dom.is_custom_element_defined(t));
            let old = if ce { dom.get_attribute(id, &name).map(str::to_string) } else { None };
            let _ = dom.remove_attribute(id, &name);
            (old, ce)
        };
        mark(h);
        if notify_ce {
            let old_v = old_val.as_deref().map(js_str).unwrap_or(Value::Null);
            let _ = call_global(vm, "__nirvanaAttrChanged", &[this.clone(), js_str(&name), old_v, Value::Null]);
        }
        emit_dom_mutation(vm, "attributes", &this, Some(&name), None, None);
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "hasAttribute", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        Ok(Value::Bool(h.dom.borrow().get_attribute(id, &name).is_some()))
    });
    tree_method!(vm, m, handle, "appendChild", 1, Value::Null, |vm, this, args, h, parent| {
        let child = arg(args, 0);
        let Some(child_id) = node_arg(vm, &child, "appendChild", 1)? else { return Ok(child) };
        check_insert(vm, h, parent, child_id, None, None)?;
        let ce_nodes = {
            let mut dom = h.dom.borrow_mut();
            let inserted = if dom.tag_name(child_id) == Some("__fragment__") {
                let kids = dom.children(child_id);
                for &kid in &kids {
                    let _ = dom.append_child(parent, kid);
                }
                kids
            } else {
                let _ = dom.append_child(parent, child_id);
                vec![child_id]
            };
            collect_connected_custom_elements(&dom, parent, &inserted)
        };
        mark(h);
        notify_custom_elements(vm, h, &ce_nodes, "__nirvanaConnectCustomElement");
        emit_dom_mutation(vm, "childList", &this, None, Some(child.clone()), None);
        Ok(child)
    });
    tree_method!(vm, m, handle, "insertBefore", 2, Value::Null, |vm, this, args, h, parent| {
        let new_val = arg(args, 0);
        let Some(new_id) = node_arg(vm, &new_val, "insertBefore", 1)? else { return Ok(new_val) };
        let ref_val = arg(args, 1);
        let mut ref_id = if matches!(ref_val, Value::Null) { None } else { node_arg(vm, &ref_val, "insertBefore", 2)? };
        check_insert(vm, h, parent, new_id, ref_id, None)?;
        // DOM §4.2.3 pre-insert: a reference child equal to the node moves to its sibling.
        if ref_id == Some(new_id) {
            ref_id = h.dom.borrow().get_node(new_id).and_then(|n| n.next_sibling);
        }
        let ce_nodes = {
            let mut dom = h.dom.borrow_mut();
            let inserted = if dom.tag_name(new_id) == Some("__fragment__") {
                let kids = dom.children(new_id);
                for &kid in &kids {
                    let _ = dom.insert_before(parent, kid, ref_id);
                }
                kids
            } else {
                let _ = dom.insert_before(parent, new_id, ref_id);
                vec![new_id]
            };
            collect_connected_custom_elements(&dom, parent, &inserted)
        };
        mark(h);
        notify_custom_elements(vm, h, &ce_nodes, "__nirvanaConnectCustomElement");
        emit_dom_mutation(vm, "childList", &this, None, Some(new_val.clone()), None);
        Ok(new_val)
    });
    tree_method!(vm, m, handle, "removeChild", 1, Value::Null, |vm, this, args, h, parent| {
        let child = arg(args, 0);
        let Some(child_id) = node_arg(vm, &child, "removeChild", 1)? else { return Ok(child) };
        if h.dom.borrow().parent(child_id) != Some(parent) {
            return Err(dom_exception(vm, "NotFoundError", "Failed to execute 'removeChild' on 'Node': The node to be removed is not a child of this node."));
        }
        let ce_nodes = {
            let mut dom = h.dom.borrow_mut();
            let disc = collect_connected_custom_elements(&dom, parent, &[child_id]);
            let _ = dom.remove_child(parent, child_id);
            disc
        };
        mark(h);
        notify_custom_elements(vm, h, &ce_nodes, "__nirvanaDisconnectCustomElement");
        emit_dom_mutation(vm, "childList", &this, None, None, Some(child.clone()));
        Ok(child)
    });
    tree_method!(vm, m, handle, "replaceChild", 2, Value::Null, |vm, this, args, h, parent| {
        let new_val = arg(args, 0);
        let old_val = arg(args, 1);
        let Some(new_id) = node_arg(vm, &new_val, "replaceChild", 1)? else { return Ok(old_val) };
        let Some(old_id) = node_arg(vm, &old_val, "replaceChild", 2)? else { return Ok(old_val) };
        check_insert(vm, h, parent, new_id, None, Some(old_id))?;
        let (disc, conn) = {
            let mut dom = h.dom.borrow_mut();
            // DOM §4.2.3 replace: remove the old child first, then insert before its old
            // next sibling (skipping the node itself), so live ranges see both steps.
            let mut reference = dom.get_node(old_id).and_then(|n| n.next_sibling);
            if reference == Some(new_id) {
                reference = dom.get_node(new_id).and_then(|n| n.next_sibling);
            }
            let disc = if old_id == new_id { Vec::new() } else { collect_connected_custom_elements(&dom, parent, &[old_id]) };
            let _ = dom.remove_child(parent, old_id);
            let inserted = if dom.tag_name(new_id) == Some("__fragment__") {
                let kids = dom.children(new_id);
                for &kid in &kids {
                    let _ = dom.insert_before(parent, kid, reference);
                }
                kids
            } else {
                let _ = dom.insert_before(parent, new_id, reference);
                vec![new_id]
            };
            let conn = collect_connected_custom_elements(&dom, parent, &inserted);
            (disc, conn)
        };
        mark(h);
        notify_custom_elements(vm, h, &disc, "__nirvanaDisconnectCustomElement");
        notify_custom_elements(vm, h, &conn, "__nirvanaConnectCustomElement");
        emit_dom_mutation(vm, "childList", &this, None, Some(new_val.clone()), Some(old_val.clone()));
        Ok(old_val)
    });
    node_method!(vm, m, handle, "cloneNode", 1, Value::Null, |vm, _this, args, h, id| {
        let deep = arg(args, 0).truthy();
        let cloned = clone_node_with_templates(
            &mut h.dom.borrow_mut(),
            &mut h.template_contents.borrow_mut(),
            id,
            deep,
        );
        wrap(vm, h, cloned)
    });
    node_method!(vm, m, handle, "contains", 1, Value::Bool(false), |vm, _this, args, h, root| {
        let Some(other) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        let dom = h.dom.borrow();
        let mut cur = Some(other);
        while let Some(n) = cur {
            if n == root {
                return Ok(Value::Bool(true));
            }
            cur = dom.parent(n);
        }
        Ok(Value::Bool(false))
    });
    node_method!(vm, m, handle, "addEventListener", 2, Value::Undefined, |vm, _this, args, h, id| {
        let ty = arg_str(vm, args, 0)?;
        if let Value::Object(cb) = arg(args, 1) {
            let (capture, once) = parse_listener_options(vm, &arg(args, 2));
            h.events.add_target_listener(EventTargetId::Node(id), &ty, cb, capture, once);
        }
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "removeEventListener", 2, Value::Undefined, |vm, _this, args, h, id| {
        let ty = arg_str(vm, args, 0)?;
        if let Value::Object(cb) = arg(args, 1) {
            let (capture, _) = parse_listener_options(vm, &arg(args, 2));
            h.events.remove_target_listener(EventTargetId::Node(id), &ty, cb, capture);
        }
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "querySelector", 1, Value::Null, |vm, _this, args, h, root| {
        let compiled = compile_selector(vm, args)?;
        let found = {
            let dom = h.dom.borrow();
            let scope = scope_element(&dom, root);
            find_descendant(&dom, root, |n| compiled.matches_in(&dom, n, scope))
        };
        wrap(vm, h, found)
    });
    node_method!(vm, m, handle, "querySelectorAll", 1, Value::Undefined, |vm, _this, args, h, root| {
        let compiled = compile_selector(vm, args)?;
        let ids: Vec<NodeId> = {
            let dom = h.dom.borrow();
            let scope = scope_element(&dom, root);
            collect_matching_descendants(&dom, root, |n| compiled.matches_in(&dom, n, scope))
        };
        wrap_all(vm, h, ids)
    });
    node_method!(vm, m, handle, "matches", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let compiled = compile_selector(vm, args)?;
        Ok(Value::Bool(compiled.matches_in(&h.dom.borrow(), id, Some(id))))
    });
    node_method!(vm, m, handle, "closest", 1, Value::Null, |vm, _this, args, h, id| {
        let compiled = compile_selector(vm, args)?;
        let found = {
            let dom = h.dom.borrow();
            let mut cur = Some(id);
            let mut hit = None;
            while let Some(n) = cur {
                if compiled.matches_in(&dom, n, Some(id)) {
                    hit = Some(n);
                    break;
                }
                cur = dom.parent(n);
            }
            hit
        };
        wrap(vm, h, found)
    });
    node_method!(vm, m, handle, "remove", 0, Value::Undefined, |vm, _this, _args, h, id| {
        let disc = {
            let mut dom = h.dom.borrow_mut();
            let disc = dom.parent(id).map(|p| collect_connected_custom_elements(&dom, p, &[id])).unwrap_or_default();
            let _ = dom.detach_node(id);
            disc
        };
        mark(h);
        notify_custom_elements(vm, h, &disc, "__nirvanaDisconnectCustomElement");
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "scrollIntoView", 0, Value::Undefined, |_vm, _this, _args, h, id| {
        *h.pending_scroll.borrow_mut() = Some(ScrollIntent::Element(id));
        Ok(Value::Undefined)
    });
    {
        let h = handle.clone();
        let f = host_fn(vm, "getBoundingClientRect", 0, move |vm, this, _args, _| {
            let id = node_id(vm, &this);
            if id.is_some() {
                h.flush_layout(super::FlushKind::Layout);
            }
            let rect = id.and_then(|id| h.layout_rects.borrow().get(&id).copied());
            // Scrolled ancestor boxes move their content up and left.
            let (ex, ey) = match id {
                Some(id) if rect.is_some() => scrolled_shift(&h, id),
                _ => (0.0, 0.0),
            };
            let rect = rect.map(|[rx, ry, rw, rh, f]| [rx - ex, ry - ey, rw, rh, f]);
            let (x, y, w, hgt) = match rect {
                Some([rx, ry, rw, rh, fixed]) => {
                    let (sx, sy) = *h.scroll_offset.borrow();
                    if fixed != 0.0 {
                        (rx as f64, ry as f64, rw as f64, rh as f64)
                    } else {
                        ((rx - sx) as f64, (ry - sy) as f64, rw as f64, rh as f64)
                    }
                }
                None => (0.0, 0.0, 0.0, 0.0),
            };
            let n = Value::Number;
            // A real DOMRect when the geometry interfaces are installed.
            if let Some(Ok(rect @ Value::Object(_))) = call_global(vm, "__nirvanaMakeDOMRect", &[n(x), n(y), n(w), n(hgt)]) {
                return Ok(rect);
            }
            Ok(plain_object(
                vm,
                &[
                    ("x", n(x)),
                    ("y", n(y)),
                    ("top", n(y)),
                    ("left", n(x)),
                    ("width", n(w)),
                    ("height", n(hgt)),
                    ("right", n(x + w)),
                    ("bottom", n(y + hgt)),
                ],
            ))
        });
        m.push(("getBoundingClientRect", f));
    }
    {
        // `form.reset()` per control: clears the dirty value and checkedness flags.
        let h = handle.clone();
        let f = host_fn(vm, "__nirvanaResetControl", 0, move |vm, this, _args, _| {
            if let Some(id) = node_id(vm, &this) {
                h.dom.borrow_mut().reset_control_state(id);
                mark(&h);
            }
            Ok(Value::Undefined)
        });
        m.push(("__nirvanaResetControl", f));
    }

    // ---- accessors ----------------------------------------------------------------
    let get_tc = {
        let h = handle.clone();
        host_fn(vm, "get textContent", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            Ok(js_str(&collect_text_content(&h.dom.borrow(), id)))
        })
    };
    let set_tc = {
        let h = handle.clone();
        host_fn(vm, "set textContent", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let v = arg(args, 0);
            let text = if v.is_nullish() { String::new() } else { crate::host::to_str(vm, &v)? };
            set_text_content(&mut h.dom.borrow_mut(), id, &text);
            mark(&h);
            Ok(Value::Undefined)
        })
    };
    a.push(("textContent", Some(get_tc), Some(set_tc)));
    let get_ih = {
        let h = handle.clone();
        host_fn(vm, "get innerHTML", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            Ok(js_str(&serialize_inner_html_with_templates(
                &h.dom.borrow(),
                &h.template_contents.borrow(),
                id,
            )))
        })
    };
    let set_ih = {
        let h = handle.clone();
        host_fn(vm, "set innerHTML", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let v = arg(args, 0);
            let html = if v.is_nullish() { String::new() } else { crate::host::to_str(vm, &v)? };
            let ce_nodes = {
                let mut dom = h.dom.borrow_mut();
                set_inner_html_with_templates(&mut dom, &mut h.template_contents.borrow_mut(), id, &html);
                if dom.has_defined_custom_elements() && is_node_connected(&dom, id) {
                    let kids = dom.children(id);
                    collect_connected_custom_elements(&dom, id, &kids)
                } else {
                    Vec::new()
                }
            };
            mark(&h);
            notify_custom_elements(vm, &h, &ce_nodes, "__nirvanaConnectCustomElement");
            Ok(Value::Undefined)
        })
    };
    a.push(("innerHTML", Some(get_ih), Some(set_ih)));
    let get_oh = {
        let h = handle.clone();
        host_fn(vm, "get outerHTML", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            Ok(js_str(&serialize_outer_html(&h.dom.borrow(), id)))
        })
    };
    // `el.outerHTML = html` replaces the element with the parsed markup, in its parent's
    // context (HTML §8.5.2); a detached element is left alone, as the standard says.
    let set_oh = {
        let h = handle.clone();
        host_fn(vm, "set outerHTML", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let v = arg(args, 0);
            let html = if v.is_nullish() { String::new() } else { crate::host::to_str(vm, &v)? };
            let ce_nodes = {
                let mut dom = h.dom.borrow_mut();
                let Some(parent) = dom.parent(id) else { return Ok(Value::Undefined) };
                if dom.node_type(parent) == Some(NodeType::Document) {
                    drop(dom);
                    return Err(crate::host::dom_exception(
                        vm,
                        "NoModificationAllowedError",
                        "Failed to set the 'outerHTML' property on 'Element': This element's parent is of type '#document', which is not an element node.",
                    ));
                }
                let context = match dom.tag_name(parent) {
                    Some(t) if t != "__fragment__" => t.to_string(),
                    _ => "body".to_string(),
                };
                let holder = dom.create_element(&context);
                set_inner_html_with_templates(&mut dom, &mut h.template_contents.borrow_mut(), holder, &html);
                let made = dom.children(holder);
                for &n in &made {
                    let _ = dom.insert_before(parent, n, Some(id));
                }
                let _ = dom.remove_child(parent, id);
                let _ = dom.detach_node(holder);
                if dom.has_defined_custom_elements() && is_node_connected(&dom, parent) {
                    collect_connected_custom_elements(&dom, parent, &made)
                } else {
                    Vec::new()
                }
            };
            mark(&h);
            notify_custom_elements(vm, &h, &ce_nodes, "__nirvanaConnectCustomElement");
            Ok(Value::Undefined)
        })
    };
    a.push(("outerHTML", Some(get_oh), Some(set_oh)));
    let (get_value, set_value) = make_value_accessor(vm, handle.clone());
    a.push(("value", Some(get_value), Some(set_value)));
    for (prop, attr) in [("id", "id"), ("className", "class"), ("type", "type"), ("name", "name")] {
        let (g, s) = make_attr_accessor(vm, handle.clone(), attr);
        a.push((prop, Some(g), Some(s)));
    }
    for attr in ["href", "src"] {
        let (g, s) = make_url_accessor(vm, handle.clone(), attr);
        a.push((attr, Some(g), Some(s)));
    }
    let get_checked = {
        let h = handle.clone();
        host_fn(vm, "get checked", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Bool(false)) };
            Ok(Value::Bool(h.dom.borrow().checkedness(id)))
        })
    };
    let set_checked = {
        let h = handle.clone();
        host_fn(vm, "set checked", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            // Checkedness, not the `checked` attribute: that stays `defaultChecked`.
            let on = arg(args, 0).truthy();
            let mut dom = h.dom.borrow_mut();
            dom.set_checkedness(id, on);
            // Checking a radio button unchecks the others of its group (HTML §4.10.5.1.18).
            if on && is_radio(&dom, id) {
                for other in radio_group(&dom, id) {
                    if other != id {
                        dom.set_checkedness(other, false);
                    }
                }
            }
            drop(dom);
            mark(&h);
            Ok(Value::Undefined)
        })
    };
    a.push(("checked", Some(get_checked), Some(set_checked)));
    let get_tag = {
        let h = handle.clone();
        host_fn(vm, "get tagName", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            let dom = h.dom.borrow();
            let tag = match (dom.node_type(id), dom.char_kind(id)) {
                (_, Some(nirvana_dom::CharKind::CData)) => "#cdata-section".to_string(),
                (_, Some(nirvana_dom::CharKind::ProcessingInstruction(t))) => t.clone(),
                _ => String::new(),
            };
            if !tag.is_empty() {
                return Ok(js_str(&tag));
            }
            let tag = match dom.node_type(id) {
                Some(NodeType::Element) if dom.tag_name(id) == Some("__fragment__") => "#document-fragment".to_string(),
                Some(NodeType::Element) => dom.html_tag_name(id).unwrap_or_default(),
                Some(NodeType::Text) => "#text".to_string(),
                Some(NodeType::Comment) => "#comment".to_string(),
                Some(NodeType::Document) => "#document".to_string(),
                None => String::new(),
            };
            Ok(js_str(&tag))
        })
    };
    a.push(("tagName", Some(get_tag), None));
    a.push(("nodeName", Some(get_tag), None));

    macro_rules! tree_getter {
        ($name:literal, |$h:ident, $id:ident| $pick:expr) => {{
            let hh = handle.clone();
            let f = host_fn(vm, concat!("get ", $name), 0, move |vm, this, _args, _| {
                let Some($id) = node_id(vm, &this) else { return Ok(Value::Null) };
                let $h = &hh;
                let target: Option<NodeId> = $pick;
                wrap(vm, $h, target)
            });
            a.push(($name, Some(f), None));
        }};
    }
    {
        let hh = handle.clone();
        let f = host_fn(vm, "get parentNode", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Null) };
            let parent = hh.dom.borrow().parent(id);
            match parent {
                Some(p) if hh.dom.borrow().node_type(p) == Some(NodeType::Document) => Ok(global_get(vm, "document")),
                other => wrap(vm, &hh, other),
            }
        });
        a.push(("parentNode", Some(f), None));
    }
    // Only an element parent: a node at the top of a DocumentFragment (a template's
    // content, a range's extracted contents) has none (DOM §4.4).
    tree_getter!("parentElement", |h, id| {
        let dom = h.dom.borrow();
        dom.parent(id)
            .filter(|&p| dom.node_type(p) == Some(NodeType::Element) && dom.tag_name(p) != Some("__fragment__"))
    });
    tree_getter!("firstChild", |h, id| {
        let dom = h.dom.borrow();
        if dom.is_shadow_host(id) {
            dom.light_children(id).into_iter().next()
        } else {
            dom.get_node(id).and_then(|n| n.first_child)
        }
    });
    tree_getter!("lastChild", |h, id| {
        let dom = h.dom.borrow();
        if dom.is_shadow_host(id) {
            dom.light_children(id).into_iter().next_back()
        } else {
            dom.get_node(id).and_then(|n| n.last_child)
        }
    });
    tree_getter!("nextSibling", |h, id| scoped_sibling(&h.dom.borrow(), id, true));
    tree_getter!("previousSibling", |h, id| scoped_sibling(&h.dom.borrow(), id, false));
    {
        let hh = handle.clone();
        let f = host_fn(vm, "get childNodes", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(array(vm, Vec::new())) };
            let kids = hh.dom.borrow().light_children(id);
            wrap_all(vm, &hh, kids)
        });
        a.push(("childNodes", Some(f), None));
    }
    {
        let hh = handle.clone();
        let f = host_fn(vm, "get children", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(array(vm, Vec::new())) };
            let kids: Vec<NodeId> = {
                let dom = hh.dom.borrow();
                dom.light_children(id).into_iter().filter(|&c| dom.node_type(c) == Some(NodeType::Element)).collect()
            };
            wrap_all(vm, &hh, kids)
        });
        a.push(("children", Some(f), None));
    }

    let null_get = host_fn(vm, "get nodeValue", 0, |_, _, _, _| Ok(Value::Null));
    let null_set = host_fn(vm, "set nodeValue", 1, |_, _, _, _| Ok(Value::Undefined));

    // ---- style natives ----------------------------------------------------------------
    let mut style = Vec::new();
    {
        let h = handle.clone();
        let get = host_fn(vm, "getPropertyValue", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            let prop = arg_str(vm, args, 0)?;
            Ok(js_str(&get_style_property(&h.dom.borrow(), id, &prop)))
        });
        style.push(("getProperty", get));
        style.push(("getPropertyValue", get));
        let h = handle.clone();
        let set = host_fn(vm, "setProperty", 2, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let prop = arg_str(vm, args, 0)?;
            let val = arg_str(vm, args, 1)?;
            // CSSOM §6.7.3: the priority is "important" (any case) or empty; anything
            // else leaves the declaration alone.
            let priority = match args.get(2) {
                Some(Value::Undefined | Value::Null) | None => String::new(),
                Some(v) => vm.to_string(v)?.to_string(),
            };
            let val = if priority.eq_ignore_ascii_case("important") && !val.trim().is_empty() {
                format!("{val} !important")
            } else if priority.is_empty() {
                val
            } else {
                return Ok(Value::Undefined);
            };
            set_inline_style(vm, &h, id, &prop, &val)?;
            Ok(Value::Undefined)
        });
        style.push(("setProperty", set));
        let h = handle.clone();
        let remove = host_fn(vm, "removeProperty", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let prop = arg_str(vm, args, 0)?;
            let old = get_style_property(&h.dom.borrow(), id, &prop);
            set_inline_style(vm, &h, id, &prop, "")?;
            Ok(js_str(&old))
        });
        style.push(("removeProperty", remove));
        // `length`, `item(i)` and `getPropertyPriority` read the declarations the style
        // attribute holds, longhands in order (CSSOM §6.6).
        let h = handle.clone();
        let len = host_fn(vm, "__styleLength", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Number(0.0)) };
            let text = h.dom.borrow().get_attribute(id, "style").unwrap_or("").to_string();
            Ok(Value::Number(nirvana_css::cssom::declarations::DeclarationBlock::parse(&text).len() as f64))
        });
        style.push(("__styleLength", len));
        let h = handle.clone();
        let item = host_fn(vm, "item", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            let i = crate::host::arg_num(vm, args, 0, 0.0);
            let text = h.dom.borrow().get_attribute(id, "style").unwrap_or("").to_string();
            let block = nirvana_css::cssom::declarations::DeclarationBlock::parse(&text);
            let name = if i >= 0.0 && i.is_finite() { block.item(i as usize).unwrap_or("") } else { "" };
            Ok(js_str(name))
        });
        style.push(("item", item));
        let h = handle.clone();
        let prio = host_fn(vm, "getPropertyPriority", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            let prop = arg_str(vm, args, 0)?;
            let text = h.dom.borrow().get_attribute(id, "style").unwrap_or("").to_string();
            let block = nirvana_css::cssom::declarations::DeclarationBlock::parse(&text);
            Ok(js_str(block.get_property_priority(&prop.to_ascii_lowercase())))
        });
        style.push(("getPropertyPriority", prio));
    }

    let class_list_len = {
        let h = handle.clone();
        host_fn(vm, "get length", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Number(0.0)) };
            let n = h
                .dom
                .borrow()
                .get_attribute(id, "class")
                .map(|c| c.split_whitespace().count())
                .unwrap_or(0);
            Ok(Value::Number(n as f64))
        })
    };

    let class_list_value = {
        let (h, h2) = (handle.clone(), handle.clone());
        let get = host_fn(vm, "get value", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
            Ok(js_str(h.dom.borrow().get_attribute(id, "class").unwrap_or("")))
        });
        let set = host_fn(vm, "set value", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let v = arg_str(vm, args, 0)?;
            let _ = h2.dom.borrow_mut().set_attribute(id, "class", &v);
            mark(&h2);
            Ok(Value::Undefined)
        });
        (get, set)
    };

    let (lazy_style, lazy_class_list, lazy_dataset) = build_lazy_members(vm, handle);
    NodeNatives {
        methods: m,
        accessors: a,
        char_data: (get_tc, set_tc),
        null_value: (null_get, null_set),
        style,
        class_list: build_class_list(vm, handle),
        class_list_len,
        class_list_value,
        lazy_style,
        lazy_class_list,
        lazy_dataset,
        adopted: std::cell::Cell::new(false),
    }
}

/// Whether `.value` on this element is the control's own state ("value" mode inputs and
/// `<textarea>`), not a reflection of the `value` attribute (HTML §4.10.5.4).
fn has_value_mode(dom: &nirvana_dom::DomTree, id: NodeId) -> bool {
    match dom.tag_name(id) {
        Some(t) if t.eq_ignore_ascii_case("textarea") => true,
        Some(t) if t.eq_ignore_ascii_case("input") => {
            let ty = dom.get_attribute(id, "type").unwrap_or("text").trim().to_ascii_lowercase();
            !matches!(
                ty.as_str(),
                "hidden" | "submit" | "image" | "reset" | "button" | "checkbox" | "radio" | "file"
            )
        }
        _ => false,
    }
}

fn is_file_input(dom: &nirvana_dom::DomTree, id: NodeId) -> bool {
    dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("input"))
        && dom.get_attribute(id, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("file"))
}

fn is_radio(dom: &nirvana_dom::DomTree, id: NodeId) -> bool {
    dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("input"))
        && dom.get_attribute(id, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"))
}

/// The other radio buttons in `id`'s group: same `name`, same form owner (the nearest
/// `<form>` ancestor, or none) and same tree.
pub(crate) fn radio_group(dom: &nirvana_dom::DomTree, id: NodeId) -> Vec<NodeId> {
    let Some(name) = dom.get_attribute(id, "name").filter(|n| !n.is_empty()).map(str::to_string) else {
        return Vec::new();
    };
    let form_of = |n: NodeId| {
        let mut cur = dom.parent(n);
        while let Some(p) = cur {
            if dom.tag_name(p).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
                return Some(p);
            }
            cur = dom.parent(p);
        }
        None
    };
    let owner = form_of(id);
    let mut top = id;
    while let Some(p) = dom.parent(top) {
        top = p;
    }
    let mut out = Vec::new();
    let mut stack = vec![top];
    while let Some(n) = stack.pop() {
        if is_radio(dom, n) && dom.get_attribute(n, "name") == Some(name.as_str()) && form_of(n) == owner {
            out.push(n);
        }
        stack.extend(dom.children(n));
    }
    out
}

fn make_value_accessor(vm: &mut Vm, handle: DomHandle) -> (ObjRef, ObjRef) {
    let h = handle.clone();
    let getter = host_fn(vm, "value", 0, move |vm, this, _args, _| {
        let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
        let dom = h.dom.borrow();
        if has_value_mode(&dom, id) {
            let raw = dom.control_value(id).unwrap_or_default();
            // An input's value goes through its type's sanitization (a colour in lower case,
            // an invalid date or number as "", a range clamped to min/max/step).
            if is_tag(&dom, id, "input") {
                return Ok(js_str(&nirvana_html::sanitized_input_value(&dom, id, &raw)));
            }
            return Ok(js_str(&raw));
        }
        // A select's value is its first selected option's; an option's is its text when
        // it has no value attribute.
        if is_tag(&dom, id, "select") {
            let v = dom.selected_options(id).first().map(|&o| option_value(&dom, o)).unwrap_or_default();
            return Ok(js_str(&v));
        }
        if is_tag(&dom, id, "option") {
            return Ok(js_str(&option_value(&dom, id)));
        }
        // A file input shows the first chosen file as "C:\fakepath\<name>" (HTML
        // "filename" value mode).
        if is_file_input(&dom, id) {
            let v = dom.input_files(id).first().map(|f| format!("C:\\fakepath\\{}", f.name)).unwrap_or_default();
            return Ok(js_str(&v));
        }
        Ok(js_str(dom.get_attribute(id, "value").unwrap_or("")))
    });
    let setter = host_fn(vm, "value", 1, move |vm, this, args, _| {
        let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
        let val = arg_str(vm, args, 0)?;
        {
            let mut dom = handle.dom.borrow_mut();
            if is_file_input(&dom, id) {
                // Only the empty string can be set: it clears the chosen files.
                if !val.is_empty() {
                    drop(dom);
                    return Err(dom_exception(vm, "InvalidStateError", "This input element accepts a filename, which may only be programmatically set to the empty string."));
                }
                dom.set_input_files(id, Vec::new());
            } else if has_value_mode(&dom, id) {
                // Line breaks in a single-line input are stripped (value sanitization).
                let is_textarea = dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("textarea"));
                let v = if is_textarea {
                    val.replace("\r\n", "\n").replace('\r', "\n")
                } else {
                    nirvana_html::sanitized_input_value(&dom, id, &val)
                };
                dom.set_control_value(id, &v);
            } else if is_tag(&dom, id, "select") {
                // The first option with that value is selected, every other one is not.
                let mut found = false;
                for o in dom.select_options(id) {
                    let on = !found && option_value(&dom, o) == val;
                    found |= on;
                    dom.set_checkedness(o, on);
                }
            } else {
                let _ = dom.set_attribute(id, "value", &val);
            }
        }
        mark(&handle);
        Ok(Value::Undefined)
    });
    (getter, setter)
}

/// The `type` IDL attribute of form controls (HTML: limited to known values, with a
/// default): `select-one`/`select-multiple`, a button's `submit`/`reset`/`button`, an
/// input's known type or `text`. None for other elements, which reflect the attribute.
fn control_type(dom: &nirvana_dom::DomTree, id: NodeId) -> Option<String> {
    let raw = dom.get_attribute(id, "type").map(|t| t.trim().to_ascii_lowercase());
    if is_tag(dom, id, "select") {
        return Some(if dom.get_attribute(id, "multiple").is_some() { "select-multiple" } else { "select-one" }.into());
    }
    if is_tag(dom, id, "button") {
        return Some(match raw.as_deref() {
            Some(t @ ("reset" | "button")) => t.to_string(),
            _ => "submit".into(),
        });
    }
    if is_tag(dom, id, "input") {
        const KNOWN: &[&str] = &[
            "hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time",
            "datetime-local", "number", "range", "color", "checkbox", "radio", "file", "submit", "image", "reset", "button",
        ];
        return Some(match raw {
            Some(t) if KNOWN.contains(&t.as_str()) => t,
            _ => "text".into(),
        });
    }
    if is_tag(dom, id, "textarea") {
        return Some("textarea".into());
    }
    None
}

fn is_tag(dom: &nirvana_dom::DomTree, id: NodeId, tag: &str) -> bool {
    dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag))
}

/// An option's value: its `value` attribute, else its text with whitespace collapsed.
pub(crate) fn option_value(dom: &nirvana_dom::DomTree, option: NodeId) -> String {
    match dom.get_attribute(option, "value") {
        Some(v) => v.to_string(),
        None => collect_text_content(dom, option).split_ascii_whitespace().collect::<Vec<_>>().join(" "),
    }
}

fn make_attr_accessor(vm: &mut Vm, handle: DomHandle, attr: &'static str) -> (ObjRef, ObjRef) {
    let h = handle.clone();
    let getter = host_fn(vm, attr, 0, move |vm, this, _args, _| {
        let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
        let dom = h.dom.borrow();
        if attr == "type"
            && let Some(t) = control_type(&dom, id)
        {
            return Ok(js_str(&t));
        }
        if let Some(v) = dom.get_attribute(id, attr) {
            return Ok(js_str(v));
        }
        // A <textarea>'s value defaults to its text content (its value, once set by script
        // or typing, is kept in the `value` attribute above).
        if attr == "value" && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("textarea")) {
            return Ok(js_str(&collect_text_content(&dom, id)));
        }
        Ok(js_str(""))
    });
    let setter = host_fn(vm, attr, 1, move |vm, this, args, _| {
        let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
        let val = arg_str(vm, args, 0)?;
        let _ = handle.dom.borrow_mut().set_attribute(id, attr, &val);
        mark(&handle);
        Ok(Value::Undefined)
    });
    (getter, setter)
}

/// Elements whose `href` or `src` IDL attribute reflects a URL (HTML §2.6.1).
fn reflects_url(tag: &str, attr: &str) -> bool {
    match attr {
        "href" => matches!(tag, "a" | "area" | "link" | "base"),
        "src" => matches!(
            tag,
            "img" | "script" | "iframe" | "embed" | "video" | "audio" | "source" | "track" | "input" | "frame"
        ),
        _ => false,
    }
}

/// The document's base URL: the first `<base href>` in `<head>`, resolved against the
/// document's address, or the address itself.
pub(crate) fn document_base_url(dom: &nirvana_dom::DomTree, doc_url: &str) -> Option<nirvana_url::Url> {
    let fallback = nirvana_url::Url::parse(doc_url).ok();
    let is = |id: NodeId, t: &str| dom.tag_name(id).is_some_and(|n| n.eq_ignore_ascii_case(t));
    let html = dom.children(dom.root_id()).into_iter().find(|&c| is(c, "html"));
    let head = html.and_then(|h| dom.children(h).into_iter().find(|&c| is(c, "head")));
    let base_href = head.and_then(|h| {
        dom.children(h).into_iter().find(|&c| is(c, "base") && dom.get_attribute(c, "href").is_some())
    });
    match base_href.and_then(|b| dom.get_attribute(b, "href")) {
        Some(href) => fallback
            .as_ref()
            .and_then(|f| f.join(href.trim()).ok())
            .or_else(|| nirvana_url::Url::parse(href.trim()).ok())
            .or(fallback),
        None => fallback,
    }
}

/// `a.href`, `img.src` and the like: the attribute resolved against the document's base
/// URL (the attribute as written when it does not parse). Other elements reflect it as is.
fn make_url_accessor(vm: &mut Vm, handle: DomHandle, attr: &'static str) -> (ObjRef, ObjRef) {
    let h = handle.clone();
    let getter = host_fn(vm, attr, 0, move |_vm, this, _args, _| {
        let Some(id) = node_id(_vm, &this) else { return Ok(js_str("")) };
        let dom = h.dom.borrow();
        let Some(v) = dom.get_attribute(id, attr) else { return Ok(js_str("")) };
        let tag = dom.tag_name(id).unwrap_or("").to_ascii_lowercase();
        if !reflects_url(&tag, attr) {
            return Ok(js_str(v));
        }
        let doc_url = h.current_url.borrow().clone();
        // `<base href>` itself resolves against the document's address.
        let base = if tag == "base" { nirvana_url::Url::parse(&doc_url).ok() } else { document_base_url(&dom, &doc_url) };
        match base.and_then(|b| b.join(v.trim()).ok()).or_else(|| nirvana_url::Url::parse(v.trim()).ok()) {
            Some(u) => Ok(js_str(&u.as_str())),
            None => Ok(js_str(v)),
        }
    });
    let (_, setter) = make_attr_accessor(vm, handle, attr);
    (getter, setter)
}

fn classes_of(handle: &DomHandle, id: NodeId) -> Vec<String> {
    handle
        .dom
        .borrow()
        .get_attribute(id, "class")
        .map(|c| c.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

fn store_classes(handle: &DomHandle, id: NodeId, classes: &[String]) {
    let _ = handle.dom.borrow_mut().set_attribute(id, "class", &classes.join(" "));
    mark(handle);
}

fn build_class_list(vm: &mut Vm, handle: &DomHandle) -> Vec<(&'static str, ObjRef)> {
    let mut out = Vec::new();
    node_method!(vm, out, handle, "add", 1, Value::Undefined, |vm, _this, args, h, id| {
        let mut classes = classes_of(h, id);
        for v in args {
            let cls = crate::host::to_str(vm, v)?;
            if !cls.is_empty() && !classes.iter().any(|c| c == &cls) {
                classes.push(cls);
            }
        }
        store_classes(h, id, &classes);
        Ok(Value::Undefined)
    });
    node_method!(vm, out, handle, "remove", 1, Value::Undefined, |vm, _this, args, h, id| {
        let mut classes = classes_of(h, id);
        for v in args {
            let cls = crate::host::to_str(vm, v)?;
            classes.retain(|c| c != &cls);
        }
        store_classes(h, id, &classes);
        Ok(Value::Undefined)
    });
    node_method!(vm, out, handle, "toggle", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let cls = arg_str(vm, args, 0)?;
        if cls.is_empty() || cls.chars().any(char::is_whitespace) {
            return Ok(Value::Bool(false));
        }
        // `toggle(token, force)`: force true only adds, force false only removes.
        let force = match args.get(1) {
            None | Some(Value::Undefined) => None,
            Some(v) => Some(v.truthy()),
        };
        let mut classes = classes_of(h, id);
        let had = classes.iter().any(|c| c == &cls);
        let want = force.unwrap_or(!had);
        if want && !had {
            classes.push(cls);
            store_classes(h, id, &classes);
        } else if !want && had {
            classes.retain(|c| c != &cls);
            store_classes(h, id, &classes);
        }
        Ok(Value::Bool(want))
    });
    node_method!(vm, out, handle, "contains", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let cls = arg_str(vm, args, 0)?;
        Ok(Value::Bool(classes_of(h, id).iter().any(|c| c == &cls)))
    });
    node_method!(vm, out, handle, "replace", 2, Value::Bool(false), |vm, _this, args, h, id| {
        let old_cls = arg_str(vm, args, 0)?;
        let new_cls = arg_str(vm, args, 1)?;
        let mut classes = classes_of(h, id);
        if let Some(pos) = classes.iter().position(|c| c == &old_cls) {
            if !new_cls.is_empty() && !classes.iter().any(|c| c == &new_cls) {
                classes[pos] = new_cls;
            } else {
                classes.remove(pos);
            }
            store_classes(h, id, &classes);
            Ok(Value::Bool(true))
        } else {
            Ok(Value::Bool(false))
        }
    });
    node_method!(vm, out, handle, "item", 1, Value::Null, |vm, _this, args, h, id| {
        let idx = crate::host::arg_num(vm, args, 0, -1.0);
        if idx < 0.0 || !idx.is_finite() {
            return Ok(Value::Null);
        }
        let classes = classes_of(h, id);
        Ok(classes.get(idx as usize).map(|s| js_str(s)).unwrap_or(Value::Null))
    });
    node_method!(vm, out, handle, "toString", 0, js_str(""), |_vm, _this, _args, h, id| {
        Ok(js_str(h.dom.borrow().get_attribute(id, "class").unwrap_or("")))
    });
    node_method!(vm, out, handle, "forEach", 1, Value::Undefined, |vm, this, args, h, id| {
        let cb = arg(args, 0);
        if !vm.is_callable(&cb) {
            return Ok(Value::Undefined);
        }
        let this_arg = arg(args, 1);
        let classes = classes_of(h, id);
        for (idx, cls) in classes.iter().enumerate() {
            let _ = vm.call(&cb, this_arg.clone(), &[js_str(cls), Value::Number(idx as f64), this.clone()]);
        }
        Ok(Value::Undefined)
    });
    out
}

fn is_node_connected(dom: &nirvana_dom::DomTree, id: NodeId) -> bool {
    let mut cur = Some(id);
    while let Some(n) = cur {
        if n == dom.root_id() || dom.node_type(n) == Some(NodeType::Document) {
            return true;
        }
        cur = dom.parent(n);
    }
    false
}

fn collect_connected_custom_elements(
    dom: &nirvana_dom::DomTree,
    parent: NodeId,
    roots: &[NodeId],
) -> Vec<NodeId> {
    if !dom.has_defined_custom_elements() || !is_node_connected(dom, parent) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for &r in roots {
        if dom.tag_name(r).is_some_and(|t| dom.is_custom_element_defined(t)) {
            found.push(r);
        }
        visit_descendants(dom, r, |nid| {
            if dom.tag_name(nid).is_some_and(|t| dom.is_custom_element_defined(t)) {
                found.push(nid);
            }
            true
        });
    }
    found
}

fn notify_custom_elements(vm: &mut Vm, handle: &DomHandle, nodes: &[NodeId], hook: &str) {
    if nodes.is_empty() {
        return;
    }
    let fn_val = global_get(vm, hook);
    if !vm.is_callable(&fn_val) {
        return;
    }
    for &nid in nodes {
        if hook == "__nirvanaDisconnectCustomElement" && !handle.node_wrappers.borrow().contains_key(&nid) {
            continue;
        }
        if let Ok(obj) = create_element_object(vm, handle.clone(), nid) {
            let _ = vm.call(&fn_val, Value::Undefined, &[Value::Object(obj)]);
        }
    }
}

/// Sets one inline style property (or `cssText`) and, when the `style` attribute text
/// changed, queues the `attributes` mutation record a browser queues for it.
fn set_inline_style(vm: &mut Vm, h: &DomHandle, id: NodeId, prop: &str, val: &str) -> Result<(), Value> {
    let before = h.dom.borrow().get_attribute(id, "style").map(str::to_string);
    set_style_property(&mut h.dom.borrow_mut(), id, prop, val);
    let changed = h.dom.borrow().get_attribute(id, "style").map(str::to_string) != before;
    if changed {
        mark(h);
        if global_get(vm, "__nirvanaHasObservers").truthy() {
            let target = wrap(vm, h, Some(id))?;
            emit_dom_mutation(vm, "attributes", &target, Some("style"), None, None);
        }
    }
    Ok(())
}

fn emit_dom_mutation(
    vm: &mut Vm,
    kind: &str,
    target: &Value,
    attr_name: Option<&str>,
    added: Option<Value>,
    removed: Option<Value>,
) {
    if !global_get(vm, "__nirvanaHasObservers").truthy() {
        return;
    }
    let added = array(vm, added.into_iter().collect());
    let removed = array(vm, removed.into_iter().collect());
    let attr = attr_name.map(js_str).unwrap_or(Value::Null);
    let _ = call_global(vm, "__nirvanaEmitMutation", &[js_str(kind), target.clone(), attr, added, removed]);
}

/// Walks siblings within the same light-vs-shadow partition when the parent is a shadow host,
/// so light child nodes never step onto shadow children (and vice versa).
fn scoped_sibling(dom: &DomTree, id: NodeId, forward: bool) -> Option<NodeId> {
    let scoped = dom.parent(id).is_some_and(|p| dom.is_shadow_host(p));
    let want_shadow = scoped && dom.is_shadow_node(id);
    let mut cur = dom
        .get_node(id)
        .and_then(|n| if forward { n.next_sibling } else { n.prev_sibling });
    while let Some(sib) = cur {
        if !scoped || dom.is_shadow_node(sib) == want_shadow {
            return Some(sib);
        }
        cur = dom
            .get_node(sib)
            .and_then(|n| if forward { n.next_sibling } else { n.prev_sibling });
    }
    None
}

/// How far scrolled ancestors move a box up and left, less how far stuck boxes (the box
/// itself or an ancestor stuck inside an element scroller) move it back, for the scroll
/// offsets current now: a read right after `scrollLeft = …` matches the next frame.
pub(crate) fn scrolled_shift(h: &DomHandle, id: NodeId) -> (f32, f32) {
    let scrolls = h.element_scroll.borrow();
    if scrolls.is_empty() {
        return (0.0, 0.0);
    }
    let sticky = h.sticky_boxes.borrow();
    let dom = h.dom.borrow();
    let mut acc = (0.0f32, 0.0f32);
    let mut cur = Some(id);
    while let Some(n) = cur {
        if let Some((scroller, sb)) = sticky.get(&n) {
            let s = scrolls.get(scroller).copied().unwrap_or((0.0, 0.0));
            let (dx, dy) = sb.offset(s);
            acc.0 -= dx;
            acc.1 -= dy;
        }
        let parent = dom.parent(n);
        if let Some(p) = parent
            && let Some(&(sx, sy)) = scrolls.get(&p)
        {
            acc.0 += sx;
            acc.1 += sy;
        }
        cur = parent;
    }
    acc
}
