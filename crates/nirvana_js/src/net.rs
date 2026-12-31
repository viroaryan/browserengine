//! Real network access for page scripts: `fetch()` and `XMLHttpRequest`.
//!
//! Requests run on worker threads so a slow server never stalls the page. Finished
//! responses wait in a queue until the host pumps the runtime (`JsRuntime::pump_network`,
//! also called on every timer step), which settles the matching JS promise or XHR on
//! the script thread.
//!
//! Safety rules:
//! - only `http:` and `https:` URLs;
//! - cookies are attached and stored only for same-origin requests (or `credentials:
//!   "include"` to the same site), so a cross-origin read never carries the user's session;
//! - the host's request filter (ad blocker, sandbox gate) can veto any URL;
//! - at most [`MAX_REQUESTS_PER_PAGE`] requests per page and [`MAX_BODY_BYTES`] per body.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use priti12::{Value, Vm};
use nirvana_net::cache::{Lookup, ResourceCache, is_public_cacheable};
use nirvana_net::cookie::CookieJar;
use nirvana_net::security::Origin;
use nirvana_net::HttpHandler;
use nirvana_url::Url;

use crate::host::{arg, arg_str, array, eval_cached_prelude, get, global_get, global_set, host_fn, js_str, plain_object, to_str};
use crate::ws::WsBridge;

pub const MAX_REQUESTS_PER_PAGE: usize = 400;
pub const MAX_IN_FLIGHT: usize = 12;
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Decides whether a script request may go out: `(request_url, page_url) -> allowed`.
pub type RequestFilter = Rc<dyn Fn(&Url, &str) -> bool>;

struct Finished {
    id: u32,
    store_cookies: bool,
    result: Result<nirvana_net::Response, String>,
}

/// Shared state between the JS-facing native functions and the runtime's pump.
#[derive(Clone)]
pub struct NetBridge {
    next_id: Rc<Cell<u32>>,
    started: Rc<Cell<usize>>,
    in_flight: Rc<Cell<usize>>,
    queued: Rc<RefCell<Vec<Pending>>>,
    done: Arc<Mutex<Vec<Finished>>>,
    pub(crate) cookie_jar: Rc<RefCell<Rc<RefCell<CookieJar>>>>,
    current_url: Rc<RefCell<String>>,
    pub(crate) filter: Rc<RefCell<Option<RequestFilter>>>,
    http: HttpHandler,
    pub(crate) cache: Rc<RefCell<Option<Arc<ResourceCache>>>>,
    /// WebSocket sockets share the filter, page URL and pump with HTTP requests.
    pub(crate) ws: WsBridge,
    /// `EventSource` streams, pumped with the rest.
    pub(crate) sse: crate::sse::SseBridge,
}

struct Pending {
    id: u32,
    method: String,
    url: Url,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    store_cookies: bool,
}

impl NetBridge {
    pub fn new(cookie_jar: Rc<RefCell<CookieJar>>, current_url: Rc<RefCell<String>>) -> Self {
        let cookie_jar = Rc::new(RefCell::new(cookie_jar));
        let filter: Rc<RefCell<Option<RequestFilter>>> = Rc::new(RefCell::new(None));
        Self {
            next_id: Rc::new(Cell::new(1)),
            started: Rc::new(Cell::new(0)),
            in_flight: Rc::new(Cell::new(0)),
            queued: Rc::new(RefCell::new(Vec::new())),
            done: Arc::new(Mutex::new(Vec::new())),
            sse: crate::sse::SseBridge::new(filter.clone(), current_url.clone(), cookie_jar.clone()),
            cookie_jar,
            current_url: current_url.clone(),
            filter,
            http: HttpHandler::default(),
            cache: Rc::new(RefCell::new(None)),
            ws: WsBridge::new(Rc::new(RefCell::new(None)), current_url.clone()),
        }
    }

    /// Number of requests that have not settled yet.
    pub fn pending(&self) -> usize {
        self.in_flight.get() + self.queued.borrow().len() + self.ws.pending()
    }

