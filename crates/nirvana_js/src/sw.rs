//! Main-thread JS Web API bindings for `nirvana_sw` (`navigator.serviceWorker`):
//! - `navigator.serviceWorker.register(scriptURL, options)`
//! - `navigator.serviceWorker.getRegistration(clientURL?)` & `getRegistrations()`
//! - `navigator.serviceWorker.ready` & `navigator.serviceWorker.controller`
//! - `ServiceWorkerRegistration` (`installing`, `waiting`, `active`, `scope`, `update`, `unregister`)
//! - `ServiceWorker` (`scriptURL`, `state`, `postMessage`)
//! - Transparent `fetch()` interception through the active Service Worker!
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_storage::CachedRequest;
use nirvana_sw::{
    FetchDispatchResult, RegisterOptions, ServiceWorkerManager, ServiceWorkerRecord, SwClientInfo,
    SwRegistration, SwScriptLoader, UpdateViaCache,
};
use nirvana_workers::{structured_deserialize, structured_serialize};
use priti12::{Value, Vm};

/// Per-realm Service Worker bridge state.
#[derive(Clone)]
pub struct SwHostState {
    pub manager: ServiceWorkerManager,
    client_id: String,
    current_origin: Rc<RefCell<String>>,
    current_url: Rc<RefCell<String>>,
}

impl SwHostState {
    pub fn new(
        manager: ServiceWorkerManager,
        realm_id: u64,
        current_origin: Rc<RefCell<String>>,
        current_url: Rc<RefCell<String>>,
    ) -> Self {
        let client_id = format!("realm-{realm_id}");
        let url = current_url.borrow().clone();
        let origin = current_origin.borrow().clone();
        manager.register_client(SwClientInfo::window(client_id.clone(), url, origin));
        // Service Workers get the same off-main-thread web APIs as Dedicated Workers.
        manager.set_scope_init(crate::workers::worker_scope_init());
        Self { manager, client_id, current_origin, current_url }
    }

