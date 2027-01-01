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
//! - at most [`MAX_REQUESTS_PER_MINUTE`] requests started in any minute (a guard against a
//!   runaway loop, never reached by a page in use) and [`MAX_BODY_BYTES`] per body.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use priti12::{Value, Vm};
use nirvana_net::cache::{Lookup, ResourceCache, is_public_cacheable};
use nirvana_net::cookie::CookieJar;
use nirvana_net::security::Origin;
use nirvana_net::web_security::{
    cors_needs_preflight, is_cors_safelisted_method, is_cors_safelisted_request_header, CorsEvaluator, CorsRequest,
    CorsResponseHeaders, CredentialsMode,
};
use std::time::Instant;
use nirvana_net::HttpHandler;
use nirvana_url::Url;

use crate::host::{arg, arg_str, array, eval_cached_prelude, get, global_get, global_set, host_fn, js_str, plain_object, to_str};
use crate::ws::WsBridge;

/// Requests a page may start in any 60 seconds. It used to be 400 for the page's whole
/// life, so a page used for a while (YouTube's endless feed, a chat, a dashboard that
/// polls) had every later `fetch` fail with "request limit reached". Browsers set no
/// total; this only stops a script that fires requests in a tight loop.
pub const MAX_REQUESTS_PER_MINUTE: usize = 1200;
pub const MAX_IN_FLIGHT: usize = 12;
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Decides whether a script request may go out: `(request_url, page_url) -> allowed`.
pub type RequestFilter = Rc<dyn Fn(&Url, &str) -> bool>;

struct Finished {
    id: u32,
    store_cookies: bool,
    cors: CorsCtx,
    result: Result<nirvana_net::Response, String>,
}

/// Fetch's request mode: how a request may read an answer from another origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Cors,
    NoCors,
    SameOrigin,
}

/// What the CORS checks need to know about a request (Fetch §4.8, §4.9).
#[derive(Clone, Debug)]
struct CorsCtx {
    page_origin: Option<Origin>,
    /// The `Origin` serialisation ("null" for an opaque page origin).
    origin: String,
    mode: Mode,
    /// `credentials: "include"` (or `withCredentials`).
    include: bool,
    method: String,
    /// The page's own request headers (not Cookie, Origin or Referer).
    author_headers: Vec<(String, String)>,
    request_url: Url,
}

impl CorsCtx {
    fn request(&self, url: &Url) -> CorsRequest {
        CorsRequest {
            origin: self.origin.clone(),
            url: url.as_str(),
            method: self.method.clone(),
            headers: self.author_headers.clone(),
            credentials: if self.include { CredentialsMode::Include } else { CredentialsMode::SameOrigin },
        }
    }

    fn cross_origin(&self, url: &Url) -> bool {
        !self.page_origin.as_ref().is_some_and(|o| o.is_same_origin(&Origin::from_url(url)))
    }
}

/// The answer as the page may see it: checked against CORS when it came from another
/// origin (only exposed headers kept), opaque for `no-cors`. Returns it with its
/// `Response.type`.
fn apply_cors(
    ctx: &CorsCtx,
    eval: &Mutex<CorsEvaluator>,
    request_url: &Url,
    mut resp: nirvana_net::Response,
) -> Result<(nirvana_net::Response, &'static str), String> {
    let landed = resp.final_url.as_deref().and_then(|u| Url::parse(u).ok()).unwrap_or_else(|| request_url.clone());
    if !ctx.cross_origin(&landed) {
        return Ok((resp, "basic"));
    }
    match ctx.mode {
        Mode::SameOrigin => Err("a same-origin request reached another origin".into()),
        Mode::NoCors => {
            let mut opaque = nirvana_net::Response::ok(Vec::new(), None);
            opaque.status = 0;
            opaque.headers.clear();
            opaque.raw_headers.clear();
            opaque.mime_type = None;
            opaque.final_url = None;
            Ok((opaque, "opaque"))
        }
        Mode::Cors => {
            let allowed = CorsResponseHeaders::from_headers(&resp.raw_headers);
            let ev = eval.lock().unwrap_or_else(|p| p.into_inner());
            match ev.validate_actual_response(&ctx.request(&landed), &allowed, &resp.raw_headers) {
                Ok(exposed) => {
                    resp.headers.retain(|k, _| exposed.iter().any(|(e, _)| e.eq_ignore_ascii_case(k)));
                    resp.raw_headers = exposed;
                    Ok((resp, "cors"))
                }
                Err(e) => Err(format!("blocked by CORS policy ({e:?})")),
            }
        }
    }
}

