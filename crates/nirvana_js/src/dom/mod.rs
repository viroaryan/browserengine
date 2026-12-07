//! Modular DOM bindings with per-realm `NodeId -> JsObject` wrapper identity caching.

pub mod document;
pub mod element;
pub mod extras;
pub mod helpers;
pub mod selector;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use boa_engine::{js_string, Context, JsObject, JsValue};
use boa_gc::{Finalize, Trace};
use nirvana_dom::{DomTree, NodeId};

pub use document::init_dom;
pub use element::create_element_object;
pub use helpers::{
    collect_text_content, get_style_property, serialize_inner_html, set_inner_html,
    set_style_property, set_text_content,
};

pub type SharedDom = Rc<RefCell<DomTree>>;

/// Scroll command requested by JavaScript (`window.scrollTo` or `element.scrollIntoView`).
#[derive(Debug, Clone, PartialEq)]
pub enum ScrollIntent {
    Coords(f32, f32),
    Element(NodeId),
}

/// Live computed-style property resolver backed by the engine's `StyleTree`.
pub type ComputedStyleLookup = Rc<dyn Fn(NodeId, &str) -> Option<String>>;

#[derive(Clone, Trace, Finalize)]
pub struct DomHandle {
    #[unsafe_ignore_trace]
    pub dom: SharedDom,
    #[unsafe_ignore_trace]
    pub mutated: Rc<RefCell<bool>>,
    pub events: crate::events::EventRegistry,
    #[unsafe_ignore_trace]
    pub cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
    #[unsafe_ignore_trace]
    pub current_url: Rc<RefCell<String>>,
    /// Per-realm wrapper cache ensuring `getElementById(x) === getElementById(x)`
    /// and preserving JS framework expandos (e.g. React `__reactFiber$...`).
    #[unsafe_ignore_trace]
    pub node_wrappers: Rc<RefCell<HashMap<NodeId, JsObject>>>,
    /// Pending navigation URL triggered by `window.location.href = ...` / `location.assign(...)`.
    #[unsafe_ignore_trace]
    pub pending_navigation: Rc<RefCell<Option<String>>>,
    /// Pending scroll action triggered by `window.scrollTo(...)` or `el.scrollIntoView()`.
    #[unsafe_ignore_trace]
    pub pending_scroll: Rc<RefCell<Option<ScrollIntent>>>,
    /// Document lifecycle readiness (`"loading"`, `"interactive"`, `"complete"`).
    #[unsafe_ignore_trace]
    pub ready_state: Rc<RefCell<String>>,
    /// Layout border-box rects `[x, y, width, height, is_fixed]` in CSS px, populated after layout.
    #[unsafe_ignore_trace]
    pub layout_rects: Rc<RefCell<HashMap<NodeId, [f32; 5]>>>,
    /// Current viewport scroll offset `(scroll_x, scroll_y)` in CSS px.
    #[unsafe_ignore_trace]
    pub scroll_offset: Rc<RefCell<(f32, f32)>>,
    /// Optional live `StyleTree`-backed computed style lookup for `window.getComputedStyle(el)`.
    #[unsafe_ignore_trace]
    pub computed_style_lookup: Rc<RefCell<Option<ComputedStyleLookup>>>,
}

impl DomHandle {
    pub fn new(dom: SharedDom) -> Self {
        Self::new_with_cookies(
            dom,
            Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
            Rc::new(RefCell::new("about:blank".to_string())),
        )
    }

    pub fn new_with_cookies(
        dom: SharedDom,
        cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
        current_url: Rc<RefCell<String>>,
    ) -> Self {
        Self {
            dom,
            mutated: Rc::new(RefCell::new(false)),
            events: crate::events::EventRegistry::new(),
            cookie_jar,
            current_url,
            node_wrappers: Rc::new(RefCell::new(HashMap::new())),
            pending_navigation: Rc::new(RefCell::new(None)),
            pending_scroll: Rc::new(RefCell::new(None)),
            ready_state: Rc::new(RefCell::new("loading".to_string())),
            layout_rects: Rc::new(RefCell::new(HashMap::new())),
            scroll_offset: Rc::new(RefCell::new((0.0, 0.0))),
            computed_style_lookup: Rc::new(RefCell::new(None)),
        }
    }
}

/// Extracts `(capture, once)` from the 3rd `addEventListener` / `removeEventListener` argument.
pub(crate) fn parse_listener_options(arg: &JsValue, ctx: &mut Context) -> (bool, bool) {
    if let Some(b) = arg.as_boolean() {
        return (b, false);
    }
    if let Some(obj) = arg.as_object() {
        let capture = obj
            .get(js_string!("capture"), ctx)
            .ok()
            .is_some_and(|v| v.to_boolean());
        let once = obj
            .get(js_string!("once"), ctx)
            .ok()
            .is_some_and(|v| v.to_boolean());
        return (capture, once);
    }
    (false, false)
}

pub(crate) fn get_node_id_from_this(this: &JsValue, ctx: &mut Context) -> Option<NodeId> {
    let obj = this.as_object()?;
    let val = obj.get(js_string!("__nodeId"), ctx).ok()?;
    let raw = val.as_number()? as u32;
    Some(NodeId::from_raw(raw))
}