    pub fn set_script_loader(&self, loader: SwScriptLoader) {
        self.manager.set_script_loader(loader);
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Delivers pending `client.postMessage(...)` replies from Service Workers into `navigator.serviceWorker`.
    pub fn pump(&self, vm: &mut Vm) -> usize {
        let msgs = self.manager.drain_client_messages(&self.client_id);
        let mut count = 0;
        for msg in msgs {
            let Ok(data) = structured_deserialize(vm, &msg.data) else { continue };
            let g = Value::Object(vm.global);
            if let Ok(dispatch) = vm.get(&g, "__nirvanaSwDeliverClientMsg")
                && vm.is_callable(&dispatch)
            {
                let _ = vm.call(&dispatch, Value::Undefined, &[data, Value::str(&msg.scope)]);
                let _ = vm.run_jobs();
                count += 1;
            }
        }
        count
    }

    pub fn shutdown(&self) {
        self.manager.unregister_client(&self.client_id);
    }
}

fn worker_rec_to_js(vm: &mut Vm, rec: &ServiceWorkerRecord, scope: &str) -> Value {
    let o = vm.new_object();
    if let Some(oref) = o.as_object() {
        vm.define(oref, Rc::from("scriptURL"), Value::str(&rec.script_url));
        vm.define(oref, Rc::from("state"), Value::str(rec.state.as_str()));
        vm.define(oref, Rc::from("__scope"), Value::str(scope));
    }
    o
}

fn reg_to_js(vm: &mut Vm, reg: &SwRegistration) -> Value {
    let o = vm.new_object();
    if let Some(oref) = o.as_object() {
        vm.define(oref, Rc::from("scope"), Value::str(&reg.scope));
        vm.define(
            oref,
            Rc::from("updateViaCache"),
            Value::str(reg.update_via_cache.as_str()),
        );
        let inst = reg
            .installing
            .as_ref()
            .map(|w| worker_rec_to_js(vm, w, &reg.scope))
            .unwrap_or(Value::Null);
        let wait = reg
            .waiting
            .as_ref()
            .map(|w| worker_rec_to_js(vm, w, &reg.scope))
            .unwrap_or(Value::Null);
        let act = reg
            .active
            .as_ref()
            .map(|w| worker_rec_to_js(vm, w, &reg.scope))
            .unwrap_or(Value::Null);
        vm.define(oref, Rc::from("installing"), inst);
        vm.define(oref, Rc::from("waiting"), wait);
        vm.define(oref, Rc::from("active"), act);
    }
    o
}

/// Installs `navigator.serviceWorker` and hooks `globalThis.fetch` for Service Worker interception.
pub fn install_service_worker_api(vm: &mut Vm, state: SwHostState) {
    let g = vm.global;

    // register(scriptURL, scopeOpt, updateViaCacheOpt)
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwRegister", 3, move |vm, _this, args, _| {
            let script_url = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let scope = args
                .get(1)
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v))
                .transpose()?
                .map(|s| s.to_string());
            let uvc = args
                .get(2)
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v))
                .transpose()?
                .map(|s| UpdateViaCache::parse(s.as_ref()))
                .transpose()
                .map_err(|e| vm.type_error(&e.to_string()))?
                .unwrap_or_default();
            let page_url = st.current_url.borrow().clone();
            let reg = st
                .manager
                .register(
                    &page_url,
                    script_url.as_ref(),
                    RegisterOptions { scope, update_via_cache: uvc, ..Default::default() },
                )
                .map_err(|e| vm.type_error(&e.to_string()))?;
            Ok(reg_to_js(vm, &reg))
        });
        vm.define(g, Rc::from("__nirvanaSwRegister"), Value::Object(f));
    }

    // getRegistration(url?)
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwGetReg", 1, move |vm, _this, args, _| {
            let target = match args.first() {
                Some(v) if !v.is_nullish() => {
                    let s = vm.to_string(v)?;
                    let base = st.current_url.borrow().clone();
                    nirvana_url::Url::parse(&base)
                        .ok()
                        .and_then(|u| u.join(s.as_ref()).ok())
                        .map(|u| u.as_str())
                        .unwrap_or_else(|| s.to_string())
                }
                _ => st.current_url.borrow().clone(),
            };
            match st.manager.get_registration(&target) {
                Some(reg) => Ok(reg_to_js(vm, &reg)),
                None => Ok(Value::Undefined),
            }
        });
        vm.define(g, Rc::from("__nirvanaSwGetReg"), Value::Object(f));
    }

    // getRegistrations()
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwGetRegs", 0, move |vm, _this, _args, _| {
            let origin = st.current_origin.borrow().clone();
            let regs = st.manager.get_registrations(&origin);
            let arr = regs.iter().map(|r| reg_to_js(vm, r)).collect();
            Ok(vm.new_array(arr))
        });
        vm.define(g, Rc::from("__nirvanaSwGetRegs"), Value::Object(f));
    }

    // controller()
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwController", 0, move |vm, _this, _args, _| {
            let url = st.current_url.borrow().clone();
            match st.manager.controller_for(&st.client_id, &url) {
                Some((scope, rec)) => Ok(worker_rec_to_js(vm, &rec, &scope)),
                None => Ok(Value::Null),
            }
        });
        vm.define(g, Rc::from("__nirvanaSwController"), Value::Object(f));
    }

    // unregister(scope)
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwUnregister", 1, move |vm, _this, args, _| {
            let scope = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let ok = st
                .manager
                .unregister(scope.as_ref())
                .map_err(|e| vm.type_error(&e.to_string()))?;
            Ok(Value::Bool(ok))
        });
        vm.define(g, Rc::from("__nirvanaSwUnregister"), Value::Object(f));
    }

    // postMessage(scope, data)
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaSwPostMsg", 2, move |vm, _this, args, _| {
            let scope = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let data = args.get(1).cloned().unwrap_or(Value::Undefined);
            let rec = structured_serialize(vm, &data, &[]).map_err(|e| vm.type_error(&e.0))?;
            st.manager
                .post_message(scope.as_ref(), &st.client_id, rec)
                .map_err(|e| vm.type_error(&e.to_string()))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaSwPostMsg"), Value::Object(f));
    }

    // interceptFetch(url, method) -> null (passthrough) or { status, statusText, url, ok, __body, __headers }
    {
        let st = state;
        let f = vm.new_host_fn("__nirvanaSwInterceptFetch", 2, move |vm, _this, args, _| {
            let raw_url = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let method = args
                .get(1)
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v))
                .transpose()?
                .map(|s| s.to_string())
                .unwrap_or_else(|| "GET".into());
            let base = st.current_url.borrow().clone();
            let resolved = nirvana_url::Url::parse(&base)
                .ok()
                .and_then(|u| u.join(raw_url.as_ref()).ok())
                .map(|u| u.as_str())
                .unwrap_or_else(|| raw_url.to_string());
            let req = CachedRequest::new(resolved, method, Vec::new());
            match st.manager.intercept_fetch(&req, &st.client_id) {
                Ok(FetchDispatchResult::Responded(resp)) => {
                    let o = vm.new_object();
                    if let Some(oref) = o.as_object() {
                        vm.define(oref, Rc::from("url"), Value::str(&resp.url));
                        vm.define(oref, Rc::from("status"), Value::Number(resp.status as f64));
                        vm.define(oref, Rc::from("statusText"), Value::str(&resp.status_text));
                        vm.define(oref, Rc::from("ok"), Value::Bool((200..300).contains(&resp.status)));
                        let text = String::from_utf8_lossy(&resp.body).into_owned();
                        vm.define(oref, Rc::from("__body"), Value::str(&text));
                        let mut hdrs = Vec::with_capacity(resp.headers.len());
                        for (k, v) in &resp.headers {
                            hdrs.push(vm.new_array(vec![Value::str(k), Value::str(v)]));
                        }
                        let arr = vm.new_array(hdrs);
                        vm.define(oref, Rc::from("__headers"), arr);
                    }
                    Ok(o)
                }
                Ok(FetchDispatchResult::Passthrough) => Ok(Value::Null),
                Ok(FetchDispatchResult::NetworkError(e)) => Err(vm.type_error(&format!("TypeError: {e}"))),
                Err(_) => Ok(Value::Null),
            }
        });
        vm.define(g, Rc::from("__nirvanaSwInterceptFetch"), Value::Object(f));
    }

    // Compiled once per thread, like the other preludes (not parsed again per realm).
    let _ = crate::host::eval_cached_prelude!(vm, SW_CLIENT_API_JS, "nirvana:service_worker");
}

