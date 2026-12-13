//! End-to-end tests for main-thread `Worker`, `SharedWorker`, `MessageChannel`,
//! `BroadcastChannel`, and `structuredClone` inside `nirvana_js::JsRuntime`.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use nirvana_js::{JsRuntime, StorageBackend};

fn make_runtime(origin: &str, url: &str) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        origin,
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        url,
    )
}

#[test]
fn js_structured_clone_transfer_and_data_clone_error() {
    let mut rt = make_runtime("https://nirvana.test", "https://nirvana.test/");
    let res = rt
        .eval(
            r#"
            const ab = new ArrayBuffer(8);
            const u32 = new Uint32Array(ab);
            u32[0] = 123456;
            const orig = { a: 1, view: u32 };
            orig.cycle = orig;
            const copy = structuredClone(orig, { transfer: [ab] });
            let threw = false;
            try { structuredClone(() => 42); } catch (e) { threw = true; }
            JSON.stringify({
                detached: ab.byteLength === 0,
                cycle: copy.cycle === copy,
                val: copy.view[0],
                threw
            });
            "#,
        )
        .expect("eval ok");
    assert_eq!(res, r#"{"detached":true,"cycle":true,"val":123456,"threw":true}"#);
}

#[test]
fn js_blob_url_worker_and_message_channel_end_to_end() {
    let mut rt = make_runtime("https://spa.nirvana.test", "https://spa.nirvana.test/app");
    rt.eval(
        r#"
        globalThis.__out = [];
        const code = `
            self.onmessage = function(ev) {
                if (ev.data.op === 'mul') {
                    self.postMessage({ product: ev.data.x * ev.data.y, name: self.name });
                }
            };
        `;
        const url = URL.createObjectURL(new Blob([code], { type: 'application/javascript' }));
        const w = new Worker(url, { name: 'math-worker' });
        w.onmessage = function(e) {
            globalThis.__out.push(e.data.name + ':' + e.data.product);
        };
        w.postMessage({ op: 'mul', x: 6, y: 7 });
        globalThis.__w = w;

        // Also test main-thread MessageChannel & BroadcastChannel!
        const ch = new MessageChannel();
        ch.port1.onmessage = function(e) { globalThis.__out.push('port:' + e.data.msg); };
        ch.port2.postMessage({ msg: 'hello-port' });

        const bc1 = new BroadcastChannel('room-1');
        const bc2 = new BroadcastChannel('room-1');
        bc2.onmessage = function(e) { globalThis.__out.push('bc:' + e.data); };
        bc1.postMessage('hello-bc');
        "#,
    )
    .expect("setup ok");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = String::new();
    while Instant::now() < deadline {
        rt.pump_workers();
        got = rt.eval("globalThis.__out.slice().sort().join(',')").unwrap();
        if got == "bc:hello-bc,math-worker:42,port:hello-port" {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(got, "bc:hello-bc,math-worker:42,port:hello-port");

    rt.eval("globalThis.__w.terminate();").unwrap();
    assert_eq!(rt.worker_stats().active_dedicated, 0);
}

#[test]
fn js_shared_worker_data_url_shares_counter_across_instances() {
    let mut rt = make_runtime("https://shared.nirvana.test", "https://shared.nirvana.test/");
    rt.eval(
        r#"
        globalThis.__replies = [];
        const src = "var n=0; self.onconnect=function(e){ var p=e.ports[0]; p.onmessage=function(m){ n+=m.data; p.postMessage(n); }; };";
        const url = "data:application/javascript," + encodeURIComponent(src);
        const s1 = new SharedWorker(url, "counter");
        const s2 = new SharedWorker(url, "counter");
        s1.port.onmessage = function(e) { globalThis.__replies.push('s1:' + e.data); };
        s2.port.onmessage = function(e) { globalThis.__replies.push('s2:' + e.data); };
        s1.port.postMessage(10);
        globalThis.__s2 = s2;
        "#,
    )
    .expect("shared worker setup");

    // Wait for first reply so ordering between s1 and s2 is deterministic.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        rt.pump_workers();
        if rt.eval("globalThis.__replies.length").unwrap() == "1" {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rt.eval("globalThis.__replies[0]").unwrap(), "s1:10");

    rt.eval("globalThis.__s2.port.postMessage(32);").unwrap();
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 {
        rt.pump_workers();
        if rt.eval("globalThis.__replies.length").unwrap() == "2" {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rt.eval("globalThis.__replies[1]").unwrap(), "s2:42");
    assert_eq!(rt.worker_stats().active_shared, 1);
}
