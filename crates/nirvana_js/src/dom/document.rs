//! `document`, `window` event target, and `location` JS bindings.

use nirvana_dom::{NodeId, NodeType};
use priti12::{ObjRef, Value, Vm};

use crate::dom::element::{wrap, wrap_all};
use crate::dom::helpers::{collect_text_content, set_text_content};
use crate::dom::selector::selector_matches_node;
use crate::dom::{parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;
use crate::host::{arg, arg_num, arg_str, get, global_set, host_fn, js_str, node_id, to_str};

const PROXY_HELPERS: &str = r#"
    globalThis.__createStyleProxy = function(target) {
        return new Proxy(target, {
            get(t, p) {
                if (typeof p === 'string' && !(p in t)) {
                    return t.getProperty(p);
                }
                return t[p];
            },
            set(t, p, v) {
                if (typeof p === 'string') {
                    t.setProperty(p, String(v));
                    return true;
                }
                t[p] = v;
                return true;
            }
        });
    };
    globalThis.__createDatasetProxy = function(el) {
        function toDataAttr(prop) {
            return 'data-' + String(prop).replace(/[A-Z]/g, function(m) { return '-' + m.toLowerCase(); });
        }
        return new Proxy({}, {
            get(_t, p) {
                if (typeof p !== 'string') return undefined;
                var v = el.getAttribute(toDataAttr(p));
                return v === null ? undefined : v;
            },
            set(_t, p, v) {
                if (typeof p === 'string') {
                    el.setAttribute(toDataAttr(p), String(v));
                }
                return true;
            },
            deleteProperty(_t, p) {
                if (typeof p === 'string') {
                    el.removeAttribute(toDataAttr(p));
                }
                return true;
            }
        });
    };
"#;

fn listener_fns(vm: &mut Vm, obj: ObjRef, handle: &DomHandle, target: EventTargetId) {
    let h = handle.clone();
    vm.define_host_fn(obj, "addEventListener", 2, move |vm, _this, args, _| {
        let ty = arg_str(vm, args, 0)?;
        if let Value::Object(cb) = arg(args, 1) {
            let (capture, once) = parse_listener_options(vm, &arg(args, 2));
            h.events.add_target_listener(target, &ty, cb, capture, once);
        }
        Ok(Value::Undefined)
    });
    let h = handle.clone();
    vm.define_host_fn(obj, "removeEventListener", 2, move |vm, _this, args, _| {
        let ty = arg_str(vm, args, 0)?;
        if let Value::Object(cb) = arg(args, 1) {
            let (capture, _) = parse_listener_options(vm, &arg(args, 2));
            h.events.remove_target_listener(target, &ty, cb, capture);
        }
        Ok(Value::Undefined)
    });
}

/// Defines a function on `obj` that receives the handle.
fn method<F>(vm: &mut Vm, obj: ObjRef, handle: &DomHandle, name: &str, len: u32, f: F)
where
    F: Fn(&mut Vm, &DomHandle, &[Value]) -> Result<Value, Value> + 'static,
{
    let h = handle.clone();
    vm.define_host_fn(obj, name, len, move |vm, _this, args, _| f(vm, &h, args));
}

/// Defines an accessor on `obj` whose getter (and optional setter) receive the handle.
fn accessor<G>(vm: &mut Vm, obj: ObjRef, handle: &DomHandle, name: &str, get: G, set: Option<Box<dyn Fn(&mut Vm, &DomHandle, &[Value]) -> Result<Value, Value>>>)
where
    G: Fn(&mut Vm, &DomHandle) -> Result<Value, Value> + 'static,
{
    let h = handle.clone();
    let g = host_fn(vm, name, 0, move |vm, _this, _args, _| get(vm, &h));
    let s = set.map(|f| {
        let h = handle.clone();
        host_fn(vm, name, 1, move |vm, _this, args, _| f(vm, &h, args))
    });
    vm.define_host_accessor(obj, name, Some(g), s);
}

fn first_element(handle: &DomHandle, pred: impl Fn(&nirvana_dom::DomTree, NodeId) -> bool) -> Option<NodeId> {
    let dom = handle.dom.borrow();
    dom.nodes().find(|&n| pred(&dom, n))
}

fn all_elements(handle: &DomHandle, pred: impl Fn(&nirvana_dom::DomTree, NodeId) -> bool) -> Vec<NodeId> {
    let dom = handle.dom.borrow();
    dom.nodes().filter(|&n| pred(&dom, n)).collect()
}

fn is_tag(dom: &nirvana_dom::DomTree, n: NodeId, tag: &str) -> bool {
    dom.node_type(n) == Some(NodeType::Element) && dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case(tag))
}

