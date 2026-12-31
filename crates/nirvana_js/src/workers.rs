//! Main-thread JS bindings for `nirvana_workers`:
//! - `globalThis.Worker` (real OS threads, supports `blob:`, `data:`, and `http(s):` URLs)
//! - `globalThis.SharedWorker` (origin+URL+name deduplicated threads with `.port`)
//! - `globalThis.MessageChannel` & `globalThis.MessagePort` (entangled cross-thread ports)
//! - `globalThis.BroadcastChannel` (origin-scoped pub-sub across realms & workers)
//! - `globalThis.structuredClone(value, { transfer })` (HTML §2.7.3)
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_url::Url;
use nirvana_workers::{
    BroadcastHub, BroadcastId, PortHub, PortId, ScriptLoader, SharedWorkerConnect, SharedWorkerHub,
    WorkerConfig, WorkerEvent, WorkerId, WorkerManager, WorkerPoolStats, WorkerTelemetry,
    structured_deserialize, structured_serialize,
};
use priti12::{Value, Vm};

use crate::module_loader::NirvanaModuleLoader;

/// Shared handle to a page's worker subsystem, pumped from `JsRuntime::pump_network` & `step_timers`.
#[derive(Clone)]
pub struct WorkersHostState {
    inner: Rc<RefCell<WorkersInner>>,
    cross_origin_isolated: Rc<std::cell::Cell<bool>>,
}

struct WorkersInner {
    manager: WorkerManager,
    shared: SharedWorkerHub,
    ports: PortHub,
    broadcasts: BroadcastHub,
    telemetry: WorkerTelemetry,
    local_ports: Vec<PortId>,
    local_broadcasts: Vec<BroadcastId>,
    current_origin: Rc<RefCell<String>>,
    current_url: Rc<RefCell<String>>,
    module_loader: Rc<NirvanaModuleLoader>,
    custom_loader: Option<ScriptLoader>,
}

impl WorkersHostState {
    /// Whether the document may share memory with workers started from now on.
    pub fn set_cross_origin_isolated(&self, isolated: bool) {
        self.cross_origin_isolated.set(isolated);
        self.inner.borrow_mut().manager.set_cross_origin_isolated(isolated);
    }

    pub fn new(
        current_origin: Rc<RefCell<String>>,
        current_url: Rc<RefCell<String>>,
        module_loader: Rc<NirvanaModuleLoader>,
    ) -> Self {
        let ports = PortHub::new();
        let broadcasts = BroadcastHub::new();
        let manager = WorkerManager::new(ports.clone(), broadcasts.clone());
        let shared = SharedWorkerHub::new(ports.clone(), broadcasts.clone());
        Self {
            cross_origin_isolated: Rc::default(),
            inner: Rc::new(RefCell::new(WorkersInner {
                manager,
                shared,
                ports,
                broadcasts,
                telemetry: WorkerTelemetry::default(),
                local_ports: Vec::new(),
                local_broadcasts: Vec::new(),
                current_origin,
                current_url,
                module_loader,
                custom_loader: None,
            })),
        }
    }

    /// Installs a custom script loader for workers (useful for offline tests or Service Workers).
    pub fn set_script_loader(&self, loader: ScriptLoader) {
        self.inner.borrow_mut().custom_loader = Some(loader);
    }

    /// Returns a snapshot of live worker counts and message telemetry.
    pub fn stats(&self) -> WorkerPoolStats {
        let st = self.inner.borrow();
        st.telemetry.snapshot(st.manager.live_count(), st.shared.active_count())
    }

    /// Returns the number of currently alive dedicated + shared workers.
    pub fn active_workers(&self) -> usize {
        let st = self.inner.borrow();
        st.manager.live_count() + st.shared.active_count()
    }

