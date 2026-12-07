//! A single document realm backed by Boa.
//!
//! One [`JsRuntime`] is one realm: it owns a fresh `Context`, its own console buffer,
//! timer queue, identity-cached DOM bindings, and capture/bubble event registry.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use boa_engine::{
    builtins::promise::PromiseState,
    js_string,
    module::Module,
    native_function::NativeFunction,
    object::ObjectInitializer,
    property::Attribute,
    Context, JsObject, JsValue, Source,
};
use boa_gc::{Finalize, Trace};
use nirvana_dom::NodeId;
use nirvana_net::sandbox::SandboxCounters;

use crate::budget::ScriptBudget;
use crate::console::{init_console, LogEntry, LogStore};
use crate::dom::{create_element_object, init_dom, DomHandle, ScrollIntent, SharedDom};
use crate::events::EventTargetId;
use crate::storage::{create_storage_object, StorageBackend};
use crate::timers::{init_timers, TimerQueue};

static REALM_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Trace, Finalize)]
struct FlagCapture {
    #[unsafe_ignore_trace]
    flag: Rc<RefCell<bool>>,
}

#[derive(Clone, Trace, Finalize)]
struct DualFlagCapture {
    #[unsafe_ignore_trace]
    stop: Rc<RefCell<bool>>,
    #[unsafe_ignore_trace]
    stop_immediate: Rc<RefCell<bool>>,
}

/// Loop-iteration ceiling for one timer callback.
const TIMER_LOOP_LIMIT: u64 = 400_000;
/// A timer callback running longer than this is treated as a runaway.
const RUNAWAY_TIMER_MS: u64 = 300;

pub struct JsRuntime {
    context: Context,
    log_store: LogStore,
    timer_queue: TimerQueue,
    /// Timer callbacks that hit the loop limit or ran too long; they are not run again.
    runaway_timers: Vec<JsObject>,
    dom_handle: Option<DomHandle>,
    storage_backend: Rc<RefCell<StorageBackend>>,
    current_origin: Rc<RefCell<String>>,
    current_url: Rc<RefCell<String>>,
    cookie_jar: Rc<RefCell<nirvana_net::cookie::CookieJar>>,
    counters: SandboxCounters,
    realm_id: u64,
    net: crate::net::NetBridge,
    module_loader: Rc<crate::module_loader::NirvanaModuleLoader>,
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
        let log_store: LogStore = Arc::new(Mutex::new(Vec::new()));
        let timer_queue = TimerQueue::new();
        let current_origin = Rc::new(RefCell::new(origin.to_string()));
        let current_url = Rc::new(RefCell::new(url.to_string()));
        let net = crate::net::NetBridge::new(cookie_jar.clone(), current_url.clone());
        let module_loader = Rc::new(crate::module_loader::NirvanaModuleLoader::new(
            current_url.clone(),
            net.clone(),
        ));

        let mut context = Context::builder()
            .module_loader(module_loader.clone())
            .build()
            .unwrap_or_default();
        context.runtime_limits_mut().set_loop_iteration_limit(2_000_000);
        context.runtime_limits_mut().set_recursion_limit(512);

        let _ = init_console(&mut context, log_store.clone());
        let _ = init_timers(&mut context, timer_queue.clone());
        init_storage(&mut context, storage_backend.clone(), current_origin.clone());
        crate::webapi::install_web_apis(&mut context);
        crate::net::install_net(&mut context, net.clone());

        Self {
            context,
            log_store,
            timer_queue,
            runaway_timers: Vec::new(),
            dom_handle: None,
            storage_backend,
            current_origin,
            current_url,
            cookie_jar,
            counters: SandboxCounters::default(),
            realm_id: REALM_COUNTER.fetch_add(1, Ordering::Relaxed),
            net,
            module_loader,
        }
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

