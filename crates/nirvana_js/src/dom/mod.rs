//! Modular DOM bindings with per-realm `NodeId -> JsObject` wrapper identity caching.

pub mod document;
pub(crate) mod editing;
pub mod element;
pub mod extras;
pub mod range;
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

/// How much of the rendering pipeline a script read needs brought up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushKind {
    /// Computed styles only (`getComputedStyle`).
    Style,
    /// Styles and box geometry (`getBoundingClientRect`, `offsetWidth`, `scrollHeight`).
    Layout,
}

/// What a forced style or layout pass hands to scripts. Fields left `None` keep the
/// geometry from the last pass (a style flush leaves the boxes alone).
#[derive(Default)]
pub struct LayoutSnapshot {
    /// Border boxes `[x, y, width, height, is_fixed]`, as in [`DomHandle::layout_rects`].
    pub rects: Option<HashMap<NodeId, [f32; 5]>>,
    /// Sticky boxes inside element scrollers, as in [`DomHandle::sticky_boxes`].
    pub sticky: Option<HashMap<NodeId, (NodeId, nirvana_core::sticky::StickyBox)>>,
    /// Scroll metrics, as in [`DomHandle::scroll_metrics`].
    pub metrics: Option<HashMap<NodeId, [f32; 5]>>,
    /// The computed style lookup of the fresh style pass.
    pub computed_style: Option<ComputedStyleLookup>,
    /// Hit testing over the fresh layout.
    pub hit_tester: Option<HitTester>,
    /// Where the fresh layout put each character of text.
    pub text_layout: Option<TextLayoutRef>,
}

/// Where layout put the characters of Text nodes, in page coordinates (CSS px, before
/// any scrolling). Offsets are character (Unicode scalar) offsets into a node's data;
/// the DOM tree passed in is the live one, which matches the layout it was built from.
pub trait TextLayout {
    /// One box `[x, y, width, height]` per line piece of characters `[from, to)` of
    /// `text`; a single zero-width box at the caret when `from == to`.
    fn text_rects(&self, dom: &DomTree, text: NodeId, from: usize, to: usize) -> Vec<[f32; 4]>;
    /// The line boxes of the text inside `element`, in line order.
    fn line_rects(&self, dom: &DomTree, element: NodeId) -> Vec<[f32; 4]>;
    /// The caret nearest page point `(x, y)` in the text under `scope` (the whole page
    /// for `None`): a Text node and a character offset.
    fn caret_at(&self, dom: &DomTree, scope: Option<NodeId>, x: f32, y: f32) -> Option<(NodeId, usize)>;
}

/// A shared [`TextLayout`].
pub type TextLayoutRef = Rc<dyn TextLayout>;

/// What is painted at a viewport point `(x, y)` in CSS px with the page scrolled by
/// `(scroll_x, scroll_y)`: every node whose hit area covers it, topmost first (text
/// nodes included). Built by the engine from the painted page, so stacking, clips,
/// transforms and `pointer-events` count.
pub type HitTester = Rc<dyn Fn(f32, f32, f32, f32) -> Vec<NodeId>>;

/// The engine's forced style and layout pass (HTML's "update the rendering" run early, as
/// browsers do when a script reads geometry after changing the page). `None` when the
/// last pass is still current, or when the engine declines (a page that forces layout
/// in a loop runs out of its per-frame allowance and reads the last geometry).
pub type LayoutFlush = Rc<dyn Fn(FlushKind) -> Option<LayoutSnapshot>>;

/// Which simple dialog a script opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
}

/// The user's answer: OK or Cancel, and the text for a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogAnswer {
    pub ok: bool,
    pub text: String,
}

/// Shows `alert` / `confirm` / `prompt` (kind, message, prompt default) and waits for the
/// answer; None when no dialog could be shown.
pub type DialogHandler = Rc<dyn Fn(DialogKind, &str, &str) -> Option<DialogAnswer>>;

/// Rasterises a canvas: (width, height, recorded commands) -> bytes.
pub type CanvasRasterFn = Box<dyn Fn(u32, u32, &str) -> Option<Vec<u8>>>;