const SW_CLIENT_API_JS: &str = r#"
(function(g) {
    function wrapWorker(raw) {
        if (!raw) return null;
        return {
            scriptURL: raw.scriptURL,
            state: raw.state,
            onstatechange: null,
            onerror: null,
            postMessage: function(data) { __nirvanaSwPostMsg(raw.__scope, data); }
        };
    }

    function wrapReg(raw) {
        if (!raw) return undefined;
        var scope = raw.scope;
        return {
            scope: scope,
            updateViaCache: raw.updateViaCache,
            installing: wrapWorker(raw.installing),
            waiting: wrapWorker(raw.waiting),
            active: wrapWorker(raw.active),
            onupdatefound: null,
            update: function() {
                var r = __nirvanaSwGetReg(scope);
                return Promise.resolve(wrapReg(r));
            },
            unregister: function() { return Promise.resolve(__nirvanaSwUnregister(scope)); }
        };
    }

    var _swListeners = Object.create(null);
    var swContainer = {
        onmessage: null,
        oncontrollerchange: null,
        addEventListener: function(type, fn) {
            if (typeof fn !== 'function') return;
            (_swListeners[type] || (_swListeners[type] = [])).push(fn);
        },
        removeEventListener: function(type, fn) {
            var list = _swListeners[type];
            if (!list) return;
            _swListeners[type] = list.filter(function(x) { return x !== fn; });
        },
        startMessages: function() {},
        register: function(url, opts) {
            try {
                var scope = (opts && opts.scope != null) ? String(opts.scope) : null;
                var uvc = (opts && opts.updateViaCache != null) ? String(opts.updateViaCache) : null;
                var raw = __nirvanaSwRegister(String(url), scope, uvc);
                return Promise.resolve(wrapReg(raw));
            } catch (e) {
                return Promise.reject(e);
            }
        },
        getRegistration: function(url) {
            var raw = __nirvanaSwGetReg(url == null ? null : String(url));
            return Promise.resolve(wrapReg(raw));
        },
        getRegistrations: function() {
            return Promise.resolve(__nirvanaSwGetRegs().map(wrapReg));
        }
    };
    Object.defineProperty(swContainer, 'controller', {
        get: function() { return wrapWorker(__nirvanaSwController()); },
        configurable: true
    });
    Object.defineProperty(swContainer, 'ready', {
        get: function() {
            var raw = __nirvanaSwGetReg(null);
            return Promise.resolve(wrapReg(raw));
        },
        configurable: true
    });

    if (g.navigator && typeof g.navigator === 'object') {
        g.navigator.serviceWorker = swContainer;
    }

    g.__nirvanaSwDeliverClientMsg = function(data, scope) {
        var ev = { type: 'message', data: data, origin: '', source: wrapWorker(__nirvanaSwController()), ports: [], scope: scope };
        if (typeof swContainer.onmessage === 'function') swContainer.onmessage.call(swContainer, ev);
        var list = (_swListeners['message'] || []).slice();
        for (var i = 0; i < list.length; i++) list[i].call(swContainer, ev);
    };

    // Wrap globalThis.fetch so controlled pages transparently route through active Service Worker first!
    var _origFetch = g.fetch;
    if (typeof _origFetch === 'function') {
        g.fetch = function(input, init) {
            var url = (input && typeof input === 'object' && input.url) ? String(input.url) : String(input || '');
            var method = (init && init.method) ? String(init.method) : ((input && input.method) ? String(input.method) : 'GET');
            try {
                var hit = __nirvanaSwInterceptFetch(url, method);
                if (hit !== null) {
                    var hmap = Object.create(null);
                    var hlist = hit.__headers || [];
                    for (var i = 0; i < hlist.length; i++) hmap[hlist[i][0].toLowerCase()] = hlist[i][1];
                    var bodyStr = hit.__body || '';
                    return Promise.resolve({
                        url: hit.url,
                        status: hit.status,
                        statusText: hit.statusText,
                        ok: hit.ok,
                        headers: {
                            get: function(k) { var v = hmap[String(k).toLowerCase()]; return v === undefined ? null : v; },
                            has: function(k) { return String(k).toLowerCase() in hmap; }
                        },
                        text: function() { return Promise.resolve(bodyStr); },
                        json: function() { return Promise.resolve(JSON.parse(bodyStr)); }
                    });
                }
            } catch (e) {
                return Promise.reject(e);
            }
            return _origFetch.apply(this, arguments);
        };
    }
})(globalThis);
"#;
