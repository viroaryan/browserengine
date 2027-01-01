//! Real `WebSocket` for page scripts, over `nirvana_net::ws` (RFC 6455).
//!
//! The flow mirrors `net.rs`: a host function called from JS hands work to a background
//! thread, finished work waits in an event queue, and the runtime's pump (`NetBridge::pump`,
//! called every script wave and on every timer step) delivers the events to the script
//! thread, so JS callbacks always run single-threaded on the page's event loop.
//!
//! Policy: the same request filter (sandbox CSP `connect-src`, mixed content, ad blocker)
//! that governs `fetch` vetoes a WebSocket URL — `ws:`/`wss:` are checked as their
//! `http:`/`https:` equivalents, which makes mixed-content rules (no `ws:` from an
//! `https:` page) fall out exactly right. A page has at most [`MAX_WS_PER_PAGE`]
//! sockets open at once; a closed one frees its place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nirvana_net::security::Origin;
use nirvana_net::ws::{encode_client_frame, Opcode, WsClient, MAX_WS_MESSAGE};
use nirvana_url::Url;
use priti12::{Value, Vm};

use crate::host::{arg, arg_num, arg_str, eval_cached_prelude, get, global_get, global_set, host_fn, js_str, to_str};
use crate::net::RequestFilter;

/// Sockets one page may have open at once (browsers cap similarly via file descriptors).
pub const MAX_WS_PER_PAGE: usize = 16;

/// An event a socket produced, waiting for the script thread.
#[derive(Debug)]
enum WsEvent {
    Open { id: u32, protocol: Option<String> },
    Message { id: u32, text: Option<String>, b64: Option<String> },
    Close { id: u32, code: u16, reason: String, clean: bool },
    Error { id: u32, message: String },
}

/// Per-socket state the JS thread keeps while the reader thread owns the transport.
struct LiveSocket {
    /// Fully serialised frames (mask, header, payload) waiting to be written.
    outbox: Arc<Mutex<Vec<u8>>>,
    /// A close the page requested; the reader thread sends it on its next pass.
    close_req: Arc<Mutex<Option<(u16, String)>>>,
    /// Set when the page abandons the socket (close during CONNECTING).
    alive: Arc<AtomicBool>,
}

impl LiveSocket {
    /// All fields are `Arc`s, so a clone shares the same state with the reader thread.
    fn clone_for_map(&self) -> LiveSocket {
        LiveSocket {
            outbox: self.outbox.clone(),
            close_req: self.close_req.clone(),
            alive: self.alive.clone(),
        }
    }
}

/// Shared state between the JS-facing natives and the reader threads. Cheap to clone.
#[derive(Clone)]
pub struct WsBridge {
    next_id: Rc<Cell<u32>>,
    live: Rc<RefCell<HashMap<u32, LiveSocket>>>,
    events: Arc<Mutex<Vec<WsEvent>>>,
    /// Random-mask state, only touched on the JS thread.
    rng: Rc<Cell<u64>>,
    pub(crate) filter: Rc<RefCell<Option<RequestFilter>>>,
    pub(crate) current_url: Rc<RefCell<String>>,
    connecting: Arc<AtomicUsize>,
}