/// Rasterises a canvas's commands and keeps them under a key: (key, width, height, commands).
pub type CanvasSnapshotFn = Box<dyn Fn(&str, u32, u32, &str) -> bool>;

/// Keeps straight RGBA bytes as an image: (key, width, height, bytes).
pub type ImagePutFn = Box<dyn Fn(&str, u32, u32, Vec<u8>) -> bool>;

/// The embedder's canvas rasteriser, for pixel read-back (`getImageData`, `toDataURL`).
/// Each function gets the canvas size and its recorded command stream.
pub struct CanvasBackend {
    /// Straight-alpha RGBA, exactly `width * height * 4` bytes.
    pub pixels: CanvasRasterFn,
    /// A PNG file of the bitmap.
    pub png: CanvasRasterFn,
    /// Rasterises commands now and keeps the result as an image under a key, so later
    /// `drawImage` and read-back see a snapshot: `ImageBitmap`, `OffscreenCanvas`, and
    /// a canvas drawn into another before its first frame. Returns whether it drew.
    pub snapshot: CanvasSnapshotFn,
    /// Keeps straight-alpha RGBA bytes (`width * height * 4`) as an image under a key
    /// (`createImageBitmap(imageData)`). Returns whether the size matched.
    pub put: ImagePutFn,
    /// Drops a kept image (`ImageBitmap.close()`).
    pub forget: Box<dyn Fn(&str)>,
}

/// Whether a key names an image that script may write through the canvas backend: a
/// canvas's or a bitmap's, never a page image's URL.
pub fn is_script_image_key(key: &str) -> bool {
    key.starts_with("nirvana-canvas:") || key.starts_with("nirvana-bitmap:")
}

/// A file a link with a `download` attribute asked to save (`<a download>`, including the
/// `a.click()` a web app's Export button makes): the address, the name the page gave,
/// and for a `blob:` or `data:` address its bytes and type, read at once because the
/// page usually revokes the blob right after.
#[derive(Clone, Debug)]
pub struct ScriptDownload {
    pub url: String,
    pub name: String,
    pub data: Option<(Vec<u8>, String)>,
}

/// A script-submitted POST form: absolute action URL, `enctype`, and the entry list.
#[derive(Debug, Clone, PartialEq)]
pub struct FormPost {
    pub url: String,
    pub enctype: String,
    pub entries: Vec<(String, nirvana_dom::FormValue)>,
}