    /// Delivers all pending messages/errors from Dedicated Workers, SharedWorkers,
    /// entangled `MessagePort`s, and `BroadcastChannel`s into the main-thread `Vm`.
    pub fn pump(&self, vm: &mut Vm) -> usize {
        let mut delivered = 0usize;

        // 1. Drain Dedicated Worker events.
        let worker_events = { self.inner.borrow_mut().manager.drain_events() };
        for ev in worker_events {
            match ev {
                WorkerEvent::Message { worker_id, data } => {
                    if !data.transferred_ports.is_empty() {
                        let mut st = self.inner.borrow_mut();
                        for &pid in &data.transferred_ports {
                            if !st.local_ports.contains(&pid) {
                                st.local_ports.push(pid);
                            }
                        }
                    }
                    let Ok(val) = structured_deserialize(vm, &data) else { continue };
                    let ports_arr = wrap_main_ports(vm, &data.transferred_ports);
                    let g = Value::Object(vm.global);
                    if let Ok(dispatch) = vm.get(&g, "__nirvanaMainWorkerMsg")
                        && vm.is_callable(&dispatch)
                    {
                        let _ = vm.call(
                            &dispatch,
                            Value::Undefined,
                            &[Value::Number(worker_id.0 as f64), val, ports_arr],
                        );
                        let _ = vm.run_jobs();
                        self.inner.borrow().telemetry.record_deliver();
                        delivered += 1;
                    }
                }
                WorkerEvent::Error { worker_id, message, filename, lineno } => {
                    self.inner.borrow().telemetry.record_error();
                    let g = Value::Object(vm.global);
                    if let Ok(dispatch) = vm.get(&g, "__nirvanaMainWorkerErr")
                        && vm.is_callable(&dispatch)
                    {
                        let _ = vm.call(
                            &dispatch,
                            Value::Undefined,
                            &[
                                Value::Number(worker_id.0 as f64),
                                Value::str(&message),
                                Value::str(&filename),
                                Value::Number(lineno as f64),
                            ],
                        );
                        let _ = vm.run_jobs();
                        delivered += 1;
                    }
                }
                WorkerEvent::Console { worker_id, level, text } => {
                    let g = Value::Object(vm.global);
                    if let Ok(cons) = vm.get(&g, "console")
                        && let Ok(func) = vm.get(&cons, if level.is_empty() { "log" } else { &level })
                        && vm.is_callable(&func)
                    {
                        let line = format!("[worker#{}] {text}", worker_id.0);
                        let _ = vm.call(&func, cons, &[Value::str(&line)]);
                    }
                }
                WorkerEvent::Terminated { .. } => {}
            }
        }

        // 2. Drain SharedWorker errors (surface to any registered listeners).
        let shared_errs = { self.inner.borrow().shared.drain_errors() };
        for err in shared_errs {
            self.inner.borrow().telemetry.record_error();
            let g = Value::Object(vm.global);
            if let Ok(dispatch) = vm.get(&g, "__nirvanaMainSharedErr")
                && vm.is_callable(&dispatch)
            {
                let _ = vm.call(
                    &dispatch,
                    Value::Undefined,
                    &[
                        Value::Number(err.worker_id.0 as f64),
                        Value::str(&err.message),
                        Value::str(&err.filename),
                    ],
                );
                let _ = vm.run_jobs();
                delivered += 1;
            }
        }

        // 3. Drain entangled MessagePort messages owned by the main thread.
        let port_msgs = {
            let st = self.inner.borrow();
            if st.local_ports.is_empty() {
                Vec::new()
            } else {
                st.ports.drain_for_ports(&st.local_ports)
            }
        };
        for (pid, msgs) in port_msgs {
            for rec in msgs {
                if !rec.transferred_ports.is_empty() {
                    let mut st = self.inner.borrow_mut();
                    for &tp in &rec.transferred_ports {
                        if !st.local_ports.contains(&tp) {
                            st.local_ports.push(tp);
                        }
                    }
                }
                let Ok(val) = structured_deserialize(vm, &rec) else { continue };
                let ports_arr = wrap_main_ports(vm, &rec.transferred_ports);
                let g = Value::Object(vm.global);
                if let Ok(dispatch) = vm.get(&g, "__nirvanaMainPortMsg")
                    && vm.is_callable(&dispatch)
                {
                    let _ = vm.call(
                        &dispatch,
                        Value::Undefined,
                        &[Value::Number(pid.0 as f64), val, ports_arr],
                    );
                    let _ = vm.run_jobs();
                    self.inner.borrow().telemetry.record_deliver();
                    delivered += 1;
                }
            }
        }

        // 4. Drain BroadcastChannel messages owned by the main thread.
        let bc_msgs: Vec<(BroadcastId, Vec<nirvana_workers::SerializedRecord>)> = {
            let st = self.inner.borrow();
            st.local_broadcasts
                .iter()
                .filter_map(|&bid| {
                    let msgs = st.broadcasts.drain(bid);
                    if msgs.is_empty() { None } else { Some((bid, msgs)) }
                })
                .collect()
        };
        for (bid, msgs) in bc_msgs {
            for rec in msgs {
                let Ok(val) = structured_deserialize(vm, &rec) else { continue };
                let g = Value::Object(vm.global);
                if let Ok(dispatch) = vm.get(&g, "__nirvanaMainBcMsg")
                    && vm.is_callable(&dispatch)
                {
                    let _ = vm.call(
                        &dispatch,
                        Value::Undefined,
                        &[Value::Number(bid.0 as f64), val],
                    );
                    let _ = vm.run_jobs();
                    self.inner.borrow().telemetry.record_deliver();
                    delivered += 1;
                }
            }
        }

        delivered
    }

