//! `ServiceWorkerGlobalScope` execution engine powered by `priti12::Vm`.
//!
//! Runs a Service Worker script in a dedicated realm with:
//! - `self.caches` backed by the shared `nirvana_storage::StorageHub`
//! - `self.clients` (`claim()`, `matchAll()`, `get(id)`)
//! - `self.registration` (`scope`, `updateViaCache`, `navigationPreload`)
//! - `self.skipWaiting()`
//! - `ExtendableEvent.waitUntil(promise)` & `FetchEvent.respondWith(responseOrPromise)`
//! - `Response`, `Request`, `Headers`, `fetch()` (network or pluggable fetcher)
//! - `structuredClone`, `importScripts`, `setTimeout` / `setInterval`
//! - the embedder's off-main-thread web APIs (`URL`, `TextEncoder`, `atob`, `crypto`)
//!   through a [`ScopeInit`], as Dedicated Workers get them
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use nirvana_net::http::HttpHandler;
use nirvana_storage::{CacheQueryOptions, CachedRequest, CachedResponse, StorageHub};
use nirvana_url::Url;
use nirvana_workers::worker::ScopeInit;
use nirvana_workers::{SerializedRecord, structured_deserialize, structured_serialize};
use priti12::{Value, Vm};

use crate::lifecycle::SwClientInfo;
use crate::scope::{SwError, UpdateViaCache};

const SW_EVENT_TICKS: u64 = 20_000_000;

/// How far ahead a turn runs the scope's timers. A realm lives for one turn (boot plus
/// one event), so a timer either runs before the turn ends or never: timers due within
/// this much of the turn run in order of their due time once promises settle, and later
/// ones are dropped with the realm, as a browser drops them when it stops an idle worker.
const SW_TIMER_HORIZON_MS: f64 = 1_000.0;
/// At most this many timer callbacks per turn (a `setInterval` cannot spin a turn).
const SW_TIMER_CALLBACKS_PER_TURN: usize = 256;

/// One pending `setTimeout` / `setInterval`, on the turn's own clock (milliseconds).
struct SwTimer {
    id: u32,
    due_ms: f64,
    interval_ms: Option<f64>,
    callback: Value,
    args: Vec<Value>,
}

#[derive(Default)]
struct SwTimers {
    next_id: u32,
    now_ms: f64,
    pending: Vec<SwTimer>,
}

/// Optional network fetcher override (returns `CachedResponse` for a `CachedRequest`).
pub type SwNetworkFetcher =
    Arc<dyn Fn(&CachedRequest) -> Result<CachedResponse, String> + Send + Sync>;

/// Result of dispatching a `FetchEvent` into a `ServiceWorkerGlobalScope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchDispatchResult {
    /// The Service Worker called `event.respondWith(...)` and the response settled.
    Responded(CachedResponse),
    /// The Service Worker did not call `event.respondWith(...)`; fall back to network.
    Passthrough,
    /// `event.respondWith(...)` rejected or threw an error (network error per W3C §5.5).
    NetworkError(String),
}

/// Side-effects recorded during a lifecycle or message dispatch turn.
#[derive(Debug, Clone, Default)]
pub struct SwTurnEffects {
    pub skip_waiting_called: bool,
    pub clients_claimed: bool,
    pub client_messages: Vec<(String, SerializedRecord)>,
    pub wait_until_rejected: Option<String>,
}

/// Live `ServiceWorkerGlobalScope` runtime for one active/installing Service Worker script.
pub struct SwRealm {
    vm: Vm,
    origin: String,
    scope: String,
    script_url: String,
    effects: Rc<RefCell<SwTurnEffects>>,
    clients_snapshot: Rc<RefCell<Vec<SwClientInfo>>>,
    timers: Rc<RefCell<SwTimers>>,
}

impl SwRealm {
    /// Creates and evaluates a new `ServiceWorkerGlobalScope` for `(origin, scope, script_url, source)`.
    pub fn boot(
        origin: String,
        scope: String,
        script_url: String,
        update_via_cache: UpdateViaCache,
        source: &str,
        storage: StorageHub,
        fetcher: Option<SwNetworkFetcher>,
    ) -> Result<Self, SwError> {
        Self::boot_with(origin, scope, script_url, update_via_cache, source, storage, fetcher, None)
    }

    /// [`SwRealm::boot`], with `scope_init` run on the fresh scope before the script.
    #[allow(clippy::too_many_arguments)]
    pub fn boot_with(
        origin: String,
        scope: String,
        script_url: String,
        update_via_cache: UpdateViaCache,
        source: &str,
        storage: StorageHub,
        fetcher: Option<SwNetworkFetcher>,
        scope_init: Option<ScopeInit>,
    ) -> Result<Self, SwError> {
        let mut vm = Vm::new();
        vm.budget = SW_EVENT_TICKS;
        let effects = Rc::new(RefCell::new(SwTurnEffects::default()));
        let clients_snapshot = Rc::new(RefCell::new(Vec::<SwClientInfo>::new()));
        let timers = Rc::new(RefCell::new(SwTimers::default()));
        if let Some(init) = scope_init {
            init(&mut vm);
        }
        install_sw_timers(&mut vm, timers.clone());

        install_sw_globals(
            &mut vm,
            &origin,
            &scope,
            &script_url,
            update_via_cache,
            storage,
            fetcher,
            effects.clone(),
            clients_snapshot.clone(),
        );

        vm.eval(source).map_err(SwError::ScriptError)?;
        let mut realm = Self { vm, origin, scope, script_url, effects, clients_snapshot, timers };
        realm.settle();
        Ok(realm)
    }

