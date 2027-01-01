//! ES module loading for sites like GitHub that split their code into many chunks: the
//! static imports of a module and the targets of `import()` calls made together download
//! in parallel, a page may load far more than 96 modules, and the static-import scanner
//! finds only real import / export-from declarations.

use nirvana_js::module_loader::static_import_specifiers;
use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Serves `/m/<name>.js` after a short delay and records the most requests in flight at once.
/// `/m/main.js` imports a..f statically; `/m/c<N>.js` are leaf chunks.
fn spawn_server() -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let now = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let served = Arc::new(AtomicUsize::new(0));
    let (now2, peak2, served2) = (now.clone(), peak.clone(), served.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let (now, peak, served) = (now2.clone(), peak2.clone(), served2.clone());
            std::thread::spawn(move || loop {
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(1) => head.push(b[0]),
                        _ => return,
                    }
                }
                let path = String::from_utf8_lossy(&head).split(' ').nth(1).unwrap_or("").to_string();
                let cur = now.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(120));
                let name = path.trim_start_matches("/m/").trim_end_matches(".js");
                let body = if name == "main" {
                    "import { a } from './a.js'; import { b } from \"./b.js\"; import './c.js';\n\
                     import { d } from './d.js'; export { d as dd } from './d.js'; import * as e from './e.js'; import f, { g } from './f.js';\n\
                     globalThis.mainSum = a + b + d + e.e + f + g;"
                        .to_string()
                } else if name.len() == 1 {
                    format!("export const {name} = 1; export default 1; export const g = 1;")
                } else {
                    format!("export const id = '{name}';")
                };
                served.fetch_add(1, Ordering::SeqCst);
                now.fetch_sub(1, Ordering::SeqCst);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                if s.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            });
        }
    });
    let _ = served;
    (port, now, peak)
}

fn page(port: u16) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        &format!("http://127.0.0.1:{port}"),
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://127.0.0.1:{port}/page"),
    )
}

fn wait_for(rt: &mut JsRuntime, expr: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
        let out = rt.eval(expr).unwrap_or_default();
        if !out.is_empty() && out != "undefined" && out != "null" {
            return out;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    "timeout".into()
}

#[test]
fn static_imports_of_a_module_download_in_parallel() {
    let (port, _now, peak) = spawn_server();
    let mut rt = page(port);
    rt.eval_module("import './m/main.js';", Some(&format!("http://127.0.0.1:{port}/page"))).unwrap();
    assert_eq!(wait_for(&mut rt, "globalThis.mainSum"), "6");
    assert!(peak.load(Ordering::SeqCst) >= 3, "imports were fetched one at a time (peak {})", peak.load(Ordering::SeqCst));
}

#[test]
fn import_calls_made_together_download_in_parallel_past_96_modules() {
    let (port, _now, peak) = spawn_server();
    let mut rt = page(port);
    let started = Instant::now();
    rt.eval(
        "globalThis.got = null; var ps = []; for (var i = 0; i < 130; i++) ps.push(import('/m/c' + i + '.js'));\n\
         Promise.all(ps).then(function (ms) { got = ms.length + ':' + ms[129].id; }, function (e) { got = 'fail ' + e; });",
    )
    .unwrap();
    assert_eq!(wait_for(&mut rt, "globalThis.got"), "130:c129");
    // One at a time this is 130 x 120 ms = 15.6 s.
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert!(peak.load(Ordering::SeqCst) >= 8, "peak {}", peak.load(Ordering::SeqCst));
}

#[test]
fn scanner_finds_only_import_declarations() {
    let src = r#"
        import a from "./a.js";
        import { b as c } from './b.js';
        import './side.js';
        import * as ns from "x/ns";
        export { d } from "./d.js";
        export * from './e.js';
        export const s = "from './not-me.js'";
        // import z from './comment.js';
        /* import y from './block.js' */
        const t = `import q from './template.js'`;
        function f() { import('./dynamic.js'); if (import.meta.url) {} }
        export default { from: 'obj' };
        import{g}from"./min.js";export*from"./min2.js";
    "#;
    assert_eq!(
        static_import_specifiers(src),
        vec!["./a.js", "./b.js", "./side.js", "x/ns", "./d.js", "./e.js", "./min.js", "./min2.js"]
    );
}
