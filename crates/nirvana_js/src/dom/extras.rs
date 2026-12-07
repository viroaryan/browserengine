//! Natives behind the JS DOM prelude (`dom_prelude.js`) and its installation.

use boa_engine::{
    js_string, native_function::NativeFunction, object::builtins::JsArray, Context, JsArgs,
    JsObject, JsValue, Source,
};

use crate::dom::{get_node_id_from_this, DomHandle};
use crate::events::EventTargetId;

const DOM_PRELUDE: &str = include_str!("dom_prelude.js");
const CANVAS_PRELUDE: &str = include_str!("canvas_prelude.js");

fn event_target_of(value: &JsValue, ctx: &mut Context) -> Option<EventTargetId> {
    let obj = value.as_object()?;
    let global = ctx.global_object();
    if JsObject::equals(&obj, &global) {
        return Some(EventTargetId::Window);
    }
    if let Some(doc) = global.get(js_string!("document"), ctx).ok().and_then(|d| d.as_object())
        && JsObject::equals(&obj, &doc)
    {
        return Some(EventTargetId::Document);
    }
    get_node_id_from_this(value, ctx).map(EventTargetId::Node)
}

/// Installs the natives and evaluates the DOM prelude. Call once `document` exists.
pub fn install_dom_extras(context: &mut Context, handle: DomHandle) {
    // __nirvanaTakeListeners(target, type, capture?) -> [callback...] (drops `once` entries)
    let take = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let Some(target) = event_target_of(args.get_or_undefined(0), ctx) else {
                return Ok(JsArray::new(ctx)?.into());
            };
            let ty = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let capture = args.get_or_undefined(2).as_boolean();
            let list = handle.events.take_phase_listeners(target, &ty, capture);
            Ok(JsArray::from_iter(list.into_iter().map(JsValue::from), ctx).into())
        },
        handle.clone(),
    );
    // __nirvanaAttrNames(el) -> [name...]
    let names = NativeFunction::from_copy_closure_with_captures(
        |_this, args, handle, ctx| {
            let Some(id) = get_node_id_from_this(args.get_or_undefined(0), ctx) else {
                return Ok(JsArray::new(ctx)?.into());
            };
            let list: Vec<JsValue> = {
                let dom = handle.dom.borrow();
                match dom.get_node(id).map(|n| &n.data) {
                    Some(nirvana_dom::NodeData::Element(data)) => data
                        .attributes
                        .iter()
                        .map(|(k, _)| js_string!(k.as_str()).into())
                        .collect(),
                    _ => Vec::new(),
                }
            };
            Ok(JsArray::from_iter(list, ctx).into())
        },
        handle,
    );
    let realm = context.realm().clone();
    let global = context.global_object();
    let _ = global.set(js_string!("__nirvanaTakeListeners"), take.to_js_function(&realm), false, context);
    let _ = global.set(js_string!("__nirvanaAttrNames"), names.to_js_function(&realm), false, context);
    // __nirvanaMeasureText(family, weight, italic, sizePx, text) -> advance width in px
    let measure = NativeFunction::from_fn_ptr(|_this, args, ctx| {
        let family = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let weight = args.get_or_undefined(1).to_number(ctx)?.clamp(100.0, 900.0) as u16;
        let italic = args.get_or_undefined(2).to_boolean();
        let size = args.get_or_undefined(3).to_number(ctx)? as f32;
        let text = args.get_or_undefined(4).to_string(ctx)?.to_std_string_escaped();
        if !(size.is_finite() && size > 0.0) || text.is_empty() {
            return Ok(JsValue::from(0));
        }
        let families: Vec<String> = family
            .split(',')
            .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
            .filter(|f| !f.is_empty())
            .collect();
        let font = nirvana_font::resolve_font(&families, weight, italic);
        Ok(JsValue::from(nirvana_font::measure_run(&font, &text, size, 0.0) as f64))
    });
    let _ = global.set(js_string!("__nirvanaMeasureText"), measure.to_js_function(&realm), false, context);
    if let Err(e) = context.eval(Source::from_bytes(DOM_PRELUDE.as_bytes())) {
        eprintln!("nirvana_js: DOM prelude failed: {e}");
    }
    if std::env::var("NIRVANA_NO_CANVAS").is_err() && let Err(e) = context.eval(Source::from_bytes(CANVAS_PRELUDE.as_bytes())) {
        eprintln!("nirvana_js: canvas prelude failed: {e}");
    }
}

/// Gives a fresh node wrapper the constructor prototype matching its node type and tag,
/// so `el instanceof HTMLElement` holds and page polyfills reach it.
pub(crate) fn assign_prototype(
    context: &mut Context,
    element: &JsObject,
    node_type: i32,
    tag: Option<&str>,
) {
    let global = context.global_object();
    let Some(proto_for) = global
        .get(js_string!("__NirvanaProtoFor"), context)
        .ok()
        .and_then(|v| v.as_callable())
    else {
        return;
    };
    let tag_val: JsValue = tag.map(|t| js_string!(t).into()).unwrap_or(JsValue::undefined());
    if let Ok(proto) = proto_for.call(&JsValue::undefined(), &[node_type.into(), tag_val], context)
        && let Some(proto) = proto.as_object()
    {
        element.set_prototype(Some(proto.clone()));
    }
}
