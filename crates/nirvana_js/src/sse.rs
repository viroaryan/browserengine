//! Real `EventSource` (HTML §9.2) for page scripts, over `nirvana_net::sse`.
//!
//! Same shape as `ws.rs`: `__nirvanaSseOpen` starts a reader thread, the thread queues
//! open / message / error / closed events, and the runtime's network pump hands them to
//! `__nirvanaSseEvents(json)` on the script thread.
//!
//! Policy: the URL goes through the same request filter as `fetch` (CSP `connect-src`,
//! mixed content, ad blocker). Cookies go only to the page's own origin, or to another
//! origin when the page asked `withCredentials`; a cross-origin stream must pass CORS
//! (`Access-Control-Allow-Origin`, and `-Allow-Credentials` with credentials) or it
//! fails for good. A dropped connection reconnects after the server's `retry:` time
//! (3 s by default) with `Last-Event-ID`; a non-200 or non-`text/event-stream` answer
//! closes the source, as browsers do.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nirvana_net::cookie::CookieJar;
use nirvana_net::security::Origin;
use nirvana_net::sse::{self, SseOpenError, SseRead};
use nirvana_net::web_security::SseParser;
use nirvana_url::Url;
use priti12::{Value, Vm};

use crate::host::{arg, arg_num, arg_str, eval_cached_prelude, global_get, global_set, host_fn, js_str};
use crate::net::RequestFilter;

/// Event sources one page may open.
pub const MAX_SSE_PER_PAGE: usize = 16;
/// Reconnect waits are clamped to this (a hostile `retry:` can't park a thread for days
/// or spin it with 0).
const MIN_RETRY_MS: u64 = 250;
const MAX_RETRY_MS: u64 = 60_000;

#[derive(Debug)]
enum SseJsEvent {
    Open { id: u32, url: String },
    Message { id: u32, kind: String, data: String, last_id: String },
    /// The connection dropped; the source reconnects (readyState CONNECTING).
    Error { id: u32 },
    /// The source failed for good (readyState CLOSED).
    Closed { id: u32 },
}

/// Shared state between the JS-facing natives and the reader threads. Cheap to clone.
#[derive(Clone)]
pub struct SseBridge {
    next_id: Rc<Cell<u32>>,
    live: Rc<RefCell<HashMap<u32, Arc<AtomicBool>>>>,
    events: Arc<Mutex<Vec<SseJsEvent>>>,
    opened: Rc<Cell<usize>>,
    pub(crate) filter: Rc<RefCell<Option<RequestFilter>>>,
    pub(crate) current_url: Rc<RefCell<String>>,
    pub(crate) cookie_jar: Rc<RefCell<Rc<RefCell<CookieJar>>>>,
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl SseBridge {
    pub fn new(
        filter: Rc<RefCell<Option<RequestFilter>>>,
        current_url: Rc<RefCell<String>>,
        cookie_jar: Rc<RefCell<Rc<RefCell<CookieJar>>>>,
    ) -> Self {
        Self {
            next_id: Rc::new(Cell::new(1)),
            live: Rc::new(RefCell::new(HashMap::new())),
            events: Arc::new(Mutex::new(Vec::new())),
            opened: Rc::new(Cell::new(0)),
            filter,
            current_url,
            cookie_jar,
        }
    }

    /// Validates and starts one source on a background thread. Returns its id and the
    /// absolute URL. Called on the JS thread.
    fn open(&self, raw_url: &str, with_credentials: bool) -> Result<(u32, String), String> {
        let page_url = self.current_url.borrow().clone();
        let url = Url::parse(&page_url)
            .ok()
            .and_then(|b| b.join(raw_url).ok())
            .or_else(|| Url::parse(raw_url).ok())
            .ok_or_else(|| format!("the URL '{raw_url}' is invalid"))?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(format!("the URL '{raw_url}' is not http(s)"));
        }
        if self.opened.get() >= MAX_SSE_PER_PAGE {
            return Err("EventSource limit reached".into());
        }
        match self.filter.borrow().as_ref() {
            Some(filter) if !filter(&url, &page_url) => return Err("blocked by browser policy".into()),
            Some(_) => {}
            None => {
                if let Ok(page) = Url::parse(&page_url)
                    && nirvana_net::security::is_mixed_content(&Origin::from_url(&page), &url)
                {
                    return Err("blocked by browser policy".into());
                }
            }
        }

        let page_origin = Url::parse(&page_url).ok().map(|u| Origin::from_url(&u));
        let same_origin = page_origin.as_ref().is_some_and(|o| o.is_same_origin(&Origin::from_url(&url)));
        let origin_str = page_origin.as_ref().filter(|o| !o.is_opaque()).map(Origin::as_string);
        let send_cookies = same_origin || with_credentials;
        let mut headers: Vec<(String, String)> = Vec::new();
        if let Some(o) = &origin_str {
            headers.push(("Origin".into(), o.clone()));
            headers.push(("Referer".into(), page_url.clone()));
        }
        if send_cookies {
            let jar = self.cookie_jar.borrow().clone();
            if let Some(c) = jar.borrow().get_cookie_header_value(&url, true) {
                headers.push(("Cookie".into(), c));
            }
        }

        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.opened.set(self.opened.get() + 1);
        let alive = Arc::new(AtomicBool::new(true));
        self.live.borrow_mut().insert(id, alive.clone());
        let events = self.events.clone();
        let abs = url.as_str();
        let cors = (!same_origin).then(|| (origin_str.unwrap_or_else(|| "null".into()), with_credentials));
        let spawned = std::thread::Builder::new()
            .name("nirvana-sse".into())
            .spawn(move || run_source(id, url, headers, cors, alive, events));
        if spawned.is_err() {
            lock(&self.events).push(SseJsEvent::Closed { id });
        }
        Ok((id, abs))
    }