impl WsBridge {
    pub fn new(filter: Rc<RefCell<Option<RequestFilter>>>, current_url: Rc<RefCell<String>>) -> Self {
        Self {
            next_id: Rc::new(Cell::new(1)),
            live: Rc::new(RefCell::new(HashMap::new())),
            events: Arc::new(Mutex::new(Vec::new())),
            rng: Rc::new(Cell::new(0x9E3779B97F4A7C15)),
            filter,
            current_url,
            connecting: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Sockets still handshaking (so a host pumping "until network is idle" waits for them).
    pub fn pending(&self) -> usize {
        self.connecting.load(Ordering::Relaxed)
    }

    /// Advances and returns the mask-RNG state so every frame gets a fresh key.
    fn next_mask_rng(&self) -> u64 {
        let mut v = self.rng.get();
        v ^= v << 13;
        v ^= v >> 7;
        v ^= v << 17;
        if v == 0 {
            v = 0x9E3779B97F4A7C15;
        }
        self.rng.set(v);
        v
    }

    /// Validates and starts one connection on a background thread. Called on the JS thread.
    fn open(&self, raw_url: &str, protocols: Vec<String>) -> Result<u32, String> {
        let url = nirvana_net::ws::parse_ws_url(raw_url)?;
        // At most this many open at once; a closed socket frees its place, so a page that
        // reconnects (chat, live scores) keeps working however often it does.
        if self.live.borrow().len() >= MAX_WS_PER_PAGE {
            return Err("WebSocket limit reached".to_string());
        }

        // Policy gate: same filter as fetch, with ws/wss presented as their http/https
        // equivalents so mixed content and CSP rules apply unchanged.
        let gate_scheme = if url.secure { "https" } else { "http" };
        let gate_str = format!("{gate_scheme}://{}{}", url.host_with_port(), url.path);
        let page_url = self.current_url.borrow().clone();
        let gate_url = Url::parse(&gate_str).map_err(|e| format!("bad WebSocket URL: {e}"))?;
        if let Some(filter) = self.filter.borrow().as_ref()
            && !filter(&gate_url, &page_url)
        {
            return Err("blocked by browser policy".to_string());
        }
        if self.filter.borrow().is_none() {
            // No host filter installed (tests, headless runs): still enforce mixed content.
            if let Ok(page) = Url::parse(&page_url)
                && nirvana_net::security::is_mixed_content(&Origin::from_url(&page), &gate_url)
            {
                return Err("blocked by browser policy".to_string());
            }
        }

        let id = self.next_id.get();
        self.next_id.set(id + 1);

        // Origin header: exactly what a browser sends for a WebSocket handshake.
        let mut extra: Vec<(String, String)> = Vec::new();
        if let Ok(page) = Url::parse(&page_url) {
            let origin = Origin::from_url(&page);
            if !origin.is_opaque() {
                extra.push(("Origin".into(), origin.as_string()));
            }
        }

        let state = LiveSocket {
            outbox: Arc::new(Mutex::new(Vec::new())),
            close_req: Arc::new(Mutex::new(None)),
            alive: Arc::new(AtomicBool::new(true)),
        };
        self.live.borrow_mut().insert(id, state.clone_for_map());

        self.connecting.fetch_add(1, Ordering::Relaxed);
        let events = self.events.clone();
        let connecting = self.connecting.clone();
        let outbox = state.outbox;
        let close_req = state.close_req;
        let alive = state.alive;

        let spawned = std::thread::Builder::new().name("nirvana-ws".into()).spawn(move || {
            let conn_res = {
                let _dec = DecrementOnDrop(connecting);
                WsClient::connect(&url, &protocols, &extra, Duration::from_secs(10), Duration::from_secs(15))
            };
            match conn_res {
                Err(e) => {
                    let mut q = lock(&events);
                    q.push(WsEvent::Error { id, message: e });
                    q.push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                }
                Ok((mut client, proto)) => {
                    // A close() that arrived during CONNECTING fails the connection.
                    if !alive.load(Ordering::Relaxed) {
                        client.shutdown();
                        lock(&events).push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                    } else {
                        lock(&events).push(WsEvent::Open { id, protocol: proto });
                        let mut last_activity = Instant::now();
                        let mut last_ping = Instant::now();
                        let mut closing_since: Option<Instant> = None;
                        loop {
                            if !alive.load(Ordering::Relaxed) {
                                let _ = client.send_close(1001, "gone away");
                                lock(&events).push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                                break;
                            }
                            {
                                let mut q = lock(&outbox);
                                if !q.is_empty() {
                                    let bytes = std::mem::take(&mut *q);
                                    if client.send_raw(&bytes).is_ok() {
                                        last_activity = Instant::now();
                                    } else {
                                        drop(q);
                                        lock(&events).push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                                        break;
                                    }
                                }
                            }
                            {
                                let mut cr = lock(&close_req);
                                if let Some((code, reason)) = cr.take() {
                                    let _ = client.send_close(code, &reason);
                                    closing_since = Some(Instant::now());
                                }
                            }
                            match client.read_message(MAX_WS_MESSAGE) {
                                Ok(nirvana_net::ws::Incoming::Text(t)) => {
                                    last_activity = Instant::now();
                                    lock(&events).push(WsEvent::Message { id, text: Some(t), b64: None });
                                }
                                Ok(nirvana_net::ws::Incoming::Binary(b)) => {
                                    last_activity = Instant::now();
                                    let b64 = nirvana_net::ws::base64_encode(&b);
                                    lock(&events).push(WsEvent::Message { id, text: None, b64: Some(b64) });
                                }
                                Err(nirvana_net::ws::WsError::WouldBlock) => {}
                                Err(nirvana_net::ws::WsError::Closed(code, reason, clean)) => {
                                    lock(&events).push(WsEvent::Close { id, code, reason, clean });
                                    break;
                                }
                                Err(nirvana_net::ws::WsError::TooBig) => {
                                    lock(&events).push(WsEvent::Close { id, code: 1009, reason: "message too big".into(), clean: false });
                                    break;
                                }
                                Err(nirvana_net::ws::WsError::Protocol(m)) => {
                                    lock(&events).push(WsEvent::Close { id, code: 1002, reason: m, clean: false });
                                    break;
                                }
                                Err(nirvana_net::ws::WsError::Io(e)) => {
                                    let mut q = lock(&events);
                                    q.push(WsEvent::Error { id, message: e });
                                    q.push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                                    break;
                                }
                            }
                            let now = Instant::now();
                            if now.duration_since(last_activity) > Duration::from_secs(20)
                                && now.duration_since(last_ping) > Duration::from_secs(20)
                                && client.send_ping(b"nirvana").is_ok()
                            {
                                last_ping = now;
                            }
                            if let Some(t) = closing_since
                                && t.elapsed() > Duration::from_secs(3)
                            {
                                client.shutdown();
                                lock(&events).push(WsEvent::Close { id, code: 1006, reason: String::new(), clean: false });
                                break;
                            }
                        }
                    }
                }
            }
        });
        if spawned.is_err() {
            self.connecting.fetch_sub(1, Ordering::Relaxed);
            self.live.borrow_mut().remove(&id);
            return Err("could not start WebSocket thread".to_string());
        }
        Ok(id)
    }

    /// Queues one frame on the socket's outbox. Called on the JS thread.
    fn send(&self, id: u32, kind: u8, data: &str) -> Result<(), String> {
        let live = self.live.borrow();
        let Some(s) = live.get(&id) else {
            return Err("no such socket".to_string());
        };
        let mut rng = self.next_mask_rng();
        let frame = match kind {
            0 => encode_client_frame(Opcode::Text, data.as_bytes(), &mut rng),
            1 => {
                let bytes = nirvana_net::ws::base64_decode(data)?;
                encode_client_frame(Opcode::Binary, &bytes, &mut rng)
            }
            _ => return Err("bad frame kind".to_string()),
        };
        lock(&s.outbox).extend_from_slice(&frame);
        Ok(())
    }

    /// Queues a close handshake, or fails the connection while still connecting.
    fn request_close(&self, id: u32, code: u16, reason: &str) {
        let live = self.live.borrow();
        if let Some(s) = live.get(&id) {
            *lock(&s.close_req) = Some((code, reason.to_string()));
        }
    }

    /// Bytes queued but not yet written (the page's `bufferedAmount`).
    fn buffered(&self, id: u32) -> usize {
        let live = self.live.borrow();
        live.get(&id).map(|s| lock(&s.outbox).len()).unwrap_or(0)
    }

    /// Removes a socket from the live set once its close event was drained.
    fn forget(&self, id: u32) {
        self.live.borrow_mut().remove(&id);
    }

    /// Delivers queued events to `__nirvanaWsEvents(json)`. Returns how many were delivered.
    pub fn pump(&self, vm: &mut Vm) -> usize {
        let drained: Vec<WsEvent> = match self.events.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return 0,
        };
        if drained.is_empty() {
            return 0;
        }
        let count = drained.len();
        let mut ids_closed = Vec::new();
        let json = events_to_json(&drained, &mut ids_closed);
        for id in ids_closed {
            self.forget(id);
        }
        let f = global_get(vm, "__nirvanaWsEvents");
        if vm.is_callable(&f) {
            let _ = vm.call_toplevel(&f, Value::Undefined, &[js_str(&json)]);
            let _ = vm.run_jobs();
        }
        count
    }
}

/// The reader thread and the JS-side map share every field through `Arc`s.
struct DecrementOnDrop(Arc<AtomicUsize>);
impl Drop for DecrementOnDrop {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn events_to_json(events: &[WsEvent], ids_closed: &mut Vec<u32>) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("[");
    for (i, e) in events.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match e {
            WsEvent::Open { id, protocol } => {
                let _ = write!(out, "{{\"id\":{id},\"type\":\"open\",\"protocol\":");
                match protocol {
                    Some(p) => {
                        let _ = write!(out, "\"{}\"", json_escape(p));
                    }
                    None => out.push_str("null"),
                }
                out.push('}');
            }
            WsEvent::Message { id, text, b64 } => {
                if let Some(t) = text {
                    let _ = write!(out, "{{\"id\":{id},\"type\":\"message\",\"data\":\"{}\"}}", json_escape(t));
                } else if let Some(b) = b64 {
                    let _ = write!(out, "{{\"id\":{id},\"type\":\"message\",\"b64\":\"{b}\"}}");
                } else {
                    let _ = write!(out, "{{\"id\":{id},\"type\":\"error\",\"message\":\"empty message\"}}");
                }
            }
            WsEvent::Close { id, code, reason, clean } => {
                let _ = write!(
                    out,
                    "{{\"id\":{id},\"type\":\"close\",\"code\":{code},\"reason\":\"{}\",\"clean\":{}}}",
                    json_escape(reason),
                    clean
                );
                ids_closed.push(*id);
            }
            WsEvent::Error { id, message } => {
                let _ = write!(out, "{{\"id\":{id},\"type\":\"error\",\"message\":\"{}\"}}", json_escape(message));
            }
        }
    }
    out.push(']');
    out
}