    /// Runs promise jobs, then the timers due within [`SW_TIMER_HORIZON_MS`] of the
    /// turn, in due order, running jobs after each callback.
    fn settle(&mut self) {
        let _ = self.vm.run_jobs();
        for _ in 0..SW_TIMER_CALLBACKS_PER_TURN {
            let next = {
                let mut t = self.timers.borrow_mut();
                let Some(i) = t
                    .pending
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.due_ms <= SW_TIMER_HORIZON_MS)
                    .min_by(|a, b| a.1.due_ms.total_cmp(&b.1.due_ms).then(a.1.id.cmp(&b.1.id)))
                    .map(|(i, _)| i)
                else {
                    break;
                };
                let timer = t.pending.remove(i);
                t.now_ms = t.now_ms.max(timer.due_ms);
                if let Some(every) = timer.interval_ms {
                    t.pending.push(SwTimer {
                        id: timer.id,
                        due_ms: timer.due_ms + every,
                        interval_ms: Some(every),
                        callback: timer.callback.clone(),
                        args: timer.args.clone(),
                    });
                }
                timer
            };
            self.vm.budget = SW_EVENT_TICKS;
            if self.vm.is_callable(&next.callback) {
                let _ = self.vm.call(&next.callback, Value::Object(self.vm.global), &next.args);
            } else if let Ok(code) = self.vm.to_string(&next.callback) {
                // `setTimeout("code", ms)`: the string is run as a script.
                let code = code.to_string();
                let _ = self.vm.eval(&code);
            }
            let _ = self.vm.run_jobs();
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn script_url(&self) -> &str {
        &self.script_url
    }

    /// Updates the client list visible to `self.clients.matchAll()` / `self.clients.get(id)`.
    pub fn set_clients(&self, clients: Vec<SwClientInfo>) {
        *self.clients_snapshot.borrow_mut() = clients;
    }

    /// Dispatches `install` or `activate` ExtendableEvent and drains `waitUntil()` promises.
    pub fn dispatch_lifecycle(&mut self, event_type: &str) -> Result<SwTurnEffects, SwError> {
        *self.effects.borrow_mut() = SwTurnEffects::default();
        self.vm.budget = SW_EVENT_TICKS;
        let g = Value::Object(self.vm.global);
        let dispatch = self
            .vm
            .get(&g, "__nirvanaSwDispatchLifecycle")
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.vm
            .call(&dispatch, g, &[Value::str(event_type)])
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.settle();

        let eff = self.effects.borrow().clone();
        if let Some(ref err) = eff.wait_until_rejected {
            return Err(SwError::ScriptError(format!(
                "ServiceWorker '{event_type}' waitUntil rejected: {err}"
            )));
        }
        Ok(eff)
    }

    /// Dispatches a `FetchEvent` and returns either the intercepted `CachedResponse`,
    /// `Passthrough`, or `NetworkError`.
    pub fn dispatch_fetch(
        &mut self,
        req: &CachedRequest,
        client_id: &str,
    ) -> Result<(FetchDispatchResult, SwTurnEffects), SwError> {
        *self.effects.borrow_mut() = SwTurnEffects::default();
        self.vm.budget = SW_EVENT_TICKS;
        let g = Value::Object(self.vm.global);
        let dispatch = self
            .vm
            .get(&g, "__nirvanaSwDispatchFetch")
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;

        let mut hdr_arr = Vec::with_capacity(req.headers.len());
        for (k, v) in &req.headers {
            hdr_arr.push(self.vm.new_array(vec![Value::str(k), Value::str(v)]));
        }
        let js_hdrs = self.vm.new_array(hdr_arr);

        self.vm
            .call(
                &dispatch,
                g.clone(),
                &[
                    Value::str(&req.url),
                    Value::str(&req.method),
                    js_hdrs,
                    Value::str(client_id),
                ],
            )
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.settle();

        let outcome = read_fetch_outcome(&mut self.vm);
        let eff = self.effects.borrow().clone();
        Ok((outcome, eff))
    }

    /// Dispatches an `ExtendableMessageEvent` (`self.onmessage` / `addEventListener('message', ...)`).
    pub fn dispatch_message(
        &mut self,
        data: &SerializedRecord,
        client_id: &str,
    ) -> Result<SwTurnEffects, SwError> {
        *self.effects.borrow_mut() = SwTurnEffects::default();
        self.vm.budget = SW_EVENT_TICKS;
        let val = structured_deserialize(&mut self.vm, data)
            .map_err(|e| SwError::ScriptError(e.0))?;
        let g = Value::Object(self.vm.global);
        let dispatch = self
            .vm
            .get(&g, "__nirvanaSwDispatchMessage")
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.vm
            .call(&dispatch, g, &[val, Value::str(client_id)])
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.settle();
        Ok(self.effects.borrow().clone())
    }

    /// Dispatches a Background Sync (`sync`) or Push (`push`) ExtendableEvent.
    pub fn dispatch_background_event(
        &mut self,
        event_type: &str,
        tag_or_payload: &str,
    ) -> Result<SwTurnEffects, SwError> {
        *self.effects.borrow_mut() = SwTurnEffects::default();
        self.vm.budget = SW_EVENT_TICKS;
        let g = Value::Object(self.vm.global);
        let dispatch = self
            .vm
            .get(&g, "__nirvanaSwDispatchBg")
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.vm
            .call(&dispatch, g, &[Value::str(event_type), Value::str(tag_or_payload)])
            .map_err(|e| SwError::ScriptError(format!("{e:?}")))?;
        self.settle();
        let eff = self.effects.borrow().clone();
        if let Some(ref err) = eff.wait_until_rejected {
            return Err(SwError::ScriptError(format!(
                "ServiceWorker '{event_type}' rejected: {err}"
            )));
        }
        Ok(eff)
    }
}

fn read_fetch_outcome(vm: &mut Vm) -> FetchDispatchResult {
    let g = Value::Object(vm.global);
    let Ok(slot) = vm.get(&g, "__nirvanaSwLastFetch") else {
        return FetchDispatchResult::Passthrough;
    };
    if slot.is_nullish() {
        return FetchDispatchResult::Passthrough;
    }
    let state = vm
        .get(&slot, "state")
        .ok()
        .and_then(|v| vm.to_string(&v).ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    match state.as_str() {
        "responded" => {
            let resp_v = vm.get(&slot, "response").unwrap_or(Value::Undefined);
            let status = vm
                .get(&resp_v, "status")
                .ok()
                .and_then(|v| vm.to_number(&v).ok())
                .unwrap_or(200.0) as u16;
            let status_text = vm
                .get(&resp_v, "statusText")
                .ok()
                .and_then(|v| vm.to_string(&v).ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "OK".into());
            let url = vm
                .get(&resp_v, "url")
                .ok()
                .and_then(|v| vm.to_string(&v).ok())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let body = vm
                .get(&resp_v, "__body")
                .ok()
                .and_then(|v| vm.to_string(&v).ok())
                .map(|s| s.as_bytes().to_vec())
                .unwrap_or_default();
            let headers = extract_headers(vm, &resp_v);
            FetchDispatchResult::Responded(CachedResponse {
                url,
                status,
                status_text,
                headers,
                body,
            })
        }
        "error" => {
            let msg = vm
                .get(&slot, "error")
                .ok()
                .and_then(|v| vm.to_string(&v).ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "FetchEvent.respondWith rejected".into());
            FetchDispatchResult::NetworkError(msg)
        }
        _ => FetchDispatchResult::Passthrough,
    }
}

fn extract_headers(vm: &mut Vm, resp_v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(hdrs) = vm.get(resp_v, "__headers") else {
        return out;
    };
    if hdrs.is_nullish() || hdrs.as_object().is_none() {
        return out;
    }
    let len = vm
        .get(&hdrs, "length")
        .ok()
        .and_then(|v| vm.to_number(&v).ok())
        .unwrap_or(0.0) as usize;
    for i in 0..len.min(256) {
        if let Ok(pair) = vm.get(&hdrs, &i.to_string())
            && let Ok(k) = vm.get(&pair, "0")
            && let Ok(v) = vm.get(&pair, "1")
            && let (Ok(ks), Ok(vs)) = (vm.to_string(&k), vm.to_string(&v))
        {
            out.push((ks.to_string(), vs.to_string()));
        }
    }
    out
}

/// `setTimeout`, `setInterval`, `clearTimeout` and `clearInterval` on the scope's turn
/// clock (see [`SW_TIMER_HORIZON_MS`]).
fn install_sw_timers(vm: &mut Vm, timers: Rc<RefCell<SwTimers>>) {
    let g = vm.global;
    for (name, repeat) in [("setTimeout", false), ("setInterval", true)] {
        let t = timers.clone();
        let f = vm.new_host_fn(name, 2, move |vm, _this, args, _| {
            let callback = args.first().cloned().unwrap_or(Value::Undefined);
            let delay = args.get(1).and_then(|v| vm.to_number(v).ok()).filter(|d| d.is_finite()).unwrap_or(0.0).max(0.0);
            let mut st = t.borrow_mut();
            st.next_id = st.next_id.wrapping_add(1).max(1);
            let id = st.next_id;
            let due_ms = st.now_ms + delay;
            // An interval never repeats faster than every 4 ms (HTML §8.6 nesting clamp).
            let interval_ms = repeat.then_some(delay.max(4.0));
            st.pending.push(SwTimer { id, due_ms, interval_ms, callback, args: args.iter().skip(2).cloned().collect() });
            Ok(Value::Number(f64::from(id)))
        });
        vm.define(g, Rc::from(name), Value::Object(f));
    }
    let t = timers;
    let clear = vm.new_host_fn("clearTimeout", 1, move |vm, _this, args, _| {
        if let Some(id) = args.first().and_then(|v| vm.to_number(v).ok()) {
            t.borrow_mut().pending.retain(|x| f64::from(x.id) != id);
        }
        Ok(Value::Undefined)
    });
    vm.define(g, Rc::from("clearTimeout"), Value::Object(clear));
    vm.define(g, Rc::from("clearInterval"), Value::Object(clear));
}

#[allow(clippy::too_many_arguments)]
fn install_sw_globals(
    vm: &mut Vm,
    origin: &str,
    scope: &str,
    script_url: &str,
    update_via_cache: UpdateViaCache,
    storage: StorageHub,
    fetcher: Option<SwNetworkFetcher>,
    effects: Rc<RefCell<SwTurnEffects>>,
    clients_snapshot: Rc<RefCell<Vec<SwClientInfo>>>,
) {
    let g = vm.global;
    vm.define(g, Rc::from("self"), Value::Object(g));
    vm.define(g, Rc::from("origin"), Value::str(origin));
    vm.define(g, Rc::from("__nirvanaSwScope"), Value::str(scope));
    vm.define(g, Rc::from("__nirvanaSwScriptUrl"), Value::str(script_url));
    vm.define(g, Rc::from("__nirvanaSwUpdateViaCache"), Value::str(update_via_cache.as_str()));

    // skipWaiting()
    {
        let eff = effects.clone();
        let f = vm.new_host_fn("__nirvanaSwSkipWaiting", 0, move |_vm, _this, _args, _| {
            eff.borrow_mut().skip_waiting_called = true;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaSwSkipWaiting"), Value::Object(f));
    }

    // clients.claim()
    {
        let eff = effects.clone();
        let f = vm.new_host_fn("__nirvanaSwClientsClaim", 0, move |_vm, _this, _args, _| {
            eff.borrow_mut().clients_claimed = true;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaSwClientsClaim"), Value::Object(f));
    }

    // clients.matchAll() / get(id)
    {
        let snap = clients_snapshot;
        let f = vm.new_host_fn("__nirvanaSwClientsList", 0, move |vm, _this, _args, _| {
            let list = snap.borrow().clone();
            let mut out = Vec::with_capacity(list.len());
            for c in list {
                let o = vm.new_object();
                if let Some(oref) = o.as_object() {
                    vm.define(oref, Rc::from("id"), Value::str(&c.id));
                    vm.define(oref, Rc::from("url"), Value::str(&c.url));
                    vm.define(oref, Rc::from("type"), Value::str(&c.client_type));
                    vm.define(oref, Rc::from("visibilityState"), Value::str(&c.visibility_state));
                    vm.define(oref, Rc::from("focused"), Value::Bool(c.focused));
                }
                out.push(o);
            }
            Ok(vm.new_array(out))
        });
        vm.define(g, Rc::from("__nirvanaSwClientsList"), Value::Object(f));
    }

    // client.postMessage(data)
    {
        let eff = effects.clone();
        let f = vm.new_host_fn("__nirvanaSwClientPost", 2, move |vm, _this, args, _| {
            let cid = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let msg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let rec = structured_serialize(vm, &msg, &[]).map_err(|e| vm.type_error(&e.0))?;
            eff.borrow_mut().client_messages.push((cid.to_string(), rec));
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaSwClientPost"), Value::Object(f));
    }

    // waitUntil rejection hook
    {
        let eff = effects;
        let f = vm.new_host_fn("__nirvanaSwWaitRejected", 1, move |vm, _this, args, _| {
            let msg = args
                .first()
                .and_then(|v| vm.to_string(v).ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "rejected".into());
            eff.borrow_mut().wait_until_rejected = Some(msg);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaSwWaitRejected"), Value::Object(f));
    }

    // structuredClone
    {
        let f = vm.new_host_fn("structuredClone", 1, |vm, _this, args, _| {
            let val = args.first().cloned().unwrap_or(Value::Undefined);
            let rec = structured_serialize(vm, &val, &[]).map_err(|e| vm.type_error(&e.0))?;
            structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.0))
        });
        vm.define(g, Rc::from("structuredClone"), Value::Object(f));
    }

    // CacheStorage native hook connected to shared `StorageHub::caches`!
    {
        let caches = storage.caches;
        let orig = origin.to_string();
        let base_url = script_url.to_string();
        let f = vm.new_host_fn("__nirvanaSwCacheOp", 5, move |vm, _this, args, _| {
            let op = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let resolve = |raw: &str| -> String {
                if let Ok(base) = Url::parse(&base_url)
                    && let Ok(u) = base.join(raw)
                {
                    return u.as_str();
                }
                raw.to_string()
            };
            match op.as_ref() {
                "open" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    caches.open(&orig, name.as_ref()).map_err(|e| vm.type_error(&e.to_string()))?;
                    Ok(Value::Bool(true))
                }
                "has" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    Ok(Value::Bool(caches.has(&orig, name.as_ref())))
                }
                "deleteCache" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let ok = caches
                        .delete_cache(&orig, name.as_ref())
                        .map_err(|e| vm.type_error(&e.to_string()))?;
                    Ok(Value::Bool(ok))
                }
                "keys" => {
                    let list = caches.keys(&orig);
                    Ok(vm.new_array(list.iter().map(|s| Value::str(s)).collect()))
                }
                "put" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req_v = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let resp_v = args.get(3).cloned().unwrap_or(Value::Undefined);
                    let req_url = vm
                        .get(&req_v, "url")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| resolve(s.as_ref()))
                        .unwrap_or_default();
                    let req_method = vm
                        .get(&req_v, "method")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "GET".into());
                    let req_hdrs = extract_headers(vm, &req_v);
                    let status = vm
                        .get(&resp_v, "status")
                        .ok()
                        .and_then(|v| vm.to_number(&v).ok())
                        .unwrap_or(200.0) as u16;
                    let status_text = vm
                        .get(&resp_v, "statusText")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "OK".into());
                    let resp_hdrs = extract_headers(vm, &resp_v);
                    let body = vm
                        .get(&resp_v, "__body")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| s.as_bytes().to_vec())
                        .unwrap_or_default();
                    caches
                        .put(
                            &orig,
                            cname.as_ref(),
                            CachedRequest::new(req_url.clone(), req_method, req_hdrs),
                            CachedResponse {
                                url: req_url,
                                status,
                                status_text,
                                headers: resp_hdrs,
                                body,
                            },
                        )
                        .map_err(|e| vm.type_error(&e.to_string()))?;
                    Ok(Value::Undefined)
                }
                "match" => {
                    let cname_v = args.get(1).cloned().unwrap_or(Value::Null);
                    let req_v = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let opts_v = args.get(3).cloned().unwrap_or(Value::Null);
                    let req_url = vm
                        .get(&req_v, "url")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| resolve(s.as_ref()))
                        .unwrap_or_default();
                    let req_method = vm
                        .get(&req_v, "method")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "GET".into());
                    let req_hdrs = extract_headers(vm, &req_v);
                    let mut opts = CacheQueryOptions {
                        ignore_search: matches!(vm.get(&opts_v, "ignoreSearch"), Ok(Value::Bool(true))),
                        ignore_method: matches!(vm.get(&opts_v, "ignoreMethod"), Ok(Value::Bool(true))),
                        ignore_vary: matches!(vm.get(&opts_v, "ignoreVary"), Ok(Value::Bool(true))),
                        cache_name: None,
                    };
                    if !cname_v.is_nullish() {
                        opts.cache_name = Some(vm.to_string(&cname_v)?.to_string());
                    }
                    match caches.match_request(&orig, &CachedRequest::new(req_url, req_method, req_hdrs), &opts) {
                        Some(resp) => Ok(make_raw_resp(vm, &resp)),
                        None => Ok(Value::Undefined),
                    }
                }
                "delete" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req_v = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let req_url = vm
                        .get(&req_v, "url")
                        .ok()
                        .and_then(|v| vm.to_string(&v).ok())
                        .map(|s| resolve(s.as_ref()))
                        .unwrap_or_default();
                    let ok = caches
                        .cache_delete(&orig, cname.as_ref(), &CachedRequest::get(req_url), &CacheQueryOptions::default())
                        .map_err(|e| vm.type_error(&e.to_string()))?;
                    Ok(Value::Bool(ok))
                }
                _ => Ok(Value::Undefined),
            }
        });
        vm.define(g, Rc::from("__nirvanaSwCacheOp"), Value::Object(f));
    }

    // importScripts(...urls): fetches each script (through the same fetcher as `fetch()`)
    // and runs it in the scope, in order (HTML §10.3.4). Workbox and most generated
    // service workers start with it.
    {
        let base_url = script_url.to_string();
        let fetcher = fetcher.clone();
        let f = vm.new_host_fn("importScripts", 1, move |vm, _this, args, _| {
            for a in args {
                let raw = vm.to_string(a)?.to_string();
                let resolved = Url::parse(&base_url)
                    .ok()
                    .and_then(|b| b.join(&raw).ok())
                    .map(|u| u.as_str())
                    .ok_or_else(|| vm.type_error(&format!("SyntaxError: importScripts: bad URL {raw}")))?;
                let (status, body) = if let Some(ref custom) = fetcher {
                    let resp = custom(&CachedRequest::new(resolved.clone(), "GET".to_string(), Vec::new()))
                        .map_err(|e| vm.type_error(&format!("NetworkError: importScripts({resolved}): {e}")))?;
                    (resp.status, resp.body)
                } else {
                    let parsed = Url::parse(&resolved).map_err(|e| vm.type_error(&e.to_string()))?;
                    let r = HttpHandler::default()
                        .request("GET", &parsed, &[], None, 8 * 1024 * 1024)
                        .map_err(|e| vm.type_error(&format!("NetworkError: importScripts({resolved}): {e}")))?;
                    (r.status, r.body)
                };
                if !(200..300).contains(&status) {
                    return Err(vm.type_error(&format!("NetworkError: importScripts({resolved}) answered HTTP {status}")));
                }
                let src = String::from_utf8_lossy(&body).into_owned();
                vm.eval(&src).map_err(|e| vm.type_error(&e))?;
            }
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("importScripts"), Value::Object(f));
    }

    // fetch() inside ServiceWorkerGlobalScope (uses pluggable fetcher or live HttpHandler)
    {
        let base_url = script_url.to_string();
        let f = vm.new_host_fn("__nirvanaSwFetchSync", 3, move |vm, _this, args, _| {
            let raw_url = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let method = args
                .get(1)
                .filter(|v| !v.is_nullish())
                .and_then(|v| vm.to_string(v).ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "GET".into());
            let resolved = if let Ok(base) = Url::parse(&base_url)
                && let Ok(u) = base.join(raw_url.as_ref())
            {
                u.as_str()
            } else {
                raw_url.to_string()
            };
            let req = CachedRequest::new(resolved.clone(), method.clone(), Vec::new());
            if let Some(ref custom) = fetcher {
                let resp = custom(&req).map_err(|e| vm.type_error(&format!("NetworkError: {e}")))?;
                return Ok(make_raw_resp(vm, &resp));
            }
            let parsed = Url::parse(&resolved).map_err(|e| vm.type_error(&e.to_string()))?;
            let http = HttpHandler::default();
            let r = http
                .request(&method, &parsed, &[], None, 8 * 1024 * 1024)
                .map_err(|e| vm.type_error(&format!("NetworkError: {e}")))?;
            let resp = CachedResponse {
                url: resolved,
                status: r.status,
                status_text: "OK".into(),
                headers: r.headers.into_iter().collect(),
                body: r.body,
            };
            Ok(make_raw_resp(vm, &resp))
        });
        vm.define(g, Rc::from("__nirvanaSwFetchSync"), Value::Object(f));
    }

    let _ = vm.eval(SW_GLOBAL_SCOPE_JS);
}