pub fn init_dom(vm: &mut Vm, handle: DomHandle) -> Result<(), String> {
    let global = vm.global;
    global_set(vm, "window", Value::Object(global));
    global_set(vm, "self", Value::Object(global));
    vm.eval(PROXY_HELPERS)?;

    // window.addEventListener / removeEventListener / scrollTo
    listener_fns(vm, global, &handle, EventTargetId::Window);
    let h = handle.clone();
    let scroll = host_fn(vm, "scrollTo", 2, move |vm, _this, args, _| {
        let a0 = arg(args, 0);
        let (x, y) = if a0.as_object().is_some() {
            let left = get(vm, &a0, "left");
            let top = get(vm, &a0, "top");
            let num = |v: Value| if let Value::Number(n) = v { n } else { 0.0 };
            (num(left) as f32, num(top) as f32)
        } else {
            (arg_num(vm, args, 0, 0.0) as f32, arg_num(vm, args, 1, 0.0) as f32)
        };
        if x.is_finite() && y.is_finite() {
            *h.pending_scroll.borrow_mut() = Some(ScrollIntent::Coords(x.max(0.0), y.max(0.0)));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "scrollTo", Value::Object(scroll));
    global_set(vm, "scroll", Value::Object(scroll));

    let location = build_location_object(vm, &handle);
    global_set(vm, "location", Value::Object(location));

    let doc = vm.new_object();
    let Value::Object(d) = doc else { return Err("no document object".into()) };
    vm.define_hidden(d, "nodeType", Value::Number(9.0));
    vm.define_hidden(d, "nodeName", js_str("#document"));
    vm.define(d, "location".into(), Value::Object(location));
    vm.define_hidden(d, "defaultView", Value::Object(global));

    method(vm, d, &handle, "getElementById", 1, |vm, h, args| {
        let id = arg_str(vm, args, 0)?;
        let found = first_element(h, |dom, n| {
            dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(id.as_str())
        });
        wrap(vm, h, found)
    });
    method(vm, d, &handle, "querySelector", 1, |vm, h, args| {
        let sel = arg_str(vm, args, 0)?;
        let found = first_element(h, |dom, n| selector_matches_node(dom, n, &sel));
        wrap(vm, h, found)
    });
    method(vm, d, &handle, "querySelectorAll", 1, |vm, h, args| {
        let sel = arg_str(vm, args, 0)?;
        let ids = all_elements(h, |dom, n| selector_matches_node(dom, n, &sel));
        wrap_all(vm, h, ids)
    });
    method(vm, d, &handle, "getElementsByTagName", 1, |vm, h, args| {
        let tag = arg_str(vm, args, 0)?;
        let ids = all_elements(h, |dom, n| {
            dom.node_type(n) == Some(NodeType::Element)
                && (tag == "*" || dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case(&tag)))
        });
        wrap_all(vm, h, ids)
    });
    method(vm, d, &handle, "getElementsByClassName", 1, |vm, h, args| {
        let cls = arg_str(vm, args, 0)?;
        let wanted: Vec<&str> = cls.split_whitespace().collect();
        let ids = all_elements(h, |dom, n| {
            dom.node_type(n) == Some(NodeType::Element)
                && !wanted.is_empty()
                && dom
                    .get_attribute(n, "class")
                    .is_some_and(|c| wanted.iter().all(|w| c.split_whitespace().any(|x| x == *w)))
        });
        wrap_all(vm, h, ids)
    });
    method(vm, d, &handle, "createElement", 1, |vm, h, args| {
        let tag = arg_str(vm, args, 0)?;
        let n = h.dom.borrow_mut().create_element(&tag);
        wrap(vm, h, Some(n))
    });
    method(vm, d, &handle, "createElementNS", 2, |vm, h, args| {
        let ns_uri = arg_str(vm, args, 0)?;
        let tag = arg_str(vm, args, 1)?;
        // Qualified names may carry a prefix (`svg:rect`); the local name is stored.
        let local = tag.rsplit(':').next().unwrap_or(&tag).to_string();
        let namespace = match ns_uri.as_str() {
            "http://www.w3.org/2000/svg" => nirvana_dom::Namespace::Svg,
            "http://www.w3.org/1998/Math/MathML" => nirvana_dom::Namespace::MathMl,
            _ => nirvana_dom::Namespace::Html,
        };
        let n = h.dom.borrow_mut().create_element_ns(&local, namespace);
        wrap(vm, h, Some(n))
    });
    method(vm, d, &handle, "createTextNode", 1, |vm, h, args| {
        let text = arg_str(vm, args, 0)?;
        let n = h.dom.borrow_mut().create_text(&text);
        wrap(vm, h, Some(n))
    });
    method(vm, d, &handle, "createComment", 1, |vm, h, args| {
        let text = arg_str(vm, args, 0)?;
        let n = h.dom.borrow_mut().create_comment(&text);
        wrap(vm, h, Some(n))
    });
    method(vm, d, &handle, "createDocumentFragment", 0, |vm, h, _args| {
        let n = h.dom.borrow_mut().create_element("__fragment__");
        wrap(vm, h, Some(n))
    });
    listener_fns(vm, d, &handle, EventTargetId::Document);

    accessor(
        vm,
        d,
        &handle,
        "title",
        |_vm, h| {
            let dom = h.dom.borrow();
            let title = dom.nodes().find(|&n| is_tag(&dom, n, "title"));
            Ok(js_str(&title.map(|n| collect_text_content(&dom, n)).unwrap_or_default()))
        },
        Some(Box::new(|vm, h, args| {
            let text = arg_str(vm, args, 0)?;
            let title = first_element(h, |dom, n| is_tag(dom, n, "title"));
            if let Some(n) = title {
                set_text_content(&mut h.dom.borrow_mut(), n, &text);
                *h.mutated.borrow_mut() = true;
            }
            Ok(Value::Undefined)
        })),
    );
    for (prop, tag) in [("body", "body"), ("documentElement", "html"), ("head", "head")] {
        accessor(vm, d, &handle, prop, move |vm, h| {
            let found = first_element(h, |dom, n| is_tag(dom, n, tag));
            wrap(vm, h, found)
        }, None);
    }
    accessor(vm, d, &handle, "readyState", |_vm, h| Ok(js_str(&h.ready_state.borrow())), None);
    accessor(
        vm,
        d,
        &handle,
        "cookie",
        |_vm, h| {
            let url_str = h.current_url.borrow().clone();
            let jar = h.cookie_jar.borrow();
            let cookies = jar.get_cookies_for_url_str(&url_str, false);
            let s = cookies
                .iter()
                .filter(|c| !c.http_only)
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; ");
            Ok(js_str(&s))
        },
        Some(Box::new(|vm, h, args| {
            let header = arg_str(vm, args, 0)?;
            let url_str = h.current_url.borrow().clone();
            if let Ok(url) = nirvana_url::Url::parse(&url_str) {
                let domain = url.host().unwrap_or("");
                let path = url.path();
                if let Some(mut cookie) = nirvana_net::cookie::parse_set_cookie(&header, domain, path) {
                    cookie.http_only = false;
                    h.cookie_jar.borrow_mut().store_with_context(cookie, &url, false);
                }
            }
            Ok(Value::Undefined)
        })),
    );

    let h = handle.clone();
    let computed = host_fn(vm, "__nirvanaComputedStyleProp", 2, move |vm, _this, args, _| {
        let Some(nid) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let prop_raw = match args.get(1) {
            Some(v) => to_str(vm, v).unwrap_or_default(),
            None => String::new(),
        };
        if prop_raw.is_empty() {
            return Ok(Value::Undefined);
        }
        // Convert JS camelCase (`backgroundColor`) to CSS kebab-case (`background-color`).
        let prop = if prop_raw.starts_with("--") {
            prop_raw
        } else {
            let mut out = String::with_capacity(prop_raw.len() + 4);
            for ch in prop_raw.chars() {
                if ch.is_ascii_uppercase() {
                    out.push('-');
                    out.push(ch.to_ascii_lowercase());
                } else {
                    out.push(ch);
                }
            }
            out
        };
        if let Some(ref lookup) = *h.computed_style_lookup.borrow()
            && let Some(val) = lookup(nid, &prop)
        {
            return Ok(js_str(&val));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaComputedStyleProp", Value::Object(computed));
    global_set(vm, "document", doc);
    // The document object is reachable from the global, but keep it pinned: the host
    // dispatches events to it even if a page deletes `window.document`.
    vm.add_host_root(d);
    crate::dom::extras::install_dom_extras(vm, handle);
    Ok(())
}

fn build_location_object(vm: &mut Vm, handle: &DomHandle) -> ObjRef {
    let loc = vm.new_object();
    let Value::Object(l) = loc else { unreachable!("new_object returns an object") };
    let url_of = |h: &DomHandle| h.current_url.borrow().clone();
    let navigate: fn(&mut Vm, &DomHandle, &[Value]) -> Result<Value, Value> = |vm, h, args| {
        let target = arg_str(vm, args, 0)?;
        if !target.trim().is_empty() {
            *h.pending_navigation.borrow_mut() = Some(target);
        }
        Ok(Value::Undefined)
    };
    accessor(vm, l, handle, "href", move |_vm, h| Ok(js_str(&url_of(h))), Some(Box::new(navigate)));
    accessor(vm, l, handle, "pathname", move |_vm, h| {
        let path = nirvana_url::Url::parse(&url_of(h)).map(|p| p.path().to_string()).unwrap_or_else(|_| "/".into());
        Ok(js_str(&path))
    }, None);
    for prop in ["host", "hostname"] {
        accessor(vm, l, handle, prop, move |_vm, h| {
            let host = nirvana_url::Url::parse(&url_of(h)).ok().and_then(|p| p.host().map(str::to_string)).unwrap_or_default();
            Ok(js_str(&host))
        }, None);
    }
    accessor(vm, l, handle, "hash", move |_vm, h| {
        let u = url_of(h);
        Ok(js_str(&u.split_once('#').map(|(_, f)| format!("#{f}")).unwrap_or_default()))
    }, None);
    accessor(vm, l, handle, "search", move |_vm, h| {
        let u = url_of(h);
        let before_hash = u.split('#').next().unwrap_or(&u);
        Ok(js_str(&before_hash.split_once('?').map(|(_, q)| format!("?{q}")).unwrap_or_default()))
    }, None);
    accessor(vm, l, handle, "origin", move |_vm, h| {
        let origin = nirvana_url::Url::parse(&url_of(h))
            .map(|p| nirvana_net::security::Origin::from_url(&p).storage_key())
            .unwrap_or_else(|_| "null".into());
        Ok(js_str(&origin))
    }, None);
    accessor(vm, l, handle, "protocol", move |_vm, h| {
        let u = url_of(h);
        Ok(js_str(&u.split_once(':').map(|(s, _)| format!("{s}:")).unwrap_or_else(|| "https:".into())))
    }, None);
    method(vm, l, handle, "assign", 1, navigate);
    method(vm, l, handle, "replace", 1, navigate);
    method(vm, l, handle, "reload", 0, |_vm, h, _args| {
        let cur = h.current_url.borrow().clone();
        *h.pending_navigation.borrow_mut() = Some(cur);
        Ok(Value::Undefined)
    });
    method(vm, l, handle, "toString", 0, move |_vm, h, _args| Ok(js_str(&url_of(h))));
    vm.add_host_root(l);
    l
}
