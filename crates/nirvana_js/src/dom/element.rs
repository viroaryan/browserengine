//! Identity-cached DOM `Node` / `Element` JS wrapper bindings.

use boa_engine::{
    js_string,
    native_function::NativeFunction,
    object::builtins::JsArray,
    object::ObjectInitializer,
    property::Attribute,
    Context, JsArgs, JsObject, JsResult, JsValue,
};
use nirvana_dom::{NodeId, NodeType};

use crate::dom::helpers::{
    clone_node_subtree, collect_text_content, get_style_property, serialize_inner_html,
    serialize_outer_html, set_inner_html, set_style_property, set_text_content,
};
use crate::dom::selector::{collect_descendants, selector_matches_node};
use crate::dom::{get_node_id_from_this, parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;

/// Returns the canonical JS wrapper object for `node_id` in this realm.
/// Repeated calls for the same `node_id` return the exact same `JsObject` (`===`),
/// preserving JS framework expandos such as React `__reactFiber$...` and `__reactProps$...`.
pub fn create_element_object(
    context: &mut Context,
    handle: DomHandle,
    node_id: NodeId,
) -> JsResult<JsObject> {
    if let Some(existing) = handle.node_wrappers.borrow().get(&node_id).cloned() {
        return Ok(existing);
    }

    let raw_id = node_id.raw() as f64;
    let node_type_num: i32 = {
        let dom = handle.dom.borrow();
        if dom.tag_name(node_id) == Some("__fragment__") {
            11
        } else {
            match dom.node_type(node_id) {
                Some(NodeType::Element) => 1,
                Some(NodeType::Text) => 3,
                Some(NodeType::Comment) => 8,
                Some(NodeType::Document) => 9,
                None => 1,
            }
        }
    };

    let get_attr_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let dom = handle.dom.borrow();
            match dom.get_attribute(eid, &name) {
                Some(val) => Ok(js_string!(val).into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );

    let set_attr_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let val = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let _ = handle.dom.borrow_mut().set_attribute(eid, &name, &val);
            *handle.mutated.borrow_mut() = true;
            emit_dom_mutation(ctx, "attributes", this, Some(&name), None, None);
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let rem_attr_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let _ = handle.dom.borrow_mut().remove_attribute(eid, &name);
            *handle.mutated.borrow_mut() = true;
            emit_dom_mutation(ctx, "attributes", this, Some(&name), None, None);
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let has_attr_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::from(false));
            };
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            Ok(JsValue::from(handle.dom.borrow().get_attribute(eid, &name).is_some()))
        },
        handle.clone(),
    );

    let get_tc_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let text = collect_text_content(&handle.dom.borrow(), eid);
            Ok(js_string!(text).into())
        },
        handle.clone(),
    );
    let set_tc_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let arg0 = args.get_or_undefined(0);
            let text = if arg0.is_null_or_undefined() {
                String::new()
            } else {
                arg0.to_string(ctx)?.to_std_string_escaped()
            };
            set_text_content(&mut handle.dom.borrow_mut(), eid, &text);
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let get_ih_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let html = serialize_inner_html(&handle.dom.borrow(), eid);
            Ok(js_string!(html).into())
        },
        handle.clone(),
    );
    let set_ih_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let arg0 = args.get_or_undefined(0);
            let html = if arg0.is_null_or_undefined() {
                String::new()
            } else {
                arg0.to_string(ctx)?.to_std_string_escaped()
            };
            set_inner_html(&mut handle.dom.borrow_mut(), eid, &html);
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let get_oh_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let html = serialize_outer_html(&handle.dom.borrow(), eid);
            Ok(js_string!(html).into())
        },
        handle.clone(),
    );

    let (get_val_fn, set_val_fn) = make_attr_accessor(handle.clone(), "value");
    let (get_id_fn, set_id_fn) = make_attr_accessor(handle.clone(), "id");
    let (get_cls_fn, set_cls_fn) = make_attr_accessor(handle.clone(), "class");
    let (get_href_fn, set_href_fn) = make_attr_accessor(handle.clone(), "href");
    let (get_src_fn, set_src_fn) = make_attr_accessor(handle.clone(), "src");
    let (get_type_fn, set_type_fn) = make_attr_accessor(handle.clone(), "type");
    let (get_name_fn, set_name_fn) = make_attr_accessor(handle.clone(), "name");

    let get_checked_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::from(false));
            };
            Ok(JsValue::from(handle.dom.borrow().get_attribute(eid, "checked").is_some()))
        },
        handle.clone(),
    );
    let set_checked_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let on = args.get_or_undefined(0).to_boolean();
            let mut dom = handle.dom.borrow_mut();
            if on {
                let _ = dom.set_attribute(eid, "checked", "");
            } else {
                let _ = dom.remove_attribute(eid, "checked");
            }
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let get_tag_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let dom = handle.dom.borrow();
            let tag = match dom.node_type(eid) {
                Some(NodeType::Element) if dom.tag_name(eid) == Some("__fragment__") => {
                    "#document-fragment".to_string()
                }
                Some(NodeType::Element) => dom.tag_name(eid).unwrap_or("").to_ascii_uppercase(),
                Some(NodeType::Text) => "#text".to_string(),
                Some(NodeType::Comment) => "#comment".to_string(),
                Some(NodeType::Document) => "#document".to_string(),
                None => String::new(),
            };
            Ok(js_string!(tag).into())
        },
        handle.clone(),
    );

    // Tree traversal getters
    let get_parent_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let parent = handle.dom.borrow().parent(eid);
            match parent {
                Some(pid) if handle.dom.borrow().node_type(pid) == Some(NodeType::Document) => {
                    ctx.global_object().get(js_string!("document"), ctx)
                }
                Some(pid) => Ok(create_element_object(ctx, handle.clone(), pid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    // `parentElement` is the parent only when that parent is an element (never the document).
    let get_parent_element_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let parent = handle.dom.borrow().parent(eid);
            match parent {
                Some(pid) if handle.dom.borrow().node_type(pid) == Some(NodeType::Element) => {
                    Ok(create_element_object(ctx, handle.clone(), pid)?.into())
                }
                _ => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let get_first_child_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let first = handle.dom.borrow().get_node(eid).and_then(|n| n.first_child);
            match first {
                Some(cid) => Ok(create_element_object(ctx, handle.clone(), cid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let get_last_child_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let last = handle.dom.borrow().get_node(eid).and_then(|n| n.last_child);
            match last {
                Some(cid) => Ok(create_element_object(ctx, handle.clone(), cid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let get_next_sib_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let next = handle.dom.borrow().get_node(eid).and_then(|n| n.next_sibling);
            match next {
                Some(sid) => Ok(create_element_object(ctx, handle.clone(), sid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let get_prev_sib_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let prev = handle.dom.borrow().get_node(eid).and_then(|n| n.prev_sibling);
            match prev {
                Some(sid) => Ok(create_element_object(ctx, handle.clone(), sid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let get_child_nodes_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsArray::new(ctx)?.into());
            };
            let kids = handle.dom.borrow().children(eid);
            let arr = JsArray::new(ctx)?;
            for cid in kids {
                let obj = create_element_object(ctx, handle.clone(), cid)?;
                arr.push(obj, ctx)?;
            }
            Ok(arr.into())
        },
        handle.clone(),
    );
    let get_children_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsArray::new(ctx)?.into());
            };
            let kids: Vec<NodeId> = {
                let dom = handle.dom.borrow();
                dom.children(eid)
                    .into_iter()
                    .filter(|&c| dom.node_type(c) == Some(NodeType::Element))
                    .collect()
            };
            let arr = JsArray::new(ctx)?;
            for cid in kids {
                let obj = create_element_object(ctx, handle.clone(), cid)?;
                arr.push(obj, ctx)?;
            }
            Ok(arr.into())
        },
        handle.clone(),
    );

    // Tree mutation methods
    let append_child_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(parent_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let child_val = args.get_or_undefined(0);
            let Some(child_id) = get_node_id_from_this(child_val, ctx) else {
                return Ok(JsValue::null());
            };
            {
                let mut dom = handle.dom.borrow_mut();
                if dom.tag_name(child_id) == Some("__fragment__") {
                    for frag_kid in dom.children(child_id) {
                        let _ = dom.append_child(parent_id, frag_kid);
                    }
                } else {
                    let _ = dom.append_child(parent_id, child_id);
                }
            }
            *handle.mutated.borrow_mut() = true;
            emit_dom_mutation(ctx, "childList", this, None, Some(child_val.clone()), None);
            Ok(child_val.clone())
        },
        handle.clone(),
    );
    let insert_before_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(parent_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let new_val = args.get_or_undefined(0);
            let Some(new_id) = get_node_id_from_this(new_val, ctx) else {
                return Ok(JsValue::null());
            };
            let ref_id = get_node_id_from_this(args.get_or_undefined(1), ctx);
            {
                let mut dom = handle.dom.borrow_mut();
                if dom.tag_name(new_id) == Some("__fragment__") {
                    for frag_kid in dom.children(new_id) {
                        let _ = dom.insert_before(parent_id, frag_kid, ref_id);
                    }
                } else {
                    let _ = dom.insert_before(parent_id, new_id, ref_id);
                }
            }
            *handle.mutated.borrow_mut() = true;
            emit_dom_mutation(ctx, "childList", this, None, Some(new_val.clone()), None);
            Ok(new_val.clone())
        },
        handle.clone(),
    );
    let remove_child_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(parent_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let child_val = args.get_or_undefined(0);
            if let Some(child_id) = get_node_id_from_this(child_val, ctx) {
                let _ = handle.dom.borrow_mut().remove_child(parent_id, child_id);
                *handle.mutated.borrow_mut() = true;
                emit_dom_mutation(ctx, "childList", this, None, None, Some(child_val.clone()));
            }
            Ok(child_val.clone())
        },
        handle.clone(),
    );
    let replace_child_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(parent_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let new_val = args.get_or_undefined(0);
            let old_val = args.get_or_undefined(1);
            if let (Some(new_id), Some(old_id)) = (
                get_node_id_from_this(new_val, ctx),
                get_node_id_from_this(old_val, ctx),
            ) {
                let mut dom = handle.dom.borrow_mut();
                if dom.tag_name(new_id) == Some("__fragment__") {
                    for frag_kid in dom.children(new_id) {
                        let _ = dom.insert_before(parent_id, frag_kid, Some(old_id));
                    }
                } else {
                    let _ = dom.insert_before(parent_id, new_id, Some(old_id));
                }
                let _ = dom.remove_child(parent_id, old_id);
                *handle.mutated.borrow_mut() = true;
            }
            Ok(old_val.clone())
        },
        handle.clone(),
    );
    let clone_node_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let deep = args.get_or_undefined(0).to_boolean();
            let cloned = clone_node_subtree(&mut handle.dom.borrow_mut(), eid, deep);
            match cloned {
                Some(cid) => Ok(create_element_object(ctx, handle.clone(), cid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let contains_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(root_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::from(false));
            };
            let Some(other_id) = get_node_id_from_this(args.get_or_undefined(0), ctx) else {
                return Ok(JsValue::from(false));
            };
            let dom = handle.dom.borrow();
            let mut cur = Some(other_id);
            while let Some(nid) = cur {
                if nid == root_id {
                    return Ok(JsValue::from(true));
                }
                cur = dom.parent(nid);
            }
            Ok(JsValue::from(false))
        },
        handle.clone(),
    );

    // Style proxy
    let style_get_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let prop = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            Ok(js_string!(get_style_property(&handle.dom.borrow(), eid, &prop)).into())
        },
        handle.clone(),
    );
    let style_set_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let prop = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let val = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            set_style_property(&mut handle.dom.borrow_mut(), eid, &prop, &val);
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let add_ev_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, once) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle.events.add_target_listener(
                    EventTargetId::Node(eid),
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
    let rem_ev_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = args.get_or_undefined(1).as_object() {
                let (capture, _) = parse_listener_options(args.get_or_undefined(2), ctx);
                handle
                    .events
                    .remove_target_listener(EventTargetId::Node(eid), &ev_type, &cb, capture);
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );

    let el_qs_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(root_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let found = {
                let dom = handle.dom.borrow();
                collect_descendants(&dom, root_id)
                    .into_iter()
                    .find(|&nid| selector_matches_node(&dom, nid, &sel))
            };
            match found {
                Some(nid) => Ok(create_element_object(ctx, handle.clone(), nid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let el_qsa_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(root_id) = get_node_id_from_this(this, ctx) else {
                return Ok(JsArray::new(ctx)?.into());
            };
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let ids: Vec<NodeId> = {
                let dom = handle.dom.borrow();
                collect_descendants(&dom, root_id)
                    .into_iter()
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
    let el_matches_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::from(false));
            };
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            Ok(JsValue::from(selector_matches_node(&handle.dom.borrow(), eid, &sel)))
        },
        handle.clone(),
    );
    let el_closest_fn = NativeFunction::from_copy_closure_with_captures(
        |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::null());
            };
            let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let found = {
                let dom = handle.dom.borrow();
                let mut cur = Some(eid);
                let mut hit = None;
                while let Some(nid) = cur {
                    if selector_matches_node(&dom, nid, &sel) {
                        hit = Some(nid);
                        break;
                    }
                    cur = dom.parent(nid);
                }
                hit
            };
            match found {
                Some(nid) => Ok(create_element_object(ctx, handle.clone(), nid)?.into()),
                None => Ok(JsValue::null()),
            }
        },
        handle.clone(),
    );
    let el_remove_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            if let Some(eid) = get_node_id_from_this(this, ctx) {
                let _ = handle.dom.borrow_mut().detach_node(eid);
                *handle.mutated.borrow_mut() = true;
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let scroll_into_view_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            if let Some(eid) = get_node_id_from_this(this, ctx) {
                *handle.pending_scroll.borrow_mut() = Some(ScrollIntent::Element(eid));
            }
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let rect_fn = NativeFunction::from_copy_closure_with_captures(
        |this, _args, handle, ctx| {
            let (x, y, w, h) = if let Some(eid) = get_node_id_from_this(this, ctx)
                && let Some(&[rx, ry, rw, rh, is_fixed]) = handle.layout_rects.borrow().get(&eid)
            {
                let (sx, sy) = *handle.scroll_offset.borrow();
                if is_fixed != 0.0 {
                    (rx as f64, ry as f64, rw as f64, rh as f64)
                } else {
                    ((rx - sx) as f64, (ry - sy) as f64, rw as f64, rh as f64)
                }
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            let r = ObjectInitializer::new(ctx)
                .property(js_string!("x"), x, Attribute::all())
                .property(js_string!("y"), y, Attribute::all())
                .property(js_string!("top"), y, Attribute::all())
                .property(js_string!("left"), x, Attribute::all())
                .property(js_string!("width"), w, Attribute::all())
                .property(js_string!("height"), h, Attribute::all())
                .property(js_string!("right"), x + w, Attribute::all())
                .property(js_string!("bottom"), y + h, Attribute::all())
                .build();
            Ok(r.into())
        },
        handle.clone(),
    );
    let noop_fn = NativeFunction::from_fn_ptr(|_this, _args, _ctx| Ok(JsValue::undefined()));

    let realm = context.realm().clone();
    let node_attr = Attribute::READONLY | Attribute::NON_ENUMERABLE;
    let raw_style_obj = ObjectInitializer::new(context)
        .property(js_string!("__nodeId"), raw_id, node_attr)
        .function(style_get_fn.clone(), js_string!("getProperty"), 1)
        .function(style_get_fn, js_string!("getPropertyValue"), 1)
        .function(style_set_fn.clone(), js_string!("setProperty"), 2)
        .function(style_set_fn, js_string!("removeProperty"), 1)
        .build();

    let global = context.global_object();
    let style_val = global
        .get(js_string!("__createStyleProxy"), context)
        .ok()
        .and_then(|f| f.as_callable().map(|c| c.call(&JsValue::undefined(), &[raw_style_obj.into()], context)))
        .and_then(Result::ok)
        .unwrap_or(JsValue::undefined());

    let class_list_obj = build_class_list_object(context, handle.clone(), node_id)?;
    let owner_doc = global.get(js_string!("document"), context).unwrap_or(JsValue::null());

    let element = ObjectInitializer::new(context)
        .property(js_string!("__nodeId"), raw_id, node_attr)
        .property(js_string!("nodeType"), node_type_num, Attribute::READONLY)
        .property(js_string!("ownerDocument"), owner_doc, Attribute::READONLY)
        .property(js_string!("style"), style_val, Attribute::all())
        .property(js_string!("classList"), class_list_obj, Attribute::READONLY)
        .function(get_attr_fn, js_string!("getAttribute"), 1)
        .function(set_attr_fn, js_string!("setAttribute"), 2)
        .function(rem_attr_fn, js_string!("removeAttribute"), 1)
        .function(has_attr_fn, js_string!("hasAttribute"), 1)
        .function(append_child_fn, js_string!("appendChild"), 1)
        .function(insert_before_fn, js_string!("insertBefore"), 2)
        .function(remove_child_fn, js_string!("removeChild"), 1)
        .function(replace_child_fn, js_string!("replaceChild"), 2)
        .function(clone_node_fn, js_string!("cloneNode"), 1)
        .function(contains_fn, js_string!("contains"), 1)
        .function(add_ev_fn, js_string!("addEventListener"), 2)
        .function(rem_ev_fn, js_string!("removeEventListener"), 2)
        .function(el_qs_fn, js_string!("querySelector"), 1)
        .function(el_qsa_fn, js_string!("querySelectorAll"), 1)
        .function(el_matches_fn, js_string!("matches"), 1)
        .function(el_closest_fn, js_string!("closest"), 1)
        .function(el_remove_fn, js_string!("remove"), 0)
        .function(scroll_into_view_fn, js_string!("scrollIntoView"), 0)
        .function(rect_fn, js_string!("getBoundingClientRect"), 0)
        .function(noop_fn.clone(), js_string!("focus"), 0)
        .function(noop_fn, js_string!("blur"), 0)
        .accessor(js_string!("textContent"), Some(get_tc_fn.clone().to_js_function(&realm)), Some(set_tc_fn.clone().to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("innerHTML"), Some(get_ih_fn.to_js_function(&realm)), Some(set_ih_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("outerHTML"), Some(get_oh_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("value"), Some(get_val_fn.to_js_function(&realm)), Some(set_val_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("id"), Some(get_id_fn.to_js_function(&realm)), Some(set_id_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("className"), Some(get_cls_fn.to_js_function(&realm)), Some(set_cls_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("href"), Some(get_href_fn.to_js_function(&realm)), Some(set_href_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("src"), Some(get_src_fn.to_js_function(&realm)), Some(set_src_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("type"), Some(get_type_fn.to_js_function(&realm)), Some(set_type_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("name"), Some(get_name_fn.to_js_function(&realm)), Some(set_name_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("checked"), Some(get_checked_fn.to_js_function(&realm)), Some(set_checked_fn.to_js_function(&realm)), Attribute::all())
        .accessor(js_string!("tagName"), Some(get_tag_fn.clone().to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("nodeName"), Some(get_tag_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("parentNode"), Some(get_parent_fn.clone().to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("parentElement"), Some(get_parent_element_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("firstChild"), Some(get_first_child_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("lastChild"), Some(get_last_child_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("nextSibling"), Some(get_next_sib_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("previousSibling"), Some(get_prev_sib_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("childNodes"), Some(get_child_nodes_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .accessor(js_string!("children"), Some(get_children_fn.to_js_function(&realm)), None, Attribute::READONLY)
        .build();

    // Per WHATWG DOM §4.4 / §4.10, `data` and writable `nodeValue` belong ONLY on
    // CharacterData (`Text` / `Comment`), NEVER on `Element` (where Polymer/YouTube/Web
    // Components store JS data models on `el.data = {...}`!).
    if node_type_num == 3 || node_type_num == 8 {
        let _ = element.define_property_or_throw(
            js_string!("data"),
            boa_engine::property::PropertyDescriptor::builder()
                .get(get_tc_fn.clone().to_js_function(&realm))
                .set(set_tc_fn.clone().to_js_function(&realm))
                .enumerable(true)
                .configurable(true)
                .build(),
            context,
        );
        let _ = element.define_property_or_throw(
            js_string!("nodeValue"),
            boa_engine::property::PropertyDescriptor::builder()
                .get(get_tc_fn.to_js_function(&realm))
                .set(set_tc_fn.to_js_function(&realm))
                .enumerable(true)
                .configurable(true)
                .build(),
            context,
        );
    } else {
        let _ = element.define_property_or_throw(
            js_string!("nodeValue"),
            boa_engine::property::PropertyDescriptor::builder()
                .get(NativeFunction::from_fn_ptr(|_this, _args, _ctx| Ok(JsValue::null())).to_js_function(&realm))
                .set(NativeFunction::from_fn_ptr(|_this, _args, _ctx| Ok(JsValue::undefined())).to_js_function(&realm))
                .enumerable(true)
                .configurable(true)
                .build(),
            context,
        );
    }

    if let Ok(ds_fn) = global.get(js_string!("__createDatasetProxy"), context)
        && let Some(callable) = ds_fn.as_callable()
        && let Ok(ds) = callable.call(&JsValue::undefined(), &[element.clone().into()], context)
    {
        let _ = element.set(js_string!("dataset"), ds, false, context);
    }

    let tag = handle.dom.borrow().tag_name(node_id).map(str::to_string);
    crate::dom::extras::assign_prototype(context, &element, node_type_num, tag.as_deref());

    handle.node_wrappers.borrow_mut().insert(node_id, element.clone());
    Ok(element)
}

fn make_attr_accessor(handle: DomHandle, attr: &'static str) -> (NativeFunction, NativeFunction) {
    let getter = NativeFunction::from_copy_closure_with_captures(
        move |this, _args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(js_string!("").into());
            };
            let val = handle.dom.borrow().get_attribute(eid, attr).unwrap_or("").to_string();
            Ok(js_string!(val).into())
        },
        handle.clone(),
    );
    let setter = NativeFunction::from_copy_closure_with_captures(
        move |this, args, handle, ctx| {
            let Some(eid) = get_node_id_from_this(this, ctx) else {
                return Ok(JsValue::undefined());
            };
            let val = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let _ = handle.dom.borrow_mut().set_attribute(eid, attr, &val);
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle,
    );
    (getter, setter)
}

fn build_class_list_object(
    context: &mut Context,
    handle: DomHandle,
    node_id: NodeId,
) -> JsResult<JsValue> {
    let raw_id = node_id.raw() as f64;
    let add_fn = NativeFunction::from_copy_closure_with_captures(
        move |_this, args, handle, ctx| {
            let nid = NodeId::from_raw(raw_id as u32);
            let mut classes: Vec<String> = handle
                .dom
                .borrow()
                .get_attribute(nid, "class")
                .map(|c| c.split_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            for arg in args {
                let cls = arg.to_string(ctx)?.to_std_string_escaped();
                if !cls.is_empty() && !classes.iter().any(|c| c == &cls) {
                    classes.push(cls);
                }
            }
            let _ = handle.dom.borrow_mut().set_attribute(nid, "class", &classes.join(" "));
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let rem_fn = NativeFunction::from_copy_closure_with_captures(
        move |_this, args, handle, ctx| {
            let nid = NodeId::from_raw(raw_id as u32);
            let mut classes: Vec<String> = handle
                .dom
                .borrow()
                .get_attribute(nid, "class")
                .map(|c| c.split_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            for arg in args {
                let cls = arg.to_string(ctx)?.to_std_string_escaped();
                classes.retain(|c| c != &cls);
            }
            let _ = handle.dom.borrow_mut().set_attribute(nid, "class", &classes.join(" "));
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::undefined())
        },
        handle.clone(),
    );
    let tog_fn = NativeFunction::from_copy_closure_with_captures(
        move |_this, args, handle, ctx| {
            let nid = NodeId::from_raw(raw_id as u32);
            let cls = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let mut classes: Vec<String> = handle
                .dom
                .borrow()
                .get_attribute(nid, "class")
                .map(|c| c.split_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            let present = if classes.iter().any(|c| c == &cls) {
                classes.retain(|c| c != &cls);
                false
            } else {
                classes.push(cls);
                true
            };
            let _ = handle.dom.borrow_mut().set_attribute(nid, "class", &classes.join(" "));
            *handle.mutated.borrow_mut() = true;
            Ok(JsValue::from(present))
        },
        handle.clone(),
    );
    let has_fn = NativeFunction::from_copy_closure_with_captures(
        move |_this, args, handle, ctx| {
            let nid = NodeId::from_raw(raw_id as u32);
            let cls = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let has = handle
                .dom
                .borrow()
                .get_attribute(nid, "class")
                .is_some_and(|c| c.split_whitespace().any(|w| w == cls));
            Ok(JsValue::from(has))
        },
        handle,
    );
    let obj = ObjectInitializer::new(context)
        .function(add_fn, js_string!("add"), 1)
        .function(rem_fn, js_string!("remove"), 1)
        .function(tog_fn, js_string!("toggle"), 1)
        .function(has_fn, js_string!("contains"), 1)
        .build();
    Ok(obj.into())
}

fn emit_dom_mutation(
    ctx: &mut Context,
    kind: &str,
    target: &JsValue,
    attr_name: Option<&str>,
    added: Option<JsValue>,
    removed: Option<JsValue>,
) {
    let global = ctx.global_object();
    let has_obs = global
        .get(js_string!("__nirvanaHasObservers"), ctx)
        .ok()
        .is_some_and(|v| v.to_boolean());
    if !has_obs {
        return;
    }
    let Ok(func_val) = global.get(js_string!("__nirvanaEmitMutation"), ctx) else {
        return;
    };
    let Some(func_obj) = func_val.as_object() else {
        return;
    };
    let added_arr: JsValue = match added {
        Some(v) => boa_engine::object::builtins::JsArray::from_iter([v], ctx).into(),
        None => boa_engine::object::builtins::JsArray::from_iter(std::iter::empty::<JsValue>(), ctx).into(),
    };
    let removed_arr: JsValue = match removed {
        Some(v) => boa_engine::object::builtins::JsArray::from_iter([v], ctx).into(),
        None => boa_engine::object::builtins::JsArray::from_iter(std::iter::empty::<JsValue>(), ctx).into(),
    };
    let attr_val = match attr_name {
        Some(a) => js_string!(a).into(),
        None => JsValue::null(),
    };
    let _ = func_obj.call(
        &JsValue::undefined(),
        &[js_string!(kind).into(), target.clone(), attr_val, added_arr, removed_arr],
        ctx,
    );
}
