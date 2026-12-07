//! Identity-cached DOM `Node` / `Element` JS wrapper bindings.
//!
//! Every wrapper is a priti12 host object whose host id is the node's raw id, so the
//! native methods find their node in O(1). The native methods and accessors are built
//! once per realm ([`NodeNatives`]) and shared by every wrapper.

use std::rc::Rc;

use nirvana_dom::{NodeId, NodeType};
use priti12::{ObjRef, Value, Vm};

use crate::dom::helpers::{
    clone_node_subtree, collect_text_content, get_style_property, serialize_inner_html,
    serialize_outer_html, set_inner_html, set_style_property, set_text_content,
};
use crate::dom::selector::{collect_descendants, selector_matches_node};
use crate::dom::{parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;
use crate::host::{
    arg, arg_str, array, call_global, global_get, host_fn, js_str, node_id, plain_object, R,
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
}

impl NodeNatives {
    /// Every function object, for the GC root set.
    pub(crate) fn all(&self) -> Vec<ObjRef> {
        let mut out: Vec<ObjRef> = self.methods.iter().map(|m| m.1).collect();
        for (_, g, s) in &self.accessors {
            out.extend(g.iter().chain(s.iter()).copied());
        }
        out.extend([self.char_data.0, self.char_data.1, self.null_value.0, self.null_value.1]);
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

    let element = vm.new_host_object(raw_id, None);
    // Cache first: the helpers below call back into JS, which may ask for this node again.
    handle.node_wrappers.borrow_mut().insert(node_id, element);

    vm.define_hidden(element, "__nodeId", Value::Number(raw_id as f64));
    vm.define_hidden(element, "nodeType", Value::Number(kind as f64));
    let owner_doc = global_get(vm, "document");
    vm.define_hidden(element, "ownerDocument", owner_doc);

    // style: a Proxy (from the prelude) over a small object of style natives.
    let raw_style = vm.new_object();
    if let Value::Object(rs) = raw_style {
        vm.define_hidden(rs, "__nodeId", Value::Number(raw_id as f64));
        for (name, f) in &natives.style {
            vm.define_hidden(rs, name, Value::Object(*f));
        }
    }
    let style = call_global(vm, "__createStyleProxy", &[raw_style]).and_then(Result::ok).unwrap_or(Value::Undefined);
    vm.define(element, Rc::from("style"), style);

    let class_list = vm.new_object();
    if let Value::Object(cl) = class_list {
        vm.define_hidden(cl, "__nodeId", Value::Number(raw_id as f64));
        for (name, f) in &natives.class_list {
            vm.define_hidden(cl, name, Value::Object(*f));
        }
    }
    vm.define_hidden(element, "classList", class_list);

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

    if let Some(Ok(ds)) = call_global(vm, "__createDatasetProxy", &[Value::Object(element)]) {
        vm.define(element, Rc::from("dataset"), ds);
    }

    let tag = handle.dom.borrow().tag_name(node_id).map(str::to_string);
    crate::dom::extras::assign_prototype(vm, element, kind, tag.as_deref());
    Ok(element)
}

fn natives(vm: &mut Vm, handle: &DomHandle) -> Rc<NodeNatives> {
    if let Some(n) = handle.natives.borrow().as_ref() {
        return n.clone();
    }
    let n = Rc::new(build_natives(vm, handle));
    *handle.natives.borrow_mut() = Some(n.clone());
    n
}

fn mark(handle: &DomHandle) {
    *handle.mutated.borrow_mut() = true;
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

fn build_natives(vm: &mut Vm, handle: &DomHandle) -> NodeNatives {
    let mut m: Vec<(&'static str, ObjRef)> = Vec::new();
    let mut a: Vec<(&'static str, Option<ObjRef>, Option<ObjRef>)> = Vec::new();

    node_method!(vm, m, handle, "getAttribute", 1, Value::Null, |vm, _this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        Ok(h.dom.borrow().get_attribute(id, &name).map(js_str).unwrap_or(Value::Null))
    });
    node_method!(vm, m, handle, "setAttribute", 2, Value::Undefined, |vm, this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        let val = arg_str(vm, args, 1)?;
        let _ = h.dom.borrow_mut().set_attribute(id, &name, &val);
        mark(h);
        emit_dom_mutation(vm, "attributes", &this, Some(&name), None, None);
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "removeAttribute", 1, Value::Undefined, |vm, this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        let _ = h.dom.borrow_mut().remove_attribute(id, &name);
        mark(h);
        emit_dom_mutation(vm, "attributes", &this, Some(&name), None, None);
        Ok(Value::Undefined)
    });
    node_method!(vm, m, handle, "hasAttribute", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let name = arg_str(vm, args, 0)?;
        Ok(Value::Bool(h.dom.borrow().get_attribute(id, &name).is_some()))
    });
    node_method!(vm, m, handle, "appendChild", 1, Value::Null, |vm, this, args, h, parent| {
        let child = arg(args, 0);
        let Some(child_id) = node_id(vm, &child) else { return Ok(Value::Null) };
        {
            let mut dom = h.dom.borrow_mut();
            if dom.tag_name(child_id) == Some("__fragment__") {
                for kid in dom.children(child_id) {
                    let _ = dom.append_child(parent, kid);
                }
            } else {
                let _ = dom.append_child(parent, child_id);
            }
        }
        mark(h);
        emit_dom_mutation(vm, "childList", &this, None, Some(child.clone()), None);
        Ok(child)
    });
    node_method!(vm, m, handle, "insertBefore", 2, Value::Null, |vm, this, args, h, parent| {
        let new_val = arg(args, 0);
        let Some(new_id) = node_id(vm, &new_val) else { return Ok(Value::Null) };
        let ref_id = node_id(vm, &arg(args, 1));
        {
            let mut dom = h.dom.borrow_mut();
            if dom.tag_name(new_id) == Some("__fragment__") {
                for kid in dom.children(new_id) {
                    let _ = dom.insert_before(parent, kid, ref_id);
                }
            } else {
                let _ = dom.insert_before(parent, new_id, ref_id);
            }
        }
        mark(h);
        emit_dom_mutation(vm, "childList", &this, None, Some(new_val.clone()), None);
        Ok(new_val)
    });
    node_method!(vm, m, handle, "removeChild", 1, Value::Null, |vm, this, args, h, parent| {
        let child = arg(args, 0);
        if let Some(child_id) = node_id(vm, &child) {
            let _ = h.dom.borrow_mut().remove_child(parent, child_id);
            mark(h);
            emit_dom_mutation(vm, "childList", &this, None, None, Some(child.clone()));
        }
        Ok(child)
    });
    node_method!(vm, m, handle, "replaceChild", 2, Value::Null, |vm, _this, args, h, parent| {
        let new_val = arg(args, 0);
        let old_val = arg(args, 1);
        if let (Some(new_id), Some(old_id)) = (node_id(vm, &new_val), node_id(vm, &old_val)) {
            let mut dom = h.dom.borrow_mut();
            if dom.tag_name(new_id) == Some("__fragment__") {
                for kid in dom.children(new_id) {
                    let _ = dom.insert_before(parent, kid, Some(old_id));
                }
            } else {
                let _ = dom.insert_before(parent, new_id, Some(old_id));
            }
            let _ = dom.remove_child(parent, old_id);
            drop(dom);
            mark(h);
        }
        Ok(old_val)
    });
    node_method!(vm, m, handle, "cloneNode", 1, Value::Null, |vm, _this, args, h, id| {
        let deep = arg(args, 0).truthy();
        let cloned = clone_node_subtree(&mut h.dom.borrow_mut(), id, deep);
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
        let sel = arg_str(vm, args, 0)?;
        let found = {
            let dom = h.dom.borrow();
            collect_descendants(&dom, root).into_iter().find(|&n| selector_matches_node(&dom, n, &sel))
        };
        wrap(vm, h, found)
    });
    node_method!(vm, m, handle, "querySelectorAll", 1, Value::Undefined, |vm, _this, args, h, root| {
        let sel = arg_str(vm, args, 0)?;
        let ids: Vec<NodeId> = {
            let dom = h.dom.borrow();
            collect_descendants(&dom, root).into_iter().filter(|&n| selector_matches_node(&dom, n, &sel)).collect()
        };
        wrap_all(vm, h, ids)
    });
    node_method!(vm, m, handle, "matches", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let sel = arg_str(vm, args, 0)?;
        Ok(Value::Bool(selector_matches_node(&h.dom.borrow(), id, &sel)))
    });
    node_method!(vm, m, handle, "closest", 1, Value::Null, |vm, _this, args, h, id| {
        let sel = arg_str(vm, args, 0)?;
        let found = {
            let dom = h.dom.borrow();
            let mut cur = Some(id);
            let mut hit = None;
            while let Some(n) = cur {
                if selector_matches_node(&dom, n, &sel) {
                    hit = Some(n);
                    break;
                }
                cur = dom.parent(n);
            }
            hit
        };
        wrap(vm, h, found)
    });
    node_method!(vm, m, handle, "remove", 0, Value::Undefined, |_vm, _this, _args, h, id| {
        let _ = h.dom.borrow_mut().detach_node(id);
        mark(h);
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
            let rect = id.and_then(|id| h.layout_rects.borrow().get(&id).copied());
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
    let noop = host_fn(vm, "focus", 0, |_, _, _, _| Ok(Value::Undefined));
    m.push(("focus", noop));
    m.push(("blur", noop));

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
            Ok(js_str(&serialize_inner_html(&h.dom.borrow(), id)))
        })
    };
    let set_ih = {
        let h = handle.clone();
        host_fn(vm, "set innerHTML", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let v = arg(args, 0);
            let html = if v.is_nullish() { String::new() } else { crate::host::to_str(vm, &v)? };
            set_inner_html(&mut h.dom.borrow_mut(), id, &html);
            mark(&h);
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
    a.push(("outerHTML", Some(get_oh), None));
    for (prop, attr) in [
        ("value", "value"),
        ("id", "id"),
        ("className", "class"),
        ("href", "href"),
        ("src", "src"),
        ("type", "type"),
        ("name", "name"),
    ] {
        let (g, s) = make_attr_accessor(vm, handle.clone(), attr);
        a.push((prop, Some(g), Some(s)));
    }
    let get_checked = {
        let h = handle.clone();
        host_fn(vm, "get checked", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Bool(false)) };
            Ok(Value::Bool(h.dom.borrow().get_attribute(id, "checked").is_some()))
        })
    };
    let set_checked = {
        let h = handle.clone();
        host_fn(vm, "set checked", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let mut dom = h.dom.borrow_mut();
            if arg(args, 0).truthy() {
                let _ = dom.set_attribute(id, "checked", "");
            } else {
                let _ = dom.remove_attribute(id, "checked");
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
            let tag = match dom.node_type(id) {
                Some(NodeType::Element) if dom.tag_name(id) == Some("__fragment__") => "#document-fragment".to_string(),
                Some(NodeType::Element) => dom.tag_name(id).unwrap_or("").to_ascii_uppercase(),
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
    tree_getter!("parentElement", |h, id| {
        let dom = h.dom.borrow();
        dom.parent(id).filter(|&p| dom.node_type(p) == Some(NodeType::Element))
    });
    tree_getter!("firstChild", |h, id| h.dom.borrow().get_node(id).and_then(|n| n.first_child));
    tree_getter!("lastChild", |h, id| h.dom.borrow().get_node(id).and_then(|n| n.last_child));
    tree_getter!("nextSibling", |h, id| h.dom.borrow().get_node(id).and_then(|n| n.next_sibling));
    tree_getter!("previousSibling", |h, id| h.dom.borrow().get_node(id).and_then(|n| n.prev_sibling));
    {
        let hh = handle.clone();
        let f = host_fn(vm, "get childNodes", 0, move |vm, this, _args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(array(vm, Vec::new())) };
            let kids = hh.dom.borrow().children(id);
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
                dom.children(id).into_iter().filter(|&c| dom.node_type(c) == Some(NodeType::Element)).collect()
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
            set_style_property(&mut h.dom.borrow_mut(), id, &prop, &val);
            mark(&h);
            Ok(Value::Undefined)
        });
        style.push(("setProperty", set));
        let h = handle.clone();
        let remove = host_fn(vm, "removeProperty", 1, move |vm, this, args, _| {
            let Some(id) = node_id(vm, &this) else { return Ok(Value::Undefined) };
            let prop = arg_str(vm, args, 0)?;
            set_style_property(&mut h.dom.borrow_mut(), id, &prop, "");
            mark(&h);
            Ok(Value::Undefined)
        });
        style.push(("removeProperty", remove));
    }

    NodeNatives {
        methods: m,
        accessors: a,
        char_data: (get_tc, set_tc),
        null_value: (null_get, null_set),
        style,
        class_list: build_class_list(vm, handle),
    }
}

fn make_attr_accessor(vm: &mut Vm, handle: DomHandle, attr: &'static str) -> (ObjRef, ObjRef) {
    let h = handle.clone();
    let getter = host_fn(vm, attr, 0, move |vm, this, _args, _| {
        let Some(id) = node_id(vm, &this) else { return Ok(js_str("")) };
        Ok(js_str(h.dom.borrow().get_attribute(id, attr).unwrap_or("")))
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
        let mut classes = classes_of(h, id);
        let present = if classes.iter().any(|c| c == &cls) {
            classes.retain(|c| c != &cls);
            false
        } else {
            classes.push(cls);
            true
        };
        store_classes(h, id, &classes);
        Ok(Value::Bool(present))
    });
    node_method!(vm, out, handle, "contains", 1, Value::Bool(false), |vm, _this, args, h, id| {
        let cls = arg_str(vm, args, 0)?;
        Ok(Value::Bool(classes_of(h, id).iter().any(|c| c == &cls)))
    });
    out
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