    fn close(&self, id: u32) {
        if let Some(alive) = self.live.borrow_mut().remove(&id) {
            alive.store(false, Ordering::Relaxed);
        }
    }

    /// Delivers queued events to `__nirvanaSseEvents(json)`. Returns how many were delivered.
    pub fn pump(&self, vm: &mut Vm) -> usize {
        let drained: Vec<SseJsEvent> = std::mem::take(&mut *lock(&self.events));
        if drained.is_empty() {
            return 0;
        }
        let mut json = String::from("[");
        for (i, ev) in drained.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            match ev {
                SseJsEvent::Open { id, url } => json.push_str(&format!("{{\"id\":{id},\"type\":\"open\",\"url\":{}}}", quote(url))),
                SseJsEvent::Message { id, kind, data, last_id } => json.push_str(&format!(
                    "{{\"id\":{id},\"type\":\"message\",\"kind\":{},\"data\":{},\"lastId\":{}}}",
                    quote(kind),
                    quote(data),
                    quote(last_id)
                )),
                SseJsEvent::Error { id } => json.push_str(&format!("{{\"id\":{id},\"type\":\"error\"}}")),
                SseJsEvent::Closed { id } => {
                    self.live.borrow_mut().remove(id);
                    json.push_str(&format!("{{\"id\":{id},\"type\":\"closed\"}}"));
                }
            }
        }
        json.push(']');
        let f = global_get(vm, "__nirvanaSseEvents");
        if vm.is_callable(&f) {
            let _ = vm.call_toplevel(&f, Value::Undefined, &[js_str(&json)]);
            let _ = vm.run_jobs();
        }
        drained.len()
    }
}

