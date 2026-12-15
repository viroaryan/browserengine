//! Real OS-thread Dedicated Web Worker runtime (`DedicatedWorkerGlobalScope`, HTML §10.2).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Each [`WorkerHandle`] spawns a dedicated `std::thread` with its own isolated
//! [`priti12::Vm`], event loop, timers (`setTimeout`/`setInterval`), `importScripts(...)`,
//! `postMessage`/`onmessage`/`onerror`, `close()`, `structuredClone`, `MessageChannel`,
//! `BroadcastChannel`, `console`, and `performance.now()`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nirvana_net::HttpHandler;
use nirvana_url::Url;
use priti12::{Value, Vm};

use crate::broadcast::{BroadcastHub, BroadcastId};
use crate::channel::PortHub;
use crate::clone::{
    PortId, SerializedRecord, structured_deserialize, structured_serialize,
};

/// Maximum concurrent workers per browsing context (prevents fork-bomb pages).
pub const MAX_WORKERS_PER_PAGE: usize = 16;
/// Default stack size for each worker OS thread (4 MiB).
const WORKER_STACK_BYTES: usize = 4 * 1024 * 1024;
/// Per-turn JS tick budget on a worker thread.
const WORKER_TURN_TICKS: u64 = 20_000_000;

/// Opaque identifier for a spawned Dedicated Worker.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WorkerId(pub u64);

/// Pluggable script loader for worker entry scripts and `importScripts(...)`.
/// Supports virtual/blob/inline scripts in tests & `nirvana_js` as well as real HTTP(S).
pub type ScriptLoader = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Installs the host's web platform APIs (`TextEncoder`, `crypto`, `URL`, ...) into a
/// worker's global scope before its script runs. Supplied by the embedder, which owns
/// those APIs.
pub type ScopeInit = Arc<dyn Fn(&mut Vm) + Send + Sync>;

/// Event delivered from a worker thread back to its owner (main thread or parent worker).
#[derive(Clone, Debug)]
pub enum WorkerEvent {
    Message { worker_id: WorkerId, data: SerializedRecord },
    Error { worker_id: WorkerId, message: String, filename: String, lineno: u32 },
    Console { worker_id: WorkerId, level: String, text: String },
    Terminated { worker_id: WorkerId },
}

/// Configuration used when spawning a new Dedicated Worker.
#[derive(Clone)]
pub struct WorkerConfig {
    pub script_url: String,
    pub origin: String,
    pub name: String,
    /// Optional pre-resolved source (e.g. `blob:` URL or inline source).
    pub inline_source: Option<String>,
    pub ports: PortHub,
    pub broadcasts: BroadcastHub,
    pub loader: Option<ScriptLoader>,
    pub scope_init: Option<ScopeInit>,
}

/// Commands sent from parent thread -> worker thread.
enum WorkerCmd {
    Message(SerializedRecord),
    Terminate,
}

struct WorkerInbox {
    queue: Mutex<VecDeque<WorkerCmd>>,
    wake: Condvar,
}

impl WorkerInbox {
    fn new() -> Self {
        Self { queue: Mutex::new(VecDeque::new()), wake: Condvar::new() }
    }

    fn push(&self, cmd: WorkerCmd) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(cmd);
        self.wake.notify_one();
    }

    fn pop_wait(&self, timeout: Duration) -> Option<WorkerCmd> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = q.pop_front() {
            return Some(c);
        }
        let (mut q, _) = self.wake.wait_timeout(q, timeout).unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }
}

/// Live handle to one OS-thread Dedicated Worker.
pub struct WorkerHandle {
    pub id: WorkerId,
    inbox: Arc<WorkerInbox>,
    terminated: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    /// Posts a structured-cloned message to the worker thread.
    pub fn post_message(&self, msg: SerializedRecord) -> bool {
        if self.terminated.load(Ordering::Acquire) {
            return false;
        }
        self.inbox.push(WorkerCmd::Message(msg));
        true
    }

