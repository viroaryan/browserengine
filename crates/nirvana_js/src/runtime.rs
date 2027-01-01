//! A single document realm backed by priti12, Nirvana's own JavaScript engine.
//!
//! One [`JsRuntime`] is one realm: it owns a fresh [`priti12::Vm`], its own console buffer,
//! timer queue, identity-cached DOM bindings, and capture/bubble event registry.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nirvana_dom::NodeId;
use nirvana_net::sandbox::SandboxCounters;
use priti12::{ObjRef, Value, Vm};

use crate::budget::ScriptBudget;
use crate::console::{init_console, LogEntry, LogStore};
use crate::dom::{create_element_object, init_dom, DomHandle, ScrollIntent, SharedDom};
use crate::events::EventTargetId;
use crate::host::{get, global_get, js_str, plain_object, set, to_str};
use crate::storage::{create_storage_object, StorageBackend};
use crate::timers::{init_timers, TimerQueue};

static REALM_COUNTER: AtomicU64 = AtomicU64::new(1);

/// priti12 counts work in ticks (loop back-edges and calls). Boa, which Nirvana used
/// before, limited each loop separately; a script budget "iteration" is worth this many
/// ticks so whole scripts get comparable room.
const TICKS_PER_ITERATION: u64 = 16;
/// Work allowed for one script or callback run without a frame budget.
const DEFAULT_TICKS: u64 = 40_000_000;
/// Loop-iteration ceiling for one timer callback.
const TIMER_LOOP_LIMIT: u64 = 4_000_000;
/// A timer callback running longer than this is treated as a runaway.
const RUNAWAY_TIMER_MS: u64 = 1_200;
/// Most timer callbacks one `step_timers` call runs: a page can re-arm zero-delay timers
/// forever, and the virtual clock does not advance while it does.
const MAX_TIMER_FIRES_PER_STEP: usize = 2048;
/// Wall-clock cap for one microtask drain or network pump. A page whose promise chain
/// keeps scheduling itself is cut off here instead of freezing the engine.
const MICROTASK_DRAIN_MS: u64 = 5000;
/// Wall-clock cap for one host-initiated call (an event listener, an observer callback).
const HOST_CALL_MS: u64 = 1000;
/// Wall time a script that has started may always use before a wall-clock limit stops it.
/// The shorter limits above decide whether work starts and how long a drain goes on, but
/// stopping a finite script half way (a framework's commit on a slow phone) leaves the page
/// stuck for good: React then never renders again. Runaway loops are still stopped early by
/// the tick allowance, which counts work rather than time.
const MIN_SCRIPT_RUN_MS: u64 = 10_000;
/// Live-object ceiling for one realm (the engine collects garbage before refusing).
const MAX_LIVE_OBJECTS: usize = 4_000_000;
/// Rust stack page scripts may use for re-entrant calls (callbacks, getters, `yield*`).
/// The Android app runs the engine on its 8 MiB `NirvanaRender` thread (4 MiB for
/// `NirvanaNet`); 3 MiB leaves room for the caller plus the 1 MiB parse/compile budget,
/// and lets callback recursion (`tree.map(render)`) go several hundred levels deep.
const NATIVE_STACK_LIMIT: usize = 3 * 1024 * 1024;

/// True for the error priti12 raises when a script runs out of budget or time.
fn is_budget_abort(err: &str) -> bool {
    err.contains("script terminated")
}

/// Every JS object the host keeps between calls into the engine. The VM asks for them
/// at each garbage collection.
#[derive(Clone, Default)]
struct HostRoots {
    dom: Rc<RefCell<Option<DomHandle>>>,
    timers: TimerQueue,
    wasm: crate::wasm::WasmHostState,
    runaway: Rc<RefCell<Vec<ObjRef>>>,
    temp: Rc<RefCell<Vec<ObjRef>>>,
}

impl HostRoots {
    fn collect(&self, out: &mut Vec<ObjRef>) {
        if let Some(h) = self.dom.borrow().as_ref() {
            h.roots(out);
        }
        self.timers.roots(out);
        self.wasm.roots(out);
        out.extend(self.runaway.borrow().iter().copied());
        out.extend(self.temp.borrow().iter().copied());
    }

    /// Keeps `objs` alive until the returned guard is dropped.
    fn pin(&self, objs: impl IntoIterator<Item = ObjRef>) -> TempRoots {
        let mut t = self.temp.borrow_mut();
        let mark = t.len();
        t.extend(objs);
        TempRoots { temp: self.temp.clone(), mark }
    }
}

struct TempRoots {
    temp: Rc<RefCell<Vec<ObjRef>>>,
    mark: usize,
}

impl Drop for TempRoots {
    fn drop(&mut self) {
        self.temp.borrow_mut().truncate(self.mark);
    }
}

/// Where a pointer, mouse or touch event happened.
#[derive(Debug, Clone, Copy)]
struct PointerInfo {
    client: (f32, f32),
    page: (f32, f32),
}

/// Origin for `Event.timeStamp`.
fn event_epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

pub struct JsRuntime {
    vm: Vm,
    log_store: LogStore,
    timer_queue: TimerQueue,
    /// Timer callbacks that hit the loop limit or ran too long; they are not run again.
    runaway_timers: Rc<RefCell<Vec<ObjRef>>>,
    roots: HostRoots,
    dom_handle: Option<DomHandle>,
    storage_backend: Rc<RefCell<StorageBackend>>,
    current_origin: Rc<RefCell<String>>,
    current_url: Rc<RefCell<String>>,
    cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
    counters: SandboxCounters,
    realm_id: u64,
    net: crate::net::NetBridge,
    module_loader: Rc<crate::module_loader::NirvanaModuleLoader>,
    inline_modules: Cell<u32>,
    permission_host: Rc<RefCell<crate::permissions::PermissionHost>>,
    workers: crate::workers::WorkersHostState,
    storage_hub: nirvana_storage::StorageHub,
    sw: crate::sw::SwHostState,
}

impl Default for JsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl JsRuntime {
    pub fn new() -> Self {
        Self::with_storage_and_cookies(
            Rc::new(RefCell::new(StorageBackend::new())),
            "null",
            Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
            "about:blank",
        )
    }

    pub fn with_storage_and_cookies(
        storage_backend: Rc<RefCell<StorageBackend>>,
        origin: &str,
        cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
        url: &str,
    ) -> Self {
        Self::with_storage_cookies_and_hub(storage_backend, origin, cookie_jar, url, None)
    }

    /// Like [`Self::with_storage_and_cookies`], with the IndexedDB / CacheStorage / OPFS
    /// hub to use. The browser passes the profile's disk-backed hub so site data survives
    /// reloads and restarts; `None` gives the realm its own in-memory hub (private tabs).
    pub fn with_storage_cookies_and_hub(
        storage_backend: Rc<RefCell<StorageBackend>>,
        origin: &str,
        cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
        url: &str,
        storage_hub: Option<nirvana_storage::StorageHub>,
    ) -> Self {
        let log_store: LogStore = Arc::new(Mutex::new(Vec::new()));
        let timer_queue = TimerQueue::new();
        let current_origin = Rc::new(RefCell::new(origin.to_string()));
        let current_url = Rc::new(RefCell::new(url.to_string()));
        let net = crate::net::NetBridge::new(cookie_jar.clone(), current_url.clone());
        let module_loader = Rc::new(crate::module_loader::NirvanaModuleLoader::new(
            current_url.clone(),
            net.clone(),
        ));
        let runaway_timers = Rc::new(RefCell::new(Vec::new()));
        let wasm_state = crate::wasm::WasmHostState::new();
        let roots = HostRoots {
            dom: Rc::new(RefCell::new(None)),
            timers: timer_queue.clone(),
            wasm: wasm_state.clone(),
            runaway: runaway_timers.clone(),
            temp: Rc::new(RefCell::new(Vec::new())),
        };

        let mut vm = Vm::new();
        vm.set_native_stack_limit(NATIVE_STACK_LIMIT);
        vm.max_live_objects = MAX_LIVE_OBJECTS;
        vm.budget = DEFAULT_TICKS;
        let provider_roots = roots.clone();
        vm.root_provider = Some(Rc::new(move |out: &mut Vec<ObjRef>| provider_roots.collect(out)));
        vm.module_host = Some(Rc::new(crate::module_loader::ModuleHostBridge(module_loader.clone())));

        init_console(&mut vm, log_store.clone());
        init_timers(&mut vm, timer_queue.clone());
        init_storage(&mut vm, storage_backend.clone(), current_origin.clone());
        let permission_host = Rc::new(RefCell::new(crate::permissions::PermissionHost::default()));
        crate::permissions::install(&mut vm, permission_host.clone(), current_origin.clone(), current_url.clone());
        crate::webapi::install_web_apis(&mut vm);
        crate::subtle_crypto::install_subtle_crypto(&mut vm);
        crate::wasm::install_wasm(&mut vm, wasm_state);
        let webgl_state = crate::webgl::WebGlHostState::new();
        crate::webgl::install_webgl(&mut vm, webgl_state);
        let workers = crate::workers::WorkersHostState::new(
            current_origin.clone(),
            current_url.clone(),
            module_loader.clone(),
        );
        crate::workers::install_workers(&mut vm, workers.clone());
        let storage_hub = storage_hub.unwrap_or_else(nirvana_storage::StorageHub::in_memory);
        let storage_state = crate::idb::StorageHostState::new(
            storage_hub.clone(),
            current_origin.clone(),
            current_url.clone(),
        );
        crate::idb::install_storage_apis(&mut vm, storage_state);
        crate::net::install_net(&mut vm, net.clone());
        let realm_id = REALM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let sw_mgr = nirvana_sw::ServiceWorkerManager::in_memory(storage_hub.clone());
        let sw = crate::sw::SwHostState::new(
            sw_mgr,
            realm_id,
            current_origin.clone(),
            current_url.clone(),
        );
        crate::sw::install_service_worker_api(&mut vm, sw.clone());
        {
            let ml = module_loader.clone();
            let reg_fn = crate::host::host_fn(&mut vm, "__nirvanaBlobReg", 2, move |vm, _this, args, _| {
                let url = crate::host::arg_str(vm, args, 0)?;
                let v = crate::host::arg(args, 1);
                let code = if v.is_nullish() { None } else { Some(crate::host::to_str(vm, &v)?) };
                ml.register_blob_source(&url, code);
                Ok(priti12::Value::Undefined)
            });
            crate::host::global_set(&mut vm, "__nirvanaBlobReg", priti12::Value::Object(reg_fn));
        }

        Self {
            vm,
            log_store,
            timer_queue,
            runaway_timers,
            roots,
            dom_handle: None,
            storage_backend,
            current_origin,
            current_url,
            cookie_jar,
            counters: SandboxCounters::default(),
            realm_id,
            net,
            module_loader,
            inline_modules: Cell::new(0),
            permission_host,
            workers,
            storage_hub,
            sw,
        }
    }

