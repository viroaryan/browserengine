//! HTML §10.2.6 `SharedWorker` — origin+URL+name deduplicated worker thread with `onconnect` ports.
//!
//! Multiple browsing contexts (or multiple callers in the same origin) creating
//! `new SharedWorker(url, name)` with the same `(origin, resolved_url, name)` attach
//! to the SAME live OS thread via entangled `MessagePort` pairs, receiving a `connect`
//! event (`e.ports = [port]`, `e.source = port`) inside `SharedWorkerGlobalScope`.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nirvana_net::http::HttpHandler;
use nirvana_url::Url;
use priti12::{Value, Vm};

use crate::broadcast::{BroadcastHub, BroadcastId};
use crate::channel::PortHub;
use crate::clone::{PortId, SerializedRecord, structured_deserialize, structured_serialize};
use crate::worker::ScriptLoader;

/// Maximum number of distinct live SharedWorkers across an origin hub.
pub const MAX_SHARED_WORKERS: usize = 16;

const SHARED_TURN_TICKS: u64 = 15_000_000;

/// Unique identifier for a running `SharedWorker` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SharedWorkerId(pub u64);

/// Key identifying a deduplicated `SharedWorker` per HTML §10.2.6.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SharedWorkerKey {
    pub origin: String,
    pub script_url: String,
    pub name: String,
}

/// Configuration for connecting to (or spawning) a `SharedWorker`.
pub struct SharedWorkerConnect {
    pub origin: String,
    pub script_url: String,
    pub name: String,
    pub inline_source: Option<String>,
    pub loader: Option<ScriptLoader>,
}

/// Result of connecting a client to a `SharedWorker`: the worker's ID and the
/// client-side `PortId` (whose entangled peer was handed to `onconnect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedWorkerClient {
    pub worker_id: SharedWorkerId,
    pub client_port: PortId,
}

/// Error emitted by a `SharedWorker` thread (delivered to connected clients or console).
#[derive(Debug, Clone)]
pub struct SharedWorkerError {
    pub worker_id: SharedWorkerId,
    pub message: String,
    pub filename: String,
}

enum SharedCmd {
    Connect(PortId),
    Shutdown,
}

struct SharedInbox {
    queue: Mutex<VecDeque<SharedCmd>>,
    cv: Condvar,
}

impl SharedInbox {
    fn new() -> Self {
        Self { queue: Mutex::new(VecDeque::new()), cv: Condvar::new() }
    }

    fn push(&self, cmd: SharedCmd) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(cmd);
        self.cv.notify_one();
    }

    fn pop_wait(&self, timeout: Duration) -> Option<SharedCmd> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cmd) = q.pop_front() {
            return Some(cmd);
        }
        let (mut q, _) = self.cv.wait_timeout(q, timeout).unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }
}

struct SharedEntry {
    id: SharedWorkerId,
    inbox: Arc<SharedInbox>,
    terminated: Arc<AtomicBool>,
    client_count: usize,
    join: Option<JoinHandle<()>>,
}

/// Thread-safe registry of live `SharedWorker` instances, shared across browsing contexts.
#[derive(Clone)]
pub struct SharedWorkerHub {
    inner: Arc<Mutex<SharedHubState>>,
    ports: PortHub,
    broadcasts: BroadcastHub,
    errors: Arc<Mutex<VecDeque<SharedWorkerError>>>,
    next_id: Arc<AtomicU64>,
}

struct SharedHubState {
    by_key: HashMap<SharedWorkerKey, SharedEntry>,
}