    /// Terminates all live dedicated & shared worker threads cleanly (called on `JsRuntime::drop`).
    pub fn shutdown(&self) {
        let mut st = self.inner.borrow_mut();
        st.manager.terminate_all();
        st.shared.shutdown_all();
        let bcs = std::mem::take(&mut st.local_broadcasts);
        for bid in bcs {
            st.broadcasts.close(bid);
        }
    }
}

fn wrap_main_ports(vm: &mut Vm, port_ids: &[PortId]) -> Value {
    if port_ids.is_empty() {
        return vm.new_array(Vec::new());
    }
    let g = Value::Object(vm.global);
    let wrap = vm.get(&g, "__nirvanaMainWrapPort").unwrap_or(Value::Undefined);
    let mut items = Vec::with_capacity(port_ids.len());
    for &pid in port_ids {
        if vm.is_callable(&wrap)
            && let Ok(p) = vm.call(&wrap, Value::Undefined, &[Value::Number(pid.0 as f64)])
        {
            items.push(p);
        }
    }
    vm.new_array(items)
}

fn collect_transfer_list(vm: &mut Vm, val: &Value) -> Vec<Value> {
    if val.is_nullish() {
        return Vec::new();
    }
    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len.min(1024));
    for i in 0..len.min(1024) {
        out.push(vm.get(val, &i.to_string()).unwrap_or(Value::Undefined));
    }
    out
}