#[derive(Clone)]
pub struct DomHandle {
    pub dom: SharedDom,
    pub mutated: Rc<RefCell<bool>>,
    /// Ranges collected while the tree was borrowed, dropped at the next range read.
    pub(crate) pending_range_drops: Rc<RefCell<Vec<u64>>>,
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
    /// A form that script submitted with `method=post`: (absolute URL, enctype, entries).
    /// `pending_navigation` holds the same URL; the engine sends these as the body.
    pub pending_form_post: Rc<RefCell<Option<FormPost>>>,
    /// Files links with a `download` attribute asked to save, for the embedder to take.
    pub pending_downloads: Rc<RefCell<Vec<ScriptDownload>>>,
    /// Set by the embedder; without it canvas read-back gives transparent pixels.
    pub canvas_backend: Rc<RefCell<Option<Rc<CanvasBackend>>>>,
    /// When the engine last delivered a user tap (transient activation), and whether any came.
    pub user_activation: Rc<Cell<Option<std::time::Instant>>>,
    pub has_been_active: Rc<Cell<bool>>,
    /// URLs `window.open` asked to open in a new tab, for the embedder.
    pub pending_new_tabs: Rc<RefCell<Vec<String>>>,
    /// Text the page put on the clipboard (`navigator.clipboard.writeText`, copy/cut).
    pub clipboard_write: Rc<RefCell<Option<String>>>,
    /// Screen wake locks the page holds (`navigator.wakeLock.request('screen')`).
    pub wake_locks: Rc<Cell<u32>>,
    /// `window.close()` was called since the app last asked.
    pub close_request: Rc<Cell<bool>>,
    /// The document's URL changed without a navigation (`history.pushState`, a fragment)
    /// since the app last asked: the new URL, for the address bar.
    pub url_change: Rc<RefCell<Option<String>>>,
    /// `window.print()` was called since the app last asked.
    pub print_request: Rc<Cell<bool>>,
    /// The page entered (true) or left (false) fullscreen since the app last asked.
    pub fullscreen_change: Rc<Cell<Option<bool>>>,
    /// `screen.orientation.lock()` while fullscreen: the orientation asked for ("" to unlock).
    pub orientation_request: Rc<RefCell<Option<String>>>,
    /// `navigator.share()` requests as (title, text, url).
    pub share_requests: Rc<RefCell<Vec<(String, String, String)>>>,
    /// Pointer Events §10: whether the (one, touch) pointer is down, the element that
    /// has captured it, and the one `setPointerCapture` / `releasePointerCapture` asked
    /// for, which takes over at the next pointer event.
    pub pointer_down: Rc<Cell<bool>>,
    /// An `<input type=file>` whose `click()` / `showPicker()` the page called during a
    /// tap: the embedder opens its file chooser for it.
    pub file_chooser_request: Rc<Cell<Option<nirvana_dom::NodeId>>>,
    /// A date, time or colour input whose `showPicker()` the page called during a tap.
    pub value_picker_request: Rc<Cell<Option<nirvana_dom::NodeId>>>,
    /// A `<select>` whose `showPicker()` the page called, for the embedder.
    pub select_picker_request: Rc<Cell<Option<nirvana_dom::NodeId>>>,
    pub pointer_capture: Rc<Cell<Option<nirvana_dom::NodeId>>>,
    pub pending_pointer_capture: Rc<Cell<Option<nirvana_dom::NodeId>>>,
    /// Set by the embedder; without it alert/confirm/prompt answer as if no one is there.
    pub dialog_handler: Rc<RefCell<Option<DialogHandler>>>,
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
    /// `<img>` elements whose source failed to load or decode (complete but broken).
    pub image_broken: Rc<RefCell<std::collections::HashSet<NodeId>>>,
    /// Set when a script changed an element's scroll offset since the engine last looked.
    pub element_scroll_dirty: Rc<Cell<bool>>,
    /// Optional live `StyleTree`-backed computed style lookup for `window.getComputedStyle(el)`.
    pub computed_style_lookup: Rc<RefCell<Option<ComputedStyleLookup>>>,
    /// The engine's animation timeline, once the engine installs it.
    pub animation_host: Rc<RefCell<Option<AnimationHost>>>,
    /// Hit testing over the page as last laid out, for `elementFromPoint`.
    pub hit_tester: Rc<RefCell<Option<HitTester>>>,
    /// Character positions of the page as last laid out, for Range and caret geometry.
    pub text_layout: Rc<RefCell<Option<TextLayoutRef>>>,
    /// The engine's forced style and layout pass, once the engine installs it.
    pub layout_flush: Rc<RefCell<Option<LayoutFlush>>>,
    /// Set while a forced pass runs, so a read it causes does not start another.
    layout_flushing: Rc<Cell<bool>>,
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
            pending_range_drops: Rc::new(RefCell::new(Vec::new())),
            dom_version: Rc::new(Cell::new(1)),
            events: crate::events::EventRegistry::new(),
            cookie_jar,
            current_url,
            node_wrappers: Rc::new(RefCell::new(HashMap::new())),
            natives: Rc::new(RefCell::new(None)),
            pending_navigation: Rc::new(RefCell::new(None)),
            pending_form_post: Rc::new(RefCell::new(None)),
            pending_downloads: Rc::new(RefCell::new(Vec::new())),
            canvas_backend: Rc::new(RefCell::new(None)),
            dialog_handler: Rc::new(RefCell::new(None)),
            user_activation: Rc::new(Cell::new(None)),
            has_been_active: Rc::new(Cell::new(false)),
            pending_new_tabs: Rc::new(RefCell::new(Vec::new())),
            clipboard_write: Rc::new(RefCell::new(None)),
            share_requests: Rc::new(RefCell::new(Vec::new())),
            fullscreen_change: Rc::new(Cell::new(None)),
            print_request: Rc::new(Cell::new(false)),
            wake_locks: Rc::new(Cell::new(0)),
            close_request: Rc::new(Cell::new(false)),
            url_change: Rc::new(RefCell::new(None)),
            orientation_request: Rc::new(RefCell::new(None)),
            pointer_down: Rc::new(Cell::new(false)),
            select_picker_request: Rc::new(Cell::new(None)),
            file_chooser_request: Rc::new(Cell::new(None)),
            value_picker_request: Rc::new(Cell::new(None)),
            pointer_capture: Rc::new(Cell::new(None)),
            pending_pointer_capture: Rc::new(Cell::new(None)),
            pending_scroll: Rc::new(RefCell::new(None)),
            ready_state: Rc::new(RefCell::new("loading".to_string())),
            layout_rects: Rc::new(RefCell::new(HashMap::new())),
            sticky_boxes: Rc::new(RefCell::new(HashMap::new())),
            scroll_offset: Rc::new(RefCell::new((0.0, 0.0))),
            viewport: Rc::new(Cell::new((392.0, 844.0))),
            element_scroll: Rc::new(RefCell::new(HashMap::new())),
            scroll_metrics: Rc::new(RefCell::new(HashMap::new())),
            image_natural: Rc::new(RefCell::new(HashMap::new())),
            image_broken: Rc::new(RefCell::new(std::collections::HashSet::new())),
            element_scroll_dirty: Rc::new(Cell::new(false)),
            computed_style_lookup: Rc::new(RefCell::new(None)),
            animation_host: Rc::new(RefCell::new(None)),
            hit_tester: Rc::new(RefCell::new(None)),
            text_layout: Rc::new(RefCell::new(None)),
            layout_flush: Rc::new(RefCell::new(None)),
            layout_flushing: Rc::new(Cell::new(false)),
            template_contents: Rc::new(RefCell::new(HashMap::new())),
            named: Rc::new(named::NamedProps::default()),
        }
    }
}