impl SharedWorkerHub {
    pub fn new(ports: PortHub, broadcasts: BroadcastHub) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SharedHubState { by_key: HashMap::new() })),
            ports,
            broadcasts,
            errors: Arc::new(Mutex::new(VecDeque::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn ports(&self) -> &PortHub {
        &self.ports
    }

    pub fn broadcasts(&self) -> &BroadcastHub {
        &self.broadcasts
    }

    /// Connects to an existing `SharedWorker` matching `(origin, script_url, name)`,
    /// or spawns a new dedicated OS thread for it if none is active.
    pub fn connect(&self, req: SharedWorkerConnect) -> Result<SharedWorkerClient, String> {
        let key = SharedWorkerKey {
            origin: req.origin.clone(),
            script_url: req.script_url.clone(),
            name: req.name.clone(),
        };

        let (client_port, worker_port) = self.ports.create_channel();
        self.ports.start(client_port);
        self.ports.start(worker_port);

        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Purge already-terminated shared workers first.
        st.by_key.retain(|_, e| !e.terminated.load(Ordering::Acquire));

        if let Some(existing) = st.by_key.get_mut(&key) {
            existing.client_count += 1;
            existing.inbox.push(SharedCmd::Connect(worker_port));
            return Ok(SharedWorkerClient { worker_id: existing.id, client_port });
        }

        if st.by_key.len() >= MAX_SHARED_WORKERS {
            self.ports.close(client_port);
            self.ports.close(worker_port);
            return Err(format!("SharedWorker limit ({MAX_SHARED_WORKERS}) exceeded"));
        }

        let id = SharedWorkerId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let inbox = Arc::new(SharedInbox::new());
        inbox.push(SharedCmd::Connect(worker_port));
        let terminated = Arc::new(AtomicBool::new(false));

        let t_inbox = inbox.clone();
        let t_term = terminated.clone();
        let t_ports = self.ports.clone();
        let t_broadcasts = self.broadcasts.clone();
        let t_errors = self.errors.clone();
        let t_req = req;

        let handle = thread::Builder::new()
            .name(format!("nirvana-shared-worker-{}", id.0))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                run_shared_worker_thread(id, t_req, t_ports, t_broadcasts, t_inbox, t_term, t_errors);
            })
            .map_err(|e| format!("failed to spawn SharedWorker thread: {e}"))?;

        st.by_key.insert(
            key,
            SharedEntry {
                id,
                inbox,
                terminated,
                client_count: 1,
                join: Some(handle),
            },
        );

        Ok(SharedWorkerClient { worker_id: id, client_port })
    }

    /// Returns the number of currently active `SharedWorker` threads.
    pub fn active_count(&self) -> usize {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.by_key.values().filter(|e| !e.terminated.load(Ordering::Acquire)).count()
    }

    /// Drains any runtime errors reported by `SharedWorker` threads.
    pub fn drain_errors(&self) -> Vec<SharedWorkerError> {
        let mut q = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }

    /// Gracefully shuts down and joins all live `SharedWorker` threads.
    pub fn shutdown_all(&self) {
        let entries: Vec<SharedEntry> = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.by_key.drain().map(|(_, v)| v).collect()
        };
        for mut entry in entries {
            entry.terminated.store(true, Ordering::Release);
            entry.inbox.push(SharedCmd::Shutdown);
            if let Some(j) = entry.join.take() {
                let _ = j.join();
            }
        }
    }
}

struct SharedTimer {
    id: u32,
    due: Instant,
    interval: Option<Duration>,
    callback: Value,
}

#[derive(Default)]
struct SharedLocalState {
    next_timer_id: u32,
    timers: Vec<SharedTimer>,
    local_ports: Vec<PortId>,
    local_broadcasts: Vec<BroadcastId>,
    close_requested: bool,
}