/// Sends the CORS preflight (`OPTIONS`) a non-simple cross-origin request needs, unless
/// the preflight cache already covers it. Runs on the request's worker thread.
fn preflight(http: &HttpHandler, eval: &Mutex<CorsEvaluator>, ctx: &CorsCtx, url: &Url) -> Result<(), String> {
    let req = ctx.request(url);
    let Some(pf) = eval.lock().unwrap_or_else(|p| p.into_inner()).prepare_preflight(&req, Instant::now()) else {
        return Ok(());
    };
    let mut headers = vec![
        ("Origin".to_string(), pf.origin.clone()),
        ("Access-Control-Request-Method".to_string(), pf.access_control_request_method.clone()),
    ];
    if !pf.access_control_request_headers.is_empty() {
        headers.push(("Access-Control-Request-Headers".to_string(), pf.access_control_request_headers.join(",")));
    }
    let resp = http.request("OPTIONS", url, &headers, None, 64 * 1024).map_err(|e| format!("CORS preflight failed: {e}"))?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("CORS preflight answered HTTP {}", resp.status));
    }
    let allowed = CorsResponseHeaders::from_headers(&resp.raw_headers);
    eval.lock()
        .unwrap_or_else(|p| p.into_inner())
        .validate_preflight(&req, &allowed, Instant::now())
        .map_err(|e| format!("blocked by CORS policy ({e:?})"))
}

/// Shared state between the JS-facing native functions and the runtime's pump.
#[derive(Clone)]
pub struct NetBridge {
    next_id: Rc<Cell<u32>>,
    /// When each request of the last minute started, oldest first.
    started: Rc<RefCell<std::collections::VecDeque<std::time::Instant>>>,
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
    /// CORS checks and the preflight cache, shared with the worker threads.
    cors: Arc<Mutex<CorsEvaluator>>,
}

struct Pending {
    id: u32,
    method: String,
    url: Url,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    store_cookies: bool,
    cors: CorsCtx,
}

