//! `document`, `window` event target, and `location` JS bindings.

use nirvana_dom::{NodeId, NodeType};
use priti12::{ObjRef, Value, Vm};

use crate::dom::element::{wrap, wrap_all};
use crate::dom::helpers::{collect_text_content, set_text_content};
use crate::dom::selector::{collect_matching_descendants, find_descendant};
use crate::dom::{parse_listener_options, DomHandle, ScrollIntent};
use crate::events::EventTargetId;

/// The largest `blob:` or `data:` file a page may hand over to save.
const MAX_SCRIPT_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
use crate::host::{arg, arg_num, arg_str, call_global, dom_exception, eval_cached_prelude, get, global_set, host_fn, js_str, node_id, to_str};

const PROXY_HELPERS: &str = r#"
    // Standard CSS property names, so `'opacity' in el.style` is true as in browsers.
    // Animation libraries (GSAP's CSSPlugin, Velocity, jQuery's vendor-prefix probe) use
    // that check to decide whether a key is a style or a plain property.
    // Built on first use (about 400 names, each camel-cased), not for every page.
    var __cssPropsSet = null;
    function __cssProps() { return __cssPropsSet || (__cssPropsSet = __buildCssProps()); }
    function __buildCssProps() {
        var names = ('align-content align-items align-self all animation animation-composition animation-delay animation-direction ' +
            'animation-duration animation-fill-mode animation-iteration-count animation-name animation-play-state animation-timing-function ' +
            'appearance aspect-ratio backdrop-filter backface-visibility background background-attachment background-blend-mode ' +
            'background-clip background-color background-image background-origin background-position background-position-x ' +
            'background-position-y background-repeat background-size block-size border border-block border-block-color ' +
            'border-block-end border-block-start border-block-style border-block-width border-bottom border-bottom-color ' +
            'border-bottom-left-radius border-bottom-right-radius border-bottom-style border-bottom-width border-collapse ' +
            'border-color border-end-end-radius border-end-start-radius border-image border-image-outset border-image-repeat ' +
            'border-image-slice border-image-source border-image-width border-inline border-inline-color border-inline-end ' +
            'border-inline-start border-inline-style border-inline-width border-left border-left-color border-left-style ' +
            'border-left-width border-radius border-right border-right-color border-right-style border-right-width border-spacing ' +
            'border-start-end-radius border-start-start-radius border-style border-top border-top-color border-top-left-radius ' +
            'border-top-right-radius border-top-style border-top-width border-width bottom box-decoration-break box-shadow ' +
            'box-sizing break-after break-before break-inside caption-side caret-color clear clip clip-path clip-rule color ' +
            'color-scheme column-count column-fill column-gap column-rule column-rule-color column-rule-style column-rule-width ' +
            'column-span column-width columns contain contain-intrinsic-size container container-name container-type content ' +
            'content-visibility counter-increment counter-reset counter-set cursor cx cy d direction display dominant-baseline ' +
            'empty-cells fill fill-opacity fill-rule filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink ' +
            'flex-wrap float flood-color flood-opacity font font-family font-feature-settings font-kerning ' +
            'font-optical-sizing font-size font-size-adjust font-stretch font-style font-synthesis font-variant ' +
            'font-variant-caps font-variant-east-asian font-variant-ligatures font-variant-numeric font-variation-settings ' +
            'font-weight forced-color-adjust gap grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column ' +
            'grid-column-end grid-column-gap grid-column-start grid-gap grid-row grid-row-end grid-row-gap grid-row-start ' +
            'grid-template grid-template-areas grid-template-columns grid-template-rows height hyphens image-rendering ' +
            'inline-size inset inset-block inset-block-end inset-block-start inset-inline inset-inline-end inset-inline-start ' +
            'isolation justify-content justify-items justify-self left letter-spacing lighting-color line-break line-height ' +
            'list-style list-style-image list-style-position list-style-type margin margin-block margin-block-end ' +
            'margin-block-start margin-bottom margin-inline margin-inline-end margin-inline-start margin-left margin-right ' +
            'margin-top marker marker-end marker-mid marker-start mask mask-clip mask-composite mask-image mask-mode mask-origin ' +
            'mask-position mask-repeat mask-size mask-type max-block-size max-height max-inline-size max-width min-block-size ' +
            'min-height min-inline-size min-width mix-blend-mode object-fit object-position offset offset-distance offset-path ' +
            'offset-rotate opacity order orphans outline outline-color outline-offset outline-style outline-width overflow ' +
            'overflow-anchor overflow-clip-margin overflow-wrap overflow-x overflow-y overscroll-behavior overscroll-behavior-x ' +
            'overscroll-behavior-y padding padding-block padding-block-end padding-block-start padding-bottom padding-inline ' +
            'padding-inline-end padding-inline-start padding-left padding-right padding-top page-break-after page-break-before ' +
            'page-break-inside paint-order perspective perspective-origin place-content place-items place-self pointer-events ' +
            'position quotes r resize right rotate row-gap rx ry scale scroll-behavior scroll-margin scroll-margin-bottom ' +
            'scroll-margin-left scroll-margin-right scroll-margin-top scroll-padding scroll-padding-bottom scroll-padding-left ' +
            'scroll-padding-right scroll-padding-top scroll-snap-align scroll-snap-stop scroll-snap-type scrollbar-color ' +
            'scrollbar-gutter scrollbar-width shape-image-threshold shape-margin shape-outside shape-rendering stop-color ' +
            'stop-opacity stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit ' +
            'stroke-opacity stroke-width tab-size table-layout text-align text-align-last text-anchor text-combine-upright ' +
            'text-decoration text-decoration-color text-decoration-line text-decoration-skip-ink text-decoration-style ' +
            'text-decoration-thickness text-emphasis text-emphasis-color text-emphasis-position text-emphasis-style text-indent ' +
            'text-orientation text-overflow text-rendering text-shadow text-transform text-underline-offset ' +
            'text-underline-position text-wrap top touch-action transform transform-box transform-origin transform-style ' +
            'transition transition-behavior transition-delay transition-duration transition-property transition-timing-function ' +
            'translate unicode-bidi user-select vector-effect vertical-align view-transition-name visibility white-space ' +
            'widows width will-change word-break word-spacing word-wrap writing-mode x y z-index zoom ' +
            '-webkit-appearance -webkit-backdrop-filter -webkit-background-clip -webkit-box-orient -webkit-font-smoothing ' +
            '-webkit-line-clamp -webkit-mask -webkit-mask-image -webkit-tap-highlight-color -webkit-text-fill-color ' +
            '-webkit-text-size-adjust -webkit-text-stroke -webkit-text-stroke-color -webkit-text-stroke-width ' +
            '-webkit-transform -webkit-transform-origin -webkit-transition -webkit-user-select').split(' ');
        var set = Object.create(null);
        for (var i = 0; i < names.length; i++) {
            var n = names[i];
            set[n] = true;
            var camel = n.replace(/-([a-z])/g, function (_, c) { return c.toUpperCase(); });
            // `-webkit-foo` is exposed as `webkitFoo` and `WebkitFoo`.
            if (n.charAt(0) === '-') { camel = camel.charAt(0).toLowerCase() + camel.slice(1); set[camel.charAt(0).toUpperCase() + camel.slice(1)] = true; }
            set[camel] = true;
        }
        ['cssText', 'cssFloat', 'length', 'parentRule'].forEach(function (k) { set[k] = true; });
        return set;
    }
    globalThis.__createStyleProxy = function(target, el) {
        var proxy = new Proxy(target, {
            has(t, p) {
                return (typeof p === 'string' && __cssProps()[p] === true) || (p in t);
            },
            get(t, p) {
                if (p === 'length') return t.__styleLength();
                // style[0], style[1]...: the declared longhands in order.
                if (typeof p === 'string' && /^(0|[1-9][0-9]*)$/.test(p)) {
                    var n = t.__styleLength(), i = Number(p);
                    return i < n ? t.item(i) : undefined;
                }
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
        // `el.style = "color: red"` sets the whole inline style, as `cssText` does.
        if (el) {
            Object.defineProperty(el, 'style', {
                get: function () { return proxy; },
                set: function (v) { proxy.cssText = v === null || v === undefined ? '' : String(v); },
                enumerable: true,
                configurable: true
            });
        }
        return proxy;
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

/// A native property setter: it gets the VM, the DOM handle and the assigned value.
type Setter = Box<dyn Fn(&mut Vm, &DomHandle, &[Value]) -> Result<Value, Value>>;
/// Defines an accessor on `obj` whose getter (and optional setter) receive the handle.
fn accessor<G>(vm: &mut Vm, obj: ObjRef, handle: &DomHandle, name: &str, get: G, set: Option<Setter>)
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

fn first_element(handle: &DomHandle, mut pred: impl FnMut(&nirvana_dom::DomTree, NodeId) -> bool) -> Option<NodeId> {
    let dom = handle.dom.borrow();
    find_descendant(&dom, dom.root_id(), |n| pred(&dom, n))
}

fn all_elements(handle: &DomHandle, mut pred: impl FnMut(&nirvana_dom::DomTree, NodeId) -> bool) -> Vec<NodeId> {
    let dom = handle.dom.borrow();
    collect_matching_descendants(&dom, dom.root_id(), |n| pred(&dom, n))
}

fn is_tag(dom: &nirvana_dom::DomTree, n: NodeId, tag: &str) -> bool {
    dom.node_type(n) == Some(NodeType::Element) && dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case(tag))
}

pub fn init_dom(vm: &mut Vm, handle: DomHandle) -> Result<(), String> {
    let global = vm.global;
    global_set(vm, "window", Value::Object(global));
    global_set(vm, "self", Value::Object(global));
    eval_cached_prelude!(vm, PROXY_HELPERS, "nirvana:proxy_helpers")?;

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
            let target = clamp_page_scroll(&h, x, y);
            *h.pending_scroll.borrow_mut() = Some(ScrollIntent::Coords(target.0, target.1));
            // Scripts read `scrollY` right after `scrollTo`, before the engine scrolls.
            *h.scroll_offset.borrow_mut() = target;
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "scrollTo", Value::Object(scroll));
    global_set(vm, "scroll", Value::Object(scroll));
    let h = handle.clone();
    let scroll_by = host_fn(vm, "scrollBy", 2, move |vm, _this, args, _| {
        let a0 = arg(args, 0);
        let (dx, dy) = if a0.as_object().is_some() {
            let num = |v: Value| if let Value::Number(n) = v { n } else { 0.0 };
            let left = get(vm, &a0, "left");
            let top = get(vm, &a0, "top");
            (num(left) as f32, num(top) as f32)
        } else {
            (arg_num(vm, args, 0, 0.0) as f32, arg_num(vm, args, 1, 0.0) as f32)
        };
        if dx.is_finite() && dy.is_finite() {
            let (sx, sy) = *h.scroll_offset.borrow();
            let target = clamp_page_scroll(&h, sx + dx, sy + dy);
            *h.pending_scroll.borrow_mut() = Some(ScrollIntent::Coords(target.0, target.1));
            *h.scroll_offset.borrow_mut() = target;
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "scrollBy", Value::Object(scroll_by));
    let h = handle.clone();
    let page_scroll = host_fn(vm, "__nirvanaPageScroll", 0, move |vm, _this, _args, _| {
        let (x, y) = *h.scroll_offset.borrow();
        Ok(crate::host::array(vm, vec![Value::Number(f64::from(x)), Value::Number(f64::from(y))]))
    });
    global_set(vm, "__nirvanaPageScroll", Value::Object(page_scroll));
    // Focus lives in the DOM's element state (what `:focus` matches and what the engine
    // shows the caret in): `__nirvanaFocused()` reads it, `__nirvanaSetFocused(node|null)`
    // moves it. The engine adopts a focus change made here on its next frame.
    let h = handle.clone();
    let focused = host_fn(vm, "__nirvanaFocused", 0, move |vm, _this, _args, _| {
        let id = h.dom.borrow().element_state().focused;
        let live = id.filter(|&n| h.dom.borrow().get_node(n).is_some());
        wrap(vm, &h, live)
    });
    global_set(vm, "__nirvanaFocused", Value::Object(focused));
    let h = handle.clone();
    let set_focused = host_fn(vm, "__nirvanaSetFocused", 1, move |vm, _this, args, _| {
        let a0 = arg(args, 0);
        let id = if a0.is_nullish() { None } else { node_id(vm, &a0) };
        let mut dom = h.dom.borrow_mut();
        let mut st = dom.element_state();
        st.focused = id;
        dom.set_element_state(st);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetFocused", Value::Object(set_focused));
    crate::dom::editing::install(vm, &handle);
    // `form.submit()` / `requestSubmit()` with `method=post`: the engine navigates to the
    // URL and sends the entries as the request body.
    let h = handle.clone();
    let submit_post = host_fn(vm, "__nirvanaSubmitPost", 3, move |vm, _this, args, _| {
        let url = arg_str(vm, args, 0)?;
        let enctype = arg_str(vm, args, 1)?;
        let list = arg(args, 2);
        let mut entries = Vec::new();
        if let Value::Object(_) = list {
            let len = get(vm, &list, "length");
            let n = if let Value::Number(x) = len { x.max(0.0) as usize } else { 0 };
            for i in 0..n.min(100_000) {
                let pair = get(vm, &list, &i.to_string());
                let kv = get(vm, &pair, "0");
                let k = to_str(vm, &kv)?;
                let vv = get(vm, &pair, "1");
                // A File (or Blob) entry keeps its bytes for a multipart body.
                let bytes = get(vm, &vv, "_u8");
                let value = match priti12::typed_array::bytes_of(vm, &bytes) {
                    Some(data) if vv.as_object().is_some() => {
                        let name_v = get(vm, &vv, "name");
                        let name = if name_v.is_undefined() { "blob".to_string() } else { to_str(vm, &name_v)? };
                        let type_v = get(vm, &vv, "type");
                        let mime = if type_v.is_undefined() { String::new() } else { to_str(vm, &type_v)? };
                        let lm = match get(vm, &vv, "lastModified") {
                            Value::Number(n) => n,
                            _ => 0.0,
                        };
                        nirvana_dom::FormValue::File(std::sync::Arc::new(nirvana_dom::FileData {
                            name,
                            mime,
                            last_modified: lm,
                            bytes: std::sync::Arc::from(data),
                        }))
                    }
                    _ => nirvana_dom::FormValue::Text(to_str(vm, &vv)?),
                };
                entries.push((k, value));
            }
        }
        *h.pending_form_post.borrow_mut() = Some(crate::dom::FormPost { url: url.clone(), enctype, entries });
        *h.pending_navigation.borrow_mut() = Some(url);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSubmitPost", Value::Object(submit_post));
    let h = handle.clone();
    // `__nirvanaDownload(href, name)`: a link with a `download` attribute was activated.
    // A `blob:` or `data:` address is read now (pages revoke the blob straight after the
    // click); other addresses are left for the embedder to fetch.
    let download = host_fn(vm, "__nirvanaDownload", 2, move |vm, _this, args, _| {
        let url = to_str(vm, &arg(args, 0))?;
        let name_v = arg(args, 1);
        let name = if name_v.is_nullish() { String::new() } else { to_str(vm, &name_v)? };
        let lower = url.trim_start().to_ascii_lowercase();
        let data = if lower.starts_with("blob:") {
            let f = crate::host::global_get(vm, "__nirvanaBlobFor");
            if !vm.is_callable(&f) {
                return Ok(Value::Bool(false));
            }
            let blob = vm.call(&f, Value::Undefined, &[js_str(&url)])?;
            if blob.as_object().is_none() {
                return Ok(Value::Bool(false));
            }
            let u8 = get(vm, &blob, "_u8");
            let bytes = match priti12::typed_array::bytes_of(vm, &u8) {
                Some(b) => b,
                None => {
                    // A Blob made from strings only keeps its text.
                    let t = get(vm, &blob, "_text");
                    if t.is_nullish() {
                        return Ok(Value::Bool(false));
                    }
                    to_str(vm, &t)?.into_bytes()
                }
            };
            let type_v = get(vm, &blob, "type");
            let mime = if type_v.is_nullish() { String::new() } else { to_str(vm, &type_v)? };
            Some((bytes, mime))
        } else if lower.starts_with("data:") {
            match nirvana_net::handler::process_data_url(&url.trim_start()[5..]) {
                Ok((bytes, mime)) => Some((bytes, mime)),
                Err(_) => return Ok(Value::Bool(false)),
            }
        } else {
            None
        };
        if data.as_ref().is_some_and(|(b, _)| b.len() > MAX_SCRIPT_DOWNLOAD_BYTES) {
            return Ok(Value::Bool(false));
        }
        let mut pending = h.pending_downloads.borrow_mut();
        if pending.len() >= 8 {
            return Ok(Value::Bool(false));
        }
        pending.push(crate::dom::ScriptDownload { url, name, data });
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaDownload", Value::Object(download));
    let h = handle.clone();
    let viewport = host_fn(vm, "__nirvanaViewport", 0, move |vm, _this, _args, _| {
        let (w, hgt) = h.viewport.get();
        Ok(crate::host::array(vm, vec![Value::Number(f64::from(w)), Value::Number(f64::from(hgt))]))
    });
    global_set(vm, "__nirvanaViewport", Value::Object(viewport));

    // Element scrolling: `[scrollLeft, scrollTop, clientWidth, clientHeight, scrollWidth,
    // scrollHeight, clips]` of an element, and setting its scroll offset (clamped like browsers).
    let h = handle.clone();
    let el_scroll = host_fn(vm, "__nirvanaElScroll", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Null) };
        h.flush_layout(super::FlushKind::Layout);
        // `null` when the element has no box (not laid out yet, or `display: none`).
        let Some([cw, ch, sw, sh, clips]) = h.scroll_metrics.borrow().get(&id).copied() else {
            return Ok(Value::Null);
        };
        let (sl, st) = h.element_scroll.borrow().get(&id).copied().unwrap_or((0.0, 0.0));
        let items = [sl, st, cw, ch, sw, sh, clips].iter().map(|v| Value::Number(f64::from(*v))).collect();
        Ok(crate::host::array(vm, items))
    });
    global_set(vm, "__nirvanaElScroll", Value::Object(el_scroll));
    // `__nirvanaHitTest(x, y)`: the elements painted at viewport point (x, y), topmost
    // first, after bringing layout up to date (`elementsFromPoint`).
    let h = handle.clone();
    let hit = host_fn(vm, "__nirvanaHitTest", 2, move |vm, _this, args, _| {
        let (x, y) = (arg_num(vm, args, 0, f64::NAN), arg_num(vm, args, 1, f64::NAN));
        if !(x.is_finite() && y.is_finite()) {
            return crate::dom::element::wrap_all(vm, &h, Vec::new());
        }
        let ids = h.elements_at(x as f32, y as f32);
        crate::dom::element::wrap_all(vm, &h, ids)
    });
    global_set(vm, "__nirvanaHitTest", Value::Object(hit));
    // `[naturalWidth, naturalHeight]` of a loaded `<img>`, or `null` before it has loaded.
    let h = handle.clone();
    let img_natural = host_fn(vm, "__nirvanaImgNatural", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Null) };
        let Some((w, hh)) = h.image_natural.borrow().get(&id).copied() else {
            return Ok(Value::Null);
        };
        Ok(crate::host::array(vm, vec![Value::Number(f64::from(w)), Value::Number(f64::from(hh))]))
    });
    global_set(vm, "__nirvanaImgNatural", Value::Object(img_natural));
    // Whether an `<img>`'s source failed to load or decode.
    let h = handle.clone();
    let img_broken = host_fn(vm, "__nirvanaImgBroken", 1, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        Ok(Value::Bool(h.image_broken.borrow().contains(&id)))
    });
    global_set(vm, "__nirvanaImgBroken", Value::Object(img_broken));
    let h = handle.clone();
    let set_el_scroll = host_fn(vm, "__nirvanaSetElScroll", 3, move |vm, _this, args, _| {
        let Some(id) = node_id(vm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
        h.flush_layout(super::FlushKind::Layout);
        let cur = h.element_scroll.borrow().get(&id).copied().unwrap_or((0.0, 0.0));
        // Before the element has a box, keep the offset as asked: the engine clamps it
        // against the first layout, as a browser's forced layout would.
        let [cw, ch, sw, sh, _] = h.scroll_metrics.borrow().get(&id).copied().unwrap_or([0.0, 0.0, f32::INFINITY, f32::INFINITY, 0.0]);
        let (ax, ay) = (arg_num(vm, args, 1, f64::NAN), arg_num(vm, args, 2, f64::NAN));
        let pick = |v: f64, keep: f32, max: f32| {
            let v = if v.is_finite() { v as f32 } else { keep };
            v.clamp(0.0, max.max(0.0))
        };
        let next = (pick(ax, cur.0, sw - cw), pick(ay, cur.1, sh - ch));
        if next != cur {
            h.element_scroll.borrow_mut().insert(id, next);
            h.element_scroll_dirty.set(true);
        }
        Ok(Value::Bool(next != cur))
    });
    global_set(vm, "__nirvanaSetElScroll", Value::Object(set_el_scroll));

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
        let compiled = crate::dom::selector::compile_selector(vm, args)?;
        let found = first_element(h, |dom, n| compiled.matches_in(dom, n, None));
        wrap(vm, h, found)
    });
    method(vm, d, &handle, "querySelectorAll", 1, |vm, h, args| {
        let compiled = crate::dom::selector::compile_selector(vm, args)?;
        let ids = all_elements(h, |dom, n| compiled.matches_in(dom, n, None));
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
        if !nirvana_dom::names::is_valid_element_local_name(&tag) {
            return Err(dom_exception(vm, "InvalidCharacterError", &format!("'{tag}' is not a valid element name.")));
        }
        let n = h.dom.borrow_mut().create_element(&tag);
        wrap(vm, h, Some(n))
    });
    method(vm, d, &handle, "createElementNS", 2, |vm, h, args| {
        use nirvana_dom::names::{NameContext, validate_and_extract};
        let ns_uri = match arg(args, 0) {
            Value::Null | Value::Undefined => None,
            _ => Some(arg_str(vm, args, 0)?),
        };
        let qualified = arg_str(vm, args, 1)?;
        let name = match validate_and_extract(ns_uri.as_deref(), &qualified, NameContext::Element) {
            Ok(n) => n,
            Err(e) => {
                return Err(dom_exception(vm, e.exception_name(), &format!("'{qualified}' is not a valid qualified name here.")));
            }
        };
        let n = h.dom.borrow_mut().create_element_qualified(&name);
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
            let title = find_descendant(&dom, dom.root_id(), |n| is_tag(&dom, n, "title"));
            // HTML: strip and collapse ASCII whitespace.
            let raw = title.map(|n| collect_text_content(&dom, n)).unwrap_or_default();
            Ok(js_str(&raw.split_ascii_whitespace().collect::<Vec<_>>().join(" ")))
        },
        Some(Box::new(|vm, h, args| {
            let text = arg_str(vm, args, 0)?;
            let title = first_element(h, |dom, n| is_tag(dom, n, "title"));
            let title = title.or_else(|| {
                // No `<title>` yet: one is added to `<head>` (HTML "document.title" setter).
                let head = first_element(h, |dom, n| is_tag(dom, n, "head"))?;
                let mut dom = h.dom.borrow_mut();
                let t = dom.create_element("title");
                dom.append_child(head, t).ok()?;
                Some(t)
            });
            if let Some(n) = title {
                set_text_content(&mut h.dom.borrow_mut(), n, &text);
                *h.mutated.borrow_mut() = true;
            }
            Ok(Value::Undefined)
        })),
    );
    // DOM §4.5: the document element is the document's element child, whatever its tag.
    accessor(vm, d, &handle, "documentElement", |vm, h| {
        let found = {
            let dom = h.dom.borrow();
            dom.children(dom.root_id())
                .into_iter()
                .find(|&c| dom.node_type(c) == Some(NodeType::Element) && dom.tag_name(c) != Some("__fragment__"))
        };
        wrap(vm, h, found)
    }, None);
    for (prop, tag) in [("body", "body"), ("head", "head")] {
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
                if let Some(mut cookie) = nirvana_net::cookie::parse_set_cookie(
                    &header,
                    domain,
                    nirvana_net::cookie::default_cookie_path(path),
                ) {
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
        // A pseudo-element (third argument, `before` / `after` / ...) is looked up under
        // a `::name|property` key.
        let pseudo = match args.get(2) {
            Some(v @ Value::String(_)) => to_str(vm, v).unwrap_or_default(),
            _ => String::new(),
        };
        // Sizes, margins, paddings and insets resolve to used pixels, which need layout.
        let boxed_pseudo = pseudo.is_empty() || pseudo == "before" || pseudo == "after";
        let kind = if boxed_pseudo && is_layout_dependent_property(&prop) {
            super::FlushKind::Layout
        } else {
            super::FlushKind::Style
        };
        h.flush_layout(kind);
        let key = if pseudo.is_empty() { prop } else { format!("::{pseudo}|{prop}") };
        let lookup = h.computed_style_lookup.borrow().clone();
        if let Some(lookup) = lookup
            && let Some(val) = lookup(nid, &key)
        {
            return Ok(js_str(&val));
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaComputedStyleProp", Value::Object(computed));
    // `__nirvanaAnim(op, ...args)`: the engine's animation timeline. A DOM node argument
    // goes over as its node id. `undefined` when no engine timeline is connected.
    let h = handle.clone();
    let anim = host_fn(vm, "__nirvanaAnim", 6, move |vm, _this, args, _| {
        let Some(host) = h.animation_host.borrow().clone() else { return Ok(Value::Undefined) };
        let op = to_str(vm, &arg(args, 0))?;
        let mut rest = Vec::with_capacity(args.len().saturating_sub(1));
        for v in args.iter().skip(1) {
            let s = match node_id(vm, v) {
                Some(n) => n.raw().to_string(),
                None => match v {
                    Value::Undefined | Value::Null => String::new(),
                    _ => to_str(vm, v)?,
                },
            };
            rest.push(s);
        }
        Ok(js_str(&host(&op, &rest)))
    });
    global_set(vm, "__nirvanaAnim", Value::Object(anim));
    let h = handle.clone();
    let node_by_id = host_fn(vm, "__nirvanaNodeById", 1, move |vm, _this, args, _| {
        let n = arg_num(vm, args, 0, -1.0);
        if n.is_nan() || n < 0.0 {
            return Ok(Value::Null);
        }
        let id = NodeId::from_raw(n as u32);
        if h.dom.borrow().get_node(id).is_none() {
            return Ok(Value::Null);
        }
        wrap(vm, &h, Some(id))
    });
    global_set(vm, "__nirvanaNodeById", Value::Object(node_by_id));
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
    // Setters go through the session history in the DOM prelude (`__nirvanaLocationSet`),
    // which moves to a fragment in place and navigates for anything else.
    let set_part = |prop: &'static str| -> Setter {
        Box::new(move |vm, h, args| {
            let value = arg_str(vm, args, 0)?;
            match call_global(vm, "__nirvanaLocationSet", &[js_str(prop), js_str(&value)]) {
                Some(r) => r.map(|_| Value::Undefined),
                None => {
                    if prop == "href" && !value.trim().is_empty() {
                        *h.pending_navigation.borrow_mut() = Some(value);
                    }
                    Ok(Value::Undefined)
                }
            }
        })
    };
    accessor(vm, l, handle, "href", move |_vm, h| Ok(js_str(&url_of(h))), Some(set_part("href")));
    accessor(vm, l, handle, "pathname", move |_vm, h| {
        let path = nirvana_url::Url::parse(&url_of(h)).map(|p| p.path().to_string()).unwrap_or_else(|_| "/".into());
        Ok(js_str(&path))
    }, Some(set_part("pathname")));
    accessor(vm, l, handle, "hostname", move |_vm, h| {
        let host = nirvana_url::Url::parse(&url_of(h)).ok().and_then(|p| p.host().map(str::to_string)).unwrap_or_default();
        Ok(js_str(&host))
    }, Some(set_part("hostname")));
    // `host` and `port` leave out the scheme's default port.
    let explicit_port = |u: &str| -> Option<u16> {
        let p = nirvana_url::Url::parse(u).ok()?;
        let default = match p.scheme() {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            "ftp" => 21,
            _ => 0,
        };
        (p.port() != 0 && p.port() != default).then_some(p.port())
    };
    accessor(vm, l, handle, "host", move |_vm, h| {
        let u = url_of(h);
        let host = nirvana_url::Url::parse(&u).ok().and_then(|p| p.host().map(str::to_string)).unwrap_or_default();
        Ok(js_str(&match explicit_port(&u) {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }))
    }, Some(set_part("host")));
    accessor(vm, l, handle, "port", move |_vm, h| {
        Ok(js_str(&explicit_port(&url_of(h)).map(|p| p.to_string()).unwrap_or_default()))
    }, Some(set_part("port")));
    accessor(vm, l, handle, "hash", move |_vm, h| {
        let u = url_of(h);
        Ok(js_str(&u.split_once('#').map(|(_, f)| if f.is_empty() { String::new() } else { format!("#{f}") }).unwrap_or_default()))
    }, Some(set_part("hash")));
    accessor(vm, l, handle, "search", move |_vm, h| {
        let u = url_of(h);
        let before_hash = u.split('#').next().unwrap_or(&u);
        Ok(js_str(&before_hash.split_once('?').map(|(_, q)| if q.is_empty() { String::new() } else { format!("?{q}") }).unwrap_or_default()))
    }, Some(set_part("search")));
    accessor(vm, l, handle, "origin", move |_vm, h| {
        let origin = nirvana_url::Url::parse(&url_of(h))
            .map(|p| nirvana_net::security::Origin::from_url(&p).storage_key())
            .unwrap_or_else(|_| "null".into());
        Ok(js_str(&origin))
    }, None);
    accessor(vm, l, handle, "protocol", move |_vm, h| {
        let u = url_of(h);
        Ok(js_str(&u.split_once(':').map(|(s, _)| format!("{s}:")).unwrap_or_else(|| "https:".into())))
    }, Some(set_part("protocol")));
    let via_history = |kind: &'static str| {
        move |vm: &mut Vm, h: &DomHandle, args: &[Value]| -> Result<Value, Value> {
            let value = arg_str(vm, args, 0)?;
            match call_global(vm, "__nirvanaLocationSet", &[js_str(kind), js_str(&value)]) {
                Some(r) => r.map(|_| Value::Undefined),
                None => navigate(vm, h, args),
            }
        }
    };
    method(vm, l, handle, "assign", 1, via_history("assign"));
    method(vm, l, handle, "replace", 1, via_history("replace"));
    method(vm, l, handle, "reload", 0, |_vm, h, _args| {
        let cur = h.current_url.borrow().clone();
        *h.pending_navigation.borrow_mut() = Some(cur);
        Ok(Value::Undefined)
    });
    method(vm, l, handle, "toString", 0, move |_vm, h, _args| Ok(js_str(&url_of(h))));
    vm.add_host_root(l);
    l
}

/// The `<html>` element, whose scroll metrics describe the viewport and the page.
fn document_element(dom: &nirvana_dom::DomTree) -> Option<NodeId> {
    let root = dom.root_id();
    dom.children(root)
        .iter()
        .copied()
        .find(|&c| dom.node_type(c) == Some(NodeType::Element))
}

/// Clamps a page scroll target to `0..=page extent - viewport`, when the page has been laid out.
fn clamp_page_scroll(h: &DomHandle, x: f32, y: f32) -> (f32, f32) {
    h.flush_layout(super::FlushKind::Layout);
    let metrics = {
        let dom = h.dom.borrow();
        document_element(&dom).and_then(|html| h.scroll_metrics.borrow().get(&html).copied())
    };
    match metrics {
        Some([cw, ch, sw, sh, _]) if sw > 0.0 && sh > 0.0 => {
            (x.clamp(0.0, (sw - cw).max(0.0)), y.clamp(0.0, (sh - ch).max(0.0)))
        }
        _ => (x.max(0.0), y.max(0.0)),
    }
}

/// The properties whose `getComputedStyle` value is the used value from layout (CSSOM
/// §9 resolved values), so reading one forces a layout rather than only a restyle.
pub(crate) fn is_layout_dependent_property(prop: &str) -> bool {
    matches!(
        prop,
        "width"
            | "height"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "top"
            | "right"
            | "bottom"
            | "left"
    )
}