impl DomHandle {
    /// Brings styles (and, for [`FlushKind::Layout`], box geometry) up to date before a
    /// script reads them, so a read right after a change sees the change. Returns whether
    /// anything new was published.
    pub fn flush_layout(&self, kind: FlushKind) -> bool {
        let Some(flush) = self.layout_flush.borrow().clone() else { return false };
        if self.layout_flushing.replace(true) {
            return false;
        }
        let snapshot = flush(kind);
        self.layout_flushing.set(false);
        let Some(snap) = snapshot else { return false };
        self.publish_layout(snap);
        true
    }

    /// Replaces the geometry and styles scripts read with `snap`'s (fields it leaves
    /// `None` stay as they are).
    pub fn publish_layout(&self, snap: LayoutSnapshot) {
        if let Some(rects) = snap.rects {
            *self.layout_rects.borrow_mut() = rects;
        }
        if let Some(sticky) = snap.sticky {
            *self.sticky_boxes.borrow_mut() = sticky;
        }
        if let Some(metrics) = snap.metrics {
            *self.scroll_metrics.borrow_mut() = metrics;
        }
        if let Some(lookup) = snap.computed_style {
            *self.computed_style_lookup.borrow_mut() = Some(lookup);
        }
        if let Some(tester) = snap.hit_tester {
            *self.hit_tester.borrow_mut() = Some(tester);
        }
        if let Some(text) = snap.text_layout {
            *self.text_layout.borrow_mut() = Some(text);
        }
    }

    /// The elements painted at viewport point `(x, y)`, topmost first, each once: text
    /// hits count as their parent element. Empty before the page is laid out.
    pub fn elements_at(&self, x: f32, y: f32) -> Vec<NodeId> {
        self.flush_layout(FlushKind::Layout);
        let Some(tester) = self.hit_tester.borrow().clone() else { return Vec::new() };
        let (sx, sy) = *self.scroll_offset.borrow();
        let hits = tester(x, y, sx, sy);
        let dom = self.dom.borrow();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for mut id in hits {
            while dom.node_type(id).is_some_and(|t| t != nirvana_dom::NodeType::Element) {
                match dom.parent(id) {
                    Some(p) => id = p,
                    None => break,
                }
            }
            if dom.node_type(id) == Some(nirvana_dom::NodeType::Element) && seen.insert(id) {
                out.push(id);
            }
        }
        out
    }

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