fn decode_data_url_text(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        let bytes = decode_base64_simple(payload)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(percent_decode(payload))
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_base64_simple(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut i = 0;
    while i + 3 < clean.len() {
        let a = val(clean[i])?;
        let b = val(clean[i + 1])?;
        out.push((a << 2) | (b >> 4));
        if clean[i + 2] != b'=' {
            let c = val(clean[i + 2])?;
            out.push((b << 4) | (c >> 2));
            if clean[i + 3] != b'=' {
                let d = val(clean[i + 3])?;
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Some(out)
}

fn resolve_inline_worker_source(
    vm: &mut Vm,
    url: &str,
    module_loader: &NirvanaModuleLoader,
) -> Option<String> {
    if url.starts_with("blob:") {
        if let Some(s) = module_loader.get_blob_source(url) {
            return Some(s);
        }
        let g = Value::Object(vm.global);
        if let Ok(f) = vm.get(&g, "__nirvanaBlobFor")
            && vm.is_callable(&f)
            && let Ok(v) = vm.call(&f, Value::Undefined, &[Value::str(url)])
            && !v.is_nullish()
        {
            // The store holds the Blob itself (or, in the fallback store, its text).
            let text = if matches!(v, Value::Object(_)) { vm.get(&v, "_text").ok()? } else { v };
            if let Value::String(s) = text {
                return Some(s.to_string());
            }
        }
        return None;
    }
    if url.starts_with("data:") {
        return decode_data_url_text(url);
    }
    None
}

/// Gives each Dedicated Worker the web APIs the page has that work off the main thread:
/// `TextEncoder`/`TextDecoder`, `URL`, `atob`/`btoa`, `crypto.getRandomValues`,
/// `crypto.subtle` and the rest of [`crate::webapi::install_web_apis`].
pub fn worker_scope_init() -> nirvana_workers::worker::ScopeInit {
    std::sync::Arc::new(|vm: &mut Vm| {
        crate::webapi::install_web_apis(vm);
        crate::subtle_crypto::install_subtle_crypto(vm);
    })
}

fn resolve_worker_url(base_url: &str, spec: &str) -> String {
    if spec.starts_with("blob:") || spec.starts_with("data:") {
        return spec.to_string();
    }
    if let Ok(base) = Url::parse(base_url)
        && let Ok(joined) = base.join(spec)
    {
        return joined.as_str();
    }
    spec.to_string()
}

/// Installs `structuredClone`, `MessageChannel`, `MessagePort`, `BroadcastChannel`,
/// `Worker`, and `SharedWorker` onto `vm.global`.
pub fn install_workers(vm: &mut Vm, state: WorkersHostState) {
    let g = vm.global;

    // 1. Spec-compliant `structuredClone(value, options)` with `{ transfer }` & `DataCloneError`.
    let sc_fn = vm.new_host_fn("structuredClone", 1, |vm, _this, args, _| {
        let val = args.first().cloned().unwrap_or(Value::Undefined);
        let transfers = args
            .get(1)
            .and_then(|opts| vm.get(opts, "transfer").ok())
            .map(|t| collect_transfer_list(vm, &t))
            .unwrap_or_default();
        let rec = structured_serialize(vm, &val, &transfers)
            .map_err(|e| crate::host::dom_exception(vm, "DataCloneError", &e.0))?;
        structured_deserialize(vm, &rec)
            .map_err(|e| crate::host::dom_exception(vm, "DataCloneError", &e.0))
    });
    vm.define(g, Rc::from("structuredClone"), Value::Object(sc_fn));

    // 2. Worker native primitives
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaWorkerSpawn", 2, move |vm, _this, args, _| {
            let raw_url = args.first().map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
            let name = args.get(1).map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
            let (origin, base_url, ports, broadcasts, loader, ml, tel) = {
                let inner = st.inner.borrow();
                (
                    inner.current_origin.borrow().clone(),
                    inner.current_url.borrow().clone(),
                    inner.ports.clone(),
                    inner.broadcasts.clone(),
                    inner.custom_loader.clone(),
                    inner.module_loader.clone(),
                    inner.telemetry.clone(),
                )
            };
            let resolved = resolve_worker_url(&base_url, &raw_url);
            let inline_source = resolve_inline_worker_source(vm, &resolved, &ml);
            tel.try_acquire(&origin).map_err(|e| vm.type_error(&e))?;
            let wid = st
                .inner
                .borrow_mut()
                .manager
                .spawn(WorkerConfig {
                    script_url: resolved,
                    origin: origin.clone(),
                    name: name.to_string(),
                    inline_source,
                    ports,
                    broadcasts,
                    loader,
                    scope_init: Some(crate::workers::worker_scope_init()),
                })
                .map_err(|e| {
                    tel.release(&origin);
                    vm.type_error(&e)
                })?;
            Ok(Value::Number(wid.0 as f64))
        });
        vm.define(g, Rc::from("__nirvanaWorkerSpawn"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaWorkerPost", 3, move |vm, _this, args, _| {
            let wid = WorkerId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let transfers = args.get(2).map(|t| collect_transfer_list(vm, t)).unwrap_or_default();
            let rec = structured_serialize(vm, &msg, &transfers)
                .map_err(|e| crate::host::dom_exception(vm, "DataCloneError", &e.0))?;
            nirvana_workers::worker::check_shareable(vm, &rec, st.cross_origin_isolated.get())?;
            let inner = st.inner.borrow();
            inner.telemetry.record_post(rec.nodes.len() * 32);
            inner.manager.post_message(wid, rec);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaWorkerPost"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaWorkerTerminate", 1, move |vm, _this, args, _| {
            let wid = WorkerId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let mut inner = st.inner.borrow_mut();
            let origin = inner.current_origin.borrow().clone();
            inner.manager.terminate(wid);
            inner.telemetry.release(&origin);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaWorkerTerminate"), Value::Object(f));
    }

    // 3. SharedWorker native primitive
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSharedWorkerConnect", 2, move |vm, _this, args, _| {
            let raw_url = args.first().map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
            let name = args.get(1).map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
            let (origin, base_url, loader, ml, shared) = {
                let inner = st.inner.borrow();
                (
                    inner.current_origin.borrow().clone(),
                    inner.current_url.borrow().clone(),
                    inner.custom_loader.clone(),
                    inner.module_loader.clone(),
                    inner.shared.clone(),
                )
            };
            let resolved = resolve_worker_url(&base_url, &raw_url);
            let inline_source = resolve_inline_worker_source(vm, &resolved, &ml);
            let client = shared
                .connect(SharedWorkerConnect {
                    origin,
                    script_url: resolved,
                    name: name.to_string(),
                    inline_source,
                    loader,
                })
                .map_err(|e| vm.type_error(&e))?;
            {
                let mut inner = st.inner.borrow_mut();
                if !inner.local_ports.contains(&client.client_port) {
                    inner.local_ports.push(client.client_port);
                }
            }
            Ok(vm.new_array(vec![
                Value::Number(client.worker_id.0 as f64),
                Value::Number(client.client_port.0 as f64),
            ]))
        });
        vm.define(g, Rc::from("__nirvanaSharedWorkerConnect"), Value::Object(f));
    }

    // 4. MessageChannel / MessagePort native primitives
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainCreateChannel", 0, move |vm, _this, _args, _| {
            let mut inner = st.inner.borrow_mut();
            let (p1, p2) = inner.ports.create_channel();
            inner.local_ports.push(p1);
            inner.local_ports.push(p2);
            Ok(vm.new_array(vec![Value::Number(p1.0 as f64), Value::Number(p2.0 as f64)]))
        });
        vm.define(g, Rc::from("__nirvanaMainCreateChannel"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainPortPost", 3, move |vm, _this, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let transfers = args.get(2).map(|t| collect_transfer_list(vm, t)).unwrap_or_default();
            let rec = structured_serialize(vm, &msg, &transfers)
                .map_err(|e| crate::host::dom_exception(vm, "DataCloneError", &e.0))?;
            nirvana_workers::worker::check_shareable(vm, &rec, st.cross_origin_isolated.get())?;
            let inner = st.inner.borrow();
            inner.telemetry.record_post(rec.nodes.len() * 32);
            inner.ports.post_message(pid, rec);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaMainPortPost"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainPortStart", 1, move |vm, _this, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            st.inner.borrow().ports.start(pid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaMainPortStart"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainPortClose", 1, move |vm, _this, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            st.inner.borrow().ports.close(pid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaMainPortClose"), Value::Object(f));
    }

    // 5. BroadcastChannel native primitives
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainBcOpen", 1, move |vm, _this, args, _| {
            let name = args.first().map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
            let mut inner = st.inner.borrow_mut();
            let origin = inner.current_origin.borrow().clone();
            let bid = inner.broadcasts.open(&origin, name.as_ref());
            inner.local_broadcasts.push(bid);
            Ok(Value::Number(bid.0 as f64))
        });
        vm.define(g, Rc::from("__nirvanaMainBcOpen"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaMainBcPost", 2, move |vm, _this, args, _| {
            let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let rec = structured_serialize(vm, &msg, &[])
                .map_err(|e| crate::host::dom_exception(vm, "DataCloneError", &e.0))?;
            nirvana_workers::worker::check_shareable(vm, &rec, st.cross_origin_isolated.get())?;
            let inner = st.inner.borrow();
            inner.telemetry.record_post(rec.nodes.len() * 32);
            let _ = inner.broadcasts.post_message(bid, &rec);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaMainBcPost"), Value::Object(f));
    }

    {
        let st = state;
        let f = vm.new_host_fn("__nirvanaMainBcClose", 1, move |vm, _this, args, _| {
            let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let mut inner = st.inner.borrow_mut();
            inner.broadcasts.close(bid);
            inner.local_broadcasts.retain(|&id| id != bid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaMainBcClose"), Value::Object(f));
    }

    // Compiled once per thread, like the other preludes (not parsed again per realm).
    let _ = crate::host::eval_cached_prelude!(vm, MAIN_WORKERS_JS, "nirvana:workers");
}

const MAIN_WORKERS_JS: &str = r#"
(function(g) {
    var _workers = Object.create(null);
    var _sharedWorkers = Object.create(null);
    var _ports = Object.create(null);
    var _bcs = Object.create(null);

    function MessagePort(id) {
        this.__nirvanaPortId = id;
        this._onmessage = null;
        this._listeners = Object.create(null);
        _ports[id] = this;
    }
    Object.defineProperty(MessagePort.prototype, 'onmessage', {
        get: function() { return this._onmessage; },
        set: function(fn) {
            this._onmessage = typeof fn === 'function' ? fn : null;
            if (this._onmessage) this.start();
        },
        configurable: true
    });
    MessagePort.prototype.start = function() {
        __nirvanaMainPortStart(this.__nirvanaPortId);
    };
    MessagePort.prototype.close = function() {
        __nirvanaMainPortClose(this.__nirvanaPortId);
    };
    MessagePort.prototype.postMessage = function(data, transferOrOptions) {
        var transfer = Array.isArray(transferOrOptions)
            ? transferOrOptions
            : (transferOrOptions && Array.isArray(transferOrOptions.transfer) ? transferOrOptions.transfer : []);
        __nirvanaMainPortPost(this.__nirvanaPortId, data, transfer);
    };
    MessagePort.prototype.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    };
    MessagePort.prototype.removeEventListener = function(type, fn) {
        var list = this._listeners[type];
        if (!list) return;
        this._listeners[type] = list.filter(function(x) { return x !== fn; });
    };
    MessagePort.prototype.dispatchEvent = function(ev) {
        if (ev.type === 'message' && typeof this._onmessage === 'function') this._onmessage.call(this, ev);
        var list = (this._listeners[ev.type] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(this, ev);
        return true;
    };
    g.MessagePort = MessagePort;

    g.MessageChannel = function MessageChannel() {
        var ids = __nirvanaMainCreateChannel();
        this.port1 = new MessagePort(ids[0]);
        this.port2 = new MessagePort(ids[1]);
    };

    function BroadcastChannel(name) {
        this.name = String(name);
        this.__nirvanaBcId = __nirvanaMainBcOpen(this.name);
        this.onmessage = null;
        this.onmessageerror = null;
        this._listeners = Object.create(null);
        _bcs[this.__nirvanaBcId] = this;
    }
    BroadcastChannel.prototype.postMessage = function(data) {
        __nirvanaMainBcPost(this.__nirvanaBcId, data);
    };
    BroadcastChannel.prototype.close = function() {
        __nirvanaMainBcClose(this.__nirvanaBcId);
        delete _bcs[this.__nirvanaBcId];
    };
    BroadcastChannel.prototype.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    };
    BroadcastChannel.prototype.removeEventListener = function(type, fn) {
        var list = this._listeners[type];
        if (!list) return;
        this._listeners[type] = list.filter(function(x) { return x !== fn; });
    };
    g.BroadcastChannel = BroadcastChannel;

    function Worker(url, options) {
        var name = (options && options.name != null) ? String(options.name) : '';
        this.__nirvanaWorkerId = __nirvanaWorkerSpawn(String(url), name);
        this.onmessage = null;
        this.onerror = null;
        this.onmessageerror = null;
        this._listeners = Object.create(null);
        _workers[this.__nirvanaWorkerId] = this;
    }
    Worker.prototype.postMessage = function(data, transferOrOptions) {
        var transfer = Array.isArray(transferOrOptions)
            ? transferOrOptions
            : (transferOrOptions && Array.isArray(transferOrOptions.transfer) ? transferOrOptions.transfer : []);
        __nirvanaWorkerPost(this.__nirvanaWorkerId, data, transfer);
    };
    Worker.prototype.terminate = function() {
        __nirvanaWorkerTerminate(this.__nirvanaWorkerId);
        delete _workers[this.__nirvanaWorkerId];
    };
    Worker.prototype.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    };
    Worker.prototype.removeEventListener = function(type, fn) {
        var list = this._listeners[type];
        if (!list) return;
        this._listeners[type] = list.filter(function(x) { return x !== fn; });
    };
    g.Worker = Worker;

    function SharedWorker(url, nameOrOptions) {
        var name = '';
        if (typeof nameOrOptions === 'string') name = nameOrOptions;
        else if (nameOrOptions && nameOrOptions.name != null) name = String(nameOrOptions.name);
        var pair = __nirvanaSharedWorkerConnect(String(url), name);
        this.__nirvanaSharedId = pair[0];
        this.port = new MessagePort(pair[1]);
        this.onerror = null;
        this._listeners = Object.create(null);
        (_sharedWorkers[pair[0]] || (_sharedWorkers[pair[0]] = [])).push(this);
    }
    SharedWorker.prototype.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    };
    g.SharedWorker = SharedWorker;

    g.__nirvanaMainWrapPort = function(portId) {
        return _ports[portId] || new MessagePort(portId);
    };
    g.__nirvanaMainWorkerMsg = function(workerId, data, ports) {
        var w = _workers[workerId];
        if (!w) return;
        var ev = { type: 'message', data: data, origin: '', ports: ports || [] };
        if (typeof w.onmessage === 'function') w.onmessage.call(w, ev);
        var list = (w._listeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(w, ev);
    };
    g.__nirvanaMainWorkerErr = function(workerId, message, filename, lineno) {
        var w = _workers[workerId];
        if (!w) return;
        var ev = { type: 'error', message: message, filename: filename, lineno: lineno, colno: 0 };
        if (typeof w.onerror === 'function') w.onerror.call(w, ev);
        var list = (w._listeners['error'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(w, ev);
    };
    g.__nirvanaMainSharedErr = function(sharedId, message, filename) {
        var arr = _sharedWorkers[sharedId];
        if (!arr) return;
        var ev = { type: 'error', message: message, filename: filename, lineno: 0, colno: 0 };
        for (var j = 0; j < arr.length; j++) {
            var sw = arr[j];
            if (typeof sw.onerror === 'function') sw.onerror.call(sw, ev);
            var list = (sw._listeners['error'] || []).slice();
            for (var i = 0; i < list.length; i++) list[i].call(sw, ev);
        }
    };
    g.__nirvanaMainPortMsg = function(portId, data, ports) {
        var p = _ports[portId];
        if (!p) return;
        var ev = { type: 'message', data: data, origin: '', ports: ports || [] };
        if (typeof p._onmessage === 'function') p._onmessage.call(p, ev);
        var list = (p._listeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(p, ev);
    };
    g.__nirvanaMainBcMsg = function(bcId, data) {
        var bc = _bcs[bcId];
        if (!bc) return;
        var ev = { type: 'message', data: data, origin: '' };
        if (typeof bc.onmessage === 'function') bc.onmessage.call(bc, ev);
        var list = (bc._listeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(bc, ev);
    };
})(globalThis);
"#;
