//! `document`, `window` event target, and `location` JS bindings.

use boa_engine::{
    js_string,
    native_function::NativeFunction,
    object::builtins::JsArray,
    object::ObjectInitializer,
    property::Attribute,
    Context, JsArgs, JsResult, JsValue, Source,
};
use nirvana_dom::{NodeId, NodeType};

use crate::dom::element::create_element_object;
use crate::dom::helpers::{collect_text_content, set_text_content};
use crate::dom::selector::selector_matches_node;
use crate::dom::{parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;

pub fn init_dom(context: &mut Context, handle: DomHandle) -> JsResult<()> {
    let global = context.global_object();
    global.set(js_string!("window"), global.clone(), false, context)?;
    global.set(js_string!("self"), global.clone(), false, context)?;

    // Install __createStyleProxy & __createDatasetProxy helpers
    let proxy_script = r#"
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
    let _ = context.eval(Source::from_bytes(proxy_script.as_bytes()));

    // Wire window.addEventListener / removeEventListener / scrollTo
    let win_add = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, once) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle.events.add_target_listener(
                    EventTargetId::Window,
                    &ev_type,
                    cb.clone(),
                    capture,
                    once,
                );
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let win_rem = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, _) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle
                    .events
                    .remove_target_listener(EventTargetId::Window, &ev_type, &cb, capture);
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let win_scroll = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let a0 = args.get_or_undefined(0);
            let (x, y) = if let Some(obj) = a0.as_object() {
                let left = obj
                    .get(js_string!("left"), ctx)
                    .ok()
                    .and_then(|v| v.as_number())
                    .unwrap_or(0.0) as f32;
                let top = obj
                    .get(js_string!("top"), ctx)
                    .ok()
                    .and_then(|v| v.as_number())
                    .unwrap_or(0.0) as f32;
                (left, top)
            } else {
                let x = a0.to_number(ctx).unwrap_or(0.0) as f32;
                let y = args.get_or_undefined(1).to_number(ctx).unwrap_or(0.0) as f32;
                (x, y)
            };
            if x.is_finite() && y.is_finite() {
                *handle.pending_scroll.borrow_mut() = Some(ScrollIntent::Coords(x.max(0.0), y.max(0.0)));
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let win_add_fn = win_add.to_js_function(context.realm());
    let win_rem_fn = win_rem.to_js_function(context.realm());
    let win_scroll_fn = win_scroll.to_js_function(context.realm());
    global.set(js_string!("addEventListener"), win_add_fn, false, context)?;
    global.set(js_string!("removeEventListener"), win_rem_fn, false, context)?;
    global.set(js_string!("scrollTo"), win_scroll_fn.clone(), false, context)?;
    global.set(js_string!("scroll"), win_scroll_fn, false, context)?;

    // Build `location` object shared by `window.location` and `document.location`
    let location_obj = build_location_object(context, handle.clone())?;
    global.set(js_string!("location"), location_obj.clone(), false, context)?;

    // Document lookup & creation methods
    let get_element_by_id = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let id_str = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let found = {
                let dom = handle.dom.borrow();
                dom.nodes().find(|&nid| {
                    dom.node_type(nid) == Some(NodeType::Element)
                        && dom.get_attribute(nid, "id") == Some(&id_str)
                })
            };
            match found {
                Some(nid) => Ok(create_element_object(ctx, handle.clone(), nid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );

    let query_selector = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let found = {
                let dom = handle.dom.borrow();
                dom.nodes().find(|&nid| selector_matches_node(&dom, nid, &sel))
            };
            match found {
                Some(nid) => Ok(create_element_object(ctx, handle.clone(), nid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );

    let query_selector_all = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let ids: Vec<NodeId> = {
                let dom = handle.dom.borrow();
                dom.nodes()
                    .filter(|&nid| selector_matches_node(&dom, nid, &sel))
                    .collect()
            };
            let arr = JsArray::new(ctx)?;
            for nid in ids {
                let el = create_element_object(ctx, handle.clone(), nid)?;
                arr.push(el, ctx)?;
            }
            Ok(arr.into())
        },
        handle.clone(),
    );

    let get_elements_by_tag = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let tag = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let ids: Vec<NodeId> = {
                let dom = handle.dom.borrow();
                dom.nodes()
                    .filter(|&nid| {
                        dom.node_type(nid) == Some(NodeType::Element)
                            && (tag == "*"
                                || dom
                                    .tag_name(nid)
                                    .is_some_and(|t| t.eq_ignore_ascii_case(&tag)))
                    })
                    .collect()
            };
            let arr = JsArray::new(ctx)?;
            for nid in ids {
                let el = create_element_object(ctx, handle.clone(), nid)?;
                arr.push(el, ctx)?;
            }
            Ok(arr.into())
        },
        handle.clone(),
    );

    let get_elements_by_class = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let cls = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let ids: Vec<NodeId> = {
                let dom = handle.dom.borrow();
                dom.nodes()
                    .filter(|&nid| {
                        dom.node_type(nid) == Some(NodeType::Element)
                            && dom
                                .get_attribute(nid, "class")
                                .is_some_and(|c| c.split_whitespace().any(|w| w == cls))
                    })
                    .collect()
            };
            let arr = JsArray::new(ctx)?;
            for nid in ids {
                let el = create_element_object(ctx, handle.clone(), nid)?;
                arr.push(el, ctx)?;
            }
            Ok(arr.into())
        },
        handle.clone(),
    );

    let create_element = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let tag = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let nid = handle.dom.borrow_mut().create_element(&tag);
            Ok(create_element_object(ctx, handle.clone(), nid)?.into())
        },
        handle.clone(),
    );

    let create_element_ns = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let ns_uri = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let tag = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            // Qualified names may carry a prefix (`svg:rect`); the local name is stored.
            let local = tag.rsplit(':').next().unwrap_or(&tag).to_string();
            let namespace = match ns_uri.as_str() {
                "http://www.w3.org/2000/svg" => nirvana_dom::Namespace::Svg,
                "http://www.w3.org/1998/Math/MathML" => nirvana_dom::Namespace::MathMl,
                _ => nirvana_dom::Namespace::Html,
            };
            let nid = handle.dom.borrow_mut().create_element_ns(&local, namespace);
            Ok(create_element_object(ctx, handle.clone(), nid)?.into())
        },
        handle.clone(),
    );

    let create_text_node = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let nid = handle.dom.borrow_mut().create_text(&text);
            Ok(create_element_object(ctx, handle.clone(), nid)?.into())
        },
        handle.clone(),
    );

    let create_comment = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let nid = handle.dom.borrow_mut().create_comment(&text);
            Ok(create_element_object(ctx, handle.clone(), nid)?.into())
        },
        handle.clone(),
    );

    let create_fragment = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, ctx| {
            let nid = handle.dom.borrow_mut().create_element("__fragment__");
            Ok(create_element_object(ctx, handle.clone(), nid)?.into())
        },
        handle.clone(),
    );

    let doc_add_ev = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, once) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle.events.add_target_listener(
                    EventTargetId::Document,
                    &ev_type,
                    cb.clone(),
                    capture,
                    once,
                );
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let doc_rem_ev = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, _) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle
                    .events
                    .remove_target_listener(EventTargetId::Document, &ev_type, &cb, capture);
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let get_title = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let dom = handle.dom.borrow();
            for n in dom.nodes() {
                if dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("title")) {
                    let text = collect_text_content(&dom, n);
                    return Ok(js_string!(text).into());
                }
            }
            Ok(js_string!("").into())
        },
        handle.clone(),
    );
    let set_title = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let title_node = {
                let dom = handle.dom.borrow();
                dom.nodes()
                    .find(|&n| dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("title")))
            };
            if let Some(n) = title_node {
                let mut dom = handle.dom.borrow_mut();
                set_text_content(&mut dom, n, &text);
                *handle.mutated.borrow_mut() = true;
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let get_body = make_tag_getter(handle.clone(), "body");
    let get_doc_el = make_tag_getter(handle.clone(), "html");
    let get_head_el = make_tag_getter(handle.clone(), "head");

    let get_ready = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let state = handle.ready_state.borrow().clone();
            Ok(js_string!(state).into())
        },
        handle.clone(),
    );

    let get_cookie = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let url_str = handle.current_url.borrow().clone();
            let jar = handle.cookie_jar.borrow();
            let cookies = jar.get_cookies_for_url_str(&url_str, false);
            let cookie_str = cookies
                .iter()
                .filter(|c| !c.http_only)
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; ");
            Ok(JsValue::from(js_string!(cookie_str.as_str())))
        },
        handle.clone(),
    );
    let set_cookie = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let cookie_header = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let url_str = handle.current_url.borrow().clone();
            if let Ok(parsed_url) = nirvana_url::Url::parse(&url_str) {
                let default_domain = parsed_url.host().unwrap_or("");
                let default_path = parsed_url.path();
                if let Some(mut cookie) = nirvana_net::cookie::parse_set_cookie(
                    &cookie_header,
                    default_domain,
                    default_path,
                ) {
                    cookie.http_only = false;
                    handle
                        .cookie_jar
                        .borrow_mut()
                        .store_with_context(cookie, &parsed_url, false);
                }
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let realm = context.realm().clone();
    let get_title_fn = get_title.to_js_function(&realm);
    let set_title_fn = set_title.to_js_function(&realm);
    let get_body_fn = get_body.to_js_function(&realm);
    let get_doc_el_fn = get_doc_el.to_js_function(&realm);
    let get_head_el_fn = get_head_el.to_js_function(&realm);
    let get_cookie_fn = get_cookie.to_js_function(&realm);
    let set_cookie_fn = set_cookie.to_js_function(&realm);
    let get_ready_fn = get_ready.to_js_function(&realm);

    let document = ObjectInitializer::new(context)
        .property(js_string!("nodeType"), 9, Attribute::READONLY)
        .property(js_string!("nodeName"), js_string!("#document"), Attribute::READONLY)
        .property(js_string!("location"), location_obj, Attribute::all())
        .property(js_string!("defaultView"), global.clone(), Attribute::READONLY)
        .function(get_element_by_id, js_string!("getElementById"), 1)
        .function(query_selector, js_string!("querySelector"), 1)
        .function(query_selector_all, js_string!("querySelectorAll"), 1)
        .function(get_elements_by_tag, js_string!("getElementsByTagName"), 1)
        .function(get_elements_by_class, js_string!("getElementsByClassName"), 1)
        .function(create_element, js_string!("createElement"), 1)
        .function(create_element_ns, js_string!("createElementNS"), 2)
        .function(create_text_node, js_string!("createTextNode"), 1)
        .function(create_comment, js_string!("createComment"), 1)
        .function(create_fragment, js_string!("createDocumentFragment"), 0)
        .function(doc_add_ev, js_string!("addEventListener"), 2)
        .function(doc_rem_ev, js_string!("removeEventListener"), 2)
        .accessor(js_string!("title"), Some(get_title_fn), Some(set_title_fn), Attribute::all())
        .accessor(js_string!("body"), Some(get_body_fn), None, Attribute::READONLY)
        .accessor(js_string!("documentElement"), Some(get_doc_el_fn), None, Attribute::READONLY)
        .accessor(js_string!("head"), Some(get_head_el_fn), None, Attribute::READONLY)
        .accessor(js_string!("readyState"), Some(get_ready_fn), None, Attribute::READONLY)
        .accessor(js_string!("cookie"), Some(get_cookie_fn), Some(set_cookie_fn), Attribute::all())
        .build();

    let computed_prop_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let Some(el_val) = args.first() else {
                return Ok(JsValue::undefined());
            };
            let Some(nid) = crate::dom::get_node_id_from_this(el_val, ctx) else {
                return Ok(JsValue::undefined());
            };
            let prop_raw = args
                .get(1)
                .and_then(|v| v.to_string(ctx).ok())
                .map(|s| s.to_std_string_escaped())
                .unwrap_or_default();
            if prop_raw.is_empty() {
                return Ok(JsValue::undefined());
            }
            // Convert JS camelCase (`backgroundColor`) to CSS kebab-case (`background-color`).
            let prop_kebab = if prop_raw.starts_with("--") {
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
            if let Some(ref lookup) = *handle.computed_style_lookup.borrow()
                && let Some(val) = lookup(nid, &prop_kebab)
            {
                return Ok(js_string!(val).into());
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let computed_prop_js = computed_prop_fn.to_js_function(&realm);
    global.set(js_string!("__nirvanaComputedStyleProp"), computed_prop_js, false, context)?;
    global.set(js_string!("document"), document, false, context)?;
    crate::dom::extras::install_dom_extras(context, handle.clone());
    Ok(())
}

fn make_tag_getter(handle: DomHandle, tag: &'static str) -> NativeFunction {
    NativeFunction::from_copy_closure_with_captures(
        move |_this, _args, handle, ctx| {
            let found = {
                let dom = handle.dom.borrow();
                dom.nodes().find(|&nid| {
                    dom.node_type(nid) == Some(NodeType::Element)
                        && dom.tag_name(nid).is_some_and(|t| t.eq_ignore_ascii_case(tag))
                })
            };
            match found {
                Some(nid) => Ok(create_element_object(ctx, handle.clone(), nid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle,
    )
}

fn build_location_object(context: &mut Context, handle: DomHandle) -> JsResult<boa_engine::JsObject> {
    let get_href = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            Ok(js_string!(u).into())
        },
        handle.clone(),
    );
    let set_href = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let target = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if !target.trim().is_empty() {
                *handle.pending_navigation.borrow_mut() = Some(target);
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let assign_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let target = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if !target.trim().is_empty() {
                *handle.pending_navigation.borrow_mut() = Some(target);
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let get_pathname = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let path = nirvana_url::Url::parse(&u)
                .map(|p| p.path().to_string())
                .unwrap_or_else(|_| "/".to_string());
            Ok(js_string!(path).into())
        },
        handle.clone(),
    );
    let get_host = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let host = nirvana_url::Url::parse(&u)
                .ok()
                .and_then(|p| p.host().map(|h| h.to_string()))
                .unwrap_or_default();
            Ok(js_string!(host).into())
        },
        handle.clone(),
    );
    let get_hash = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let hash = u
                .split_once('#')
                .map(|(_, f)| format!("#{f}"))
                .unwrap_or_default();
            Ok(js_string!(hash).into())
        },
        handle.clone(),
    );
    let get_search = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let before_hash = u.split('#').next().unwrap_or(&u);
            let search = before_hash
                .split_once('?')
                .map(|(_, q)| format!("?{q}"))
                .unwrap_or_default();
            Ok(js_string!(search).into())
        },
        handle.clone(),
    );
    let get_origin = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let origin = nirvana_url::Url::parse(&u)
                .map(|p| nirvana_net::security::Origin::from_url(&p).storage_key())
                .unwrap_or_else(|_| "null".to_string());
            Ok(js_string!(origin).into())
        },
        handle.clone(),
    );
    let get_protocol = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let u = handle.current_url.borrow().clone();
            let proto = u
                .split_once(':')
                .map(|(s, _)| format!("{s}:"))
                .unwrap_or_else(|| "https:".to_string());
            Ok(js_string!(proto).into())
        },
        handle.clone(),
    );
    let reload_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, handle, _ctx| {
            let cur = handle.current_url.borrow().clone();
            *handle.pending_navigation.borrow_mut() = Some(cur);
            Ok(JsValue::undefined())
        },
        handle,
    );

    let realm = context.realm().clone();
    let loc = ObjectInitializer::new(context)
        .accessor(
            js_string!("href"),
            Some(get_href.to_js_function(&realm)),
            Some(set_href.to_js_function(&realm)),
            Attribute::all(),
        )
        .accessor(js_string!("pathname"), Some(get_pathname.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("host"), Some(get_host.clone().to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("hostname"), Some(get_host.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("hash"), Some(get_hash.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("search"), Some(get_search.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("origin"), Some(get_origin.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("protocol"), Some(get_protocol.to_js_function(&realm)), None, Attribute::READONLY)
        .function(assign_fn.clone(), js_string!("assign"), 1)
        .function(assign_fn, js_string!("replace"), 1)
        .function(reload_fn, js_string!("reload"), 0)
        .build();
    Ok(loc)
}