    /// Connects this realm to a profile's permission decisions and a tab's outbox of
    /// prompts and notifications. Call before the page's scripts run.
    pub fn set_permission_stores(
        &mut self,
        store: Rc<RefCell<crate::permissions::SitePermissions>>,
        outbox: Rc<RefCell<crate::permissions::PageRequests>>,
    ) {
        let mut host = self.permission_host.borrow_mut();
        host.store = store;
        host.outbox = outbox;
    }

    pub fn realm_id(&self) -> u64 {
        self.realm_id
    }

    pub fn set_counters(&mut self, counters: SandboxCounters) {
        self.storage_backend.borrow_mut().set_counters(counters.clone());
        self.counters = counters;
    }

    pub fn counters(&self) -> &SandboxCounters {
        &self.counters
    }

    /// Sets `document.currentScript` directly to the JS wrapper for `node_id` (or `null` when `None`).
    pub fn set_current_script_node(&mut self, node_id: Option<NodeId>) {
        let Value::Object(doc) = global_get(&mut self.vm, "document") else {
            return;
        };
        let next = match (node_id, &self.dom_handle) {
            (Some(nid), Some(handle)) => {
                match create_element_object(&mut self.vm, handle.clone(), nid) {
                    Ok(obj) => Value::Object(obj),
                    Err(_) => Value::Null,
                }
            }
            _ => Value::Null,
        };
        let _ = self.vm.set(&Value::Object(doc), "currentScript".into(), next, false);
    }

