//! Natives behind the JS DOM prelude (`dom_prelude.js`) and its installation.

use priti12::{ObjRef, Value, Vm};

use crate::dom::DomHandle;
use crate::events::EventTargetId;
use crate::host::{arg, arg_num, arg_str, array, global_get, global_set, host_fn, js_str, node_id};

const DOM_PRELUDE: &str = include_str!("dom_prelude.js");
const CANVAS_PRELUDE: &str = include_str!("canvas_prelude.js");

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
    let h = handle;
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

    if let Err(e) = vm.eval(DOM_PRELUDE) {
        eprintln!("nirvana_js: DOM prelude failed: {e}");
    }
    if std::env::var("NIRVANA_NO_CANVAS").is_err()
        && let Err(e) = vm.eval(CANVAS_PRELUDE)
    {
        eprintln!("nirvana_js: canvas prelude failed: {e}");
    }
}

/// Gives a fresh node wrapper the constructor prototype matching its node type and tag,
/// so `el instanceof HTMLElement` holds and page polyfills reach it.
pub(crate) fn assign_prototype(vm: &mut Vm, element: ObjRef, node_type: i32, tag: Option<&str>) {
    let proto_for = global_get(vm, "__NirvanaProtoFor");
    if !vm.is_callable(&proto_for) {
        return;
    }
    let tag_val = tag.map(js_str).unwrap_or(Value::Undefined);
    if let Ok(Value::Object(proto)) = vm.call(&proto_for, Value::Undefined, &[Value::Number(node_type as f64), tag_val]) {
        let _ = vm.set_proto_of(element, Some(proto));
    }
}