    /// Signals the worker thread to stop immediately (`worker.terminate()`).
    pub fn terminate(&mut self) {
        self.terminated.store(true, Ordering::Release);
        self.inbox.push(WorkerCmd::Terminate);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }

    pub fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Manages all Dedicated Workers belonging to a single document / realm.
pub struct WorkerManager {
    next_id: AtomicU64,
    workers: HashMap<WorkerId, WorkerHandle>,
    events: Arc<Mutex<VecDeque<WorkerEvent>>>,
    pub ports: PortHub,
    pub broadcasts: BroadcastHub,
    pub default_loader: Option<ScriptLoader>,
    /// The owning document was served with COOP and COEP, so it may share memory
    /// with its workers.
    cross_origin_isolated: bool,
}

impl Default for WorkerManager {
    fn default() -> Self {
        Self::new(PortHub::new(), BroadcastHub::new())
    }
}

impl WorkerManager {
    pub fn new(ports: PortHub, broadcasts: BroadcastHub) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            workers: HashMap::new(),
            events: Arc::new(Mutex::new(VecDeque::new())),
            ports,
            broadcasts,
            default_loader: None,
            cross_origin_isolated: false,
        }
    }

    /// Spawns a new OS-thread Dedicated Worker running `config.script_url`.
    pub fn spawn(&mut self, mut config: WorkerConfig) -> Result<WorkerId, String> {
        let active = self.workers.values().filter(|w| !w.is_terminated()).count();
        if active >= MAX_WORKERS_PER_PAGE {
            return Err(format!("worker limit ({MAX_WORKERS_PER_PAGE}) exceeded"));
        }
        if config.loader.is_none() {
            config.loader = self.default_loader.clone();
        }
        let id = WorkerId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let inbox = Arc::new(WorkerInbox::new());
        let terminated = Arc::new(AtomicBool::new(false));
        let events = self.events.clone();

        let t_inbox = inbox.clone();
        let t_term = terminated.clone();
        let thread_name = format!("nirvana-worker-{}", id.0);
        let isolated = self.cross_origin_isolated;
        let join = thread::Builder::new()
            .name(thread_name)
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                run_worker_thread(id, config, isolated, t_inbox, t_term, events);
            })
            .map_err(|e| format!("failed to spawn worker thread: {e}"))?;

        self.workers.insert(id, WorkerHandle { id, inbox, terminated, join: Some(join) });
        Ok(id)
    }

    pub fn set_cross_origin_isolated(&mut self, isolated: bool) {
        self.cross_origin_isolated = isolated;
    }

    pub fn post_message(&self, id: WorkerId, msg: SerializedRecord) -> bool {
        self.workers.get(&id).is_some_and(|w| w.post_message(msg))
    }

    pub fn terminate(&mut self, id: WorkerId) {
        if let Some(mut w) = self.workers.remove(&id) {
            w.terminate();
        }
    }

    pub fn terminate_all(&mut self) {
        let keys: Vec<WorkerId> = self.workers.keys().copied().collect();
        for k in keys {
            self.terminate(k);
        }
    }

    /// Drains all events produced by worker threads (messages, errors, logs, exits).
    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }

    /// Number of currently live (non-terminated) workers.
    pub fn live_count(&self) -> usize {
        self.workers.values().filter(|w| !w.is_terminated()).count()
    }
}

// ---------------------------------------------------------------------------
// Worker OS Thread Event Loop & DedicatedWorkerGlobalScope

struct WorkerTimer {
    id: u32,
    due: Instant,
    interval: Option<Duration>,
    callback: Value,
}

#[derive(Default)]
struct WorkerLocalState {
    next_timer_id: u32,
    timers: Vec<WorkerTimer>,
    local_ports: Vec<PortId>,
    local_broadcasts: Vec<BroadcastId>,
    close_requested: bool,
}

