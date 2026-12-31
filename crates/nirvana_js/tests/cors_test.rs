//! CORS for `fetch()` and `XMLHttpRequest`. A page could read any other origin's
//! response before (only cookies were held back); now a cross-origin answer reaches the
//! page only when the server allows it, non-simple requests are preflighted, `no-cors`
//! answers are opaque, and only safelisted or exposed headers are visible.

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn spawn_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            s.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if data.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&data).to_string();
            log.lock().unwrap().push(head.clone());
            let mut parts = head.split(' ');
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let origin = head
                .lines()
                .find_map(|l| l.strip_prefix("Origin: ").or_else(|| l.strip_prefix("origin: ")))
                .unwrap_or("")
                .trim()
                .to_string();
            let (extra, body) = match (method.as_str(), path.as_str()) {
                (_, "/open") => (String::new(), "secret"),
                (_, "/star") => (
                    "Access-Control-Allow-Origin: *\r\nX-Hidden: 1\r\nX-Shown: 2\r\nAccess-Control-Expose-Headers: x-shown\r\n".to_string(),
                    "public",
                ),
                ("OPTIONS", "/put") => (
                    format!("Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Methods: PUT\r\nAccess-Control-Allow-Headers: x-token\r\n"),
                    "",
                ),
                ("PUT", "/put") => (format!("Access-Control-Allow-Origin: {origin}\r\n"), "put-ok"),
                (_, "/put-denied") => (String::new(), "should-not-run"),
                _ => (String::new(), "same"),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (port, seen)
}

/// The page is on `localhost`; the server's `127.0.0.1` address is another origin.
fn page(port: u16) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        &format!("http://localhost:{port}"),
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://localhost:{port}/page"),
    )
}

fn run(rt: &mut JsRuntime, script: &str) -> String {
    rt.eval(&format!("globalThis.__out = null; (async function () {{ {script} }})().then(function (v) {{ __out = String(v); }}, function (e) {{ __out = 'threw:' + e.name; }});"))
        .expect("script runs");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
        let out = rt.eval("__out === null ? '' : __out").unwrap_or_default();
        let out = out.trim_matches('"').to_string();
        if !out.is_empty() {
            return out;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    "timeout".into()
}

#[test]
fn a_cross_origin_answer_without_permission_is_not_readable() {
    let (port, _) = spawn_server();
    let mut rt = page(port);
    let out = run(&mut rt, &format!("var r = await fetch('http://127.0.0.1:{port}/open'); return await r.text();"));
    assert_eq!(out, "threw:TypeError");
    // The same request to the page's own origin is fine.
    let out = run(&mut rt, &format!("var r = await fetch('http://localhost:{port}/same'); return r.type + ':' + await r.text();"));
    assert_eq!(out, "basic:same");
}

#[test]
fn allowed_answers_show_only_exposed_headers() {
    let (port, _) = spawn_server();
    let mut rt = page(port);
    let out = run(
        &mut rt,
        &format!(
            "var r = await fetch('http://127.0.0.1:{port}/star');
             return [r.type, await r.text(), String(r.headers.get('x-hidden')), r.headers.get('x-shown'), r.headers.get('content-type')].join(',');"
        ),
    );
    assert_eq!(out, "cors,public,null,2,text/plain");
}

#[test]
fn non_simple_requests_are_preflighted() {
    let (port, seen) = spawn_server();
    let mut rt = page(port);
    let out = run(
        &mut rt,
        &format!("var r = await fetch('http://127.0.0.1:{port}/put', {{ method: 'PUT', headers: {{ 'X-Token': 'abc' }}, body: 'x' }}); return await r.text();"),
    );
    assert_eq!(out, "put-ok");
    let log = seen.lock().unwrap().clone();
    let put: Vec<&String> = log.iter().filter(|h| h.contains(" /put ")).collect();
    assert_eq!(put.len(), 2, "{log:?}");
    assert!(put[0].starts_with("OPTIONS /put "), "preflight first: {put:?}");
    let pf = put[0].to_ascii_lowercase();
    assert!(pf.contains("access-control-request-method: put"), "{pf}");
    assert!(pf.contains("access-control-request-headers: x-token"), "{pf}");
    assert!(put[1].starts_with("PUT /put "));

    // A refused preflight stops the real request from ever being sent.
    let out = run(&mut rt, &format!("await fetch('http://127.0.0.1:{port}/put-denied', {{ method: 'DELETE' }}); return 'sent';"));
    assert_eq!(out, "threw:TypeError");
    let log = seen.lock().unwrap().clone();
    assert!(log.iter().any(|h| h.starts_with("OPTIONS /put-denied ")));
    assert!(!log.iter().any(|h| h.starts_with("DELETE /put-denied ")), "{log:?}");
}

#[test]
fn no_cors_answers_are_opaque() {
    let (port, _) = spawn_server();
    let mut rt = page(port);
    let out = run(
        &mut rt,
        &format!("var r = await fetch('http://127.0.0.1:{port}/open', {{ mode: 'no-cors' }}); return [r.type, r.status, r.ok, (await r.text()).length].join(',');"),
    );
    assert_eq!(out, "opaque,0,false,0");
    let out = run(&mut rt, &format!("await fetch('http://127.0.0.1:{port}/open', {{ mode: 'same-origin' }}); return 'sent';"));
    assert_eq!(out, "threw:TypeError");
}

#[test]
fn xhr_follows_the_same_rules() {
    let (port, _) = spawn_server();
    let mut rt = page(port);
    let out = run(
        &mut rt,
        &format!(
            "return await new Promise(function (done) {{
               var x = new XMLHttpRequest(); x.open('GET', 'http://127.0.0.1:{port}/open');
               x.onload = function () {{ done('load:' + x.responseText); }};
               x.onerror = function () {{ done('error:' + x.status); }};
               x.send();
             }});"
        ),
    );
    assert_eq!(out, "error:0");
}