fn make_raw_resp(vm: &mut Vm, resp: &CachedResponse) -> Value {
    let o = vm.new_object();
    if let Some(oref) = o.as_object() {
        vm.define(oref, Rc::from("url"), Value::str(&resp.url));
        vm.define(oref, Rc::from("status"), Value::Number(resp.status as f64));
        vm.define(oref, Rc::from("statusText"), Value::str(&resp.status_text));
        vm.define(oref, Rc::from("ok"), Value::Bool((200..300).contains(&resp.status)));
        let text = String::from_utf8_lossy(&resp.body).into_owned();
        vm.define(oref, Rc::from("__body"), Value::str(&text));
        let mut h = Vec::with_capacity(resp.headers.len());
        for (k, v) in &resp.headers {
            h.push(vm.new_array(vec![Value::str(k), Value::str(v)]));
        }
        let arr = vm.new_array(h);
        vm.define(oref, Rc::from("__headers"), arr);
    }
    o
}

const SW_GLOBAL_SCOPE_JS: &str = r#"
(function(g) {
    // `self instanceof ServiceWorkerGlobalScope` (Workbox and others check it).
    if (typeof g.WorkerGlobalScope !== 'function') {
        var WGS = function WorkerGlobalScope() { throw new TypeError('Illegal constructor'); };
        var SWGS = function ServiceWorkerGlobalScope() { throw new TypeError('Illegal constructor'); };
        var base = typeof g.EventTarget === 'function' ? g.EventTarget.prototype : Object.prototype;
        WGS.prototype = Object.create(base, { constructor: { value: WGS, writable: true, configurable: true } });
        SWGS.prototype = Object.create(WGS.prototype, { constructor: { value: SWGS, writable: true, configurable: true } });
        g.WorkerGlobalScope = WGS;
        g.ServiceWorkerGlobalScope = SWGS;
        try { Object.setPrototypeOf(g, SWGS.prototype); } catch (e) {}
    }
    var _listeners = Object.create(null);

    g.addEventListener = function(type, fn) {
        if (typeof fn !== 'function') return;
        (_listeners[type] || (_listeners[type] = [])).push(fn);
    };
    g.removeEventListener = function(type, fn) {
        var list = _listeners[type];
        if (!list) return;
        _listeners[type] = list.filter(function(x) { return x !== fn; });
    };

    function Headers(init) {
        this._list = [];
        if (Array.isArray(init)) {
            for (var i = 0; i < init.length; i++) {
                if (Array.isArray(init[i]) && init[i].length >= 2) this.append(init[i][0], init[i][1]);
            }
        } else if (init && typeof init === 'object') {
            if (Array.isArray(init._list)) {
                for (var j = 0; j < init._list.length; j++) this.append(init._list[j][0], init._list[j][1]);
            } else {
                var ks = Object.keys(init);
                for (var k = 0; k < ks.length; k++) this.append(ks[k], init[ks[k]]);
            }
        }
    }
    Headers.prototype.append = function(k, v) { this._list.push([String(k), String(v)]); };
    Headers.prototype.set = function(k, v) {
        var lk = String(k).toLowerCase();
        this._list = this._list.filter(function(p) { return p[0].toLowerCase() !== lk; });
        this._list.push([String(k), String(v)]);
    };
    Headers.prototype.get = function(k) {
        var lk = String(k).toLowerCase();
        var vals = [];
        for (var i = 0; i < this._list.length; i++) {
            if (this._list[i][0].toLowerCase() === lk) vals.push(this._list[i][1]);
        }
        return vals.length ? vals.join(', ') : null;
    };
    Headers.prototype.has = function(k) { return this.get(k) !== null; };
    Headers.prototype.forEach = function(cb) {
        for (var i = 0; i < this._list.length; i++) cb(this._list[i][1], this._list[i][0], this);
    };
    g.Headers = Headers;

    function Response(body, init) {
        this.__body = body == null ? '' : String(body);
        this.status = (init && init.status != null) ? Number(init.status) : 200;
        this.statusText = (init && init.statusText != null) ? String(init.statusText) : 'OK';
        this.ok = this.status >= 200 && this.status < 300;
        this.url = (init && init.url) ? String(init.url) : '';
        this.headers = new Headers(init && init.headers);
        this.__headers = this.headers._list;
    }
    Response.prototype.text = function() { return Promise.resolve(this.__body); };
    Response.prototype.json = function() { return Promise.resolve(JSON.parse(this.__body)); };
    Response.prototype.clone = function() {
        return new Response(this.__body, {
            status: this.status, statusText: this.statusText, url: this.url, headers: this.headers
        });
    };
    g.Response = Response;

    function Request(input, init) {
        if (input && typeof input === 'object' && input.url) {
            this.url = String(input.url);
            this.method = String((init && init.method) || input.method || 'GET').toUpperCase();
            this.headers = new Headers((init && init.headers) || input.headers);
        } else {
            this.url = String(input || '');
            this.method = String((init && init.method) || 'GET').toUpperCase();
            this.headers = new Headers(init && init.headers);
        }
        this.__headers = this.headers._list;
    }
    g.Request = Request;

    function fromRawResp(raw) {
        if (!raw) return undefined;
        return new Response(raw.__body || '', {
            status: raw.status, statusText: raw.statusText, url: raw.url, headers: raw.__headers || []
        });
    }

    function packReq(r) {
        var req = (r instanceof Request) ? r : new Request(r);
        return { url: req.url, method: req.method, __headers: req.headers._list };
    }

    g.fetch = function(input, init) {
        try {
            var req = (input instanceof Request) ? input : new Request(input, init);
            var raw = __nirvanaSwFetchSync(req.url, req.method, req.headers._list);
            return Promise.resolve(fromRawResp(raw));
        } catch (e) {
            return Promise.reject(e);
        }
    };

    function SwCache(name) { this._name = name; }
    SwCache.prototype.put = function(req, resp) {
        var self = this;
        var pr = packReq(req);
        var read = (resp && typeof resp.text === 'function') ? resp.text() : Promise.resolve(String((resp && resp.__body) || ''));
        return read.then(function(bodyText) {
            var hdrs = (resp && resp.headers && resp.headers._list) ? resp.headers._list : (resp && resp.__headers) || [];
            __nirvanaSwCacheOp('put', self._name, pr, {
                url: (resp && resp.url) || pr.url,
                status: (resp && resp.status != null) ? resp.status : 200,
                statusText: (resp && resp.statusText) || 'OK',
                __headers: hdrs,
                __body: bodyText
            });
        });
    };
    SwCache.prototype.add = function(req) {
        var self = this;
        return g.fetch(req).then(function(resp) {
            if (!resp.ok) throw new TypeError('Cache.add HTTP ' + resp.status);
            return self.put(req, resp);
        });
    };
    SwCache.prototype.addAll = function(reqs) {
        var self = this;
        return Promise.all((reqs || []).map(function(r) { return self.add(r); })).then(function() {});
    };
    SwCache.prototype.match = function(req, opts) {
        return Promise.resolve(fromRawResp(__nirvanaSwCacheOp('match', this._name, packReq(req), opts || null)));
    };
    SwCache.prototype.delete = function(req) {
        return Promise.resolve(__nirvanaSwCacheOp('delete', this._name, packReq(req)));
    };

    g.caches = {
        open: function(name) { __nirvanaSwCacheOp('open', String(name)); return Promise.resolve(new SwCache(String(name))); },
        has: function(name) { return Promise.resolve(__nirvanaSwCacheOp('has', String(name))); },
        delete: function(name) { return Promise.resolve(__nirvanaSwCacheOp('deleteCache', String(name))); },
        keys: function() { return Promise.resolve(__nirvanaSwCacheOp('keys')); },
        match: function(req, opts) { return Promise.resolve(fromRawResp(__nirvanaSwCacheOp('match', null, packReq(req), opts || null))); }
    };

    g.skipWaiting = function() {
        __nirvanaSwSkipWaiting();
        return Promise.resolve();
    };

    function wrapClient(raw) {
        return {
            id: raw.id,
            url: raw.url,
            type: raw.type,
            visibilityState: raw.visibilityState,
            focused: raw.focused,
            postMessage: function(data) { __nirvanaSwClientPost(raw.id, data); }
        };
    }

    g.clients = {
        claim: function() { __nirvanaSwClientsClaim(); return Promise.resolve(); },
        matchAll: function() { return Promise.resolve(__nirvanaSwClientsList().map(wrapClient)); },
        get: function(id) {
            var list = __nirvanaSwClientsList();
            for (var i = 0; i < list.length; i++) {
                if (list[i].id === id) return Promise.resolve(wrapClient(list[i]));
            }
            return Promise.resolve(undefined);
        }
    };

    g.registration = {
        scope: g.__nirvanaSwScope,
        updateViaCache: g.__nirvanaSwUpdateViaCache
    };
    g.location = { href: g.__nirvanaSwScriptUrl, origin: g.origin };
    g.console = { log: function(){}, warn: function(){}, error: function(){}, info: function(){} };

    function runHandlers(type, ev) {
        var prop = g['on' + type];
        if (typeof prop === 'function') prop.call(g, ev);
        var list = (_listeners[type] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(g, ev);
    }

    g.__nirvanaSwDispatchLifecycle = function(type) {
        var promises = [];
        var ev = {
            type: type,
            waitUntil: function(p) { promises.push(Promise.resolve(p)); }
        };
        runHandlers(type, ev);
        if (promises.length) {
            Promise.all(promises).catch(function(e) {
                __nirvanaSwWaitRejected(String(e && e.message ? e.message : e));
            });
        }
    };

    g.__nirvanaSwLastFetch = null;
    g.__nirvanaSwDispatchFetch = function(url, method, hdrs, clientId) {
        g.__nirvanaSwLastFetch = { state: 'passthrough', response: null, error: null };
        var responded = false;
        var ev = {
            type: 'fetch',
            clientId: clientId || '',
            request: new Request(url, { method: method, headers: hdrs }),
            waitUntil: function(p) { Promise.resolve(p).catch(function(){}); },
            respondWith: function(respOrPromise) {
                if (responded) throw new TypeError('InvalidStateError: respondWith already called');
                responded = true;
                Promise.resolve(respOrPromise).then(function(r) {
                    if (!r || typeof r !== 'object') {
                        g.__nirvanaSwLastFetch = { state: 'error', response: null, error: 'respondWith resolved to non-Response' };
                        return;
                    }
                    var read = typeof r.text === 'function' ? r.text() : Promise.resolve(String(r.__body || ''));
                    return read.then(function(bodyText) {
                        var h = (r.headers && r.headers._list) ? r.headers._list : (r.__headers || []);
                        g.__nirvanaSwLastFetch = {
                            state: 'responded',
                            response: {
                                url: r.url || url,
                                status: r.status != null ? r.status : 200,
                                statusText: r.statusText || 'OK',
                                __headers: h,
                                __body: bodyText
                            },
                            error: null
                        };
                    });
                }, function(e) {
                    g.__nirvanaSwLastFetch = { state: 'error', response: null, error: String(e && e.message ? e.message : e) };
                });
            }
        };
        runHandlers('fetch', ev);
    };

    g.__nirvanaSwDispatchMessage = function(data, clientId) {
        var clients = __nirvanaSwClientsList();
        var src = null;
        for (var i = 0; i < clients.length; i++) {
            if (clients[i].id === clientId) { src = wrapClient(clients[i]); break; }
        }
        var ev = {
            type: 'message',
            data: data,
            origin: g.origin,
            source: src,
            ports: [],
            waitUntil: function(p) { Promise.resolve(p).catch(function(){}); }
        };
        runHandlers('message', ev);
    };

    g.__nirvanaSwDispatchBg = function(type, payload) {
        var promises = [];
        var ev = {
            type: type,
            tag: payload,
            data: { text: function() { return payload; }, json: function() { return JSON.parse(payload); } },
            waitUntil: function(p) { promises.push(Promise.resolve(p)); }
        };
        runHandlers(type, ev);
        if (promises.length) {
            Promise.all(promises).catch(function(e) {
                __nirvanaSwWaitRejected(String(e && e.message ? e.message : e));
            });
        }
    };
})(globalThis);
"#;
