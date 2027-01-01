//! Natives behind the JS DOM prelude (`dom_prelude.js`) and its installation.

use priti12::{ObjRef, Value, Vm};

use crate::dom::element::{wrap, wrap_all};
use crate::dom::DomHandle;
use crate::events::EventTargetId;
use crate::host::{arg, arg_num, arg_str, array, eval_cached_prelude, global_get, global_set, host_fn, js_str, node_id};

const DOM_PRELUDE: &str = include_str!("dom_prelude.js");
const CANVAS_PRELUDE: &str = include_str!("canvas_prelude.js");
const MEDIA_PRELUDE: &str = include_str!("media_prelude.js");
const XPATH_PRELUDE: &str = include_str!("xpath_prelude.js");
const SVG_PRELUDE: &str = include_str!("svg_prelude.js");
const PERFORMANCE_PRELUDE: &str = include_str!("performance_prelude.js");
const ANIMATIONS_PRELUDE: &str = include_str!("animations_prelude.js");
const TYPED_OM_PRELUDE: &str = include_str!("typed_om_prelude.js");
const TYPED_OM_STYLE_PRELUDE: &str = include_str!("typed_om_style_prelude.js");

fn event_target_of(vm: &mut Vm, value: &Value) -> Option<EventTargetId> {
    let o = value.as_object()?;
    if o == vm.global {
        return Some(EventTargetId::Window);
    }
    if global_get(vm, "document").as_object() == Some(o) {
        return Some(EventTargetId::Document);
    }
    node_id(vm, value).map(EventTargetId::Node)
}