impl NetBridge {
    /// Whether another request may start at `now`: fewer than [`MAX_REQUESTS_PER_MINUTE`]
    /// began in the minute before it.
    pub fn may_start_request(&self, now: std::time::Instant) -> bool {
        let mut recent = self.started.borrow_mut();
        while recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= std::time::Duration::from_secs(60)) {
            recent.pop_front();
        }
        recent.len() < MAX_REQUESTS_PER_MINUTE
    }

    /// Records a request started at `at` (for tests of the rate guard).
    pub fn note_request_started(&self, at: std::time::Instant) {
        self.started.borrow_mut().push_back(at);
    }

    pub fn new(cookie_jar: Rc<RefCell<CookieJar>>, current_url: Rc<RefCell<String>>) -> Self {
        let cookie_jar = Rc::new(RefCell::new(cookie_jar));
        let filter: Rc<RefCell<Option<RequestFilter>>> = Rc::new(RefCell::new(None));
        Self {
            next_id: Rc::new(Cell::new(1)),
            started: Rc::new(RefCell::new(std::collections::VecDeque::new())),
            in_flight: Rc::new(Cell::new(0)),
            queued: Rc::new(RefCell::new(Vec::new())),
            done: Arc::new(Mutex::new(Vec::new())),
            sse: crate::sse::SseBridge::new(filter.clone(), current_url.clone(), cookie_jar.clone()),
            cors: Arc::new(Mutex::new(CorsEvaluator::new())),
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
        let headers = self.module_request_headers(url)?;
        fetch_module_with(&self.http, url, &headers)
    }

    /// Starts fetching an ES module on a worker thread (the same checks and headers as
    /// [`Self::fetch_module_sync`]); the receiver yields its source or error.
    pub(crate) fn fetch_module_async(&self, url: &Url) -> std::sync::mpsc::Receiver<Result<String, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        match self.module_request_headers(url) {
            Err(e) => {
                let _ = tx.send(Err(e));
            }
            Ok(headers) => {
                let http = self.http.clone();
                let url = url.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(fetch_module_with(&http, &url, &headers));
                });
            }
        }
        rx
    }

    fn module_request_headers(&self, url: &Url) -> Result<Vec<(String, String)>, String> {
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
        Ok(headers)
    }

    fn spawn(&self, p: Pending) {
        self.in_flight.set(self.in_flight.get() + 1);
        let cache = self.cache.borrow().clone();
        let has_auth = p
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let has_cookie = p.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"));
        let needs_preflight = p.cors.mode == Mode::Cors && p.cors.cross_origin(&p.url) && cors_needs_preflight(&p.cors.request(&p.url));
        let cache_get = p.method == "GET" && !has_auth && !needs_preflight;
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
                        q.push(Finished { id: p.id, store_cookies: false, cors: p.cors, result: Ok(resp) });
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
        let cors_eval = self.cors.clone();
        let spawned = std::thread::Builder::new()
            .name("nirvana-fetch".into())
            .spawn(move || {
                let url_key = p.url.as_str();
                if needs_preflight && let Err(e) = preflight(&http, &cors_eval, &p.cors, &p.url) {
                    if let Ok(mut q) = done.lock() {
                        q.push(Finished { id: p.id, store_cookies: false, cors: p.cors, result: Err(e) });
                    }
                    return;
                }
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
                    q.push(Finished { id: p.id, store_cookies: p.store_cookies, cors: p.cors, result });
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
            let req_url = f.cors.request_url.clone();
            let (resp_val, err_val) = match f.result.and_then(|r| apply_cors(&f.cors, &self.cors, &req_url, r)) {
                Ok((resp, kind)) => {
                    if f.store_cookies && kind == "basic" {
                        self.store_response_cookies(&resp);
                    }
                    (response_to_js(vm, &resp, kind), Value::Null)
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

fn response_to_js(vm: &mut Vm, resp: &nirvana_net::Response, kind: &str) -> Value {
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
    let utf8 = std::str::from_utf8(&resp.body).is_ok();
    // Bytes that aren't UTF-8 also go as an ArrayBuffer, so a charset override
    // (`overrideMimeType`) can decode the exact bytes.
    let binary = (!texty && (!utf8 || !ctype.is_empty())) || !utf8;
    let bin = if binary { priti12::typed_array::new_array_buffer(vm, resp.body.clone()) } else { Value::Null };
    // The text in the response's declared charset (UTF-8 when none or unsupported), for
    // XHR's responseText; fetch's text() always reads UTF-8 (`body`).
    let enc = crate::webapi::text_codec::charset_of(&ctype)
        .and_then(crate::webapi::text_codec::Encoding::for_label)
        .unwrap_or(crate::webapi::text_codec::Encoding::Utf8);
    let charset_text = {
        let bytes = crate::webapi::text_codec::strip_bom(enc, &resp.body);
        crate::webapi::text_codec::decode(enc, bytes, false).text
    };
    plain_object(
        vm,
        &[
            ("status", Value::Number(resp.status as f64)),
            ("url", js_str(resp.final_url.as_deref().unwrap_or(""))),
            ("headers", headers),
            ("body", js_str(&String::from_utf8_lossy(&resp.body))),
            ("text", js_str(&charset_text)),
            ("bin", bin),
            ("type", js_str(kind)),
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
    let start_fn = host_fn(vm, "__nirvanaHttpStart", 6, move |vm, _this, args, _| {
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
    let sync_fn = host_fn(vm, "__nirvanaHttpSync", 6, move |vm, _this, args, _| {
        let bridge = &sync_bridge;
        let p = build_request(vm, bridge, args)?;
        let needs_preflight = p.cors.mode == Mode::Cors && p.cors.cross_origin(&p.url) && cors_needs_preflight(&p.cors.request(&p.url));
        if needs_preflight && let Err(e) = preflight(&bridge.http, &bridge.cors, &p.cors, &p.url) {
            return Err(vm.type_error(&format!("NetworkError: {e}")));
        }
        let result = bridge
            .http
            .request(&p.method, &p.url, &p.headers, p.body, MAX_BODY_BYTES)
            .map_err(|e| e.to_string())
            .and_then(|r| apply_cors(&p.cors, &bridge.cors, &p.url, r));
        match result {
            Ok((resp, kind)) => {
                if p.store_cookies && kind == "basic" {
                    bridge.store_response_cookies(&resp);
                }
                Ok(response_to_js(vm, &resp, kind))
            }
            Err(e) => Err(vm.type_error(&format!("NetworkError: {e}"))),
        }
    });
    global_set(vm, "__nirvanaHttpSync", Value::Object(sync_fn));
    // __nirvanaDataUrl(url) -> response | null: a `data:` URL read as fetch() and
    // XMLHttpRequest do (Fetch §4.2 "scheme fetch"): status 200, its MIME type (text/plain;
    // charset=US-ASCII when it names none), its bytes. Null when the URL is malformed,
    // which the caller reports as a network error.
    let data_fn = host_fn(vm, "__nirvanaDataUrl", 1, move |vm, _this, args, _| {
        let url = arg_str(vm, args, 0)?;
        let Some(payload) = url.get(..5).filter(|p| p.eq_ignore_ascii_case("data:")).map(|_| &url[5..]) else {
            return Ok(Value::Null);
        };
        if payload.len() > MAX_BODY_BYTES * 2 {
            return Ok(Value::Null);
        }
        match nirvana_net::handler::process_data_url(payload) {
            Ok((body, mime)) => {
                let mut resp = nirvana_net::Response::ok(body, Some(mime));
                resp.final_url = Some(url.clone());
                Ok(response_to_js(vm, &resp, "basic"))
            }
            Err(_) => Ok(Value::Null),
        }
    });
    global_set(vm, "__nirvanaDataUrl", Value::Object(data_fn));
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
        if !bridge.may_start_request(std::time::Instant::now()) {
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
        let mode = match arg_str(vm, args, 5).unwrap_or_default().as_str() {
            "no-cors" => Mode::NoCors,
            "same-origin" => Mode::SameOrigin,
            _ => Mode::Cors,
        };

        let page_origin = Url::parse(&page_url).ok().map(|u| Origin::from_url(&u));
        let req_origin = Origin::from_url(&url);
        let same_origin = page_origin.as_ref().is_some_and(|o| o.is_same_origin(&req_origin));
        let send_cookies = credentials != "omit" && same_origin;
        if !same_origin {
            match mode {
                Mode::SameOrigin => {
                    return Err(vm.type_error("Failed to fetch: mode is \"same-origin\" but the URL's origin is not the same"));
                }
                // A no-cors request is limited to what a plain form or image could send.
                Mode::NoCors => {
                    if !is_cors_safelisted_method(&method) {
                        return Err(vm.type_error(&format!("Failed to fetch: '{method}' is unsupported in no-cors mode")));
                    }
                    headers.retain(|(k, v)| is_cors_safelisted_request_header(k, v));
                }
                Mode::Cors => {}
            }
        }
        let cors = CorsCtx {
            origin: page_origin.as_ref().filter(|o| !o.is_opaque()).map_or_else(|| "null".to_string(), Origin::as_string),
            page_origin: page_origin.clone(),
            mode,
            include: credentials == "include",
            method: method.to_ascii_uppercase(),
            author_headers: headers.clone(),
            request_url: url.clone(),
        };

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
        bridge.started.borrow_mut().push_back(std::time::Instant::now());
        Ok(Pending { id, method, url, headers, body, store_cookies: send_cookies, cors })
    }
}

const NET_PRELUDE: &str = include_str!("net_prelude.js");

fn fetch_module_with(http: &HttpHandler, url: &Url, headers: &[(String, String)]) -> Result<String, String> {
    let resp = http.request("GET", url, headers, None, 8 * 1024 * 1024).map_err(|e| e.to_string())?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(format!("HTTP {}", resp.status));
    }
    Ok(resp.decoded_text())
}