    /// Synchronously fetches an ES module script (`import ...`), applying the same CSP/adblock
    /// filter and same-origin cookie policy as `fetch()`.
    pub(crate) fn fetch_module_sync(&self, url: &Url) -> Result<String, String> {
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err("unsupported module URL scheme".to_string());
        }
        let page_url = self.current_url.borrow().clone();
        if let Some(filter) = self.filter.borrow().as_ref()
            && !filter(url, &page_url)
        {
            return Err("blocked by browser policy".to_string());
        }
        let mut headers = vec![("Accept".to_string(), "*/*".to_string())];
        let same_origin = Url::parse(&page_url)
            .ok()
            .is_some_and(|p| Origin::from_url(&p) == Origin::from_url(url));
        if same_origin {
            let cookie = self
                .cookie_jar
                .borrow()
                .borrow()
                .get_cookie_header_value(url, true);
            if let Some(c) = cookie
                && !c.is_empty()
            {
                headers.push(("Cookie".to_string(), c));
            }
        }
        let resp = self
            .http
            .request("GET", url, &headers, None, 8 * 1024 * 1024)
            .map_err(|e| e.to_string())?;
        if resp.status < 200 || resp.status >= 300 {
            return Err(format!("HTTP {}", resp.status));
        }
        Ok(resp.decoded_text())
    }

    fn spawn(&self, p: Pending) {
        self.in_flight.set(self.in_flight.get() + 1);
        let cache = self.cache.borrow().clone();
        let has_auth = p
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let has_cookie = p.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"));
        let cache_get = p.method == "GET" && !has_auth;
        // A fresh stored copy answers at once. A stale one with a validator is revalidated
        // (`If-None-Match` / `If-Modified-Since`), so an unchanged file costs a 304 instead of
        // a second download. When the page sets its own validators, its 304 goes to it.
        let mut validators: Vec<(String, String)> = Vec::new();
        if cache_get && let Some(ref c) = cache {
            let caller_validates = p.headers.iter().any(|(k, _)| {
                k.eq_ignore_ascii_case("if-none-match") || k.eq_ignore_ascii_case("if-modified-since")
            });
            match c.lookup(&p.url.as_str()) {
                Lookup::Fresh(resp) if !has_cookie || is_public_cacheable(&resp) => {
                    if let Ok(mut q) = self.done.lock() {
                        q.push(Finished { id: p.id, store_cookies: false, result: Ok(resp) });
                    }
                    return;
                }
                Lookup::Stale { if_none_match, if_modified_since } if !caller_validates => {
                    if let Some(etag) = if_none_match {
                        validators.push(("If-None-Match".to_string(), etag));
                    }
                    if let Some(lm) = if_modified_since {
                        validators.push(("If-Modified-Since".to_string(), lm));
                    }
                }
                _ => {}
            }
        }
        let done = self.done.clone();
        let http = self.http.clone();
        let spawned = std::thread::Builder::new()
            .name("nirvana-fetch".into())
            .spawn(move || {
                let url_key = p.url.as_str();
                let mut result = if validators.is_empty() {
                    http.request(&p.method, &p.url, &p.headers, p.body.clone(), MAX_BODY_BYTES)
                } else {
                    let mut with = p.headers.clone();
                    with.extend(validators.iter().cloned());
                    http.request(&p.method, &p.url, &with, p.body.clone(), MAX_BODY_BYTES)
                }
                .map_err(|e| e.to_string());
                let mut from_cache = false;
                if !validators.is_empty()
                    && let Ok(ref resp) = result
                    && resp.status == 304
                {
                    match cache.as_ref().and_then(|c| c.revalidated(&url_key, resp)) {
                        Some(stored) => {
                            result = Ok(stored);
                            from_cache = true;
                        }
                        // The stored copy was evicted meanwhile: ask again, plainly.
                        None => {
                            result = http
                                .request(&p.method, &p.url, &p.headers, p.body.clone(), MAX_BODY_BYTES)
                                .map_err(|e| e.to_string());
                        }
                    }
                }
                if cache_get
                    && !from_cache
                    && let Ok(ref resp) = result
                    && let Some(ref c) = cache
                    && resp.status >= 200
                    && resp.status < 300
                    && (!has_cookie || is_public_cacheable(resp))
                {
                    c.insert(url_key, resp.clone());
                }
                if let Ok(mut q) = done.lock() {
                    q.push(Finished { id: p.id, store_cookies: p.store_cookies, result });
                }
            });
        if spawned.is_err() {
            self.in_flight.set(self.in_flight.get().saturating_sub(1));
        }
    }

    fn start_queued(&self) {
        loop {
            if self.in_flight.get() >= MAX_IN_FLIGHT {
                return;
            }
            let next = {
                let mut q = self.queued.borrow_mut();
                if q.is_empty() {
                    return;
                }
                q.remove(0)
            };
            self.spawn(next);
        }
    }

    /// Settles finished requests in JS. Returns how many were delivered.
    pub fn pump(&self, vm: &mut Vm) -> usize {
        // WebSocket events ride the same pump: sockets the page opened deliver their
        // open/message/close/error callbacks here, on the script thread.
        let ws_count = self.ws.pump(vm) + self.sse.pump(vm);
        let finished: Vec<Finished> = match self.done.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return 0,
        };
        if finished.is_empty() {
            self.start_queued();
            return ws_count;
        }
        let count = finished.len();
        let done_fn = global_get(vm, "__nirvanaHttpDone");
        for f in finished {
            self.in_flight.set(self.in_flight.get().saturating_sub(1));
            let (resp_val, err_val) = match f.result {
                Ok(resp) => {
                    if f.store_cookies {
                        self.store_response_cookies(&resp);
                    }
                    (response_to_js(vm, &resp), Value::Null)
                }
                Err(e) => (Value::Null, js_str(&e)),
            };
            if vm.is_callable(&done_fn) {
                let _ = vm.call_toplevel(&done_fn, Value::Undefined, &[Value::Number(f.id as f64), resp_val, err_val]);
                let _ = vm.run_jobs();
            }
        }
        self.start_queued();
        count + ws_count
    }

    fn store_response_cookies(&self, resp: &nirvana_net::Response) {
        let Some(origin_url) = resp.final_url.as_deref().and_then(|u| Url::parse(u).ok()) else {
            return;
        };
        let jar_rc = self.cookie_jar.borrow().clone();
        let mut jar = jar_rc.borrow_mut();
        let host = origin_url.host().unwrap_or("").to_string();
        for (k, v) in &resp.raw_headers {
            if k == "set-cookie"
                && let Some(c) = nirvana_net::parse_set_cookie(
                    v,
                    &host,
                    nirvana_net::cookie::default_cookie_path(origin_url.path()),
                )
            {
                jar.store_with_context(c, &origin_url, true);
            }
        }
    }
}