impl Drop for SseBridge {
    fn drop(&mut self) {
        // The last handle gone (page unloaded): stop every reader thread.
        if Rc::strong_count(&self.live) == 1 {
            for alive in self.live.borrow().values() {
                alive.store(false, Ordering::Relaxed);
            }
        }
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Cross-origin streams must be allowed by CORS: `(page origin, with credentials)`.
fn cors_allows(headers: &[(String, String)], origin: &str, credentials: bool) -> bool {
    let get = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.trim());
    match get("access-control-allow-origin") {
        Some("*") => !credentials,
        Some(o) if o == origin => !credentials || get("access-control-allow-credentials") == Some("true"),
        _ => false,
    }
}

/// The reader thread: connect, stream events, reconnect after drops until closed or failed.
fn run_source(
    id: u32,
    url: Url,
    headers: Vec<(String, String)>,
    cors: Option<(String, bool)>,
    alive: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<SseJsEvent>>>,
) {
    let push = |e: SseJsEvent| lock(&events).push(e);
    let mut parser = SseParser::new();
    let mut announced_url = None::<String>;
    while alive.load(Ordering::Relaxed) {
        let mut req = headers.clone();
        if !parser.last_event_id().is_empty() {
            req.push(("Last-Event-ID".into(), parser.last_event_id().to_string()));
        }
        match sse::open(&url, &req, Duration::from_secs(15)) {
            Ok(mut stream) => {
                if let Some((origin, creds)) = &cors
                    && !cors_allows(&stream.headers, origin, *creds)
                {
                    push(SseJsEvent::Closed { id });
                    return;
                }
                if !alive.load(Ordering::Relaxed) {
                    return;
                }
                parser.reset_stream();
                let landed = stream.final_url.as_str();
                push(SseJsEvent::Open { id, url: announced_url.get_or_insert(landed).clone() });
                loop {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    match stream.read(&mut parser, Duration::from_millis(250)) {
                        SseRead::Events(evs) => {
                            for e in evs {
                                push(SseJsEvent::Message { id, kind: e.event_type, data: e.data, last_id: e.last_event_id });
                            }
                        }
                        SseRead::Ended(_) => break,
                    }
                }
            }
            Err(SseOpenError::Fatal(_)) => {
                push(SseJsEvent::Closed { id });
                return;
            }
            Err(SseOpenError::Network(_)) => {}
        }
        if !alive.load(Ordering::Relaxed) {
            return;
        }
        push(SseJsEvent::Error { id });
        // Wait out the reconnection time in small steps so close() is quick.
        let wait = parser.reconnection_time_ms().clamp(MIN_RETRY_MS, MAX_RETRY_MS);
        let mut waited = 0;
        while waited < wait && alive.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            waited += 50;
        }
    }
}

pub fn install_sse(vm: &mut Vm, bridge: SseBridge) {
    // __nirvanaSseOpen(url, withCredentials) -> [id, absoluteUrl]   (throws SyntaxError-ish TypeError on refusal)
    let b = bridge.clone();
    let open_fn = host_fn(vm, "__nirvanaSseOpen", 2, move |vm, _this, args, _| {
        let raw = arg_str(vm, args, 0)?;
        let creds = arg(args, 1).truthy();
        match b.open(&raw, creds) {
            Ok((id, url)) => {
                let arr = crate::host::array(vm, vec![Value::Number(id as f64), js_str(&url)]);
                Ok(arr)
            }
            Err(e) => Err(vm.type_error(&format!("Failed to construct 'EventSource': {e}"))),
        }
    });
    global_set(vm, "__nirvanaSseOpen", Value::Object(open_fn));

    let b = bridge.clone();
    let close_fn = host_fn(vm, "__nirvanaSseClose", 1, move |vm, _this, args, _| {
        b.close(arg_num(vm, args, 0, 0.0) as u32);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSseClose", Value::Object(close_fn));

    if let Err(e) = eval_cached_prelude!(vm, SSE_PRELUDE, "nirvana:sse_prelude") {
        eprintln!("nirvana_js: EventSource prelude failed: {e}");
    }
}

const SSE_PRELUDE: &str = include_str!("sse_prelude.js");

#[cfg(test)]
mod tests {
    use super::cors_allows;

    #[test]
    fn cors_rules() {
        let h = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert!(cors_allows(&h(&[("Access-Control-Allow-Origin", "*")]), "https://a.example", false));
        assert!(!cors_allows(&h(&[("Access-Control-Allow-Origin", "*")]), "https://a.example", true));
        assert!(cors_allows(&h(&[("access-control-allow-origin", "https://a.example")]), "https://a.example", false));
        assert!(!cors_allows(&h(&[("access-control-allow-origin", "https://a.example")]), "https://a.example", true));
        assert!(cors_allows(
            &h(&[("access-control-allow-origin", "https://a.example"), ("Access-Control-Allow-Credentials", "true")]),
            "https://a.example",
            true
        ));
        assert!(!cors_allows(&h(&[("access-control-allow-origin", "https://b.example")]), "https://a.example", false));
        assert!(!cors_allows(&[], "https://a.example", false));
    }
}
