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

use boa_engine::{
    js_string, native_function::NativeFunction, object::builtins::JsArray, Context, JsArgs,
    JsError, JsNativeError, JsResult, JsValue, Source,
};
use boa_gc::{Finalize, Trace};
use nirvana_net::cookie::CookieJar;
use nirvana_net::security::Origin;
use nirvana_net::HttpHandler;
use nirvana_url::Url;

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
#[derive(Clone, Trace, Finalize)]
pub struct NetBridge {
    #[unsafe_ignore_trace]
    next_id: Rc<Cell<u32>>,
    #[unsafe_ignore_trace]
    started: Rc<Cell<usize>>,
    #[unsafe_ignore_trace]
    in_flight: Rc<Cell<usize>>,
    #[unsafe_ignore_trace]
    queued: Rc<RefCell<Vec<Pending>>>,
    #[unsafe_ignore_trace]
    done: Arc<Mutex<Vec<Finished>>>,
    #[unsafe_ignore_trace]
    pub(crate) cookie_jar: Rc<RefCell<Rc<RefCell<CookieJar>>>>,
    #[unsafe_ignore_trace]
    current_url: Rc<RefCell<String>>,
    #[unsafe_ignore_trace]
    pub(crate) filter: Rc<RefCell<Option<RequestFilter>>>,
    #[unsafe_ignore_trace]
    http: HttpHandler,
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
        Self {
            next_id: Rc::new(Cell::new(1)),
            started: Rc::new(Cell::new(0)),
            in_flight: Rc::new(Cell::new(0)),
            queued: Rc::new(RefCell::new(Vec::new())),
            done: Arc::new(Mutex::new(Vec::new())),
            cookie_jar: Rc::new(RefCell::new(cookie_jar)),
            current_url,
            filter: Rc::new(RefCell::new(None)),
            http: HttpHandler::default(),
        }
    }

    /// Number of requests that have not settled yet.
    pub fn pending(&self) -> usize {
        self.in_flight.get() + self.queued.borrow().len()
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
            .request("GET", url, &headers, None, 2 * 1024 * 1024)
            .map_err(|e| e.to_string())?;
        if resp.status < 200 || resp.status >= 300 {
            return Err(format!("HTTP {}", resp.status));
        }
        Ok(resp.decoded_text())
    }

    fn spawn(&self, p: Pending) {
        self.in_flight.set(self.in_flight.get() + 1);
        let done = self.done.clone();
        let http = self.http.clone();
        let spawned = std::thread::Builder::new()
            .name("nirvana-fetch".into())
            .spawn(move || {
                let result = http
                    .request(&p.method, &p.url, &p.headers, p.body, MAX_BODY_BYTES)
                    .map_err(|e| e.to_string());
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
    pub fn pump(&self, context: &mut Context) -> usize {
        let finished: Vec<Finished> = match self.done.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return 0,
        };
        if finished.is_empty() {
            self.start_queued();
            return 0;
        }
        let count = finished.len();
        let global = context.global_object();
        let done_fn = global
            .get(js_string!("__nirvanaHttpDone"), context)
            .ok()
            .and_then(|v| v.as_callable());
        for f in finished {
            self.in_flight.set(self.in_flight.get().saturating_sub(1));
            let (resp_val, err_val): (JsValue, JsValue) = match f.result {
                Ok(resp) => {
                    if f.store_cookies {
                        let origin_url = resp
                            .final_url
                            .as_deref()
                            .and_then(|u| Url::parse(u).ok());
                        if let Some(origin_url) = origin_url {
                            let jar_rc = self.cookie_jar.borrow().clone();
                            let mut jar = jar_rc.borrow_mut();
                            let host = origin_url.host().unwrap_or("").to_string();
                            for (k, v) in &resp.raw_headers {
                                if k == "set-cookie"
                                    && let Some(c) = nirvana_net::parse_set_cookie(v, &host, "/")
                                {
                                    jar.store_with_context(c, &origin_url, true);
                                }
                            }
                        }
                    }
                    match response_to_js(&resp, context) {
                        Ok(v) => (v, JsValue::null()),
                        Err(e) => (JsValue::null(), js_string!(e.to_string()).into()),
                    }
                }
                Err(e) => (JsValue::null(), js_string!(e).into()),
            };
            if let Some(cb) = &done_fn {
                let _ = cb.call(&JsValue::undefined(), &[f.id.into(), resp_val, err_val], context);
                let _ = context.run_jobs();
            }
        }
        self.start_queued();
        count
    }
}

fn response_to_js(resp: &nirvana_net::Response, context: &mut Context) -> JsResult<JsValue> {
    let headers = JsArray::new(context)?;
    for (k, v) in &resp.raw_headers {
        if k == "set-cookie" || k == "set-cookie2" {
            continue; // forbidden response header names
        }
        let pair = JsArray::from_iter(
            [js_string!(k.as_str()).into(), js_string!(v.as_str()).into()],
            context,
        );
        headers.push(pair, context)?;
    }
    let obj = boa_engine::object::ObjectInitializer::new(context)
        .property(js_string!("status"), resp.status, boa_engine::property::Attribute::all())
        .property(
            js_string!("url"),
            js_string!(resp.final_url.clone().unwrap_or_default()),
            boa_engine::property::Attribute::all(),
        )
        .property(js_string!("headers"), headers, boa_engine::property::Attribute::all())
        .property(
            js_string!("body"),
            js_string!(String::from_utf8_lossy(&resp.body).into_owned()),
            boa_engine::property::Attribute::all(),
        )
        .build();
    Ok(obj.into())
}

fn type_error(msg: &str) -> JsError {
    JsNativeError::typ().with_message(msg.to_string()).into()
}

/// Installs `__nirvanaHttpStart` and the JS `fetch` / `XMLHttpRequest` built on it.
pub fn install_net(context: &mut Context, bridge: NetBridge) {
    // __nirvanaHttpStart(method, url, headers[[k,v]], body|null, credentials) -> id
    let start_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, bridge, ctx| {
            let method = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let raw_url = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let page_url = bridge.current_url.borrow().clone();
            let url = Url::parse(&page_url)
                .ok()
                .and_then(|base| base.join(&raw_url).ok())
                .or_else(|| Url::parse(&raw_url).ok())
                .ok_or_else(|| type_error("Failed to fetch: invalid URL"))?;
            if url.scheme() != "http" && url.scheme() != "https" {
                return Err(type_error("Failed to fetch: unsupported URL scheme"));
            }
            if !matches!(
                method.to_ascii_uppercase().as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
            ) {
                return Err(type_error("Failed to fetch: unsupported method"));
            }
            if bridge.started.get() >= MAX_REQUESTS_PER_PAGE {
                return Err(type_error("Failed to fetch: request limit reached"));
            }
            if let Some(filter) = bridge.filter.borrow().as_ref()
                && !filter(&url, &page_url)
            {
                return Err(type_error("Failed to fetch: blocked by the browser"));
            }

            let mut headers: Vec<(String, String)> = Vec::new();
            if let Some(arr) = args.get_or_undefined(2).as_object() {
                let len = arr
                    .get(js_string!("length"), ctx)?
                    .to_number(ctx)
                    .unwrap_or(0.0) as u32;
                for i in 0..len.min(64) {
                    let Some(pair) = arr.get(i, ctx)?.as_object() else { continue };
                    let k = pair.get(0, ctx)?.to_string(ctx)?.to_std_string_escaped();
                    let v = pair.get(1, ctx)?.to_string(ctx)?.to_std_string_escaped();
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
            let body_val = args.get_or_undefined(3);
            let body = if body_val.is_null_or_undefined() {
                None
            } else {
                Some(body_val.to_string(ctx)?.to_std_string_escaped().into_bytes())
            };
            let credentials = args.get_or_undefined(4).to_string(ctx)?.to_std_string_escaped();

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
                if !same_origin || method.to_ascii_uppercase() != "GET" {
                    headers.push(("Origin".into(), po.as_string()));
                }
            }

            let id = bridge.next_id.get();
            bridge.next_id.set(id + 1);
            bridge.started.set(bridge.started.get() + 1);
            let pending = Pending { id, method, url, headers, body, store_cookies: send_cookies };
            if bridge.in_flight.get() >= MAX_IN_FLIGHT {
                bridge.queued.borrow_mut().push(pending);
            } else {
                bridge.spawn(pending);
            }
            Ok(JsValue::from(id))
        },
        bridge,
    );
    let realm = context.realm().clone();
    let global = context.global_object();
    let _ = global.set(
        js_string!("__nirvanaHttpStart"),
        start_fn.to_js_function(&realm),
        false,
        context,
    );
    let _ = context.eval(Source::from_bytes(NET_PRELUDE.as_bytes()));
}

const NET_PRELUDE: &str = include_str!("net_prelude.js");