fn fetch_shared_script(url: &str, base_url: &str, loader: &Option<ScriptLoader>) -> Result<String, String> {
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
    let parsed = Url::parse(&resolved).map_err(|e| format!("invalid SharedWorker URL '{resolved}': {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!("unsupported SharedWorker URL scheme: {}", parsed.scheme()));
    }
    let http = HttpHandler::default();
    let resp = http
        .request("GET", &parsed, &[("Accept".into(), "*/*".into())], None, 8 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(format!("HTTP {} fetching SharedWorker script {}", resp.status, resolved));
    }
    Ok(resp.decoded_text())
}

fn emit_shared_err(errors: &Arc<Mutex<VecDeque<SharedWorkerError>>>, id: SharedWorkerId, file: &str, msg: String) {
    let mut q = errors.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(SharedWorkerError { worker_id: id, message: msg, filename: file.to_string() });
}

fn run_shared_worker_thread(
    id: SharedWorkerId,
    req: SharedWorkerConnect,
    ports: PortHub,
    broadcasts: BroadcastHub,
    inbox: Arc<SharedInbox>,
    terminated: Arc<AtomicBool>,
    errors: Arc<Mutex<VecDeque<SharedWorkerError>>>,
) {
    let start_instant = Instant::now();
    let local = Rc::new(RefCell::new(SharedLocalState::default()));
    let mut vm = Vm::new();
    vm.budget = SHARED_TURN_TICKS;

    install_shared_scope(
        &mut vm,
        &req,
        ports.clone(),
        broadcasts.clone(),
        local.clone(),
        start_instant,
    );

    let src = match req.inline_source.clone() {
        Some(s) => Ok(s),
        None => fetch_shared_script(&req.script_url, &req.script_url, &req.loader),
    };

    match src {
        Ok(code) => {
            if let Err(err) = vm.eval(&code) {
                emit_shared_err(&errors, id, &req.script_url, err);
            }
            if let Err(e) = vm.run_jobs() {
                emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
            }
        }
        Err(err) => {
            emit_shared_err(&errors, id, &req.script_url, err);
            terminated.store(true, Ordering::Release);
            return;
        }
    }

    while !terminated.load(Ordering::Acquire) && !local.borrow().close_requested {
        let mut did_work = false;

        // 1. Fire ready timers.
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
            vm.budget = SHARED_TURN_TICKS;
            if let Err(e) = vm.call(&cb, Value::Object(vm.global), &[]) {
                emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
            }
            if let Err(e) = vm.run_jobs() {
                emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
            }
        }

        // 2. Deliver pending MessagePort messages on any connected client port.
        let port_list = local.borrow().local_ports.clone();
        if !port_list.is_empty() {
            for (pid, msgs) in ports.drain_for_ports(&port_list) {
                for rec in msgs {
                    did_work = true;
                    vm.budget = SHARED_TURN_TICKS;
                    deliver_shared_port_msg(&mut vm, pid, &rec, id, &req.script_url, &errors);
                    if let Err(e) = vm.run_jobs() {
                        emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
                    }
                }
            }
        }

        // 3. Deliver BroadcastChannel messages.
        let bc_list = local.borrow().local_broadcasts.clone();
        for bid in bc_list {
            for rec in broadcasts.drain(bid) {
                did_work = true;
                vm.budget = SHARED_TURN_TICKS;
                deliver_shared_bc_msg(&mut vm, bid, &rec, id, &req.script_url, &errors);
                if let Err(e) = vm.run_jobs() {
                    emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
                }
            }
        }

        if terminated.load(Ordering::Acquire) || local.borrow().close_requested {
            break;
        }

        // 4. Handle incoming client connections or shutdown.
        let wait_ms = if did_work { 1 } else { 5 };
        if let Some(cmd) = inbox.pop_wait(Duration::from_millis(wait_ms)) {
            match cmd {
                SharedCmd::Shutdown => break,
                SharedCmd::Connect(worker_port) => {
                    {
                        let mut st = local.borrow_mut();
                        if !st.local_ports.contains(&worker_port) {
                            st.local_ports.push(worker_port);
                        }
                    }
                    vm.budget = SHARED_TURN_TICKS;
                    dispatch_connect_event(&mut vm, worker_port, id, &req.script_url, &errors);
                    if let Err(e) = vm.run_jobs() {
                        emit_shared_err(&errors, id, &req.script_url, format!("{e:?}"));
                    }
                }
            }
        }
    }

    for bid in &local.borrow().local_broadcasts {
        broadcasts.close(*bid);
    }
    terminated.store(true, Ordering::Release);
}

fn dispatch_connect_event(
    vm: &mut Vm,
    port_id: PortId,
    id: SharedWorkerId,
    filename: &str,
    errors: &Arc<Mutex<VecDeque<SharedWorkerError>>>,
) {
    let g = Value::Object(vm.global);
    if let Ok(dispatch) = vm.get(&g, "__nirvanaSharedConnect")
        && let Err(e) = vm.call(&dispatch, g, &[Value::Number(port_id.0 as f64)])
    {
        emit_shared_err(errors, id, filename, format!("{e:?}"));
    }
}