fn response_to_js(vm: &mut Vm, resp: &nirvana_net::Response) -> Value {
    let mut headers = Vec::new();
    for (k, v) in &resp.raw_headers {
        if k == "set-cookie" || k == "set-cookie2" {
            continue; // forbidden response header names
        }
        headers.push(array(vm, vec![js_str(k), js_str(v)]));
    }
    let headers = array(vm, headers);
    // Binary bodies (video segments, images, wasm, protobuf) also travel as an ArrayBuffer
    // so arrayBuffer()/blob()/responseType='arraybuffer' see the exact bytes.
    let ctype = resp
        .raw_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    let texty = ctype.starts_with("text/") || ctype.contains("json") || ctype.contains("javascript") || ctype.contains("xml");
    let binary = !texty && (std::str::from_utf8(&resp.body).is_err() || !ctype.is_empty());
    let bin = if binary { priti12::typed_array::new_array_buffer(vm, resp.body.clone()) } else { Value::Null };
    plain_object(
        vm,
        &[
            ("status", Value::Number(resp.status as f64)),
            ("url", js_str(resp.final_url.as_deref().unwrap_or(""))),
            ("headers", headers),
            ("body", js_str(&String::from_utf8_lossy(&resp.body))),
            ("bin", bin),
        ],
    )
}


/// Installs `__nirvanaHttpStart` and the JS `fetch` / `XMLHttpRequest` built on it.
pub fn install_net(vm: &mut Vm, bridge: NetBridge) {
    let filter = bridge.filter.clone();
    let url = bridge.current_url.clone();
    let mut ws = bridge.ws.clone();
    ws.filter = filter;
    ws.current_url = url;
    crate::ws::install_ws(vm, ws);
    crate::sse::install_sse(vm, bridge.sse.clone());
    // __nirvanaHttpStart(method, url, headers[[k,v]], body|null, credentials) -> id
    let async_bridge = bridge.clone();
    let start_fn = host_fn(vm, "__nirvanaHttpStart", 5, move |vm, _this, args, _| {
        let bridge = &async_bridge;
        let pending = build_request(vm, bridge, args)?;
        let id = pending.id;
        if bridge.in_flight.get() >= MAX_IN_FLIGHT {
            bridge.queued.borrow_mut().push(pending);
        } else {
            bridge.spawn(pending);
        }
        Ok(Value::Number(id as f64))
    });
    global_set(vm, "__nirvanaHttpStart", Value::Object(start_fn));
    // __nirvanaHttpSync(...same arguments) -> response, for `XMLHttpRequest` opened with
    // `async = false`: the request runs on this thread and the script waits for it, as
    // the XHR standard says. Throws on a network error.
    let sync_bridge = bridge.clone();
    let sync_fn = host_fn(vm, "__nirvanaHttpSync", 5, move |vm, _this, args, _| {
        let bridge = &sync_bridge;
        let p = build_request(vm, bridge, args)?;
        match bridge.http.request(&p.method, &p.url, &p.headers, p.body, MAX_BODY_BYTES) {
            Ok(resp) => {
                if p.store_cookies {
                    bridge.store_response_cookies(&resp);
                }
                Ok(response_to_js(vm, &resp))
            }
            Err(e) => Err(vm.type_error(&format!("NetworkError: {e}"))),
        }
    });
    global_set(vm, "__nirvanaHttpSync", Value::Object(sync_fn));
    if let Err(e) = eval_cached_prelude!(vm, NET_PRELUDE, "nirvana:net_prelude") {
        eprintln!("nirvana_js: network prelude failed: {e}");
    }
}