fn fetch_worker_script(url: &str, base_url: &str, loader: &Option<ScriptLoader>) -> Result<String, String> {
    let resolved = if let Ok(base) = Url::parse(base_url) {
        base.join(url).map(|u| u.as_str()).unwrap_or_else(|_| url.to_string())
    } else {
        url.to_string()
    };
    if let Some(custom) = loader
        && let Ok(src) = custom(&resolved)
    {
        return Ok(src);
    }
    let parsed = Url::parse(&resolved).map_err(|e| format!("invalid worker URL '{resolved}': {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!("unsupported worker URL scheme: {}", parsed.scheme()));
    }
    let http = HttpHandler::default();
    let resp = http
        .request("GET", &parsed, &[("Accept".into(), "*/*".into())], None, 8 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(format!("HTTP {} fetching worker script {}", resp.status, resolved));
    }
    Ok(resp.decoded_text())
}

fn emit_event(events: &Arc<Mutex<VecDeque<WorkerEvent>>>, ev: WorkerEvent) {
    let mut q = events.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(ev);
}

fn run_worker_thread(
    id: WorkerId,
    config: WorkerConfig,
    cross_origin_isolated: bool,
    inbox: Arc<WorkerInbox>,
    terminated: Arc<AtomicBool>,
    events: Arc<Mutex<VecDeque<WorkerEvent>>>,
) {
    let start_instant = Instant::now();
    let local = Rc::new(RefCell::new(WorkerLocalState::default()));
    let mut vm = Vm::new();
    vm.budget = WORKER_TURN_TICKS;
    // Workers may block in `Atomics.wait`; `terminate()` ends such a wait.
    vm.set_can_block(true);
    vm.set_interrupt(terminated.clone());
    let g = vm.global;
    vm.define(g, Rc::from("crossOriginIsolated"), Value::Bool(cross_origin_isolated));

    // Install DedicatedWorkerGlobalScope native hooks.
    install_worker_scope(
        &mut vm,
        id,
        &config,
        local.clone(),
        events.clone(),
        start_instant,
        cross_origin_isolated,
    );
    if let Some(init) = config.scope_init.clone() {
        init(&mut vm);
    }

    // Load and execute the initial worker script.
    let initial_source = match config.inline_source.clone() {
        Some(src) => Ok(src),
        None => fetch_worker_script(&config.script_url, &config.script_url, &config.loader),
    };

    match initial_source {
        Ok(src) => {
            if let Err(err) = vm.eval(&src) {
                emit_event(
                    &events,
                    WorkerEvent::Error {
                        worker_id: id,
                        message: err,
                        filename: config.script_url.clone(),
                        lineno: 0,
                    },
                );
            }
            if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
        }
        Err(err) => {
            emit_event(
                &events,
                WorkerEvent::Error {
                    worker_id: id,
                    message: err,
                    filename: config.script_url.clone(),
                    lineno: 0,
                },
            );
            terminated.store(true, Ordering::Release);
            emit_event(&events, WorkerEvent::Terminated { worker_id: id });
            return;
        }
    }

    // Event loop: process incoming messages, MessagePorts, BroadcastChannels, and timers.
    while !terminated.load(Ordering::Acquire) && !local.borrow().close_requested {
        let mut did_work = false;

        // 1. Fire any ready timers.
        let now = Instant::now();
        let ready: Vec<Value> = {
            let mut st = local.borrow_mut();
            let mut due_cbs = Vec::new();
            let mut remaining = Vec::with_capacity(st.timers.len());
            for mut t in st.timers.drain(..) {
                if t.due <= now {
                    due_cbs.push(t.callback.clone());
                    if let Some(iv) = t.interval {
                        t.due = now + iv;
                        remaining.push(t);
                    }
                } else {
                    remaining.push(t);
                }
            }
            st.timers = remaining;
            due_cbs
        };
        for cb in ready {
            did_work = true;
            vm.budget = WORKER_TURN_TICKS;
            if let Err(e) = vm.call(&cb, Value::Object(vm.global), &[]) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
            if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
        }

        // 1b. Promise jobs left over from the last slice (a long `for (;;) await` loop).
        if jobs_pending() {
            did_work = true;
            vm.budget = WORKER_TURN_TICKS;
            if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
        }

        // 2. Deliver pending MessagePort messages owned by this worker.
        let port_list: Vec<PortId> = local.borrow().local_ports.clone();
        if !port_list.is_empty() {
            for (pid, msgs) in config.ports.drain_for_ports(&port_list) {
                for rec in msgs {
                    did_work = true;
                    vm.budget = WORKER_TURN_TICKS;
                    deliver_port_message(&mut vm, pid, &rec, id, &config.script_url, &events);
                    if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
                }
            }
        }

        // 3. Deliver pending BroadcastChannel messages owned by this worker.
        let bc_list: Vec<BroadcastId> = local.borrow().local_broadcasts.clone();
        for bid in bc_list {
            let msgs = config.broadcasts.drain(bid);
            for rec in msgs {
                did_work = true;
                vm.budget = WORKER_TURN_TICKS;
                deliver_broadcast_message(&mut vm, bid, &rec, id, &config.script_url, &events);
                if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
            }
        }

        if terminated.load(Ordering::Acquire) || local.borrow().close_requested {
            break;
        }

        // 4. Wait briefly for incoming parent commands (or wake up for next timer / port poll).
        let wait_ms = if jobs_pending() { 0 } else if did_work { 1 } else { 5 };
        if let Some(cmd) = inbox.pop_wait(Duration::from_millis(wait_ms)) {
            match cmd {
                WorkerCmd::Terminate => break,
                WorkerCmd::Message(rec) => {
                    // Register any transferred ports into this worker's local port list!
                    if !rec.transferred_ports.is_empty() {
                        let mut st = local.borrow_mut();
                        for &pid in &rec.transferred_ports {
                            if !st.local_ports.contains(&pid) {
                                st.local_ports.push(pid);
                            }
                        }
                    }
                    vm.budget = WORKER_TURN_TICKS;
                    deliver_worker_message(&mut vm, &rec, id, &config.script_url, &events);
                    if let Err(e) = run_job_slice(&mut vm) {
                report_worker_js_error(&mut vm, id, &config.script_url, &e, &events);
            }
                }
            }
        }
    }

    // Close all local BroadcastChannels on shutdown.
    for bid in &local.borrow().local_broadcasts {
        config.broadcasts.close(*bid);
    }
    terminated.store(true, Ordering::Release);
    emit_event(&events, WorkerEvent::Terminated { worker_id: id });
}

/// How long one turn of a worker's event loop runs promise jobs before it looks at
/// messages, timers and `terminate()` again.
const JOB_SLICE: Duration = Duration::from_millis(20);

thread_local! {
    /// Whether the worker on this thread left promise jobs queued at its last slice.
    static JOBS_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a slice of the worker's promise jobs; the rest wait for the next turn.
fn run_job_slice(vm: &mut Vm) -> Result<(), Value> {
    let more = vm.run_jobs_for(JOB_SLICE)?;
    JOBS_PENDING.with(|p| p.set(more));
    Ok(())
}

fn jobs_pending() -> bool {
    JOBS_PENDING.with(std::cell::Cell::get)
}

fn report_worker_js_error(
    vm: &mut Vm,
    id: WorkerId,
    filename: &str,
    err: &Value,
    events: &Arc<Mutex<VecDeque<WorkerEvent>>>,
) {
    let msg = vm.to_string(err).map(|s| s.to_string()).unwrap_or_else(|_| "Uncaught error".into());
    let g = Value::Object(vm.global);
    let dispatch = vm.get(&g, "__nirvanaWorkerDispatchError").unwrap_or(Value::Undefined);
    let handled = if vm.is_callable(&dispatch) {
        vm.call(&dispatch, Value::Undefined, &[Value::str(&msg), Value::str(filename)])
            .ok()
            .is_some_and(|v| v.truthy())
    } else {
        false
    };
    if !handled {
        emit_event(
            events,
            WorkerEvent::Error {
                worker_id: id,
                message: msg,
                filename: filename.to_string(),
                lineno: 0,
            },
        );
    }
}

fn deliver_worker_message(
    vm: &mut Vm,
    rec: &SerializedRecord,
    id: WorkerId,
    filename: &str,
    events: &Arc<Mutex<VecDeque<WorkerEvent>>>,
) {
    let data = match structured_deserialize(vm, rec) {
        Ok(v) => v,
        Err(e) => {
            emit_event(
                events,
                WorkerEvent::Error {
                    worker_id: id,
                    message: e.to_string(),
                    filename: filename.to_string(),
                    lineno: 0,
                },
            );
            return;
        }
    };
    let ports_arr = wrap_transferred_ports(vm, &rec.transferred_ports);
    let g = Value::Object(vm.global);
    let dispatch = vm.get(&g, "__nirvanaWorkerDispatchMsg").unwrap_or(Value::Undefined);
    if vm.is_callable(&dispatch)
        && let Err(e) = vm.call(&dispatch, Value::Undefined, &[data, ports_arr])
    {
        report_worker_js_error(vm, id, filename, &e, events);
    }
}

fn deliver_port_message(
    vm: &mut Vm,
    pid: PortId,
    rec: &SerializedRecord,
    id: WorkerId,
    filename: &str,
    events: &Arc<Mutex<VecDeque<WorkerEvent>>>,
) {
    let Ok(data) = structured_deserialize(vm, rec) else { return };
    let ports_arr = wrap_transferred_ports(vm, &rec.transferred_ports);
    let g = Value::Object(vm.global);
    let dispatch = vm.get(&g, "__nirvanaPortDispatch").unwrap_or(Value::Undefined);
    if vm.is_callable(&dispatch)
        && let Err(e) = vm.call(&dispatch, Value::Undefined, &[Value::Number(pid.0 as f64), data, ports_arr])
    {
        report_worker_js_error(vm, id, filename, &e, events);
    }
}

fn deliver_broadcast_message(
    vm: &mut Vm,
    bid: BroadcastId,
    rec: &SerializedRecord,
    id: WorkerId,
    filename: &str,
    events: &Arc<Mutex<VecDeque<WorkerEvent>>>,
) {
    let Ok(data) = structured_deserialize(vm, rec) else { return };
    let g = Value::Object(vm.global);
    let dispatch = vm.get(&g, "__nirvanaBcDispatch").unwrap_or(Value::Undefined);
    if vm.is_callable(&dispatch)
        && let Err(e) = vm.call(&dispatch, Value::Undefined, &[Value::Number(bid.0 as f64), data])
    {
        report_worker_js_error(vm, id, filename, &e, events);
    }
}

fn wrap_transferred_ports(vm: &mut Vm, port_ids: &[PortId]) -> Value {
    let g = Value::Object(vm.global);
    let wrap = vm.get(&g, "__nirvanaWrapPort").unwrap_or(Value::Undefined);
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

/// A `SharedArrayBuffer` may only leave a cross-origin isolated agent.
pub fn check_shareable(vm: &mut Vm, record: &SerializedRecord, cross_origin_isolated: bool) -> Result<(), Value> {
    if !cross_origin_isolated && record.has_shared_memory() {
        return Err(vm.type_error("DataCloneError: SharedArrayBuffer needs a cross-origin isolated page"));
    }
    Ok(())
}

fn install_worker_scope(
    vm: &mut Vm,
    id: WorkerId,
    config: &WorkerConfig,
    local: Rc<RefCell<WorkerLocalState>>,
    events: Arc<Mutex<VecDeque<WorkerEvent>>>,
    start_instant: Instant,
    cross_origin_isolated: bool,
) {
    let g = vm.global;
    vm.define(g, Rc::from("self"), Value::Object(g));
    vm.define(g, Rc::from("name"), Value::str(&config.name));

    // postMessage(data, transfer?)
    {
        let evs = events.clone();
        let f = vm.new_host_fn("postMessage", 1, move |vm, _, args, _| {
            let data = args.first().cloned().unwrap_or(Value::Undefined);
            let transfers = args.get(1).map(|t| collect_transfer_list(vm, t)).unwrap_or_default();
            let rec = structured_serialize(vm, &data, &transfers)
                .map_err(|e| vm.type_error(&e.to_string()))?;
            check_shareable(vm, &rec, cross_origin_isolated)?;
            emit_event(&evs, WorkerEvent::Message { worker_id: id, data: rec });
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("postMessage"), Value::Object(f));
    }

    // close()
    {
        let loc = local.clone();
        let f = vm.new_host_fn("close", 0, move |_, _, _, _| {
            loc.borrow_mut().close_requested = true;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("close"), Value::Object(f));
    }

    // importScripts(...urls)
    {
        let base_url = config.script_url.clone();
        let loader = config.loader.clone();
        let f = vm.new_host_fn("importScripts", 1, move |vm, _, args, _| {
            for a in args {
                let u = vm.to_string(a)?.to_string();
                let src = fetch_worker_script(&u, &base_url, &loader)
                    .map_err(|e| vm.type_error(&format!("NetworkError: importScripts failed: {e}")))?;
                vm.eval(&src).map_err(|e| vm.type_error(&e))?;
            }
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("importScripts"), Value::Object(f));
    }

    // structuredClone(value, options?)
    {
        let f = vm.new_host_fn("structuredClone", 1, |vm, _, args, _| {
            let val = args.first().cloned().unwrap_or(Value::Undefined);
            let transfers = args
                .get(1)
                .and_then(|o| vm.get(o, "transfer").ok())
                .map(|t| collect_transfer_list(vm, &t))
                .unwrap_or_default();
            let rec = structured_serialize(vm, &val, &transfers)
                .map_err(|e| vm.type_error(&e.to_string()))?;
            structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.to_string()))
        });
        vm.define(g, Rc::from("structuredClone"), Value::Object(f));
    }

    // setTimeout / setInterval / clearTimeout / clearInterval
    {
        let loc = local.clone();
        let f = vm.new_host_fn("setTimeout", 1, move |vm, _, args, _| {
            let cb = args.first().cloned().unwrap_or(Value::Undefined);
            let delay = args.get(1).and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0).max(0.0) as u64;
            let mut st = loc.borrow_mut();
            st.next_timer_id += 1;
            let tid = st.next_timer_id;
            st.timers.push(WorkerTimer {
                id: tid,
                due: Instant::now() + Duration::from_millis(delay),
                interval: None,
                callback: cb,
            });
            Ok(Value::Number(tid as f64))
        });
        vm.define(g, Rc::from("setTimeout"), Value::Object(f));
    }
    {
        let loc = local.clone();
        let f = vm.new_host_fn("setInterval", 1, move |vm, _, args, _| {
            let cb = args.first().cloned().unwrap_or(Value::Undefined);
            let delay = args.get(1).and_then(|v| vm.to_number(v).ok()).unwrap_or(10.0).max(4.0) as u64;
            let mut st = loc.borrow_mut();
            st.next_timer_id += 1;
            let tid = st.next_timer_id;
            let d = Duration::from_millis(delay);
            st.timers.push(WorkerTimer { id: tid, due: Instant::now() + d, interval: Some(d), callback: cb });
            Ok(Value::Number(tid as f64))
        });
        vm.define(g, Rc::from("setInterval"), Value::Object(f));
    }
    {
        let loc = local.clone();
        let f = vm.new_host_fn("clearTimeout", 1, move |vm, _, args, _| {
            let tid = args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u32;
            loc.borrow_mut().timers.retain(|t| t.id != tid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("clearTimeout"), Value::Object(f));
        vm.define(g, Rc::from("clearInterval"), Value::Object(f));
    }

    // MessagePort & BroadcastChannel hooks inside Worker
    {
        let ports = config.ports.clone();
        let loc = local.clone();
        let f = vm.new_host_fn("__nirvanaPortCreate", 0, move |vm, _, _, _| {
            let (p1, p2) = ports.create_channel();
            let mut st = loc.borrow_mut();
            st.local_ports.push(p1);
            st.local_ports.push(p2);
            Ok(vm.new_array(vec![Value::Number(p1.0 as f64), Value::Number(p2.0 as f64)]))
        });
        vm.define(g, Rc::from("__nirvanaPortCreate"), Value::Object(f));
    }
    {
        let ports = config.ports.clone();
        let f = vm.new_host_fn("__nirvanaPortPost", 3, move |vm, _, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let data = args.get(1).cloned().unwrap_or(Value::Undefined);
            let transfers = args.get(2).map(|t| collect_transfer_list(vm, t)).unwrap_or_default();
            let rec = structured_serialize(vm, &data, &transfers)
                .map_err(|e| vm.type_error(&e.to_string()))?;
            check_shareable(vm, &rec, cross_origin_isolated)?;
            ports.post_message(pid, rec);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaPortPost"), Value::Object(f));
    }
    {
        let ports = config.ports.clone();
        let f = vm.new_host_fn("__nirvanaPortStart", 1, move |vm, _, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            ports.start(pid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaPortStart"), Value::Object(f));
    }
    {
        let ports = config.ports.clone();
        let f = vm.new_host_fn("__nirvanaPortClose", 1, move |vm, _, args, _| {
            let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            ports.close(pid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaPortClose"), Value::Object(f));
    }
    {
        let bcs = config.broadcasts.clone();
        let origin = config.origin.clone();
        let loc = local.clone();
        let f = vm.new_host_fn("__nirvanaBcOpen", 1, move |vm, _, args, _| {
            let name = args.first().and_then(|v| vm.to_string(v).ok()).map(|s| s.to_string()).unwrap_or_default();
            let bid = bcs.open(origin.clone(), name);
            loc.borrow_mut().local_broadcasts.push(bid);
            Ok(Value::Number(bid.0 as f64))
        });
        vm.define(g, Rc::from("__nirvanaBcOpen"), Value::Object(f));
    }
    {
        let bcs = config.broadcasts.clone();
        let f = vm.new_host_fn("__nirvanaBcPost", 2, move |vm, _, args, _| {
            let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            let data = args.get(1).cloned().unwrap_or(Value::Undefined);
            let rec = structured_serialize(vm, &data, &[]).map_err(|e| vm.type_error(&e.to_string()))?;
            check_shareable(vm, &rec, cross_origin_isolated)?;
            bcs.post_message(bid, &rec).map_err(|e| vm.type_error(e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaBcPost"), Value::Object(f));
    }
    {
        let bcs = config.broadcasts.clone();
        let f = vm.new_host_fn("__nirvanaBcClose", 1, move |vm, _, args, _| {
            let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
            bcs.close(bid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaBcClose"), Value::Object(f));
    }

    // performance.now() & console forwarding
    {
        let f = vm.new_host_fn("__nirvanaPerfNow", 0, move |_, _, _, _| {
            Ok(Value::Number(start_instant.elapsed().as_secs_f64() * 1000.0))
        });
        vm.define(g, Rc::from("__nirvanaPerfNow"), Value::Object(f));
    }
    {
        let evs = events.clone();
        let f = vm.new_host_fn("__nirvanaWorkerLog", 2, move |vm, _, args, _| {
            let level = args.first().and_then(|v| vm.to_string(v).ok()).map(|s| s.to_string()).unwrap_or_else(|| "log".into());
            let text = args.get(1).and_then(|v| vm.to_string(v).ok()).map(|s| s.to_string()).unwrap_or_default();
            emit_event(&evs, WorkerEvent::Console { worker_id: id, level, text });
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaWorkerLog"), Value::Object(f));
    }

    let _ = vm.eval(WORKER_SCOPE_PRELUDE);
    let _ = vm.eval(&format!(
        "globalThis.location = Object.freeze({{ href: {url:?}, origin: {orig:?} }});",
        url = config.script_url,
        orig = config.origin,
    ));
}

const WORKER_SCOPE_PRELUDE: &str = r#"
(function(g) {
  const listeners = Object.create(null);
  g.onmessage = null;
  g.onerror = null;
  g.addEventListener = function(type, fn) {
    if (typeof fn !== "function") return;
    (listeners[type] || (listeners[type] = [])).push(fn);
  };
  g.removeEventListener = function(type, fn) {
    const arr = listeners[type];
    if (!arr) return;
    const idx = arr.indexOf(fn);
    if (idx >= 0) arr.splice(idx, 1);
  };
  g.__nirvanaWorkerDispatchMsg = function(data, ports) {
    const ev = { type: "message", data, ports: ports || [] };
    if (typeof g.onmessage === "function") g.onmessage(ev);
    const arr = listeners.message;
    if (arr) for (let i = 0; i < arr.length; i++) arr[i](ev);
  };
  g.__nirvanaWorkerDispatchError = function(message, filename) {
    let prevented = false;
    const ev = { type: "error", message, filename, preventDefault() { prevented = true; } };
    if (typeof g.onerror === "function") g.onerror(ev);
    const arr = listeners.error;
    if (arr) for (let i = 0; i < arr.length; i++) arr[i](ev);
    return prevented;
  };
  g.performance = { now: () => g.__nirvanaPerfNow() };
  g.console = {
    log(...a) { g.__nirvanaWorkerLog("log", a.map(String).join(" ")); },
    warn(...a) { g.__nirvanaWorkerLog("warn", a.map(String).join(" ")); },
    error(...a) { g.__nirvanaWorkerLog("error", a.map(String).join(" ")); }
  };

  const portMap = Object.create(null);
  class MessagePort {
    constructor(id) {
      Object.defineProperty(this, "__nirvanaPortId", { value: id, enumerable: false });
      this._onmessage = null;
      this._listeners = [];
      portMap[id] = this;
    }
    get onmessage() { return this._onmessage; }
    set onmessage(fn) {
      this._onmessage = typeof fn === "function" ? fn : null;
      if (this._onmessage) g.__nirvanaPortStart(this.__nirvanaPortId);
    }
    addEventListener(type, fn) {
      if (type === "message" && typeof fn === "function") this._listeners.push(fn);
    }
    start() { g.__nirvanaPortStart(this.__nirvanaPortId); }
    close() { g.__nirvanaPortClose(this.__nirvanaPortId); }
    postMessage(data, transfer) { g.__nirvanaPortPost(this.__nirvanaPortId, data, transfer || []); }
  }
  g.__nirvanaWrapPort = function(id) {
    return portMap[id] || new MessagePort(id);
  };
  g.__nirvanaPortDispatch = function(id, data, ports) {
    const p = portMap[id];
    if (!p) return;
    const ev = { type: "message", data, ports: ports || [] };
    if (typeof p._onmessage === "function") p._onmessage(ev);
    for (let i = 0; i < p._listeners.length; i++) p._listeners[i](ev);
  };
  class MessageChannel {
    constructor() {
      const ids = g.__nirvanaPortCreate();
      this.port1 = new MessagePort(ids[0]);
      this.port2 = new MessagePort(ids[1]);
    }
  }
  g.MessagePort = MessagePort;
  g.MessageChannel = MessageChannel;

  const bcMap = Object.create(null);
  class BroadcastChannel {
    constructor(name) {
      this.name = String(name);
      this._id = g.__nirvanaBcOpen(this.name);
      this.onmessage = null;
      this._listeners = [];
      bcMap[this._id] = this;
    }
    addEventListener(type, fn) {
      if (type === "message" && typeof fn === "function") this._listeners.push(fn);
    }
    postMessage(data) { g.__nirvanaBcPost(this._id, data); }
    close() { g.__nirvanaBcClose(this._id); delete bcMap[this._id]; }
  }
  g.__nirvanaBcDispatch = function(id, data) {
    const ch = bcMap[id];
    if (!ch) return;
    const ev = { type: "message", data };
    if (typeof ch.onmessage === "function") ch.onmessage(ev);
    for (let i = 0; i < ch._listeners.length; i++) ch._listeners[i](ev);
  };
  g.BroadcastChannel = BroadcastChannel;
})(globalThis);
"#;