fn deliver_shared_port_msg(
    vm: &mut Vm,
    pid: PortId,
    rec: &SerializedRecord,
    id: SharedWorkerId,
    filename: &str,
    errors: &Arc<Mutex<VecDeque<SharedWorkerError>>>,
) {
    let Ok(data) = structured_deserialize(vm, rec) else {
        return;
    };
    let g = Value::Object(vm.global);
    if let Ok(dispatch) = vm.get(&g, "__nirvanaDispatchPort")
        && let Err(e) = vm.call(&dispatch, g, &[Value::Number(pid.0 as f64), data])
    {
        emit_shared_err(errors, id, filename, format!("{e:?}"));
    }
}

fn deliver_shared_bc_msg(
    vm: &mut Vm,
    bid: BroadcastId,
    rec: &SerializedRecord,
    id: SharedWorkerId,
    filename: &str,
    errors: &Arc<Mutex<VecDeque<SharedWorkerError>>>,
) {
    let Ok(data) = structured_deserialize(vm, rec) else {
        return;
    };
    let g = Value::Object(vm.global);
    if let Ok(dispatch) = vm.get(&g, "__nirvanaDispatchBroadcast")
        && let Err(e) = vm.call(&dispatch, g, &[Value::Number(bid.0 as f64), data])
    {
        emit_shared_err(errors, id, filename, format!("{e:?}"));
    }
}