/// Installs the natives and evaluates the DOM prelude. Call once `document` exists.
pub fn install_dom_extras(vm: &mut Vm, handle: DomHandle) {
    // __nirvanaTakeListeners(target, type, capture?) -> [callback...] (drops `once` entries)
    let h = handle.clone();
    let take = host_fn(vm, "__nirvanaTakeListeners", 3, move |vm, _this, args, _| {
        let Some(target) = event_target_of(vm, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        let ty = arg_str(vm, args, 1)?;
        let capture = match arg(args, 2) {
            Value::Bool(b) => Some(b),
            _ => None,
        };
        let list = h.events.take_phase_listeners(target, &ty, capture);
        Ok(array(vm, list.into_iter().map(Value::Object).collect()))
    });
    global_set(vm, "__nirvanaTakeListeners", Value::Object(take));

    // __nirvanaAttrNames(el) -> [name...]
    let h = handle.clone();
    let names = host_fn(vm, "__nirvanaAttrNames", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        let list: Vec<Value> = {
            let dom = h.dom.borrow();
            match dom.get_node(id).map(|n| &n.data) {
                Some(nirvana_dom::NodeData::Element(data)) => data.attributes.iter().map(|(k, _)| js_str(k)).collect(),
                _ => Vec::new(),
            }
        };
        Ok(array(vm, list))
    });
    global_set(vm, "__nirvanaAttrNames", Value::Object(names));

    // __nirvanaDefineCustomElement(name) -> marks custom element tag as :defined
    let h = handle.clone();
    let define_ce = host_fn(vm, "__nirvanaDefineCustomElement", 1, move |vm, _this, args, _| {
        let name = arg_str(vm, args, 0)?;
        h.dom.borrow_mut().define_custom_element(&name);
        *h.mutated.borrow_mut() = true;
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaDefineCustomElement", Value::Object(define_ce));

    // __nirvanaMarkShadowHost(el) -> marks element as hosting a shadow root (:host)
    let h = handle.clone();
    let mark_host = host_fn(vm, "__nirvanaMarkShadowHost", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            h.dom.borrow_mut().mark_shadow_host(id);
            *h.mutated.borrow_mut() = true;
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMarkShadowHost", Value::Object(mark_host));

    // __nirvanaMarkShadowNode(node) -> records a host child as part of its shadow tree, so
    // rendering shows the shadow tree and distributes light children into its slots.
    let h = handle.clone();
    let mark_node = host_fn(vm, "__nirvanaMarkShadowNode", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            if matches!(arg(args, 1), Value::Bool(false)) {
                h.dom.borrow_mut().unmark_shadow_node(id);
            } else {
                h.dom.borrow_mut().mark_shadow_node(id);
            }
            *h.mutated.borrow_mut() = true;
            h.dom_version.set(h.dom_version.get().wrapping_add(1));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMarkShadowNode", Value::Object(mark_node));

    // __nirvanaDomVer() -> monotonic DOM tree mutation counter for live NodeList caching.
    let h = handle.clone();
    let dom_ver = host_fn(vm, "__nirvanaDomVer", 0, move |_vm, _this, _args, _| {
        Ok(Value::Number(h.dom_version.get() as f64))
    });
    global_set(vm, "__nirvanaDomVer", Value::Object(dom_ver));

    // __nirvanaAllChildren(node) -> raw backing children (used internally by ShadowRoot).
    let h = handle.clone();
    let all_children = host_fn(vm, "__nirvanaAllChildren", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        let kids = h.dom.borrow().children(id);
        wrap_all(vm, &h, kids)
    });
    global_set(vm, "__nirvanaAllChildren", Value::Object(all_children));

    // __nirvanaIsShadowNode(node) -> bool: true when node belongs to a host's shadow tree.
    let h = handle.clone();
    let is_shadow = host_fn(vm, "__nirvanaIsShadowNode", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        Ok(Value::Bool(h.dom.borrow().is_shadow_node(id)))
    });
    global_set(vm, "__nirvanaIsShadowNode", Value::Object(is_shadow));

    // __nirvanaDeclarativeShadowMode(node) -> "open" | "closed" | null
    let h = handle.clone();
    let decl_mode = host_fn(vm, "__nirvanaDeclarativeShadowMode", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Null) };
        match h.dom.borrow().declarative_shadow_mode(id) {
            Some(m) => Ok(js_str(m)),
            None => Ok(Value::Null),
        }
    });
    global_set(vm, "__nirvanaDeclarativeShadowMode", Value::Object(decl_mode));

    // __nirvanaTemplateContent(el) -> canonical DocumentFragment for HTMLTemplateElement.content
    let h = handle.clone();
    let tpl_content = host_fn(vm, "__nirvanaTemplateContent", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Null) };
        let frag_id = crate::dom::helpers::ensure_template_content(&mut h.dom.borrow_mut(), &mut h.template_contents.borrow_mut(), id);
        wrap(vm, &h, Some(frag_id))
    });
    global_set(vm, "__nirvanaTemplateContent", Value::Object(tpl_content));

    // __nirvanaMeasureText(family, weight, italic, sizePx, text) -> advance width in px
    let measure = host_fn(vm, "__nirvanaMeasureText", 5, |vm, _this, args, _| {
        let family = arg_str(vm, args, 0)?;
        let weight = vm.to_number(&arg(args, 1))?;
        let weight = if weight.is_nan() { 400 } else { weight.clamp(100.0, 900.0) as u16 };
        let italic = arg(args, 2).truthy();
        let size = arg_num(vm, args, 3, 0.0) as f32;
        let text = arg_str(vm, args, 4)?;
        if !(size.is_finite() && size > 0.0) || text.is_empty() {
            return Ok(Value::Number(0.0));
        }
        let families: Vec<String> = family
            .split(',')
            .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
            .filter(|f| !f.is_empty())
            .collect();
        let font = nirvana_font::resolve_font(&families, weight, italic);
        Ok(Value::Number(nirvana_font::measure_run(&font, &text, size, 0.0) as f64))
    });
    global_set(vm, "__nirvanaMeasureText", Value::Object(measure));

    // Canvas read-back: `__nirvanaCanvasRead(w, h, ops)` -> ArrayBuffer of straight RGBA
    // (or null), `__nirvanaCanvasPng(w, h, ops)` -> base64 PNG (or null).
    for (name, png) in [("__nirvanaCanvasRead", false), ("__nirvanaCanvasPng", true)] {
        let h = handle.clone();
        let f = host_fn(vm, name, 3, move |vm, _this, args, _| {
            let w = arg_num(vm, args, 0, 0.0);
            let ht = arg_num(vm, args, 1, 0.0);
            if !(w >= 1.0 && ht >= 1.0 && w <= 65535.0 && ht <= 65535.0) {
                return Ok(Value::Null);
            }
            let ops = arg_str(vm, args, 2)?;
            let Some(backend) = h.canvas_backend.borrow().clone() else { return Ok(Value::Null) };
            let (w, ht) = (w as u32, ht as u32);
            if png {
                Ok((backend.png)(w, ht, &ops).map_or(Value::Null, |b| js_str(&base64_encode(&b))))
            } else {
                Ok((backend.pixels)(w, ht, &ops)
                    .filter(|p| p.len() == w as usize * ht as usize * 4)
                    .map_or(Value::Null, |p| priti12::typed_array::new_array_buffer(vm, p)))
            }
        });
        global_set(vm, name, Value::Object(f));
    }

    // Snapshots for ImageBitmap and OffscreenCanvas: __nirvanaCanvasSnapshot(key, w, h,
    // ops) -> bool, __nirvanaImagePut(key, w, h, bytes) -> bool, __nirvanaImageForget(key).
    // Keys are limited to canvas and bitmap keys, so a page can't replace its images.
    let h = handle.clone();
    let snap = host_fn(vm, "__nirvanaCanvasSnapshot", 4, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        let (w, ht) = (arg_num(vm, args, 1, 0.0), arg_num(vm, args, 2, 0.0));
        if !crate::dom::is_script_image_key(&key) || !(w >= 1.0 && ht >= 1.0 && w <= 16384.0 && ht <= 16384.0) {
            return Ok(Value::Bool(false));
        }
        let ops = arg_str(vm, args, 3)?;
        let Some(backend) = h.canvas_backend.borrow().clone() else { return Ok(Value::Bool(false)) };
        Ok(Value::Bool((backend.snapshot)(&key, w as u32, ht as u32, &ops)))
    });
    global_set(vm, "__nirvanaCanvasSnapshot", Value::Object(snap));
    let h = handle.clone();
    let put = host_fn(vm, "__nirvanaImagePut", 4, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        let (w, ht) = (arg_num(vm, args, 1, 0.0), arg_num(vm, args, 2, 0.0));
        if !crate::dom::is_script_image_key(&key) || !(w >= 1.0 && ht >= 1.0 && w <= 16384.0 && ht <= 16384.0) {
            return Ok(Value::Bool(false));
        }
        let Some(bytes) = priti12::typed_array::bytes_of(vm, &arg(args, 3)) else { return Ok(Value::Bool(false)) };
        let Some(backend) = h.canvas_backend.borrow().clone() else { return Ok(Value::Bool(false)) };
        Ok(Value::Bool((backend.put)(&key, w as u32, ht as u32, bytes)))
    });
    global_set(vm, "__nirvanaImagePut", Value::Object(put));
    let h = handle.clone();
    let forget = host_fn(vm, "__nirvanaImageForget", 1, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        if key.starts_with("nirvana-bitmap:")
            && let Some(backend) = h.canvas_backend.borrow().clone()
        {
            (backend.forget)(&key);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaImageForget", Value::Object(forget));

    // Select and option state (HTML §4.10.7, §4.10.10): selectedness lives in the DOM
    // tree, the `selected` attribute is only the default.
    // __nirvanaSelectedOptions(select) -> [option...], __nirvanaSelectOptions(select) -> [option...]
    for (name, all) in [("__nirvanaSelectedOptions", false), ("__nirvanaSelectOptions", true)] {
        let h = handle.clone();
        let f = host_fn(vm, name, 1, move |vm, _this, args, _| {
            let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
            let ids = if all { h.dom.borrow().select_options(id) } else { h.dom.borrow().selected_options(id) };
            let mut out = Vec::with_capacity(ids.len());
            for o in ids {
                out.push(wrap(vm, &h, Some(o))?);
            }
            Ok(array(vm, out))
        });
        global_set(vm, name, Value::Object(f));
    }
    // __nirvanaOptionSelected(option) -> bool; __nirvanaSetOptionSelected(option, on)
    let h = handle.clone();
    let opt_get = host_fn(vm, "__nirvanaOptionSelected", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        Ok(Value::Bool(h.dom.borrow().option_is_selected(id)))
    });
    global_set(vm, "__nirvanaOptionSelected", Value::Object(opt_get));
    let h = handle.clone();
    let opt_set = host_fn(vm, "__nirvanaSetOptionSelected", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        h.dom.borrow_mut().set_option_selected(id, arg(args, 1).truthy());
        crate::dom::element::mark(&h);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetOptionSelected", Value::Object(opt_set));

    // The top layer (CSS Positioned Layout 4 §3), kept in the DOM tree so style matches
    // `:modal` / `:popover-open` and paint puts these boxes above everything.
    // __nirvanaTopLayerAdd(el, modal), __nirvanaTopLayerRemove(el) -> bool,
    // __nirvanaTopLayerState(el) -> 0 none / 1 modal / 2 popover, __nirvanaTopLayerList() -> [[el, modal]...]
    let h = handle.clone();
    let tl_add = host_fn(vm, "__nirvanaTopLayerAdd", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let kind = if arg(args, 1).truthy() { nirvana_dom::TopLayerKind::Modal } else { nirvana_dom::TopLayerKind::Popover };
        h.dom.borrow_mut().add_to_top_layer(id, kind);
        crate::dom::element::mark(&h);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaTopLayerAdd", Value::Object(tl_add));
    let h = handle.clone();
    let tl_remove = host_fn(vm, "__nirvanaTopLayerRemove", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        let removed = h.dom.borrow_mut().remove_from_top_layer(id);
        if removed {
            crate::dom::element::mark(&h);
        }
        Ok(Value::Bool(removed))
    });
    global_set(vm, "__nirvanaTopLayerRemove", Value::Object(tl_remove));
    let h = handle.clone();
    let tl_state = host_fn(vm, "__nirvanaTopLayerState", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Number(0.0)) };
        let dom = h.dom.borrow();
        Ok(Value::Number(if dom.is_modal(id) { 1.0 } else if dom.is_popover_open(id) { 2.0 } else { 0.0 }))
    });
    global_set(vm, "__nirvanaTopLayerState", Value::Object(tl_state));
    let h = handle.clone();
    let tl_list = host_fn(vm, "__nirvanaTopLayerList", 0, move |vm, _this, _args, _| {
        let entries = h.dom.borrow().top_layer().to_vec();
        let mut out = Vec::with_capacity(entries.len());
        for (id, kind) in entries {
            let el = wrap(vm, &h, Some(id))?;
            out.push(array(vm, vec![el, Value::Bool(kind == nirvana_dom::TopLayerKind::Modal)]));
        }
        Ok(array(vm, out))
    });
    global_set(vm, "__nirvanaTopLayerList", Value::Object(tl_list));

    // Pointer capture (Pointer Events §10.1). The engine has one pointer, id 1, a finger.
    // __nirvanaPointerCapture(el, id, op): op 0 set, 1 release, 2 has. Set and release
    // return 0, or 1 for NotFoundError (no such active pointer), 2 for InvalidStateError.
    let h = handle.clone();
    let cap = host_fn(vm, "__nirvanaPointerCapture", 3, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Number(2.0)) };
        let pid = match arg(args, 1) {
            Value::Number(n) => n,
            _ => f64::NAN,
        };
        let op = match arg(args, 2) {
            Value::Number(n) => n as i32,
            _ => 2,
        };
        let known = pid == 1.0;
        Ok(match op {
            0 => {
                if !known || !h.pointer_down.get() {
                    Value::Number(1.0)
                } else if !h.dom.borrow().is_inclusive_ancestor(h.dom.borrow().root_id(), id) {
                    Value::Number(2.0)
                } else {
                    h.pending_pointer_capture.set(Some(id));
                    Value::Number(0.0)
                }
            }
            1 => {
                if !known {
                    Value::Number(1.0)
                } else {
                    if h.pending_pointer_capture.get() == Some(id) {
                        h.pending_pointer_capture.set(None);
                    }
                    Value::Number(0.0)
                }
            }
            _ => Value::Bool(known && h.pending_pointer_capture.get() == Some(id)),
        })
    });
    global_set(vm, "__nirvanaPointerCapture", Value::Object(cap));

    // Numbers and steps of date, time, number and range inputs (HTML §4.10.5.4), from
    // nirvana_html's parsers: __nirvanaValueAsNumber(el) -> number (NaN when unset),
    // __nirvanaSetValueAsNumber(el, n), __nirvanaStepInput(el, n) (stepUp(n); negative n
    // steps down), __nirvanaRawValue(el) (the stored value before sanitization).
    let h = handle.clone();
    let as_number = host_fn(vm, "__nirvanaValueAsNumber", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Number(f64::NAN)) };
        let dom = h.dom.borrow();
        let ty = nirvana_html::InputType::from_attr(dom.get_attribute(id, "type"));
        let v = nirvana_html::sanitized_input_value(&dom, id, &dom.control_value(id).unwrap_or_default());
        Ok(Value::Number(nirvana_html::input_value_as_number(ty, &v).unwrap_or(f64::NAN)))
    });
    global_set(vm, "__nirvanaValueAsNumber", Value::Object(as_number));
    let h = handle.clone();
    let set_number = host_fn(vm, "__nirvanaSetValueAsNumber", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let n = arg_num(vm, args, 1, f64::NAN);
        let ty = nirvana_html::InputType::from_attr(h.dom.borrow().get_attribute(id, "type"));
        if !nirvana_html::input_type_has_value_as_number(ty) {
            return Err(crate::host::dom_exception(vm, "InvalidStateError", "This input element does not support Number values."));
        }
        if n.is_infinite() {
            return Err(vm.type_error("The value provided is infinite."));
        }
        let v = nirvana_html::input_value_from_number(ty, n).unwrap_or_default();
        {
            let mut dom = h.dom.borrow_mut();
            let v = nirvana_html::sanitized_input_value(&dom, id, &v);
            dom.set_control_value(id, &v);
        }
        crate::dom::element::mark(&h);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetValueAsNumber", Value::Object(set_number));
    let h = handle.clone();
    let step = host_fn(vm, "__nirvanaStepInput", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let n = arg_num(vm, args, 1, 1.0);
        let n = if n.is_finite() { n.trunc() as i64 } else { 0 };
        let result = {
            let dom = h.dom.borrow();
            let cur = nirvana_html::sanitized_input_value(&dom, id, &dom.control_value(id).unwrap_or_default());
            nirvana_html::step_input_value(&dom, id, &cur, n)
        };
        match result {
            Ok(v) => {
                {
                    let mut dom = h.dom.borrow_mut();
                    let v = nirvana_html::sanitized_input_value(&dom, id, &v);
                    dom.set_control_value(id, &v);
                }
                crate::dom::element::mark(&h);
                Ok(Value::Undefined)
            }
            Err(nirvana_html::StepError::InvalidStateError(m)) => Err(crate::host::dom_exception(vm, "InvalidStateError", &m)),
            Err(nirvana_html::StepError::Overflow) => Err(crate::host::dom_exception(vm, "InvalidStateError", "The stepped value is out of range.")),
        }
    });
    global_set(vm, "__nirvanaStepInput", Value::Object(step));
    let h = handle.clone();
    let raw = host_fn(vm, "__nirvanaRawValue", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(js_str("")) };
        Ok(js_str(&h.dom.borrow().control_value(id).unwrap_or_default()))
    });
    global_set(vm, "__nirvanaRawValue", Value::Object(raw));

    // Constraint validation from nirvana_html, the same code `:valid` / `:invalid` style
    // with: __nirvanaValidity(el) -> [willValidate, valueMissing, typeMismatch,
    // patternMismatch, tooLong, tooShort, rangeUnderflow, rangeOverflow, stepMismatch,
    // badInput, customError, message] or null for a non-control;
    // __nirvanaSetCustomValidity(el, message); __nirvanaSetUserValidity(el, on).
    let h = handle.clone();
    let validity = host_fn(vm, "__nirvanaValidity", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Null) };
        let Some(r) = nirvana_html::element_validation(&h.dom.borrow(), id) else { return Ok(Value::Null) };
        let v = &r.validity;
        let mut row: Vec<Value> = [
            r.will_validate,
            v.value_missing,
            v.type_mismatch,
            v.pattern_mismatch,
            v.too_long,
            v.too_short,
            v.range_underflow,
            v.range_overflow,
            v.step_mismatch,
            v.bad_input,
            v.custom_error,
        ]
        .into_iter()
        .map(Value::Bool)
        .collect();
        row.push(js_str(&r.validation_message));
        Ok(array(vm, row))
    });
    global_set(vm, "__nirvanaValidity", Value::Object(validity));
    let h = handle.clone();
    let set_custom = host_fn(vm, "__nirvanaSetCustomValidity", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let msg = arg_str(vm, args, 1)?;
        h.dom.borrow_mut().set_custom_validity(id, &msg);
        crate::dom::element::mark(&h);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetCustomValidity", Value::Object(set_custom));
    let h = handle.clone();
    let set_user = host_fn(vm, "__nirvanaSetUserValidity", 2, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let on = arg(args, 1).truthy();
        h.dom.borrow_mut().set_user_validity(id, on);
        crate::dom::element::mark(&h);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetUserValidity", Value::Object(set_user));

    // Chosen files of `<input type=file>` (HTML §4.10.5.1.18):
    // __nirvanaInputFiles(el) -> [[name, type, lastModified, ArrayBuffer]...],
    // __nirvanaClearInputFiles(el), __nirvanaRequestFileChooser(el).
    let h = handle.clone();
    let files_fn = host_fn(vm, "__nirvanaInputFiles", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        let files = h.dom.borrow().input_files(id).to_vec();
        let mut out = Vec::with_capacity(files.len());
        for f in files {
            let buf = priti12::typed_array::new_array_buffer(vm, f.bytes.to_vec());
            let row = vec![js_str(&f.name), js_str(&f.mime), Value::Number(f.last_modified), buf];
            out.push(array(vm, row));
        }
        Ok(array(vm, out))
    });
    global_set(vm, "__nirvanaInputFiles", Value::Object(files_fn));
    let h = handle.clone();
    let clear_files = host_fn(vm, "__nirvanaClearInputFiles", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            h.dom.borrow_mut().set_input_files(id, Vec::new());
            crate::dom::element::mark(&h);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaClearInputFiles", Value::Object(clear_files));
    let h = handle.clone();
    let req_chooser = host_fn(vm, "__nirvanaRequestFileChooser", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            h.file_chooser_request.set(Some(id));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaRequestFileChooser", Value::Object(req_chooser));
    let h = handle.clone();
    let req_value = host_fn(vm, "__nirvanaRequestValuePicker", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            h.value_picker_request.set(Some(id));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaRequestValuePicker", Value::Object(req_value));

    // __nirvanaRequestSelectPicker(select): `select.showPicker()` asks the app to open
    // the select's picker (the engine takes it with the tap that allowed it).
    let h = handle.clone();
    let req_picker = host_fn(vm, "__nirvanaRequestSelectPicker", 1, move |vm, _this, args, _| {
        if let Some(id) = node_id(vm, &arg(args, 0)) {
            h.select_picker_request.set(Some(id));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaRequestSelectPicker", Value::Object(req_picker));

    // __nirvanaUserActivation() -> [isActive, hasBeenActive]
    let h = handle.clone();
    let activation = host_fn(vm, "__nirvanaUserActivation", 0, move |vm, _this, _args, _| {
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        Ok(array(vm, vec![Value::Bool(active), Value::Bool(h.has_been_active.get())]))
    });
    global_set(vm, "__nirvanaUserActivation", Value::Object(activation));

    // Fullscreen (Fullscreen API §4): __nirvanaFullscreenEnter(el) -> 0 entered, 1 no tap,
    // 2 not in the document; __nirvanaFullscreenExit() -> the element that left, or null;
    // __nirvanaFullscreenElement() -> the element or null.
    let h = handle.clone();
    let fs_enter = host_fn(vm, "__nirvanaFullscreenEnter", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Number(2.0)) };
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        if !active {
            return Ok(Value::Number(1.0));
        }
        {
            let mut dom = h.dom.borrow_mut();
            let mut up = Some(id);
            let mut connected = false;
            while let Some(n) = up {
                if n == dom.root_id() {
                    connected = true;
                    break;
                }
                up = dom.parent(n);
            }
            if !connected {
                return Ok(Value::Number(2.0));
            }
            dom.add_to_top_layer(id, nirvana_dom::TopLayerKind::Fullscreen);
        }
        h.fullscreen_change.set(Some(true));
        crate::dom::element::mark(&h);
        Ok(Value::Number(0.0))
    });
    global_set(vm, "__nirvanaFullscreenEnter", Value::Object(fs_enter));
    let h = handle.clone();
    let fs_exit = host_fn(vm, "__nirvanaFullscreenExit", 0, move |vm, _this, _args, _| {
        let left = {
            let mut dom = h.dom.borrow_mut();
            let all: Vec<nirvana_dom::NodeId> = dom
                .top_layer()
                .iter()
                .filter(|&&(_, k)| k == nirvana_dom::TopLayerKind::Fullscreen)
                .map(|&(n, _)| n)
                .collect();
            for &n in &all {
                dom.remove_from_top_layer(n);
            }
            all.last().copied()
        };
        let Some(left) = left else { return Ok(Value::Null) };
        h.fullscreen_change.set(Some(false));
        *h.orientation_request.borrow_mut() = Some(String::new());
        crate::dom::element::mark(&h);
        wrap(vm, &h, Some(left))
    });
    global_set(vm, "__nirvanaFullscreenExit", Value::Object(fs_exit));
    let h = handle.clone();
    let fs_el = host_fn(vm, "__nirvanaFullscreenElement", 0, move |vm, _this, _args, _| {
        let el = h.dom.borrow().fullscreen_element();
        match el {
            Some(id) => wrap(vm, &h, Some(id)),
            None => Ok(Value::Null),
        }
    });
    global_set(vm, "__nirvanaFullscreenElement", Value::Object(fs_el));
    // Screen Wake Lock: __nirvanaWakeLock(+1 | -1) -> the number of locks held.
    let h = handle.clone();
    let wake = host_fn(vm, "__nirvanaWakeLock", 1, move |vm, _this, args, _| {
        let delta = arg_num(vm, args, 0, 0.0);
        let n = h.wake_locks.get();
        let n = if delta > 0.0 { n.saturating_add(1).min(64) } else if delta < 0.0 { n.saturating_sub(1) } else { n };
        h.wake_locks.set(n);
        Ok(Value::Number(n as f64))
    });
    global_set(vm, "__nirvanaWakeLock", Value::Object(wake));
    // __nirvanaWindowClose(): the app closes the tab when a script opened it.
    let h = handle.clone();
    let close = host_fn(vm, "__nirvanaWindowClose", 0, move |_vm, _this, _args, _| {
        h.close_request.set(true);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaWindowClose", Value::Object(close));
    // __nirvanaSetDocumentUrl(url): the session history moved the document to `url`
    // without loading anything (`pushState`, `replaceState`, a fragment, back/forward).
    let h = handle.clone();
    let set_url = host_fn(vm, "__nirvanaSetDocumentUrl", 1, move |vm, _this, args, _| {
        let url = crate::host::arg_str(vm, args, 0)?;
        if nirvana_url::Url::parse(&url).is_ok() {
            *h.current_url.borrow_mut() = url.clone();
            *h.url_change.borrow_mut() = Some(url);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetDocumentUrl", Value::Object(set_url));
    // __nirvanaNavigate(url): hands `url` to the engine, which loads it, or scrolls to its
    // fragment when it is this document.
    let h = handle.clone();
    let nav = host_fn(vm, "__nirvanaNavigate", 1, move |vm, _this, args, _| {
        let url = crate::host::arg_str(vm, args, 0)?;
        if !url.trim().is_empty() {
            *h.pending_navigation.borrow_mut() = Some(url);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaNavigate", Value::Object(nav));

    // __nirvanaPrint() -> whether the app's print / save-as-PDF sheet will open: once per
    // tap, so a page can't open it over and over.
    let h = handle.clone();
    let print = host_fn(vm, "__nirvanaPrint", 0, move |_vm, _this, _args, _| {
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        if !active || h.print_request.get() {
            return Ok(Value::Bool(false));
        }
        h.print_request.set(true);
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaPrint", Value::Object(print));

    // __nirvanaOrientationLock(type) -> whether the app will lock ("" unlocks); only while
    // fullscreen, as in browsers.
    let h = handle.clone();
    let lock = host_fn(vm, "__nirvanaOrientationLock", 1, move |vm, _this, args, _| {
        let want = arg_str(vm, args, 0)?;
        if !want.is_empty() && h.dom.borrow().fullscreen_element().is_none() {
            return Ok(Value::Bool(false));
        }
        *h.orientation_request.borrow_mut() = Some(want);
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaOrientationLock", Value::Object(lock));

    // __nirvanaClipboardWrite(text) -> whether the app will copy it. Pages may write the
    // clipboard only shortly after a tap, as for popups (the text is capped at 1 MiB).
    let h = handle.clone();
    let clip = host_fn(vm, "__nirvanaClipboardWrite", 1, move |vm, _this, args, _| {
        let text = arg_str(vm, args, 0)?;
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        if !active {
            return Ok(Value::Bool(false));
        }
        let mut t = text;
        if t.len() > 1 << 20 {
            let mut cut = 1 << 20;
            while !t.is_char_boundary(cut) {
                cut -= 1;
            }
            t.truncate(cut);
        }
        *h.clipboard_write.borrow_mut() = Some(t);
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaClipboardWrite", Value::Object(clip));

    // __nirvanaShare(title, text, url) -> whether the app's share sheet will open. Needs a
    // recent tap and uses it up.
    let h = handle.clone();
    let share = host_fn(vm, "__nirvanaShare", 3, move |vm, _this, args, _| {
        let title = arg_str(vm, args, 0)?;
        let text = arg_str(vm, args, 1)?;
        let url = arg_str(vm, args, 2)?;
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        let mut q = h.share_requests.borrow_mut();
        if !active || !q.is_empty() {
            return Ok(Value::Bool(false));
        }
        h.user_activation.set(None);
        q.push((title, text, url));
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaShare", Value::Object(share));

    // __nirvanaOpenWindow(url, target, features) -> 0 blocked, 1 new tab, 2 this page.
    let h = handle.clone();
    let open = host_fn(vm, "__nirvanaOpenWindow", 3, move |vm, _this, args, _| {
        let raw = arg_str(vm, args, 0)?;
        let target = arg_str(vm, args, 1)?.to_ascii_lowercase();
        // A popup needs a recent tap, and uses it up.
        let active = h.user_activation.get().is_some_and(|t| t.elapsed() < USER_ACTIVATION_WINDOW);
        if !active || raw.trim().is_empty() {
            return Ok(Value::Number(0.0));
        }
        h.user_activation.set(None);
        let doc_url = h.current_url.borrow().clone();
        let base = crate::dom::element::document_base_url(&h.dom.borrow(), &doc_url);
        let Some(url) = base.and_then(|b| b.join(raw.trim()).ok()).or_else(|| nirvana_url::Url::parse(raw.trim()).ok()) else {
            return Ok(Value::Number(0.0));
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(Value::Number(0.0));
        }
        if matches!(target.as_str(), "_self" | "_top" | "_parent") {
            *h.pending_navigation.borrow_mut() = Some(url.as_str());
            return Ok(Value::Number(2.0));
        }
        let mut tabs = h.pending_new_tabs.borrow_mut();
        if tabs.len() >= 4 {
            return Ok(Value::Number(0.0));
        }
        tabs.push(url.as_str());
        Ok(Value::Number(1.0))
    });
    global_set(vm, "__nirvanaOpenWindow", Value::Object(open));

    // __nirvanaDialog(kind 0|1|2, message, default) -> [ok, text] or null.
    let h = handle.clone();
    let dialog = host_fn(vm, "__nirvanaDialog", 3, move |vm, _this, args, _| {
        let kind = match arg_num(vm, args, 0, 0.0) as u32 {
            1 => crate::dom::DialogKind::Confirm,
            2 => crate::dom::DialogKind::Prompt,
            _ => crate::dom::DialogKind::Alert,
        };
        let message = arg_str(vm, args, 1)?;
        let dflt = arg_str(vm, args, 2)?;
        // Clone out of the cell: the handler blocks for the user, and the page may not
        // touch the handler slot meanwhile.
        let Some(handler) = h.dialog_handler.borrow().clone() else { return Ok(Value::Null) };
        match handler(kind, &message, &dflt) {
            Some(answer) => Ok(array(vm, vec![Value::Bool(answer.ok), js_str(&answer.text)])),
            None => Ok(Value::Null),
        }
    });
    global_set(vm, "__nirvanaDialog", Value::Object(dialog));

    install_media_natives(vm);
    crate::dom::range::install_natives(vm, &handle);

    // `__nirvanaSetSheetText(styleEl, text, source)`: the CSSOM text of a `<style>`
    // element's sheet, made while the element's text was `source` (`null` text clears).
    let h = handle.clone();
    let set_sheet = host_fn(vm, "__nirvanaSetSheetText", 3, move |vm, _this, args, _| {
        let Some(id) = crate::host::node_id(vm, &arg(args, 0)) else { return Ok(Value::Undefined) };
        let text = arg(args, 1);
        let value = if matches!(text, Value::Null | Value::Undefined) {
            None
        } else {
            let text = vm.to_string(&text)?.to_string();
            let source = vm.to_string(&arg(args, 2))?.to_string();
            Some((text, source))
        };
        h.dom.borrow_mut().set_sheet_override(id, value);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetSheetText", Value::Object(set_sheet));
    crate::webapi::cssom::install(vm);

    if let Err(e) = eval_cached_prelude!(vm, DOM_PRELUDE, "nirvana:dom_prelude") {
        eprintln!("nirvana_js: DOM prelude failed: {e}");
    }
    crate::dom::range::eval_prelude(vm);
    if let Err(e) = eval_cached_prelude!(vm, XPATH_PRELUDE, "nirvana:xpath_prelude") {
        eprintln!("nirvana_js: XPath prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, SVG_PRELUDE, "nirvana:svg_prelude") {
        eprintln!("nirvana_js: SVG prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, PERFORMANCE_PRELUDE, "nirvana:performance_prelude") {
        eprintln!("nirvana_js: performance prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, MEDIA_PRELUDE, "nirvana:media_prelude") {
        eprintln!("nirvana_js: media prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, TYPED_OM_PRELUDE, "nirvana:typed_om_prelude") {
        eprintln!("nirvana_js: typed OM prelude failed: {e}");
    }
    crate::webapi::typed_om::install(vm);
    if let Err(e) = eval_cached_prelude!(vm, TYPED_OM_STYLE_PRELUDE, "nirvana:typed_om_style_prelude") {
        eprintln!("nirvana_js: typed OM style prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, ANIMATIONS_PRELUDE, "nirvana:animations_prelude") {
        eprintln!("nirvana_js: animations prelude failed: {e}");
    }
    if std::env::var("NIRVANA_NO_CANVAS").is_err()
        && let Err(e) = eval_cached_prelude!(vm, CANVAS_PRELUDE, "nirvana:canvas_prelude")
    {
        eprintln!("nirvana_js: canvas prelude failed: {e}");
    }
    if let Err(e) = eval_cached_prelude!(vm, INTERFACE_TAGS_PRELUDE, "nirvana:interface_tags") {
        eprintln!("nirvana_js: interface tags prelude failed: {e}");
    }
    crate::dom::element::adopt_natives_now(vm, &handle);
}

/// Gives every DOM interface prototype its `Symbol.toStringTag` (WebIDL §3.7.3), so
/// `Object.prototype.toString.call(div)` is `[object HTMLDivElement]` as in browsers.
/// Frameworks branch on that string: Vue's `reactive()` wraps anything that reads as
/// `[object Object]` in a Proxy, so a DOM element kept in a Vue ref came back as a Proxy
/// that `!==` the element itself (Wikipedia's search dialog then marked its own input
/// inert). Runs after every other prelude so each interface they define is covered.
const INTERFACE_TAGS_PRELUDE: &str = r#"(function () {
  if (typeof Symbol !== 'function' || typeof Symbol.toStringTag !== 'symbol') return;
  var g = globalThis, TAG = Symbol.toStringTag;
  var roots = [];
  if (typeof EventTarget === 'function') roots.push(EventTarget.prototype);
  if (typeof Event === 'function') roots.push(Event.prototype);
  var listed = { DOMTokenList: 1, NodeList: 1, HTMLCollection: 1, NamedNodeMap: 1, CSSStyleDeclaration: 1,
    AbstractRange: 1, Range: 1, StaticRange: 1, Selection: 1, DOMRect: 1, DOMRectReadOnly: 1,
    DOMStringMap: 1, MutationRecord: 1, TreeWalker: 1, NodeIterator: 1, DataTransfer: 1, ValidityState: 1 };
  Object.getOwnPropertyNames(g).forEach(function (name) {
    if (!/^[A-Z][A-Za-z0-9]*$/.test(name)) return;
    var d = Object.getOwnPropertyDescriptor(g, name);
    var C = d && d.value;
    if (typeof C !== 'function') return;
    var P = C.prototype;
    if (!P || (typeof P !== 'object' && typeof P !== 'function')) return;
    if (Object.prototype.hasOwnProperty.call(P, TAG)) return;
    var dom = listed[name] === 1;
    for (var i = 0; !dom && i < roots.length; i++) dom = P === roots[i] || roots[i].isPrototypeOf(P);
    if (!dom) return;
    try { Object.defineProperty(P, TAG, { value: name, configurable: true }); } catch (e) {}
  });
})();"#;

/// Gives a fresh node wrapper the constructor prototype matching its node type and tag,
/// so `el instanceof HTMLElement` holds and page polyfills reach it.
pub(crate) fn assign_prototype(vm: &mut Vm, element: ObjRef, node_type: i32, tag: Option<&str>) {
    // __NirvanaProtoFor depends only on the pair, so its answer is kept per realm in
    // __NirvanaProtoCache: every element after the first of its tag skips the JS call
    // (which was most of the cost of wrapping a new element).
    let cache = global_get(vm, "__NirvanaProtoCache");
    let key = format!("{node_type}:{}", tag.unwrap_or(""));
    if let Value::Object(c) = cache
        && let Ok(Value::Object(proto)) = vm.get(&Value::Object(c), &key)
    {
        let _ = vm.set_proto_of(element, Some(proto));
        return;
    }
    let proto_for = global_get(vm, "__NirvanaProtoFor");
    if !vm.is_callable(&proto_for) {
        return;
    }
    let tag_val = tag.map(js_str).unwrap_or(Value::Undefined);
    if let Ok(Value::Object(proto)) = vm.call(&proto_for, Value::Undefined, &[Value::Number(node_type as f64), tag_val]) {
        if let Value::Object(c) = cache {
            vm.define(c, std::rc::Rc::from(key), Value::Object(proto));
        }
        let _ = vm.set_proto_of(element, Some(proto));
    }
}

/// Flattens time ranges into `[start0, end0, start1, end1, ...]`.
fn flat_ranges(vm: &mut Vm, ranges: Vec<(f64, f64)>) -> Value {
    let items = ranges.into_iter().flat_map(|(a, b)| [Value::Number(a), Value::Number(b)]).collect();
    array(vm, items)
}

/// Natives behind `MediaSource` / `SourceBuffer` (media_prelude.js): the bytes go to the
/// engine's MSE store, which the platform player reads.
fn install_media_natives(vm: &mut Vm) {
    use nirvana_core::media_source as mse;
    let id_of = |vm: &mut Vm, args: &[Value], i: usize| arg_num(vm, args, i, 0.0).max(0.0) as u64;
    // The creating realm owns the sources it makes; when the realm is destroyed the
    // engine drops them (see `media_source::close_owner`).
    let owner = match global_get(vm, "__nirvanaRealmId") {
        Value::Number(n) if n >= 0.0 => n as u64,
        _ => 0,
    };

    let f = host_fn(vm, "__nirvanaMseCreate", 0, move |_vm, _this, _args, _| {
        Ok(Value::Number(mse::create_with_owner(owner) as f64))
    });
    global_set(vm, "__nirvanaMseCreate", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseAddTrack", 2, move |vm, _this, args, _| {
        let id = id_of(vm, args, 0);
        let mime = arg_str(vm, args, 1)?;
        Ok(mse::add_track(id, &mime).map_or(Value::Number(-1.0), |t| Value::Number(t as f64)))
    });
    global_set(vm, "__nirvanaMseAddTrack", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseAppend", 4, move |vm, _this, args, _| {
        let id = id_of(vm, args, 0);
        let track = arg_num(vm, args, 1, 0.0).max(0.0) as usize;
        let bytes = priti12::typed_array::bytes_of(vm, &arg(args, 2)).unwrap_or_default();
        let offset = arg_num(vm, args, 3, 0.0);
        let ranges = mse::append(id, track, &bytes, offset);
        Ok(flat_ranges(vm, ranges))
    });
    global_set(vm, "__nirvanaMseAppend", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseRemove", 4, move |vm, _this, args, _| {
        let id = id_of(vm, args, 0);
        let track = arg_num(vm, args, 1, 0.0).max(0.0) as usize;
        let (a, b) = (arg_num(vm, args, 2, 0.0), arg_num(vm, args, 3, f64::INFINITY));
        let ranges = mse::remove(id, track, a, b);
        Ok(flat_ranges(vm, ranges))
    });
    global_set(vm, "__nirvanaMseRemove", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseChangeType", 3, move |vm, _this, args, _| {
        let id = id_of(vm, args, 0);
        let track = arg_num(vm, args, 1, 0.0).max(0.0) as usize;
        let mime = arg_str(vm, args, 2)?;
        mse::change_type(id, track, &mime);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMseChangeType", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseEnd", 1, move |vm, _this, args, _| {
        mse::end_of_stream(id_of(vm, args, 0));
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMseEnd", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseDuration", 2, move |vm, _this, args, _| {
        let id = id_of(vm, args, 0);
        mse::set_duration(id, arg_num(vm, args, 1, f64::NAN));
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMseDuration", Value::Object(f));

    let f = host_fn(vm, "__nirvanaMseClose", 1, move |vm, _this, args, _| {
        mse::close(id_of(vm, args, 0));
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaMseClose", Value::Object(f));
}

/// How long a tap counts as user activation (Chrome uses 5 s).
const USER_ACTIVATION_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}