    /// Publishes laid-out border-box rectangles `[x, y, w, h, is_fixed]` in CSS px to JS so
    /// `getBoundingClientRect()`, `offsetWidth/Height`, and `IntersectionObserver` see real layout.
    pub fn set_layout_rects(&self, rects: std::collections::HashMap<NodeId, [f32; 5]>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.layout_rects.borrow_mut() = rects;
        }
    }

    /// Updates the viewport scroll offset seen by `getBoundingClientRect()`.
    pub fn set_scroll_offset(&self, x: f32, y: f32) {
        if let Some(ref handle) = self.dom_handle {
            *handle.scroll_offset.borrow_mut() = (x, y);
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
        let handle = DomHandle::new_with_cookies(
            dom,
            self.cookie_jar.clone(),
            self.current_url.clone(),
        );
        init_dom(&mut self.context, handle.clone()).map_err(|e| format!("{e}"))?;
        self.dom_handle = Some(handle);
        Ok(())
    }

    pub fn set_origin(&mut self, origin: &str) {
        *self.current_origin.borrow_mut() = origin.to_string();
    }

    pub fn origin(&self) -> String {
        self.current_origin.borrow().clone()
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
            handle.cookie_jar = jar;
        }
    }

    pub fn storage_backend(&self) -> Rc<RefCell<StorageBackend>> {
        self.storage_backend.clone()
    }

    /// Consumes a pending JS-initiated navigation (`window.location.href = ...`), if any.
    pub fn take_pending_navigation(&self) -> Option<String> {
        self.dom_handle
            .as_ref()
            .and_then(|h| h.pending_navigation.borrow_mut().take())
    }

    /// Consumes a pending JS-initiated scroll (`window.scrollTo` / `el.scrollIntoView`), if any.
    pub fn take_pending_scroll(&self) -> Option<ScrollIntent> {
        self.dom_handle
            .as_ref()
            .and_then(|h| h.pending_scroll.borrow_mut().take())
    }

    /// Drains the ES Promise / `queueMicrotask` job queue safely inside `catch_unwind`.
    pub fn flush_microtasks(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.context.run_jobs();
        }));
    }

    /// Evaluates `code` in this realm and drains microtasks.
    pub fn eval(&mut self, code: &str) -> Result<String, String> {
        let source = Source::from_bytes(code.as_bytes());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match self.context.eval(source) {
                Ok(val) => {
                    let _ = self.context.run_jobs();
                    let res = val
                        .to_string(&mut self.context)
                        .map(|s| s.to_std_string_escaped())
                        .unwrap_or_else(|e| format!("[Conversion Error: {e}]"));
                    Ok(res)
                }
                Err(err) => Err(format!("{err}")),
            }
        }));
        match outcome {
            Ok(res) => res,
            Err(_) => Err("JS execution aborted safely (runtime panic recovered)".to_string()),
        }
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
    /// [`NirvanaModuleLoader`] and draining all microtask / module-evaluation jobs.
    pub fn eval_module(&mut self, code: &str, url: Option<&str>) -> Result<(), String> {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let path_buf = url.map(std::path::PathBuf::from);
            let src = Source::from_reader(code.as_bytes(), path_buf.as_deref());
            let module = Module::parse(src, None, &mut self.context).map_err(|e| format!("{e}"))?;
            if let Some(u) = url {
                self.module_loader.insert_cached(u, module.clone());
            }
            let promise = module.load_link_evaluate(&mut self.context);
            let _ = self.context.run_jobs();
            match promise.state() {
                PromiseState::Rejected(err) => {
                    let mut msg = err
                        .to_string(&mut self.context)
                        .map(|s| s.to_std_string_escaped())
                        .unwrap_or_else(|_| "Module evaluation rejected".to_string());
                    if let Some(obj) = err.as_object() {
                        if let Ok(stack) = obj.get(js_string!("stack"), &mut self.context) {
                            if !stack.is_undefined() {
                                if let Ok(st) = stack.to_string(&mut self.context) {
                                    let s = st.to_std_string_escaped();
                                    let trimmed: String = s.chars().take(400).collect();
                                    if !trimmed.is_empty() {
                                        msg.push_str(" | ");
                                        msg.push_str(&trimmed.replace('\n', " <- "));
                                    }
                                }
                            }
                        }
                    }
                    Err(msg)
                }
                _ => Ok(()),
            }
        }));
        match outcome {
            Ok(res) => res,
            Err(_) => Err("ES module aborted safely (runtime panic recovered)".to_string()),
        }
    }

    /// Evaluates an ES module inside a frame [`ScriptBudget`].
    pub fn eval_module_budgeted(
        &mut self,
        code: &str,
        url: Option<&str>,
        budget: &mut ScriptBudget,
    ) -> Result<(), String> {
        let slice = match budget.reserve_script() {
            Ok(slice) => slice,
            Err(reason) => {
                self.counters.add_blocked_scripts(1);
                return Err(reason.to_string());
            }
        };

        let previous_limit = self.context.runtime_limits().loop_iteration_limit();
        self.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(slice);
        priti12_probe(code, true);
        let result = self.eval_module(code, url);
        self.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(previous_limit);

        let hit_runtime_limit = matches!(&result, Err(err) if err.contains("RuntimeLimitError"));
        budget.finish_script(hit_runtime_limit);
        if hit_runtime_limit || budget.is_exhausted() {
            self.counters.add_script_budget_aborts(1);
        }

        match result {
            Ok(()) => Ok(()),
            Err(err) if hit_runtime_limit => {
                Err(format!("script aborted by frame budget: {err}"))
            }
            Err(err) => Err(err),
        }
    }

    /// Evaluates `code` inside a frame [`ScriptBudget`].
    pub fn eval_budgeted(
        &mut self,
        code: &str,
        budget: &mut ScriptBudget,
    ) -> Result<String, String> {
        let slice = match budget.reserve_script() {
            Ok(slice) => slice,
            Err(reason) => {
                self.counters.add_blocked_scripts(1);
                return Err(reason.to_string());
            }
        };

        let previous_limit = self.context.runtime_limits().loop_iteration_limit();
        self.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(slice);
        priti12_probe(code, false);
        let started = std::time::Instant::now();
        let result = self.eval(code);
        if std::env::var_os("NIRVANA_PROFILE").is_some() {
            let head: String = code.chars().take(70).collect::<String>().replace('\n', " ");
            eprintln!(
                "PROFILE script {} ms, {} bytes, {}: {head}",
                started.elapsed().as_millis(),
                code.len(),
                if result.is_ok() { "ok" } else { "err" }
            );
        }
        self.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(previous_limit);

        let hit_runtime_limit = matches!(&result, Err(err) if err.contains("RuntimeLimitError"));
        budget.finish_script(hit_runtime_limit);
        if hit_runtime_limit || budget.is_exhausted() {
            self.counters.add_script_budget_aborts(1);
        }

        match result {
            Ok(value) => Ok(value),
            Err(err) if hit_runtime_limit => {
                Err(format!("script aborted by frame budget: {err}"))
            }
            Err(err) => Err(err),
        }
    }

    /// Fires `DOMContentLoaded` and `load` document lifecycle events and drains microtasks + 0ms timers.
    pub fn dispatch_document_ready(&mut self, budget: Option<&mut ScriptBudget>) {
        if let Some(ref handle) = self.dom_handle {
            *handle.ready_state.borrow_mut() = "interactive".to_string();
        }
        let _ = self.dispatch_global_event(EventTargetId::Document, "DOMContentLoaded");
        let _ = self.dispatch_global_event(EventTargetId::Window, "DOMContentLoaded");
        self.flush_microtasks();
        if let Some(b) = budget {
            let _ = self.step_timers_with_budget(0, b);
        } else {
            let _ = self.step_timers(0);
        }
        if let Some(ref handle) = self.dom_handle {
            *handle.ready_state.borrow_mut() = "complete".to_string();
        }
        let _ = self.dispatch_global_event(EventTargetId::Window, "load");
        self.flush_microtasks();
    }

    fn dispatch_global_event(&mut self, target: EventTargetId, event_type: &str) -> Result<(), String> {
        let Some(ref handle) = self.dom_handle.clone() else {
            return Ok(());
        };
        let listeners = handle.events.take_phase_listeners(target, event_type, None);
        if listeners.is_empty() {
            return Ok(());
        }
        let target_val = match target {
            EventTargetId::Window => self.context.global_object().into(),
            EventTargetId::Document => self
                .context
                .global_object()
                .get(js_string!("document"), &mut self.context)
                .unwrap_or_else(|_| self.context.global_object().into()),
            EventTargetId::Node(nid) => create_element_object(&mut self.context, handle.clone(), nid)
                .map_err(|e| format!("{e}"))?
                .into(),
        };
        let event_obj = ObjectInitializer::new(&mut self.context)
            .property(js_string!("type"), js_string!(event_type), Attribute::all())
            .property(js_string!("target"), target_val.clone(), Attribute::all())
            .property(js_string!("currentTarget"), target_val.clone(), Attribute::all())
            .property(js_string!("bubbles"), true, Attribute::all())
            .property(js_string!("defaultPrevented"), false, Attribute::all())
            .build();
        for cb in listeners {
            if cb.is_callable() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = cb.call(&target_val, &[event_obj.clone().into()], &mut self.context);
                }));
            }
        }
        Ok(())
    }

    /// Lets the host veto script requests (`fetch` / XHR): `(request_url, page_url) -> allowed`.
    pub fn set_request_filter(&mut self, filter: crate::net::RequestFilter) {
        *self.net.filter.borrow_mut() = Some(filter);
    }

    /// Settles `fetch` / XHR requests whose responses have arrived. Returns how many settled.
    pub fn pump_network(&mut self) -> usize {
        let net = self.net.clone();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| net.pump(&mut self.context)))
            .unwrap_or(0)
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

    fn step_timers_budgeted(
        &mut self,
        delta_ms: u64,
        mut budget: Option<&mut ScriptBudget>,
    ) -> usize {
        let settled = self.pump_network();
        let mut to_fire = Vec::new();
        {
            let mut timers = self.timer_queue.timers.borrow_mut();
            let mut i = 0;
            while i < timers.len() {
                if timers[i].remaining_ms <= delta_ms {
                    to_fire.push((timers[i].id, timers[i].is_interval, timers[i].callback.clone()));
                    if timers[i].is_interval {
                        timers[i].remaining_ms = timers[i].delay_ms;
                        i += 1;
                    } else {
                        timers.remove(i);
                    }
                } else {
                    timers[i].remaining_ms -= delta_ms;
                    i += 1;
                }
            }
        }

        let count = to_fire.len();
        for (timer_id, is_interval, cb) in to_fire {
            if !cb.is_callable() || self.runaway_timers.iter().any(|r| JsObject::equals(r, &cb)) {
                continue;
            }
            let limit = match budget.as_deref_mut() {
                Some(budget) => match budget.reserve_script() {
                    Ok(slice) => slice,
                    Err(_) => {
                        self.counters.add_blocked_scripts(1);
                        continue;
                    }
                },
                None => 0,
            };
            let previous_limit = self.context.runtime_limits().loop_iteration_limit();
            // Timer callbacks run in small slices; a callback that spins is stopped early
            // instead of costing the full page-script allowance on every tick.
            let limit = if limit > 0 { limit.min(TIMER_LOOP_LIMIT) } else { TIMER_LOOP_LIMIT };
            self.context.runtime_limits_mut().set_loop_iteration_limit(limit);
            let started = std::time::Instant::now();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let r = cb.call(&JsValue::undefined(), &[], &mut self.context);
                let _ = self.context.run_jobs();
                r
            }));
            self.context
                .runtime_limits_mut()
                .set_loop_iteration_limit(previous_limit);
            if let Ok(Err(err)) = &outcome {
                self.report_error(&format!("timer: {err}"));
            }
            let aborted = match &outcome {
                Ok(Err(err)) => err.to_string().contains("RuntimeLimitError"),
                Err(_) => true,
                Ok(Ok(_)) => false,
            };
            // A callback that ran away (or hogged the thread) will do it again when it is
            // re-armed: drop its pending timers and never run that function again.
            if std::env::var_os("NIRVANA_PROFILE").is_some() && started.elapsed().as_millis() > 50 {
                let src = JsValue::from(cb.clone())
                    .to_string(&mut self.context)
                    .map(|s| s.to_std_string_escaped())
                    .unwrap_or_default();
                let head: String = src.chars().take(160).collect();
                eprintln!("PROFILE slow timer {} ms aborted={aborted}: {head}", started.elapsed().as_millis());
            }
            if aborted || started.elapsed() > std::time::Duration::from_millis(RUNAWAY_TIMER_MS) {
                self.timer_queue
                    .timers
                    .borrow_mut()
                    .retain(|t| t.id != timer_id && !JsObject::equals(&t.callback, &cb));
                self.runaway_timers.push(cb.clone());
            } else if aborted && is_interval {
                self.timer_queue.timers.borrow_mut().retain(|t| t.id != timer_id);
            }
            if let Some(budget) = budget.as_deref_mut() {
                budget.finish_script(aborted);
                if aborted || budget.is_exhausted() {
                    self.counters.add_script_budget_aborts(1);
                }
            }
        }
        count + settled
    }

    /// Dispatches a DOM event through the full W3C 3-phase path:
    /// 1. Capture: `Window -> Document -> ancestors`
    /// 2. Target: `target_node` (listeners + inline `on<type>` attribute)
    /// 3. Bubble: `ancestors -> Document -> Window` (listeners + inline `on<type>`)
    /// Returns `Ok(true)` if the default action is allowed, `Ok(false)` if `preventDefault()` was called.
    pub fn dispatch_event(&mut self, target_node: NodeId, event_type: &str) -> Result<bool, String> {
        let Some(handle) = self.dom_handle.clone() else {
            return Ok(true);
        };

        // Ancestors from target up to root (excluding Document root node)
        let mut ancestors_from_target = Vec::new();
        {
            let dom = handle.dom.borrow();
            let mut curr = dom.parent(target_node);
            while let Some(node_id) = curr {
                if dom.node_type(node_id) != Some(nirvana_dom::NodeType::Document) {
                    ancestors_from_target.push(node_id);
                }
                curr = dom.parent(node_id);
            }
        }

        let target_obj = create_element_object(&mut self.context, handle.clone(), target_node)
            .map_err(|e| format!("{e}"))?;

        let stopped_flag = Rc::new(RefCell::new(false));
        let stopped_immediate_flag = Rc::new(RefCell::new(false));
        let prevented_flag = Rc::new(RefCell::new(false));

        let stop_prop_fn = NativeFunction::from_copy_closure_with_captures(
            |_this, _args, cap, _ctx| {
                *cap.flag.borrow_mut() = true;
                Ok(JsValue::undefined())
            },
            FlagCapture { flag: stopped_flag.clone() },
        );
        let stop_imm_fn = NativeFunction::from_copy_closure_with_captures(
            |_this, _args, cap, _ctx| {
                *cap.stop.borrow_mut() = true;
                *cap.stop_immediate.borrow_mut() = true;
                Ok(JsValue::undefined())
            },
            DualFlagCapture {
                stop: stopped_flag.clone(),
                stop_immediate: stopped_immediate_flag.clone(),
            },
        );
        let prevent_def_fn = NativeFunction::from_copy_closure_with_captures(
            |this, _args, cap, ctx| {
                *cap.flag.borrow_mut() = true;
                if let Some(obj) = this.as_object() {
                    let _ = obj.set(js_string!("defaultPrevented"), true, false, ctx);
                }
                Ok(JsValue::undefined())
            },
            FlagCapture { flag: prevented_flag.clone() },
        );

        let event_obj = ObjectInitializer::new(&mut self.context)
            .property(js_string!("type"), js_string!(event_type), Attribute::all())
            .property(js_string!("target"), target_obj.clone(), Attribute::all())
            .property(js_string!("currentTarget"), target_obj.clone(), Attribute::all())
            .property(js_string!("bubbles"), true, Attribute::all())
            .property(js_string!("cancelable"), true, Attribute::all())
            .property(js_string!("defaultPrevented"), false, Attribute::all())
            .property(js_string!("eventPhase"), 0, Attribute::all())
            .function(stop_prop_fn, js_string!("stopPropagation"), 0)
            .function(stop_imm_fn, js_string!("stopImmediatePropagation"), 0)
            .function(prevent_def_fn, js_string!("preventDefault"), 0)
            .build();

        let inline_attr = format!("on{}", event_type.to_ascii_lowercase());

        // Helper closure to invoke listeners on one target
        let fire_target = |ctx_self: &mut Self,
                               target: EventTargetId,
                               phase: i32,
                               capture_filter: Option<bool>,
                               run_inline: bool|
         -> Result<(), String> {
            let listeners = handle
                .events
                .take_phase_listeners(target, event_type, capture_filter);
            let inline_code = if run_inline {
                if let EventTargetId::Node(nid) = target {
                    handle
                        .dom
                        .borrow()
                        .get_attribute(nid, &inline_attr)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                } else {
                    None
                }
            } else {
                None
            };
            if listeners.is_empty() && inline_code.is_none() {
                return Ok(());
            }

            let curr_val: JsValue = match target {
                EventTargetId::Window => ctx_self.context.global_object().into(),
                EventTargetId::Document => ctx_self
                    .context
                    .global_object()
                    .get(js_string!("document"), &mut ctx_self.context)
                    .unwrap_or_else(|_| ctx_self.context.global_object().into()),
                EventTargetId::Node(nid) => {
                    create_element_object(&mut ctx_self.context, handle.clone(), nid)
                        .map_err(|e| format!("{e}"))?
                        .into()
                }
            };
            let _ = event_obj.set(js_string!("currentTarget"), curr_val.clone(), false, &mut ctx_self.context);
            let _ = event_obj.set(js_string!("eventPhase"), phase, false, &mut ctx_self.context);

            // Execute inline HTML `on<type>="..."` handler if present
            if let Some(code) = inline_code {
                let wrapped = format!("(function(event){{ {code} }})");
                let ret_false = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Ok(fn_val) = ctx_self.context.eval(Source::from_bytes(wrapped.as_bytes()))
                        && let Some(callable) = fn_val.as_callable()
                        && let Ok(res) = callable.call(&curr_val, &[event_obj.clone().into()], &mut ctx_self.context)
                    {
                        return res.as_boolean() == Some(false);
                    }
                    false
                }))
                .unwrap_or(false);
                if ret_false {
                    *prevented_flag.borrow_mut() = true;
                    let _ = event_obj.set(js_string!("defaultPrevented"), true, false, &mut ctx_self.context);
                }
            }

            // Execute JS property handler `el.onclick` if assigned as a function
            if run_inline
                && let Some(obj) = curr_val.as_object()
                && let Ok(prop_fn) = obj.get(js_string!(inline_attr.as_str()), &mut ctx_self.context)
                && let Some(callable) = prop_fn.as_callable()
            {
                let ret_false = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    callable
                        .call(&curr_val, &[event_obj.clone().into()], &mut ctx_self.context)
                        .ok()
                        .and_then(|v| v.as_boolean())
                        == Some(false)
                }))
                .unwrap_or(false);
                if ret_false {
                    *prevented_flag.borrow_mut() = true;
                    let _ = event_obj.set(js_string!("defaultPrevented"), true, false, &mut ctx_self.context);
                }
            }

            for listener in listeners {
                if *stopped_immediate_flag.borrow() {
                    break;
                }
                if listener.is_callable() {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _ = listener.call(
                            &curr_val,
                            &[event_obj.clone().into()],
                            &mut ctx_self.context,
                        );
                    }));
                }
            }
            Ok(())
        };

        // Phase 1: Capture (Window -> Document -> top-down ancestors)
        fire_target(self, EventTargetId::Window, 1, Some(true), false)?;
        if !*stopped_flag.borrow() {
            fire_target(self, EventTargetId::Document, 1, Some(true), false)?;
        }
        for &anc in ancestors_from_target.iter().rev() {
            if *stopped_flag.borrow() {
                break;
            }
            fire_target(self, EventTargetId::Node(anc), 1, Some(true), false)?;
        }

        // Phase 2: Target
        if !*stopped_flag.borrow() {
            fire_target(self, EventTargetId::Node(target_node), 2, None, true)?;
        }

        // Phase 3: Bubble (bottom-up ancestors -> Document -> Window)
        for &anc in &ancestors_from_target {
            if *stopped_flag.borrow() {
                break;
            }
            fire_target(self, EventTargetId::Node(anc), 3, Some(false), true)?;
        }
        if !*stopped_flag.borrow() {
            fire_target(self, EventTargetId::Document, 3, Some(false), false)?;
        }
        if !*stopped_flag.borrow() {
            fire_target(self, EventTargetId::Window, 3, Some(false), false)?;
        }

        // Drain microtasks queued by click/event handlers (Promises, React state updates)
        self.flush_microtasks();

        Ok(!*prevented_flag.borrow())
    }

    pub fn has_mutated(&self) -> bool {
        self.dom_handle
            .as_ref()
            .map(|h| *h.mutated.borrow())
            .unwrap_or(false)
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
        if let Ok(mut logs) = self.log_store.lock() {
            if logs.len() < 500 {
                logs.push(LogEntry {
                    level: crate::console::LogLevel::Error,
                    message: message.to_string(),
                });
            }
        }
    }

    pub fn clear_logs(&self) {
        if let Ok(mut lock) = self.log_store.lock() {
            lock.clear();
        }
    }

    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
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