fn collect_transfers(vm: &mut Vm, val: &Value) -> Vec<Value> {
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

fn install_shared_scope(
    vm: &mut Vm,
    req: &SharedWorkerConnect,
    ports: PortHub,
    broadcasts: BroadcastHub,
    local: Rc<RefCell<SharedLocalState>>,
    start_instant: Instant,
) {
    let g = vm.global;
    vm.define(g, Rc::from("self"), Value::Object(g));
    vm.define(g, Rc::from("name"), Value::str(&req.name));
    vm.define(g, Rc::from("origin"), Value::str(&req.origin));

    // close()
    let local_close = local.clone();
    let close_fn = vm.new_host_fn("close", 0, move |_vm, _this, _args, _| {
        local_close.borrow_mut().close_requested = true;
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("close"), Value::Object(close_fn));

    // importScripts(...urls)
    let base_url = req.script_url.clone();
    let loader = req.loader.clone();
    let import_fn = vm.new_host_fn("importScripts", 1, move |vm, _this, args, _| {
        for arg in args {
            let url = vm.to_string(arg)?;
            let src = fetch_shared_script(&url, &base_url, &loader)
                .map_err(|e| vm.type_error(&format!("importScripts('{url}') failed: {e}")))?;
            vm.eval(&src).map_err(|e| vm.type_error(&format!("importScripts('{url}'): {e}")))?;
        }
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("importScripts"), Value::Object(import_fn));

    // structuredClone
    let sc_fn = vm.new_host_fn("structuredClone", 1, |vm, _this, args, _| {
        let val = args.first().cloned().unwrap_or(Value::Undefined);
        let transfers = args
            .get(1)
            .and_then(|opts| vm.get(opts, "transfer").ok())
            .map(|t| collect_transfers(vm, &t))
            .unwrap_or_default();
        let rec = structured_serialize(vm, &val, &transfers).map_err(|e| vm.type_error(&e.0))?;
        structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.0))
    });
    vm.define(g, Rc::from("structuredClone"), Value::Object(sc_fn));

    // Timers
    let l_to = local.clone();
    let set_timeout = vm.new_host_fn("setTimeout", 2, move |vm, _this, args, _| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let ms = args.get(1).and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0).max(0.0) as u64;
        let mut st = l_to.borrow_mut();
        st.next_timer_id = st.next_timer_id.wrapping_add(1).max(1);
        let tid = st.next_timer_id;
        st.timers.push(SharedTimer {
            id: tid,
            due: Instant::now() + Duration::from_millis(ms),
            interval: None,
            callback: cb,
        });
        Ok(Value::Number(tid as f64))
    });
    vm.define(g, Rc::from("setTimeout"), Value::Object(set_timeout));

    let l_iv = local.clone();
    let set_interval = vm.new_host_fn("setInterval", 2, move |vm, _this, args, _| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let ms = args.get(1).and_then(|v| vm.to_number(v).ok()).unwrap_or(10.0).max(4.0) as u64;
        let mut st = l_iv.borrow_mut();
        st.next_timer_id = st.next_timer_id.wrapping_add(1).max(1);
        let tid = st.next_timer_id;
        let dur = Duration::from_millis(ms);
        st.timers.push(SharedTimer {
            id: tid,
            due: Instant::now() + dur,
            interval: Some(dur),
            callback: cb,
        });
        Ok(Value::Number(tid as f64))
    });
    vm.define(g, Rc::from("setInterval"), Value::Object(set_interval));

    let l_clr = local.clone();
    let clear_timer = vm.new_host_fn("clearTimeout", 1, move |vm, _this, args, _| {
        let tid = args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u32;
        l_clr.borrow_mut().timers.retain(|t| t.id != tid);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("clearTimeout"), Value::Object(clear_timer));
    vm.define(g, Rc::from("clearInterval"), Value::Object(clear_timer));

    // performance.now()
    let perf_now = vm.new_host_fn("now", 0, move |_vm, _this, _args, _| {
        Ok(Value::Number(start_instant.elapsed().as_secs_f64() * 1000.0))
    });
    let perf = vm.new_object();
    if let Some(p_ref) = perf.as_object() {
        vm.define(p_ref, Rc::from("now"), Value::Object(perf_now));
    }
    vm.define(g, Rc::from("performance"), perf);

    // Port & Broadcast native primitives
    let p_create = ports.clone();
    let l_p = local.clone();
    let create_ch = vm.new_host_fn("__nirvanaCreateChannel", 0, move |vm, _this, _args, _| {
        let (p1, p2) = p_create.create_channel();
        {
            let mut st = l_p.borrow_mut();
            st.local_ports.push(p1);
            st.local_ports.push(p2);
        }
        Ok(vm.new_array(vec![Value::Number(p1.0 as f64), Value::Number(p2.0 as f64)]))
    });
    vm.define(g, Rc::from("__nirvanaCreateChannel"), Value::Object(create_ch));

    let p_post = ports.clone();
    let port_post = vm.new_host_fn("__nirvanaPortPost", 3, move |vm, _this, args, _| {
        let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
        let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
        let transfers = args.get(2).map(|t| collect_transfers(vm, t)).unwrap_or_default();
        let rec = structured_serialize(vm, &msg, &transfers).map_err(|e| vm.type_error(&e.0))?;
        p_post.post_message(pid, rec);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("__nirvanaPortPost"), Value::Object(port_post));

    let p_start = ports.clone();
    let port_start = vm.new_host_fn("__nirvanaPortStart", 1, move |vm, _this, args, _| {
        let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
        p_start.start(pid);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("__nirvanaPortStart"), Value::Object(port_start));

    let p_close = ports;
    let port_close = vm.new_host_fn("__nirvanaPortClose", 1, move |vm, _this, args, _| {
        let pid = PortId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
        p_close.close(pid);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("__nirvanaPortClose"), Value::Object(port_close));

    let b_open = broadcasts.clone();
    let b_origin = req.origin.clone();
    let l_b = local;
    let bc_open = vm.new_host_fn("__nirvanaBcOpen", 1, move |vm, _this, args, _| {
        let name = args.first().map(|v| vm.to_string(v)).transpose()?.unwrap_or_default();
        let bid = b_open.open(&b_origin, name.as_ref());
        l_b.borrow_mut().local_broadcasts.push(bid);
        Ok(Value::Number(bid.0 as f64))
    });
    vm.define(g, Rc::from("__nirvanaBcOpen"), Value::Object(bc_open));

    let b_post = broadcasts.clone();
    let bc_post = vm.new_host_fn("__nirvanaBcPost", 2, move |vm, _this, args, _| {
        let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
        let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
        let rec = structured_serialize(vm, &msg, &[]).map_err(|e| vm.type_error(&e.0))?;
        let _ = b_post.post_message(bid, &rec);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("__nirvanaBcPost"), Value::Object(bc_post));

    let b_close = broadcasts;
    let bc_close = vm.new_host_fn("__nirvanaBcClose", 1, move |vm, _this, args, _| {
        let bid = BroadcastId(args.first().and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0) as u64);
        b_close.close(bid);
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("__nirvanaBcClose"), Value::Object(bc_close));

    // WorkerLocation & WorkerNavigator + SharedWorkerGlobalScope event wiring
    vm.define(g, Rc::from("__nirvanaWorkerHref"), Value::str(&req.script_url));
    let _ = vm.eval(SHARED_WORKER_PRELUDE);
}

const SHARED_WORKER_PRELUDE: &str = r#"
(function(g) {
    var _listeners = Object.create(null);
    var _ports = Object.create(null);
    var _bcs = Object.create(null);

    g.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (_listeners[type] || (_listeners[type] = [])).push(fn);
    };
    g.removeEventListener = function(type, fn) {
        var list = _listeners[type];
        if (!list) return;
        _listeners[type] = list.filter(function(x) { return x !== fn; });
    };
    g.dispatchEvent = function(ev) {
        var list = (_listeners[ev.type] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(g, ev);
        return true;
    };

    g.navigator = {
        userAgent: 'Mozilla/5.0 (Linux; Android 14; Mobile) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 Nirvana/1.0',
        language: 'en-US',
        languages: ['en-US', 'en'],
        onLine: true,
        hardwareConcurrency: 8,
        platform: 'Linux aarch64'
    };
    g.location = { href: g.__nirvanaWorkerHref || '', origin: g.origin || '' };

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
        }
    });
    MessagePort.prototype.start = function() { __nirvanaPortStart(this.__nirvanaPortId); };
    MessagePort.prototype.close = function() { __nirvanaPortClose(this.__nirvanaPortId); };
    MessagePort.prototype.postMessage = function(data, transfer) {
        __nirvanaPortPost(this.__nirvanaPortId, data, transfer || []);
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
    g.MessagePort = MessagePort;

    g.MessageChannel = function MessageChannel() {
        var ids = __nirvanaCreateChannel();
        this.port1 = new MessagePort(ids[0]);
        this.port2 = new MessagePort(ids[1]);
    };

    function BroadcastChannel(name) {
        this.name = String(name);
        this.__nirvanaBcId = __nirvanaBcOpen(this.name);
        this.onmessage = null;
        this._listeners = Object.create(null);
        _bcs[this.__nirvanaBcId] = this;
    }
    BroadcastChannel.prototype.postMessage = function(data) { __nirvanaBcPost(this.__nirvanaBcId, data); };
    BroadcastChannel.prototype.close = function() {
        __nirvanaBcClose(this.__nirvanaBcId);
        delete _bcs[this.__nirvanaBcId];
    };
    BroadcastChannel.prototype.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    };
    g.BroadcastChannel = BroadcastChannel;

    g.__nirvanaSharedConnect = function(portId) {
        var port = new MessagePort(portId);
        var ev = { type: 'connect', data: '', origin: g.origin || '', ports: [port], source: port };
        if (typeof g.onconnect === 'function') g.onconnect.call(g, ev);
        g.dispatchEvent(ev);
    };
    g.__nirvanaDispatchPort = function(portId, data) {
        var p = _ports[portId];
        if (!p) return;
        var ev = { type: 'message', data: data, origin: g.origin || '', ports: [] };
        if (typeof p._onmessage === 'function') p._onmessage.call(p, ev);
        var list = (p._listeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(p, ev);
    };
    g.__nirvanaDispatchBroadcast = function(bcId, data) {
        var bc = _bcs[bcId];
        if (!bc) return;
        var ev = { type: 'message', data: data, origin: g.origin || '' };
        if (typeof bc.onmessage === 'function') bc.onmessage.call(bc, ev);
        var list = (bc._listeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(bc, ev);
    };
    g.console = { log: function(){}, warn: function(){}, error: function(){}, info: function(){} };
})(globalThis);
"#;