/// Checks a script request (`method, url, headers[[k,v]], body|null, credentials`)
/// against the browser's rules and adds the cookies, `Referer` and `Origin` it carries.
fn build_request(vm: &mut Vm, bridge: &NetBridge, args: &[Value]) -> Result<Pending, Value> {
    {
        let method = arg_str(vm, args, 0)?;
        let raw_url = arg_str(vm, args, 1)?;
        let page_url = bridge.current_url.borrow().clone();
        let Some(url) = Url::parse(&page_url)
            .ok()
            .and_then(|base| base.join(&raw_url).ok())
            .or_else(|| Url::parse(&raw_url).ok())
        else {
            return Err(vm.type_error("Failed to fetch: invalid URL"));
        };
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(vm.type_error("Failed to fetch: unsupported URL scheme"));
        }
        if !matches!(
            method.to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) {
            return Err(vm.type_error("Failed to fetch: unsupported method"));
        }
        if bridge.started.get() >= MAX_REQUESTS_PER_PAGE {
            return Err(vm.type_error("Failed to fetch: request limit reached"));
        }
        if let Some(filter) = bridge.filter.borrow().as_ref()
            && !filter(&url, &page_url)
        {
            return Err(vm.type_error("Failed to fetch: blocked by the browser"));
        }

        let mut headers: Vec<(String, String)> = Vec::new();
        let list = arg(args, 2);
        if list.as_object().is_some() {
            let len_val = get(vm, &list, "length");
            let len = vm.to_number(&len_val).unwrap_or(0.0);
            let len = if len.is_finite() && len > 0.0 { (len as u32).min(64) } else { 0 };
            for i in 0..len {
                let pair = get(vm, &list, &i.to_string());
                if pair.as_object().is_none() {
                    continue;
                }
                let k_val = get(vm, &pair, "0");
                let k = to_str(vm, &k_val)?;
                let v_val = get(vm, &pair, "1");
                let v = to_str(vm, &v_val)?;
                let lk = k.to_ascii_lowercase();
                // Forbidden request headers stay under the browser's control.
                if matches!(
                    lk.as_str(),
                    "cookie" | "host" | "content-length" | "connection" | "referer" | "origin"
                        | "accept-encoding" | "transfer-encoding" | "keep-alive"
                ) || lk.starts_with("sec-")
                    || lk.starts_with("proxy-")
                {
                    continue;
                }
                if k.chars().all(|c| c.is_ascii_graphic()) && !v.contains(['\r', '\n']) {
                    headers.push((k, v));
                }
            }
        }
        let body_val = arg(args, 3);
        // Binary bodies (typed arrays, multipart forms) arrive as bytes, text as a string.
        let body = if body_val.is_nullish() {
            None
        } else if let Some(bytes) = priti12::typed_array::bytes_of(vm, &body_val) {
            Some(bytes)
        } else {
            Some(to_str(vm, &body_val)?.into_bytes())
        };
        if body.as_ref().is_some_and(|b| b.len() > MAX_BODY_BYTES) {
            return Err(vm.type_error("Failed to fetch: request body too large"));
        }
        let credentials = arg_str(vm, args, 4)?;

        let page_origin = Url::parse(&page_url).ok().map(|u| Origin::from_url(&u));
        let req_origin = Origin::from_url(&url);
        let same_origin = page_origin.as_ref().is_some_and(|o| o.is_same_origin(&req_origin));
        let send_cookies = credentials != "omit" && same_origin;

        if send_cookies {
            let jar_rc = bridge.cookie_jar.borrow().clone();
            if let Some(c) = jar_rc.borrow().get_cookie_header_value(&url, true) {
                headers.push(("Cookie".into(), c));
            }
        }
        if let Some(po) = &page_origin
            && !po.is_opaque()
        {
            headers.push(("Referer".into(), page_url.clone()));
            if !same_origin || !method.eq_ignore_ascii_case("GET") {
                headers.push(("Origin".into(), po.as_string()));
            }
        }

        let id = bridge.next_id.get();
        bridge.next_id.set(id + 1);
        bridge.started.set(bridge.started.get() + 1);
        Ok(Pending { id, method, url, headers, body, store_cookies: send_cookies })
    }
}

const NET_PRELUDE: &str = include_str!("net_prelude.js");