/// Installs the WebSocket natives and the JS `WebSocket` class.
pub fn install_ws(vm: &mut Vm, bridge: WsBridge) {
    // __nirvanaWsOpen(url, protocols[]) -> id   (throws on policy/parsing refusals)
    let b = bridge.clone();
    let open_fn = host_fn(vm, "__nirvanaWsOpen", 2, move |vm, _this, args, _| {
        let raw = arg_str(vm, args, 0)?;
        let mut protocols = Vec::new();
        let list = arg(args, 1);
        if list.as_object().is_some() {
            let len_val = get(vm, &list, "length");
            let len = vm.to_number(&len_val).unwrap_or(0.0);
            let len = if len.is_finite() && len > 0.0 { (len as u32).min(8) } else { 0 };
            for i in 0..len {
                let v = get(vm, &list, &i.to_string());
                let p = to_str(vm, &v)?;
                if !p.is_empty() && p.len() <= 64 && p.chars().all(|c| c.is_ascii_graphic()) {
                    protocols.push(p);
                }
            }
        }
        match b.open(&raw, protocols) {
            Ok(id) => Ok(Value::Number(id as f64)),
            Err(e) => Err(vm.type_error(&format!("Failed to open WebSocket: {e}"))),
        }
    });
    global_set(vm, "__nirvanaWsOpen", Value::Object(open_fn));

    // __nirvanaWsSend(id, kind(0=text|1=base64), data)
    let b = bridge.clone();
    let send_fn = host_fn(vm, "__nirvanaWsSend", 3, move |vm, _this, args, _| {
        let id = arg_num(vm, args, 0, 0.0) as u32;
        let kind = arg_num(vm, args, 1, 0.0) as u8;
        let data = arg_str(vm, args, 2)?;
        b.send(id, kind, &data).map(|_| Value::Undefined).map_err(|e| vm.type_error(&e))
    });
    global_set(vm, "__nirvanaWsSend", Value::Object(send_fn));

    // __nirvanaWsClose(id, code, reason)
    let b = bridge.clone();
    let close_fn = host_fn(vm, "__nirvanaWsClose", 3, move |vm, _this, args, _| {
        let id = arg_num(vm, args, 0, 0.0) as u32;
        let code = arg_num(vm, args, 1, 1000.0) as u16;
        let reason = arg_str(vm, args, 2).unwrap_or_default();
        let mut end = reason.len().min(123);
        while end > 0 && !reason.is_char_boundary(end) {
            end -= 1;
        }
        b.request_close(id, code, &reason[..end]);
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaWsClose", Value::Object(close_fn));

    // __nirvanaWsBuffered(id) -> bytes queued
    let buffered_fn = host_fn(vm, "__nirvanaWsBuffered", 1, move |vm, _this, args, _| {
        let id = arg_num(vm, args, 0, 0.0) as u32;
        Ok(Value::Number(bridge.buffered(id) as f64))
    });
    global_set(vm, "__nirvanaWsBuffered", Value::Object(buffered_fn));

    if let Err(e) = eval_cached_prelude!(vm, WS_PRELUDE, "nirvana:ws_prelude") {
        eprintln!("nirvana_js: WebSocket prelude failed: {e}");
    }
}

const WS_PRELUDE: &str = include_str!("ws_prelude.js");