    /// Publishes laid-out border-box rectangles `[x, y, w, h, is_fixed]` in CSS px to JS so
    /// `getBoundingClientRect()`, `offsetWidth/Height`, and `IntersectionObserver` see real layout.
    pub fn set_layout_rects(&self, rects: std::collections::HashMap<NodeId, [f32; 5]>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.layout_rects.borrow_mut() = rects;
        }
    }

    /// Publishes the sticky boxes that stick inside element scrollers, from the latest
    /// layout: node to (scroller, constraint at zero scroll).
    pub fn set_sticky_boxes(&self, boxes: std::collections::HashMap<NodeId, (NodeId, nirvana_core::sticky::StickyBox)>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.sticky_boxes.borrow_mut() = boxes;
        }
    }

    /// Publishes the natural size of each loaded `<img>` (for `naturalWidth`/`naturalHeight`
    /// and `complete`).
    /// The `<img>` elements whose source failed, for `complete` and `decode()`.
    pub fn set_broken_images(&self, ids: std::collections::HashSet<NodeId>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.image_broken.borrow_mut() = ids;
        }
    }

    pub fn set_image_natural_sizes(&self, sizes: std::collections::HashMap<NodeId, (f32, f32)>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.image_natural.borrow_mut() = sizes;
        }
    }

    /// Updates the viewport scroll offset seen by `getBoundingClientRect()`.
    pub fn set_scroll_offset(&self, x: f32, y: f32) {
        if let Some(ref handle) = self.dom_handle {
            *handle.scroll_offset.borrow_mut() = (x, y);
        }
    }

    /// Publishes `[client_width, client_height, scroll_width, scroll_height, clips]` per element,
    /// for `clientWidth`, `scrollHeight` and clamping `scrollTop`.
    pub fn set_scroll_metrics(&self, metrics: std::collections::HashMap<NodeId, [f32; 5]>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.scroll_metrics.borrow_mut() = metrics;
        }
    }

    /// Sets the layout viewport size scripts see as `innerWidth` / `innerHeight`. Returns
    /// whether it changed (the page then gets a `resize` event from the engine).
    pub fn set_viewport(&self, width: f32, height: f32) -> bool {
        let Some(ref handle) = self.dom_handle else { return false };
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return false;
        }
        handle.viewport.replace((width, height)) != (width, height)
    }

    /// Sets the element scroll offsets scripts see (after the user scrolled a box).
    pub fn set_element_scroll(&self, offsets: std::collections::HashMap<NodeId, (f32, f32)>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.element_scroll.borrow_mut() = offsets;
        }
    }

    /// The element scroll offsets, if a script changed one (`el.scrollTop = ...`,
    /// `el.scrollTo(...)`) since the last call.
    pub fn take_element_scroll_changes(&self) -> Option<std::collections::HashMap<NodeId, (f32, f32)>> {
        let handle = self.dom_handle.as_ref()?;
        if !handle.element_scroll_dirty.replace(false) {
            return None;
        }
        Some(handle.element_scroll.borrow().clone())
    }

    /// Connects the Web Animations API (`element.animate()`, `getAnimations()`) to the
    /// engine's animation timeline.
    pub fn set_animation_host(&self, host: crate::dom::AnimationHost) {
        if let Some(ref handle) = self.dom_handle {
            *handle.animation_host.borrow_mut() = Some(host);
        }
    }

    /// Publishes hit testing over the page as painted, for `elementFromPoint`.
    pub fn set_hit_tester(&self, tester: crate::dom::HitTester) {
        if let Some(ref handle) = self.dom_handle {
            *handle.hit_tester.borrow_mut() = Some(tester);
        }
    }

    /// Publishes where the page's text was laid out, for Range and caret geometry.
    pub fn set_text_layout(&self, text: crate::dom::TextLayoutRef) {
        if let Some(ref handle) = self.dom_handle {
            *handle.text_layout.borrow_mut() = Some(text);
        }
    }

    /// Connects the engine's forced style and layout pass: geometry and style reads made
    /// after the page changed run it first, so they see the change.
    pub fn set_layout_flush(&self, flush: crate::dom::LayoutFlush) {
        if let Some(ref handle) = self.dom_handle {
            *handle.layout_flush.borrow_mut() = Some(flush);
        }
    }

    /// Installs a live `StyleTree`-backed computed property lookup for `window.getComputedStyle(el)`.
    pub fn set_computed_style_lookup(&self, lookup: crate::dom::ComputedStyleLookup) {
        if let Some(ref handle) = self.dom_handle {
            *handle.computed_style_lookup.borrow_mut() = Some(lookup);
        }
    }

    pub fn with_full_context(
        dom: SharedDom,
        storage_backend: Rc<RefCell<StorageBackend>>,
        origin: &str,
        cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
        url: &str,
    ) -> Self {
        let mut rt = Self::with_storage_and_cookies(storage_backend, origin, cookie_jar, url);
        let _ = rt.bind_dom(dom);
        rt
    }

    /// [`Self::with_full_context`] with a shared storage hub (see
    /// [`Self::with_storage_cookies_and_hub`]).
    pub fn with_full_context_and_hub(
        dom: SharedDom,
        storage_backend: Rc<RefCell<StorageBackend>>,
        origin: &str,
        cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
        url: &str,
        storage_hub: Option<nirvana_storage::StorageHub>,
    ) -> Self {
        let mut rt = Self::with_storage_cookies_and_hub(storage_backend, origin, cookie_jar, url, storage_hub);
        let _ = rt.bind_dom(dom);
        rt
    }

    pub fn with_dom(dom: SharedDom) -> Self {
        let mut rt = Self::new();
        let _ = rt.bind_dom(dom);
        rt
    }

    pub fn with_storage(storage_backend: Rc<RefCell<StorageBackend>>, origin: &str) -> Self {
        Self::with_storage_and_cookies(
            storage_backend,
            origin,
            Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
            "about:blank",
        )
    }

    pub fn bind_dom(&mut self, dom: SharedDom) -> Result<(), String> {
        self.attach_dom(dom)
    }

    pub fn attach_dom(&mut self, dom: SharedDom) -> Result<(), String> {
        let handle = DomHandle::new_with_cookies(dom, self.cookie_jar.clone(), self.current_url.clone());
        *self.roots.dom.borrow_mut() = Some(handle.clone());
        self.vm.budget = DEFAULT_TICKS;
        // The realm's identity, as seen by host code installed from now on: media sources
        // created by this realm are tagged with it so `media_source::close_owner` can
        // reclaim them when the realm (and its page) is gone.
        crate::host::global_set(&mut self.vm, "__nirvanaRealmId", Value::Number(self.realm_id as f64));
        init_dom(&mut self.vm, handle.clone())?;
        self.dom_handle = Some(handle);
        Ok(())
    }

    pub fn set_origin(&mut self, origin: &str) {
        *self.current_origin.borrow_mut() = origin.to_string();
    }

    pub fn origin(&self) -> String {
        self.current_origin.borrow().clone()
    }

    /// Applies the document's `Cross-Origin-Opener-Policy` and
    /// `Cross-Origin-Embedder-Policy`: sets `crossOriginIsolated`, which decides
    /// whether a `SharedArrayBuffer` may be posted to a worker.
    pub fn set_cross_origin_isolated(&mut self, isolated: bool) {
        self.workers.set_cross_origin_isolated(isolated);
        let g = self.vm.global;
        self.vm.define(g, std::rc::Rc::from("crossOriginIsolated"), priti12::Value::Bool(isolated));
    }

    pub fn set_url(&mut self, url_str: &str) {
        *self.current_url.borrow_mut() = url_str.to_string();
        if let Ok(url) = nirvana_url::Url::parse(url_str) {
            let origin = nirvana_net::security::Origin::from_url(&url).storage_key();
            self.set_origin(&origin);
        }
    }

    pub fn url(&self) -> String {
        self.current_url.borrow().clone()
    }

    pub fn cookie_jar(&self) -> Rc<RefCell<nirvana_net::cookie::CookieJar>> {
        self.cookie_jar.clone()
    }

    pub fn set_cookie_jar(&mut self, jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>) {
        self.cookie_jar = jar.clone();
        *self.net.cookie_jar.borrow_mut() = jar.clone();
        if let Some(ref mut handle) = self.dom_handle {
            handle.cookie_jar = jar.clone();
        }
        if let Some(h) = self.roots.dom.borrow_mut().as_mut() {
            h.cookie_jar = jar;
        }
    }

    pub fn storage_backend(&self) -> Rc<RefCell<StorageBackend>> {
        self.storage_backend.clone()
    }

    /// Consumes a pending JS-initiated navigation (`window.location.href = ...`), if any.
    pub fn take_pending_navigation(&self) -> Option<String> {
        self.dom_handle.as_ref().and_then(|h| h.pending_navigation.borrow_mut().take())
    }

    /// Whether the page listens for touch or pointer moves, so a drag on it must reach
    /// script. Pages that don't get native scrolling with no script run per move.
    pub fn wants_drag_events(&self) -> bool {
        self.dom_handle.as_ref().is_some_and(|h| {
            h.events.listens_for_any(&["touchstart", "touchmove", "touchend", "pointermove", "pointerup"])
        })
    }

    /// The `<input type=file>` whose `click()` / `showPicker()` the page called since the
    /// last call.
    pub fn take_file_chooser_request(&self) -> Option<NodeId> {
        self.dom_handle.as_ref().and_then(|h| h.file_chooser_request.take())
    }

    /// The date, time or colour input whose `showPicker()` the page called since the
    /// last call.
    pub fn take_value_picker_request(&self) -> Option<NodeId> {
        self.dom_handle.as_ref().and_then(|h| h.value_picker_request.take())
    }

    /// The `<select>` whose `showPicker()` the page called since the last call.
    pub fn take_select_picker_request(&self) -> Option<NodeId> {
        self.dom_handle.as_ref().and_then(|h| h.select_picker_request.take())
    }

    /// A finger went down: the pointer is active (pointer id 1) and nothing captures it.
    pub fn begin_pointer(&self) {
        if let Some(h) = self.dom_handle.as_ref() {
            h.pointer_down.set(true);
            h.pointer_capture.set(None);
            h.pending_pointer_capture.set(None);
        }
    }

    /// Pointer Events "process pending pointer capture": fires `lostpointercapture` /
    /// `gotpointercapture` when the capture changed, and returns the element that now
    /// captures the pointer (pointer events go to it instead of the hit element).
    pub fn pointer_capture_target(&mut self) -> Option<NodeId> {
        let h = self.dom_handle.clone()?;
        let (old, new) = (h.pointer_capture.get(), h.pending_pointer_capture.get());
        if old != new {
            h.pointer_capture.set(new);
            if let Some(o) = old {
                let _ = self.dispatch_event(o, "lostpointercapture");
            }
            if let Some(n) = new {
                let _ = self.dispatch_event(n, "gotpointercapture");
            }
        }
        h.pointer_capture.get()
    }

    /// The finger lifted or the gesture was cancelled: capture is released implicitly
    /// (`lostpointercapture`) and the pointer is no longer active.
    pub fn end_pointer(&mut self) {
        let Some(h) = self.dom_handle.clone() else { return };
        h.pending_pointer_capture.set(None);
        let _ = self.pointer_capture_target();
        h.pointer_down.set(false);
    }

    /// URLs the page opened with `window.open` (during a tap) since the last call.
    /// Whether the page holds a screen wake lock now.
    pub fn holds_wake_lock(&self) -> bool {
        self.dom_handle.as_ref().is_some_and(|h| h.wake_locks.get() > 0)
    }

    /// Whether the page called `window.close()` since the last call.
    /// The URL the document moved to without a navigation since the last call
    /// (`history.pushState` / `replaceState`, a fragment, in-page back or forward).
    pub fn take_url_change(&self) -> Option<String> {
        self.dom_handle.as_ref().and_then(|h| h.url_change.borrow_mut().take())
    }

    pub fn take_close_request(&self) -> bool {
        self.dom_handle.as_ref().is_some_and(|h| h.close_request.replace(false))
    }

    /// Whether the page called `window.print()` since the last call.
    pub fn take_print_request(&self) -> bool {
        self.dom_handle.as_ref().is_some_and(|h| h.print_request.replace(false))
    }

    /// Whether the page entered (true) or left (false) fullscreen since the last call.
    pub fn take_fullscreen_change(&self) -> Option<bool> {
        self.dom_handle.as_ref().and_then(|h| h.fullscreen_change.take())
    }

    /// The screen orientation the fullscreen page locked to ("" to unlock) since the last call.
    pub fn take_orientation_request(&self) -> Option<String> {
        self.dom_handle.as_ref().and_then(|h| h.orientation_request.borrow_mut().take())
    }

    /// Text the page put on the clipboard since the last call, for the app to copy.
    pub fn take_clipboard_write(&self) -> Option<String> {
        self.dom_handle.as_ref().and_then(|h| h.clipboard_write.borrow_mut().take())
    }

    /// The page's `navigator.share()` requests since the last call: (title, text, url).
    pub fn take_share_requests(&self) -> Vec<(String, String, String)> {
        self.dom_handle.as_ref().map(|h| std::mem::take(&mut *h.share_requests.borrow_mut())).unwrap_or_default()
    }

    pub fn take_new_tab_requests(&self) -> Vec<String> {
        self.dom_handle.as_ref().map(|h| std::mem::take(&mut *h.pending_new_tabs.borrow_mut())).unwrap_or_default()
    }

    /// Lets `alert`, `confirm` and `prompt` show the embedder's dialogs.
    pub fn set_dialog_handler(&self, handler: crate::dom::DialogHandler) {
        if let Some(h) = self.dom_handle.as_ref() {
            *h.dialog_handler.borrow_mut() = Some(handler);
        }
    }

    /// Gives canvas read-back (`getImageData`, `toDataURL`, `toBlob`) the embedder's rasteriser.
    pub fn set_canvas_backend(&self, backend: crate::dom::CanvasBackend) {
        if let Some(h) = self.dom_handle.as_ref() {
            *h.canvas_backend.borrow_mut() = Some(Rc::new(backend));
        }
    }

    /// Consumes the body of a form that script submitted with `method=post`; its URL is
    /// the pending navigation.
    pub fn take_pending_form_post(&self) -> Option<crate::dom::FormPost> {
        self.dom_handle.as_ref().and_then(|h| h.pending_form_post.borrow_mut().take())
    }

    /// Consumes the files links with a `download` attribute asked to save, oldest first.
    pub fn take_pending_downloads(&self) -> Vec<crate::dom::ScriptDownload> {
        self.dom_handle
            .as_ref()
            .map(|h| std::mem::take(&mut *h.pending_downloads.borrow_mut()))
            .unwrap_or_default()
    }

    /// Consumes a pending JS-initiated scroll (`window.scrollTo` / `el.scrollIntoView`), if any.
    pub fn take_pending_scroll(&self) -> Option<ScrollIntent> {
        self.dom_handle.as_ref().and_then(|h| h.pending_scroll.borrow_mut().take())
    }

    /// Sets the work allowance for the next run: `ticks`, and an optional wall-clock limit.
    fn arm(&mut self, ticks: u64, deadline: Option<Instant>) {
        self.vm.budget = ticks.max(1);
        let floor = Instant::now() + Duration::from_millis(MIN_SCRIPT_RUN_MS);
        self.vm.deadline = deadline.map(|d| d.max(floor));
        // Every entry into page script passes here, so `window.someId` always reflects
        // the DOM the script is about to see.
        if let Some(handle) = self.dom_handle.clone() {
            crate::dom::named::sync(&mut self.vm, &handle);
        }
    }

    fn disarm(&mut self) {
        self.vm.budget = DEFAULT_TICKS;
        self.vm.deadline = None;
        self.report_unhandled_rejections();
    }

    /// Logs promise rejections nobody handled, as "Uncaught (in promise) ..." like browsers.
    fn report_unhandled_rejections(&mut self) {
        if self.vm.unhandled_rejections.is_empty() {
            return;
        }
        for reason in std::mem::take(&mut self.vm.unhandled_rejections) {
            let mut text = self.vm.describe_error(&reason);
            // Where it was thrown, when the reason is an Error with a stack.
            if let Ok(stack) = self.vm.get(&reason, "stack")
                && let Ok(stack) = self.vm.to_string(&stack)
                && let Some(at) = stack.find("
")
            {
                text.push_str(&stack[at..].chars().take(400).collect::<String>());
            }
            self.report_error(&format!("Uncaught (in promise) {text}"));
        }
    }

    /// Drains the Promise / `queueMicrotask` job queue.
    /// A promise chain that keeps scheduling itself ends the drain between two jobs once
    /// [`MICROTASK_DRAIN_MS`] has passed; the rest stay queued for the next drain.
    pub fn flush_microtasks(&mut self) {
        self.arm(DEFAULT_TICKS, Some(Instant::now() + Duration::from_millis(MICROTASK_DRAIN_MS)));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.vm.run_jobs_toplevel_for(Duration::from_millis(MICROTASK_DRAIN_MS));
        }));
        self.disarm();
    }

    /// Evaluates `code` in this realm and drains microtasks.
    pub fn eval(&mut self, code: &str) -> Result<String, String> {
        self.arm(DEFAULT_TICKS, None);
        let r = self.eval_armed(code);
        self.disarm();
        r
    }

    /// Appends the frames of the last uncaught error's `stack` to an error message.
    fn with_stack(&mut self, msg: String) -> String {
        match self.vm.last_error_stack.take() {
            Some(stack) => match stack.split_once('\n') {
                Some((_, frames)) => format!("{msg}\n{frames}"),
                None => msg,
            },
            None => msg,
        }
    }

    /// Names the script that the next `eval_budgeted` runs (its URL), for `error.stack`
    /// frames and `import()` referrers. Cleared after that run.
    pub fn set_script_name(&mut self, url: Option<&str>) {
        self.vm.script_name = url.map(Rc::from);
    }

    /// Evaluates `code` with whatever budget is already armed.
    fn eval_armed(&mut self, code: &str) -> Result<String, String> {
        let vm = &mut self.vm;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let v = vm.eval(code)?;
            Ok(match &v {
                Value::String(s) => s.to_string(),
                Value::Symbol(_) => vm.display(&v),
                _ => vm.to_string(&v).map(|s| s.to_string()).unwrap_or_else(|e| {
                    let msg = vm.describe_error(&e);
                    format!("[Conversion Error: {msg}]")
                }),
            })
        }));
        outcome.unwrap_or_else(|_| Err("JS execution aborted safely (runtime panic recovered)".to_string()))
    }

    /// Registers a `<script type="importmap">` JSON payload for ES module resolution.
    pub fn register_import_map(&mut self, json: &str) {
        self.module_loader.register_import_map(json);
    }

    /// Pre-populates the ES module loader with already-fetched `<link rel="modulepreload">` sources.
    pub fn preload_module_source(&mut self, url: &str, code: String) {
        self.module_loader.insert_prefetched_source(url, code);
    }

    /// Evaluates an ECMAScript module (`<script type="module">`), resolving imports through
    /// the module loader and draining all microtask / module-evaluation jobs.
    pub fn eval_module(&mut self, code: &str, url: Option<&str>) -> Result<(), String> {
        self.arm(DEFAULT_TICKS, None);
        let r = self.eval_module_armed(code, url);
        self.disarm();
        r
    }

    fn eval_module_armed(&mut self, code: &str, url: Option<&str>) -> Result<(), String> {
        let specifier = match url {
            Some(u) => u.to_string(),
            None => {
                // Inline modules resolve their imports against the document URL.
                let n = self.inline_modules.get() + 1;
                self.inline_modules.set(n);
                let doc = self.current_url.borrow().clone();
                let base = doc.split('#').next().unwrap_or(&doc).to_string();
                format!("{base}#inline-module-{n}")
            }
        };
        let vm = &mut self.vm;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vm.eval_module(&specifier, code).map(|_| ())
        }));
        outcome.unwrap_or_else(|_| Err("ES module aborted safely (runtime panic recovered)".to_string()))
    }

    /// Converts a frame budget's script slice into an engine allowance and runs `f`.
    fn run_sliced<T>(
        &mut self,
        budget: &mut ScriptBudget,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let slice = match budget.reserve_script() {
            Ok(slice) => slice,
            Err(reason) => {
                self.counters.add_blocked_scripts(1);
                return Err(reason.to_string());
            }
        };
        let deadline = Instant::now() + Duration::from_millis(budget.remaining_ms().max(1));
        self.arm(slice.saturating_mul(TICKS_PER_ITERATION), Some(deadline));
        let result = f(self);
        self.disarm();

        let hit_runtime_limit = matches!(&result, Err(err) if is_budget_abort(err));
        if std::env::var_os("NIRVANA_PROFILE").is_some() && (hit_runtime_limit || budget.is_exhausted()) {
            eprintln!("PROFILE script budget: hit_limit={hit_runtime_limit} remaining_ms={} err={:?}", budget.remaining_ms(), result.as_ref().err());
        }
        budget.finish_script(hit_runtime_limit);
        if hit_runtime_limit || budget.is_exhausted() {
            self.counters.add_script_budget_aborts(1);
        }
        match result {
            Err(err) if hit_runtime_limit => Err(format!("script aborted by frame budget: {err}")),
            other => other,
        }
    }

    /// Evaluates an ES module inside a frame [`ScriptBudget`].
    pub fn eval_module_budgeted(
        &mut self,
        code: &str,
        url: Option<&str>,
        budget: &mut ScriptBudget,
    ) -> Result<(), String> {
        self.run_sliced(budget, |rt| rt.eval_module_armed(code, url))
    }

    /// Evaluates `code` inside a frame [`ScriptBudget`].
    pub fn eval_budgeted(&mut self, code: &str, budget: &mut ScriptBudget) -> Result<String, String> {
        let profile = std::env::var_os("NIRVANA_PROFILE").is_some();
        let started = Instant::now();
        self.vm.last_error_stack = None;
        let result = self.run_sliced(budget, |rt| rt.eval_armed(code)).map_err(|e| self.with_stack(e));
        self.vm.script_name = None;
        if profile {
            let head: String = code.chars().take(70).collect::<String>().replace('\n', " ");
            let status = match &result {
                Ok(_) => "ok".to_string(),
                Err(e) => format!("err({})", e.chars().take(160).collect::<String>()),
            };
            eprintln!(
                "PROFILE script {} ms, {} bytes, {status}: {head}",
                started.elapsed().as_millis(),
                code.len(),
            );
            // NIRVANA_DUMP_SLOW=<dir> keeps the source of every script over a second, so a
            // slow one can be replayed alone (priti12's `runfile` example).
            if started.elapsed().as_millis() > 1000
                && let Some(dir) = std::env::var_os("NIRVANA_DUMP_SLOW")
            {
                let path = std::path::Path::new(&dir).join(format!("slow-{}.js", code.len()));
                let _ = std::fs::write(path, code);
            }
        }
        result
    }

    /// Fires `DOMContentLoaded` and `load` document lifecycle events and drains microtasks + 0ms timers.
    pub fn dispatch_document_ready(&mut self, budget: Option<&mut ScriptBudget>) {
        self.dispatch_dom_content_loaded(budget);
        self.dispatch_window_load();
    }

    /// The first half of [`Self::dispatch_document_ready`]: `readyState` becomes `interactive`,
    /// `DOMContentLoaded` fires, and microtasks and 0 ms timers run.
    pub fn dispatch_dom_content_loaded(&mut self, budget: Option<&mut ScriptBudget>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.ready_state.borrow_mut() = "interactive".to_string();
        }
        self.dispatch_global_event(EventTargetId::Document, "readystatechange");
        self.dispatch_global_event(EventTargetId::Document, "DOMContentLoaded");
        self.dispatch_global_event(EventTargetId::Window, "DOMContentLoaded");
        self.flush_microtasks();
        if let Some(b) = budget {
            let _ = self.step_timers_with_budget(0, b);
        } else {
            let _ = self.step_timers(0);
        }
    }

    /// The second half of [`Self::dispatch_document_ready`]: `readyState` becomes `complete` and
    /// the window's `load` fires. An engine calls it once the page has a layout, so a
    /// `load` handler that reads `scrollHeight` or scrolls the page sees real geometry.
    pub fn dispatch_window_load(&mut self) {
        self.dispatch_window_load_events();
        self.flush_microtasks();
    }

    /// `readyState` "complete", `readystatechange` and `load`, leaving the microtask queue
    /// for the host: a host that lays out between the handlers and their promise reactions
    /// gives those reactions geometry that reflects what the handlers changed.
    pub fn dispatch_window_load_events(&mut self) {
        if let Some(ref handle) = self.dom_handle {
            *handle.ready_state.borrow_mut() = "complete".to_string();
        }
        self.dispatch_global_event(EventTargetId::Document, "readystatechange");
        self.dispatch_global_event(EventTargetId::Window, "load");
    }

    /// The JS object for an event target.
    fn target_value(&mut self, handle: &DomHandle, target: EventTargetId) -> Result<Value, String> {
        Ok(match target {
            EventTargetId::Window => Value::Object(self.vm.global),
            EventTargetId::Document => match global_get(&mut self.vm, "document") {
                Value::Object(d) => Value::Object(d),
                _ => Value::Object(self.vm.global),
            },
            EventTargetId::Node(nid) => Value::Object(
                create_element_object(&mut self.vm, handle.clone(), nid).map_err(|e| self.vm.describe_error(&e))?,
            ),
        })
    }

    /// Calls `f` from the host's top level with the default allowance.
    fn call_host(&mut self, f: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        self.arm(DEFAULT_TICKS, Some(Instant::now() + Duration::from_millis(HOST_CALL_MS)));
        let vm = &mut self.vm;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vm.call_toplevel(f, this, args)))
            .unwrap_or_else(|_| Err(Value::str("JS execution aborted safely (runtime panic recovered)")));
        self.disarm();
        r
    }

    fn dispatch_global_event(&mut self, target: EventTargetId, event_type: &str) {
        let Some(handle) = self.dom_handle.clone() else { return };
        let listeners = handle.events.take_phase_listeners(target, event_type, None);
        let Ok(target_val) = self.target_value(&handle, target) else { return };
        let handler_prop = format!("on{event_type}");
        let mut on_handler = get(&mut self.vm, &target_val, &handler_prop);
        // HTML: `<body onload>` (and the other window-reflecting handlers on `<body>` or
        // `<frameset>`) is the window's `onload` handler unless script replaced it.
        if !self.vm.is_callable(&on_handler)
            && target == EventTargetId::Window
            && BODY_WINDOW_HANDLERS.contains(&event_type)
            && let Some(code) = body_window_handler_code(&handle.dom.borrow(), &handler_prop)
        {
            let wrapped = format!("(function(event){{ {code} \n}})");
            self.arm(DEFAULT_TICKS, None);
            let compiled = self.vm.eval(&wrapped);
            self.disarm();
            if let Ok(f) = compiled
                && self.vm.is_callable(&f)
            {
                on_handler = f;
            }
        }
        let has_on_handler = self.vm.is_callable(&on_handler);
        if listeners.is_empty() && !has_on_handler {
            return;
        }
        let event = plain_object(
            &mut self.vm,
            &[
                ("type", js_str(event_type)),
                ("target", target_val.clone()),
                ("currentTarget", target_val.clone()),
                ("bubbles", Value::Bool(true)),
                ("defaultPrevented", Value::Bool(false)),
            ],
        );
        let _pin = self.roots.pin(
            listeners
                .iter()
                .copied()
                .chain(event.as_object())
                .chain(on_handler.as_object()),
        );
        for cb in listeners {
            let cb = Value::Object(cb);
            if self.vm.is_callable(&cb) {
                let _ = self.call_host(&cb, target_val.clone(), std::slice::from_ref(&event));
            }
        }
        if has_on_handler {
            let _ = self.call_host(&on_handler, target_val.clone(), std::slice::from_ref(&event));
        }
        self.vm.gc_if_needed();
    }

    /// Lets the host veto script requests (`fetch` / XHR): `(request_url, page_url) -> allowed`.
    pub fn set_request_filter(&mut self, filter: crate::net::RequestFilter) {
        *self.net.filter.borrow_mut() = Some(filter);
    }

    /// Shares the engine's RFC 9111 `ResourceCache` with `fetch()` / `XMLHttpRequest`.
    pub fn set_resource_cache(&mut self, cache: Arc<nirvana_net::cache::ResourceCache>) {
        *self.net.cache.borrow_mut() = Some(cache);
    }

    /// Settles `fetch` / XHR requests and delivers pending Worker / MessagePort /
    /// BroadcastChannel events. Returns how many items settled.
    pub fn pump_network(&mut self) -> usize {
        let net = self.net.clone();
        let workers = self.workers.clone();
        let sw = self.sw.clone();
        self.arm(DEFAULT_TICKS, Some(Instant::now() + Duration::from_millis(MICROTASK_DRAIN_MS)));
        let vm = &mut self.vm;
        let n_net = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| net.pump(vm))).unwrap_or(0);
        let n_wk = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workers.pump(vm))).unwrap_or(0);
        let n_sw = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sw.pump(vm))).unwrap_or(0);
        self.disarm();
        n_net + n_wk + n_sw
    }

    /// Delivers pending events from Dedicated Workers, SharedWorkers, MessagePorts, and BroadcastChannels.
    pub fn pump_workers(&mut self) -> usize {
        let workers = self.workers.clone();
        self.arm(DEFAULT_TICKS, Some(Instant::now() + Duration::from_millis(MICROTASK_DRAIN_MS)));
        let vm = &mut self.vm;
        let n = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workers.pump(vm))).unwrap_or(0);
        self.disarm();
        n
    }

    /// Installs a custom script loader for `Worker` / `SharedWorker` scripts (e.g. tests or Service Worker routing).
    pub fn set_worker_script_loader(&self, loader: nirvana_workers::ScriptLoader) {
        self.workers.set_script_loader(loader);
    }

    /// Snapshot of live dedicated/shared workers and message telemetry for this realm.
    pub fn worker_stats(&self) -> nirvana_workers::WorkerPoolStats {
        self.workers.stats()
    }

    /// Accesses this realm's `StorageHub` (IndexedDB, CacheStorage, OPFS, QuotaManager).
    pub fn storage_hub(&self) -> &nirvana_storage::StorageHub {
        &self.storage_hub
    }

    /// Accesses this realm's `ServiceWorkerManager`.
    pub fn service_workers(&self) -> &nirvana_sw::ServiceWorkerManager {
        &self.sw.manager
    }

    /// Installs a custom script loader for `navigator.serviceWorker.register(...)`.
    pub fn set_sw_script_loader(&self, loader: nirvana_sw::SwScriptLoader) {
        self.sw.set_script_loader(loader);
    }

    /// Script requests still waiting for a response.
    pub fn pending_network(&self) -> usize {
        self.net.pending()
    }

    pub fn step_timers(&mut self, delta_ms: u64) -> usize {
        self.step_timers_budgeted(delta_ms, None)
    }

    pub fn step_timers_with_budget(&mut self, delta_ms: u64, budget: &mut ScriptBudget) -> usize {
        self.step_timers_budgeted(delta_ms, Some(budget))
    }

    fn step_timers_budgeted(&mut self, delta_ms: u64, mut budget: Option<&mut ScriptBudget>) -> usize {
        // Jobs a drain left queued when its slice ran out run before the next tasks.
        if self.vm.has_pending_jobs() {
            self.flush_microtasks();
        }
        let settled = self.pump_network();
        // The step advances a virtual clock by `delta_ms`, firing timers in due order. A
        // timer a callback schedules inside the step (a `setTimeout(0)` chain, React's
        // MessageChannel scheduler) runs in the same step once its own delay has elapsed,
        // as in a browser, instead of waiting for the next step. The frame budget and
        // MAX_TIMER_FIRES_PER_STEP bound a page that keeps re-arming zero-delay timers.
        let mut elapsed = 0u64;
        let mut count = 0usize;
        let cap = MAX_TIMER_FIRES_PER_STEP;
        loop {
            if count >= cap {
                break;
            }
            let next = {
                let timers = self.timer_queue.timers.borrow();
                timers
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.remaining_ms <= delta_ms - elapsed)
                    .min_by_key(|(i, t)| (t.remaining_ms, *i))
                    .map(|(i, t)| (i, t.remaining_ms))
            };
            let Some((idx, due)) = next else { break };
            // Check the budget before taking the timer, so a timer the frame cannot run
            // stays queued for the next step instead of being dropped.
            let reserved = match budget.as_deref_mut() {
                Some(budget) => match budget.reserve_script() {
                    Ok(slice) => Some((slice, Instant::now() + Duration::from_millis(budget.run_deadline_ms()))),
                    Err(_) => {
                        self.counters.add_blocked_scripts(1);
                        break;
                    }
                },
                None => None,
            };
            let (timer_id, cb, args) = {
                let mut timers = self.timer_queue.timers.borrow_mut();
                for t in timers.iter_mut() {
                    t.remaining_ms = t.remaining_ms.saturating_sub(due);
                }
                elapsed += due;
                self.timer_queue.advance_virtual(due);
                let t = &mut timers[idx];
                let fired = (t.id, t.callback, t.args.clone());
                if t.is_interval {
                    // Browsers clamp repeating timers to at least 4 ms.
                    t.remaining_ms = t.delay_ms.max(4);
                } else {
                    timers.remove(idx);
                }
                fired
            };
            count += 1;
            // A one-shot timer has left the queue; keep its callback alive until it runs.
            let _pin = self.roots.pin(
                std::iter::once(cb).chain(args.iter().filter_map(Value::as_object)).collect::<Vec<_>>(),
            );
            let cb_val = Value::Object(cb);
            if !self.vm.is_callable(&cb_val) || self.runaway_timers.borrow().contains(&cb) {
                if let Some(budget) = budget.as_deref_mut() {
                    budget.finish_script(false);
                }
                continue;
            }
            let (limit, deadline) = match reserved {
                Some((slice, deadline)) => (slice, Some(deadline)),
                None => (0, None),
            };
            // Timer callbacks run in small slices; a callback that spins is stopped early
            // instead of costing the full page-script allowance on every tick.
            let limit = if limit > 0 { limit.min(TIMER_LOOP_LIMIT) } else { TIMER_LOOP_LIMIT };
            let runaway_deadline = Instant::now() + Duration::from_millis(RUNAWAY_TIMER_MS);
            let deadline = Some(deadline.map_or(runaway_deadline, |d| d.min(runaway_deadline)));
            self.arm(limit.saturating_mul(TICKS_PER_ITERATION), deadline);
            let started = Instant::now();
            let vm = &mut self.vm;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                vm.call_toplevel(&cb_val, Value::Undefined, &args).map_err(|e| vm.describe_error(&e))
            }));
            self.disarm();
            // The microtask checkpoint after the task runs with the normal drain allowance,
            // not the callback's small slice: promise jobs a timer starts (an `import()`
            // evaluating a large chunk, a framework's render) were cut off half way.
            if !matches!(&outcome, Ok(Err(err)) if is_budget_abort(err)) && outcome.is_ok() {
                self.flush_microtasks();
            }
            if let Ok(Err(err)) = &outcome {
                self.report_error(&format!("timer: {err}"));
            }
            let aborted = match &outcome {
                Ok(Err(err)) => is_budget_abort(err),
                Err(_) => true,
                Ok(Ok(_)) => false,
            };
            if std::env::var_os("NIRVANA_PROFILE").is_some() && started.elapsed().as_millis() > 50 {
                let src = self.vm.display(&cb_val);
                let head: String = src.chars().take(160).collect();
                eprintln!("PROFILE slow timer {} ms aborted={aborted}: {head}", started.elapsed().as_millis());
            }
            // A callback that was forcibly aborted by the timer budget/deadline spun out of
            // control: drop its pending timers and stop re-arming it. Never blacklist a
            // callback that completed normally (e.g. a single React hydration commit).
            if aborted {
                self.timer_queue.timers.borrow_mut().retain(|t| t.id != timer_id && t.callback != cb);
                self.runaway_timers.borrow_mut().push(cb);
            }
            if let Some(budget) = budget.as_deref_mut() {
                if std::env::var_os("NIRVANA_PROFILE").is_some() && (aborted || budget.is_exhausted()) {
                    eprintln!("PROFILE timer budget: aborted={aborted} remaining_ms={} ran={} ms", budget.remaining_ms(), started.elapsed().as_millis());
                }
                budget.finish_script(aborted);
                if aborted || budget.is_exhausted() {
                    self.counters.add_script_budget_aborts(1);
                }
            }
            self.vm.gc_if_needed();
        }
        let rest = delta_ms.saturating_sub(elapsed);
        self.timer_queue.advance_virtual(rest);
        for t in self.timer_queue.timers.borrow_mut().iter_mut() {
            t.remaining_ms = t.remaining_ms.saturating_sub(rest);
        }
        count + settled
    }

    /// Dispatches a DOM event through the full W3C 3-phase path:
    /// 1. Capture: `Window -> Document -> ancestors`
    /// 2. Target: `target_node` (listeners + inline `on<type>` attribute)
    /// 3. Bubble: `ancestors -> Document -> Window` (listeners + inline `on<type>`)
    ///
    /// Returns `Ok(true)` if the default action is allowed, `Ok(false)` if `preventDefault()` was called.
    pub fn dispatch_event(&mut self, target_node: NodeId, event_type: &str) -> Result<bool, String> {
        self.dispatch_event_impl(target_node, event_type, true, None, &[])
    }

    /// Dispatches a CSS animation or transition event (`transitionend`, `animationstart`,
    /// ...): it bubbles, cannot be cancelled, is a `TransitionEvent` or `AnimationEvent`,
    /// and carries `propertyName` or `animationName`, `elapsedTime` in seconds and
    /// `pseudoElement` (CSS Transitions 1 §6, CSS Animations 1 §4).
    pub fn dispatch_css_animation_event(
        &mut self,
        target_node: NodeId,
        event_type: &str,
        name: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<bool, String> {
        let name_key = if event_type.starts_with("transition") { "propertyName" } else { "animationName" };
        let extra = [
            ("cancelable", Value::Bool(false)),
            (name_key, js_str(name)),
            ("elapsedTime", Value::Number(elapsed_s)),
            ("pseudoElement", js_str(pseudo_element)),
        ];
        self.dispatch_event_impl(target_node, event_type, true, None, &extra)
    }

    /// Dispatches a bubbling pointer, mouse or touch event carrying the tap position.
    /// `client` is the position in the viewport and `page` in the document, both in CSS px.
    /// Touch events (`touchstart`, `touchend`, ...) also get `touches`, `targetTouches` and
    /// `changedTouches` lists holding one touch point. Returns `false` when a listener called
    /// `preventDefault()`.
    pub fn dispatch_pointer_event(
        &mut self,
        target_node: NodeId,
        event_type: &str,
        client: (f32, f32),
        page: (f32, f32),
    ) -> Result<bool, String> {
        self.dispatch_event_impl(target_node, event_type, true, Some(PointerInfo { client, page }), &[])
    }

    /// Dispatches a non-bubbling DOM event (e.g. `<script>` / `<link>` `load` or `error`) directly on `target_node`.
    pub fn dispatch_event_non_bubbling(&mut self, target_node: NodeId, event_type: &str) -> Result<bool, String> {
        self.dispatch_event_impl(target_node, event_type, false, None, &[])
    }

    fn dispatch_event_impl(
        &mut self,
        target_node: NodeId,
        event_type: &str,
        bubbles: bool,
        pointer: Option<PointerInfo>,
        extra: &[(&'static str, Value)],
    ) -> Result<bool, String> {
        let Some(handle) = self.dom_handle.clone() else {
            return Ok(true);
        };
        // A tap the engine delivers is a user activation (HTML §6.4.3): it lets the page
        // open a popup or start media for a few seconds.
        if pointer.is_some() && matches!(event_type, "pointerdown" | "pointerup" | "mousedown" | "mouseup" | "touchend" | "click") {
            handle.user_activation.set(Some(std::time::Instant::now()));
            handle.has_been_active.set(true);
        }
        // A `change` the engine delivers is the user committing a new value: from now on
        // the control shows `:user-valid` / `:user-invalid` (HTML §4.10.18.4).
        if event_type == "change" {
            handle.dom.borrow_mut().set_user_validity(target_node, true);
        }

        // Ancestors from target up to root (excluding Document root node)
        let mut ancestors = Vec::new();
        // A path through a shadow tree (the target in one, or under a shadow host) needs
        // shadow roots, slots and retargeting, which the DOM prelude's dispatch handles.
        let mut through_shadow;
        {
            let dom = handle.dom.borrow();
            through_shadow = dom.is_shadow_node(target_node);
            let mut curr = dom.parent(target_node);
            while let Some(node_id) = curr {
                if dom.node_type(node_id) != Some(nirvana_dom::NodeType::Document) {
                    ancestors.push(node_id);
                }
                through_shadow = through_shadow || dom.is_shadow_host(node_id);
                curr = dom.parent(node_id);
            }
        }

        let target_val = self.target_value(&handle, EventTargetId::Node(target_node))?;
        let stopped = Rc::new(Cell::new(false));
        let stopped_now = Rc::new(Cell::new(false));
        let prevented = Rc::new(Cell::new(false));

        let mut props: Vec<(&str, Value)> = vec![
            ("type", js_str(event_type)),
            ("target", target_val.clone()),
            ("currentTarget", target_val.clone()),
            ("bubbles", Value::Bool(bubbles)),
            ("cancelable", Value::Bool(true)),
            ("defaultPrevented", Value::Bool(false)),
            ("eventPhase", Value::Number(0.0)),
            ("isTrusted", Value::Bool(true)),
            // UI events cross shadow boundaries; `change`, `load` and the like do not.
            ("composed", Value::Bool(is_composed_event(event_type))),
            ("timeStamp", Value::Number(event_epoch().elapsed().as_secs_f64() * 1000.0)),
        ];
        if let Some(p) = pointer {
            let (cx, cy) = (f64::from(p.client.0), f64::from(p.client.1));
            let (px, py) = (f64::from(p.page.0), f64::from(p.page.1));
            let pressed = matches!(
                event_type,
                "pointerdown" | "mousedown" | "touchstart" | "pointermove" | "touchmove"
            );
            props.extend([
                ("clientX", Value::Number(cx)),
                ("clientY", Value::Number(cy)),
                ("x", Value::Number(cx)),
                ("y", Value::Number(cy)),
                ("pageX", Value::Number(px)),
                ("pageY", Value::Number(py)),
                ("screenX", Value::Number(cx)),
                ("screenY", Value::Number(cy)),
                ("offsetX", Value::Number(0.0)),
                ("offsetY", Value::Number(0.0)),
                ("button", Value::Number(0.0)),
                ("buttons", Value::Number(if pressed { 1.0 } else { 0.0 })),
                ("detail", Value::Number(1.0)),
                ("altKey", Value::Bool(false)),
                ("ctrlKey", Value::Bool(false)),
                ("metaKey", Value::Bool(false)),
                ("shiftKey", Value::Bool(false)),
                ("relatedTarget", Value::Null),
            ]);
            if event_type.starts_with("pointer") {
                props.extend([
                    ("pointerId", Value::Number(1.0)),
                    ("pointerType", js_str("touch")),
                    ("isPrimary", Value::Bool(true)),
                    ("width", Value::Number(1.0)),
                    ("height", Value::Number(1.0)),
                    ("pressure", Value::Number(if pressed { 0.5 } else { 0.0 })),
                ]);
            }
            if event_type.starts_with("touch") {
                let touch = plain_object(
                    &mut self.vm,
                    &[
                        ("identifier", Value::Number(0.0)),
                        ("target", target_val.clone()),
                        ("clientX", Value::Number(cx)),
                        ("clientY", Value::Number(cy)),
                        ("pageX", Value::Number(px)),
                        ("pageY", Value::Number(py)),
                        ("screenX", Value::Number(cx)),
                        ("screenY", Value::Number(cy)),
                        ("radiusX", Value::Number(1.0)),
                        ("radiusY", Value::Number(1.0)),
                        ("force", Value::Number(1.0)),
                    ],
                );
                let _pin_touch = self.roots.pin(touch.as_object());
                // A lifted finger is no longer in `touches`.
                let lifted = matches!(event_type, "touchend" | "touchcancel");
                let active = if lifted { Vec::new() } else { vec![touch.clone()] };
                let touches = self.vm.new_array(active.clone());
                let _pin_a = self.roots.pin(touches.as_object());
                let target_touches = self.vm.new_array(active);
                let _pin_b = self.roots.pin(target_touches.as_object());
                let changed = self.vm.new_array(vec![touch]);
                let _pin_c = self.roots.pin(changed.as_object());
                props.extend([
                    ("touches", touches),
                    ("targetTouches", target_touches),
                    ("changedTouches", changed),
                ]);
            }
        }
        // Fields of the event's own interface, over the defaults above.
        for (key, value) in extra {
            match props.iter_mut().find(|(k, _)| *k == *key) {
                Some(slot) => slot.1 = value.clone(),
                None => props.push((key, value.clone())),
            }
        }
        let _pin_props = self.roots.pin(props.iter().filter_map(|(_, v)| v.as_object()));
        let event = plain_object(&mut self.vm, &props);
        let Value::Object(ev) = event else { return Ok(true) };
        {
            let s = stopped.clone();
            // `_stop` / `_stopNow` are the flags the DOM prelude's dispatch reads.
            self.vm.define_host_fn(ev, "stopPropagation", 0, move |vm, this, _, _| {
                s.set(true);
                set(vm, &this, "_stop", Value::Bool(true));
                Ok(Value::Undefined)
            });
            let (s, sn) = (stopped.clone(), stopped_now.clone());
            self.vm.define_host_fn(ev, "stopImmediatePropagation", 0, move |vm, this, _, _| {
                s.set(true);
                sn.set(true);
                set(vm, &this, "_stop", Value::Bool(true));
                set(vm, &this, "_stopNow", Value::Bool(true));
                Ok(Value::Undefined)
            });
            let p = prevented.clone();
            self.vm.define_host_fn(ev, "preventDefault", 0, move |vm, this, _, _| {
                p.set(true);
                set(vm, &this, "defaultPrevented", Value::Bool(true));
                Ok(Value::Undefined)
            });
        }
        let _pin_event = self.roots.pin([ev]);
        // Give the event the interface its type has (MouseEvent, KeyboardEvent, ...).
        let adopt = crate::host::global_get(&mut self.vm, "__nirvanaAdoptEvent");
        if self.vm.is_callable(&adopt) {
            let _pin_a = self.roots.pin(adopt.as_object());
            let _ = self.call_host(&adopt, Value::Undefined, &[event.clone(), js_str(event_type)]);
        }
        let inline_attr = format!("on{event_type}");

        let fire = |rt: &mut Self, target: EventTargetId, phase: i32, capture: Option<bool>, run_inline: bool| -> Result<(), String> {
            let listeners = handle.events.take_phase_listeners(target, event_type, capture);
            let inline_code = match target {
                EventTargetId::Node(nid) if run_inline => handle
                    .dom
                    .borrow()
                    .get_attribute(nid, &inline_attr)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                _ => None,
            };
            // `el.onclick = fn` handlers live on the wrapper; cheap to skip when absent.
            if listeners.is_empty() && inline_code.is_none() && !run_inline {
                return Ok(());
            }
            let curr = rt.target_value(&handle, target)?;
            let prop_handler = if run_inline { get(&mut rt.vm, &curr, &inline_attr) } else { Value::Undefined };
            let has_prop = rt.vm.is_callable(&prop_handler);
            if listeners.is_empty() && inline_code.is_none() && !has_prop {
                return Ok(());
            }
            let _pin = rt.roots.pin(listeners.iter().copied().chain(prop_handler.as_object()));
            set(&mut rt.vm, &event, "currentTarget", curr.clone());
            set(&mut rt.vm, &event, "eventPhase", Value::Number(phase as f64));

            // Inline HTML `on<type>="..."` handler, when the element's `on<type>` property
            // doesn't already stand for it (the DOM prelude compiles the attribute into the
            // property, and a script-set property replaces the attribute).
            if !has_prop
                && let Some(code) = inline_code
            {
                let wrapped = format!("(function(event){{ {code} }})");
                rt.arm(DEFAULT_TICKS, None);
                let compiled = rt.vm.eval(&wrapped);
                rt.disarm();
                if let Ok(f) = compiled
                    && rt.vm.is_callable(&f)
                {
                    let _pin_f = rt.roots.pin(f.as_object());
                    if let Ok(Value::Bool(false)) = rt.call_host(&f, curr.clone(), std::slice::from_ref(&event)) {
                        prevented.set(true);
                        set(&mut rt.vm, &event, "defaultPrevented", Value::Bool(true));
                    }
                }
            }
            // `el.on<type>` property handler.
            if has_prop
                && let Ok(Value::Bool(false)) = rt.call_host(&prop_handler, curr.clone(), std::slice::from_ref(&event))
            {
                prevented.set(true);
                set(&mut rt.vm, &event, "defaultPrevented", Value::Bool(true));
            }
            for listener in listeners {
                if stopped_now.get() {
                    break;
                }
                let l = Value::Object(listener);
                if rt.vm.is_callable(&l) {
                    let _ = rt.call_host(&l, curr.clone(), std::slice::from_ref(&event));
                }
            }
            Ok(())
        };

        // `window.event` holds the event while it is being dispatched (old scripts and
        // inline handlers read it); the value before is put back afterwards, so nested
        // dispatches and a page's own global `event` come out as they were.
        let prev_window_event = crate::host::global_get(&mut self.vm, "event");
        let _pin_prev = self.roots.pin(prev_window_event.as_object());
        crate::host::global_set(&mut self.vm, "event", event.clone());
        let shadow_dispatch = if through_shadow {
            let f = crate::host::global_get(&mut self.vm, "__nirvanaDispatchPath");
            self.vm.is_callable(&f).then_some(f)
        } else {
            None
        };
        if let Some(f) = shadow_dispatch {
            set(&mut self.vm, &event, "_stop", Value::Bool(false));
            set(&mut self.vm, &event, "_stopNow", Value::Bool(false));
            let _pin_f = self.roots.pin(f.as_object());
            let r = self.call_host(&f, Value::Undefined, &[target_val.clone(), event.clone()]);
            crate::host::global_set(&mut self.vm, "event", prev_window_event);
            if matches!(r, Ok(Value::Bool(false))) {
                prevented.set(true);
            }
            if let Value::Bool(true) = get(&mut self.vm, &event, "defaultPrevented") {
                prevented.set(true);
            }
            self.flush_microtasks();
            self.vm.gc_if_needed();
            return Ok(!prevented.get());
        }
        let phases = (|| -> Result<(), String> {
        // Phase 1: Capture (Window -> Document -> top-down ancestors)
        fire(self, EventTargetId::Window, 1, Some(true), false)?;
        if !stopped.get() {
            fire(self, EventTargetId::Document, 1, Some(true), false)?;
        }
        for &anc in ancestors.iter().rev() {
            if stopped.get() {
                break;
            }
            fire(self, EventTargetId::Node(anc), 1, Some(true), false)?;
        }
        // Phase 2: Target
        if !stopped.get() {
            fire(self, EventTargetId::Node(target_node), 2, None, true)?;
        }
        // Phase 3: Bubble (bottom-up ancestors -> Document -> Window)
        if bubbles {
            for &anc in &ancestors {
                if stopped.get() {
                    break;
                }
                fire(self, EventTargetId::Node(anc), 3, Some(false), true)?;
            }
            if !stopped.get() {
                fire(self, EventTargetId::Document, 3, Some(false), false)?;
            }
            if !stopped.get() {
                fire(self, EventTargetId::Window, 3, Some(false), false)?;
            }
        }
        Ok(())
        })();
        crate::host::global_set(&mut self.vm, "event", prev_window_event);
        phases?;

        // Drain microtasks queued by click/event handlers (Promises, React state updates)
        self.flush_microtasks();
        self.vm.gc_if_needed();
        Ok(!prevented.get())
    }

    pub fn has_mutated(&self) -> bool {
        self.dom_handle.as_ref().map(|h| *h.mutated.borrow()).unwrap_or(false)
    }

    pub fn clear_mutated(&self) {
        if let Some(ref h) = self.dom_handle {
            *h.mutated.borrow_mut() = false;
        }
    }

    pub fn logs(&self) -> Vec<LogEntry> {
        self.log_store.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// Records an uncaught script error in the console buffer (`console.error` level).
    pub fn report_error(&self, message: &str) {
        if let Ok(mut logs) = self.log_store.lock()
            && logs.len() < 500
        {
            logs.push(LogEntry {
                level: crate::console::LogLevel::Error,
                message: message.to_string(),
            });
        }
    }

    pub fn clear_logs(&self) {
        if let Ok(mut lock) = self.log_store.lock() {
            lock.clear();
        }
    }

    /// The engine behind this realm.
    pub fn vm_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    /// Looks up text content registered for an in-memory `blob:` URL created by `URL.createObjectURL`.
    pub fn resolve_blob_text(&mut self, url: &str) -> Option<String> {
        if let Some(s) = self.module_loader.get_blob_source(url) {
            return Some(s);
        }
        let f = global_get(&mut self.vm, "__nirvanaBlobFor");
        if self.vm.is_callable(&f)
            && let Ok(b) = self.vm.call(&f, priti12::Value::Undefined, &[js_str(url)])
            && b.as_object().is_some()
        {
            let t = crate::host::get(&mut self.vm, &b, "_text");
            if !t.is_nullish() {
                return to_str(&mut self.vm, &t).ok();
            }
        }
        None
    }

    /// The bytes of the Blob an in-memory `blob:` URL names (`URL.createObjectURL`), for
    /// images and other binary loads.
    pub fn resolve_blob_bytes(&mut self, url: &str) -> Option<Vec<u8>> {
        let f = global_get(&mut self.vm, "__nirvanaBlobFor");
        if !self.vm.is_callable(&f) {
            return None;
        }
        let b = self.vm.call(&f, priti12::Value::Undefined, &[js_str(url)]).ok()?;
        b.as_object()?;
        let u8 = crate::host::get(&mut self.vm, &b, "_u8");
        priti12::typed_array::bytes_of(&self.vm, &u8)
    }

    /// Calls the page's global function `name` with these nodes as arguments, then runs
    /// the microtasks it queued. `Ok(false)` when there is no such function.
    pub fn call_global_with_nodes(&mut self, name: &str, nodes: &[NodeId]) -> Result<bool, String> {
        let Some(handle) = self.dom_handle.clone() else { return Ok(false) };
        let f = global_get(&mut self.vm, name);
        if !self.vm.is_callable(&f) {
            return Ok(false);
        }
        let mut args = Vec::with_capacity(nodes.len());
        for &n in nodes {
            args.push(self.target_value(&handle, EventTargetId::Node(n))?);
        }
        let result = self.vm.call(&f, Value::Undefined, &args);
        let _ = self.vm.run_jobs_toplevel();
        result.map(|_| true).map_err(|_| format!("{name} threw"))
    }

    /// Calls the page's global function `name` with `node` and then `strings` (`None` is
    /// passed as `null`), runs the microtasks it queued, and returns its result as a
    /// string. `None` when there is no such function or it threw.
    pub fn call_global_with_node_and_strings(&mut self, name: &str, node: NodeId, strings: &[Option<&str>]) -> Option<String> {
        let handle = self.dom_handle.clone()?;
        let f = global_get(&mut self.vm, name);
        if !self.vm.is_callable(&f) {
            return None;
        }
        let mut args = Vec::with_capacity(strings.len() + 1);
        args.push(self.target_value(&handle, EventTargetId::Node(node)).ok()?);
        for s in strings {
            args.push(s.map_or(Value::Null, js_str));
        }
        let result = self.vm.call(&f, Value::Undefined, &args);
        let _ = self.vm.run_jobs_toplevel();
        let value = result.ok()?;
        to_str(&mut self.vm, &value).ok()
    }

    /// Reads a global as a string (`None` if it is `undefined`); handy for host probes.
    pub fn global_string(&mut self, name: &str) -> Option<String> {
        let v = global_get(&mut self.vm, name);
        if v.is_undefined() {
            return None;
        }
        to_str(&mut self.vm, &v).ok()
    }
}

impl JsRuntime {
    /// Stops this realm's workers and detaches it from service workers, as dropping it
    /// does, without freeing its heap yet. Safe to call more than once.
    pub fn shut_down_background_work(&mut self) {
        self.workers.shutdown();
        self.sw.shutdown();
    }
}

impl Drop for JsRuntime {
    fn drop(&mut self) {
        self.workers.shutdown();
        self.sw.shutdown();
    }
}

impl std::fmt::Debug for JsRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsRuntime")
            .field("logs", &self.logs().len())
            .field("has_dom", &self.dom_handle.is_some())
            .finish()
    }
}

fn init_storage(vm: &mut Vm, backend: Rc<RefCell<StorageBackend>>, origin: Rc<RefCell<String>>) {
    let local = create_storage_object(vm, backend.clone(), false, origin.clone());
    let session = create_storage_object(vm, backend, true, origin);
    let g = vm.global;
    vm.define(g, "localStorage".into(), local);
    vm.define(g, "sessionStorage".into(), session);
}

/// Event types whose `on<type>` content attribute on `<body>` or `<frameset>` sets the
/// window's handler (HTML "Window-reflecting body element event handler set").
const BODY_WINDOW_HANDLERS: &[&str] = &[
    "load", "blur", "error", "focus", "resize", "scroll", "afterprint", "beforeprint", "beforeunload",
    "hashchange", "languagechange", "message", "offline", "online", "pagehide", "pageshow", "popstate",
    "rejectionhandled", "storage", "unhandledrejection", "unload",
];

/// The source of the `<body>` (or `<frameset>`) handler attribute `attr`, if set.
fn body_window_handler_code(dom: &nirvana_dom::DomTree, attr: &str) -> Option<String> {
    let html = dom
        .children(dom.root_id())
        .into_iter()
        .find(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("html")))?;
    let body = dom
        .children(html)
        .into_iter()
        .find(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("body") || t.eq_ignore_ascii_case("frameset")))?;
    let code = dom.get_attribute(body, attr)?.trim();
    (!code.is_empty()).then(|| code.to_string())
}

/// Whether an event the engine delivers is composed (UI Events; HTML): pointer, mouse,
/// touch, key, focus, wheel and input events cross shadow-root boundaries.
fn is_composed_event(event_type: &str) -> bool {
    event_type.starts_with("pointer")
        || event_type.starts_with("mouse")
        || event_type.starts_with("touch")
        || event_type.starts_with("key")
        || event_type.starts_with("focus")
        || event_type.starts_with("composition")
        || matches!(event_type, "click" | "dblclick" | "auxclick" | "contextmenu" | "wheel" | "blur" | "input" | "beforeinput")
}
