//! `XMLHttpRequest.upload` reports the request body going out (`loadstart`, `progress`,
//! `load`, `loadend`), and `responseXML` / `responseType = 'document'` parse the answer.
//! Before, `upload` dropped every listener, and both document forms were always null.

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            let (ctype, body) = match path.as_str() {
                "/feed" => ("application/xml", "<feed><item id=\"a\">one</item><item>two</item></feed>"),
                "/page" => ("text/html", "<!doctype html><title>T</title><p class=x>hi</p>"),
                _ => ("text/plain", "ok"),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

fn page(port: u16) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        &format!("http://127.0.0.1:{port}"),
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://127.0.0.1:{port}/app"),
    )
}

fn run(rt: &mut JsRuntime, script: &str) -> String {
    rt.eval(&format!("globalThis.__out = null; (async function () {{ {script} }})().then(function (v) {{ __out = String(v); }}, function (e) {{ __out = 'threw:' + e; }});"))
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
fn upload_reports_the_body_going_out() {
    let port = spawn_server();
    let mut rt = page(port);
    let out = run(
        &mut rt,
        "var x = new XMLHttpRequest(), log = [];
         ['loadstart', 'progress', 'load', 'loadend'].forEach(function (t) {
           x.upload.addEventListener(t, function (e) { log.push(t + ':' + e.loaded + '/' + e.total); });
         });
         x.upload.onload = function () { log.push('onload'); };
         x.open('POST', '/echo');
         await new Promise(function (done) { x.onloadend = done; x.send('héllo'); });
         return [x.upload instanceof XMLHttpRequestUpload, log.join(' '), x.responseText].join('|');",
    );
    assert_eq!(out, "true|loadstart:0/6 progress:6/6 onload load:6/6 loadend:6/6|ok");
    // A GET has no body, so no upload events even with listeners.
    let out = run(
        &mut rt,
        "var y = new XMLHttpRequest(), n = 0; y.upload.addEventListener('loadstart', function () { n++; });
         y.open('GET', '/x'); await new Promise(function (done) { y.onloadend = done; y.send(); }); return n;",
    );
    assert_eq!(out, "0");
}

#[test]
fn response_documents_are_parsed() {
    let port = spawn_server();
    let mut rt = page(port);
    rt.bind_dom(Rc::new(RefCell::new(nirvana_html::parse_html("<p>app</p>")))).unwrap();
    let out = run(
        &mut rt,
        "var x = new XMLHttpRequest(); x.open('GET', '/feed');
         await new Promise(function (done) { x.onload = done; x.send(); });
         var d = x.responseXML; return [d.getElementsByTagName('item').length, d.getElementsByTagName('item')[0].getAttribute('id')].join();",
    );
    assert_eq!(out, "2,a");
    let out = run(
        &mut rt,
        "var x = new XMLHttpRequest(); x.open('GET', '/page'); x.responseType = 'document';
         await new Promise(function (done) { x.onload = done; x.send(); });
         var t = new XMLHttpRequest(); t.open('GET', '/page'); await new Promise(function (done) { t.onload = done; t.send(); });
         return [x.response.querySelector('p.x').textContent, x.responseXML === x.response, t.responseXML === null].join();",
    );
    assert_eq!(out, "hi,true,true");
}