fn init_storage(
    context: &mut Context,
    backend: Rc<RefCell<StorageBackend>>,
    origin: Rc<RefCell<String>>,
) {
    if let Ok(local) = create_storage_object(context, backend.clone(), false, origin.clone()) {
        let _ = context.register_global_property(
            js_string!("localStorage"),
            local.clone(),
            Attribute::all(),
        );
        let global = context.global_object();
        if let Ok(win) = global.get(js_string!("window"), context)
            && let Some(win_obj) = win.as_object()
        {
            let _ = win_obj.set(js_string!("localStorage"), local, false, context);
        }
    }
    if let Ok(session) = create_storage_object(context, backend, true, origin) {
        let _ = context.register_global_property(
            js_string!("sessionStorage"),
            session.clone(),
            Attribute::all(),
        );
        let global = context.global_object();
        if let Ok(win) = global.get(js_string!("window"), context)
            && let Some(win_obj) = win.as_object()
        {
            let _ = win_obj.set(js_string!("sessionStorage"), session, false, context);
        }
    }
}

#[allow(dead_code)]
fn _ensure_js_object_used(_: &JsObject) {}

/// With `NIRVANA_PRITI12` set, also parses each page script with priti12 (Nirvana's own
/// engine, being built to replace Boa) and logs the result, to measure it on real pages.
fn priti12_probe(code: &str, module: bool) {
    if std::env::var_os("NIRVANA_PRITI12").is_none() {
        return;
    }
    if let Some(dir) = std::env::var_os("NIRVANA_PRITI12_DUMP") {
        let name = format!("{}-{}.js", if module { "module" } else { "script" }, code.len());
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), code);
    }
    let started = std::time::Instant::now();
    let result = if module { priti12::parse_module(code) } else { priti12::parse_script(code) };
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(_) => eprintln!("[priti12] ok {} bytes {ms:.1} ms", code.len()),
        Err(e) => {
            let col = (e.span.start as usize).min(code.len());
            let near: String = code[code.floor_char_boundary(col.saturating_sub(40))..code.floor_char_boundary((col + 40).min(code.len()))].replace(['\n', '\r'], " ");
            eprintln!("[priti12] FAIL {} bytes: {e} near `{near}`", code.len());
        }
    }
}
