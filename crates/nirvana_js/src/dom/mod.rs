//! Modular DOM bindings with per-realm `NodeId -> JsObject` wrapper identity caching.

pub mod document;
pub mod element;
pub mod extras;
pub mod css_serialize;
pub mod helpers;
pub mod named;
pub mod selector;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use nirvana_dom::{DomTree, NodeId};
use priti12::{ObjRef, Value, Vm};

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

/// The engine's animation timeline, for the Web Animations API: an operation name and
/// string arguments in, a string (JSON or an id) out. See `nirvana_style::web_animations`.
pub type AnimationHost = Rc<dyn Fn(&str, &[String]) -> String>;

#[derive(Clone)]
pub struct DomHandle {
    pub dom: SharedDom,
    pub mutated: Rc<RefCell<bool>>,
    /// Monotonic DOM-mutation generation, used by live NodeList/HTMLCollection proxies to cache.
    pub dom_version: Rc<Cell<u64>>,
    pub events: crate::events::EventRegistry,
    pub cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
    pub current_url: Rc<RefCell<String>>,
    /// Per-realm wrapper cache ensuring `getElementById(x) === getElementById(x)`
    /// and preserving JS framework expandos (e.g. React `__reactFiber$...`).
    pub node_wrappers: Rc<RefCell<HashMap<NodeId, ObjRef>>>,
    /// Native methods shared by every node wrapper, built on first use.
    pub(crate) natives: Rc<RefCell<Option<Rc<element::NodeNatives>>>>,
    /// Pending navigation URL triggered by `window.location.href = ...` / `location.assign(...)`.
    pub pending_navigation: Rc<RefCell<Option<String>>>,
    /// Pending scroll action triggered by `window.scrollTo(...)` or `el.scrollIntoView()`.
    pub pending_scroll: Rc<RefCell<Option<ScrollIntent>>>,
    /// Document lifecycle readiness (`"loading"`, `"interactive"`, `"complete"`).
    pub ready_state: Rc<RefCell<String>>,
    /// Layout border-box rects `[x, y, width, height, is_fixed]` in CSS px, populated after layout.
    pub layout_rects: Rc<RefCell<HashMap<NodeId, [f32; 5]>>>,
    /// Sticky boxes inside element scrollers: node to (scroller, constraint at zero
    /// scroll), so geometry reads follow the scroll offsets current when they run.
    pub sticky_boxes: Rc<RefCell<HashMap<NodeId, (NodeId, nirvana_core::sticky::StickyBox)>>>,
    /// Current viewport scroll offset `(scroll_x, scroll_y)` in CSS px.
    pub scroll_offset: Rc<RefCell<(f32, f32)>>,
    /// The layout viewport `(width, height)` in CSS px: `innerWidth` / `innerHeight`.
    pub viewport: Rc<Cell<(f32, f32)>>,
    /// Scroll offsets `(left, top)` of element scroll containers, in CSS px.
    pub element_scroll: Rc<RefCell<HashMap<NodeId, (f32, f32)>>>,
    /// `[client_width, client_height, scroll_width, scroll_height, clips]` per laid-out
    /// element; `clips` is 1 when the element clips its overflow (a scroll container).
    pub scroll_metrics: Rc<RefCell<HashMap<NodeId, [f32; 5]>>>,
    /// Natural `(width, height)` of each loaded `<img>`, for `naturalWidth`/`naturalHeight`.
    pub image_natural: Rc<RefCell<HashMap<NodeId, (f32, f32)>>>,
    /// Set when a script changed an element's scroll offset since the engine last looked.
    pub element_scroll_dirty: Rc<Cell<bool>>,
    /// Optional live `StyleTree`-backed computed style lookup for `window.getComputedStyle(el)`.
    pub computed_style_lookup: Rc<RefCell<Option<ComputedStyleLookup>>>,
    /// The engine's animation timeline, once the engine installs it.
    pub animation_host: Rc<RefCell<Option<AnimationHost>>>,
    /// Backing `DocumentFragment` nodes for `<template>.content`, cloned deeply by `cloneNode(true)`.
    pub template_contents: Rc<RefCell<HashMap<NodeId, NodeId>>>,
    /// Names the WindowProperties object currently exposes (`window.someId`).
    pub named: Rc<named::NamedProps>,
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
            dom_version: Rc::new(Cell::new(1)),
            events: crate::events::EventRegistry::new(),
            cookie_jar,
            current_url,
            node_wrappers: Rc::new(RefCell::new(HashMap::new())),
            natives: Rc::new(RefCell::new(None)),
            pending_navigation: Rc::new(RefCell::new(None)),
            pending_scroll: Rc::new(RefCell::new(None)),
            ready_state: Rc::new(RefCell::new("loading".to_string())),
            layout_rects: Rc::new(RefCell::new(HashMap::new())),
            sticky_boxes: Rc::new(RefCell::new(HashMap::new())),
            scroll_offset: Rc::new(RefCell::new((0.0, 0.0))),
            viewport: Rc::new(Cell::new((392.0, 844.0))),
            element_scroll: Rc::new(RefCell::new(HashMap::new())),
            scroll_metrics: Rc::new(RefCell::new(HashMap::new())),
            image_natural: Rc::new(RefCell::new(HashMap::new())),
            element_scroll_dirty: Rc::new(Cell::new(false)),
            computed_style_lookup: Rc::new(RefCell::new(None)),
            animation_host: Rc::new(RefCell::new(None)),
            template_contents: Rc::new(RefCell::new(HashMap::new())),
            named: Rc::new(named::NamedProps::default()),
        }
    }
}

impl DomHandle {
    /// Every JS object this handle keeps alive: node wrappers and shared natives.
    pub(crate) fn roots(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.node_wrappers.borrow().values().copied());
        if let Some(n) = self.natives.borrow().as_ref() {
            out.extend(n.all());
        }
        self.events.roots(out);
    }
}

/// Extracts `(capture, once)` from the 3rd `addEventListener` / `removeEventListener` argument.
pub(crate) fn parse_listener_options(vm: &mut Vm, arg: &Value) -> (bool, bool) {
    match arg {
        Value::Bool(b) => (*b, false),
        Value::Object(_) => {
            let capture = crate::host::get(vm, arg, "capture").truthy();
            let once = crate::host::get(vm, arg, "once").truthy();
            (capture, once)
        }
        _ => (false, false),
    }
}
