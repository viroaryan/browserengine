//! A Dedicated Worker gets the page's off-main-thread web APIs, and a worker in an
//! endless `await` loop still receives messages.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_js::{JsRuntime, StorageBackend};

fn runtime() -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://scope.example",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://scope.example/app",
    )
}

fn wait_for(rt: &mut JsRuntime, expr: &str, want: &str) {
    let mut got = String::new();
    for _ in 0..1000 {
        rt.pump_workers();
        got = rt.eval(expr).expect("eval");
        if got == want {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{expr} is {got:?}, wanted {want:?}");
}

fn start_worker(rt: &mut JsRuntime, code: &str) {
    let script = format!(
        "globalThis.__out = [];\n\
         const url = URL.createObjectURL(new Blob([{code:?}]));\n\
         globalThis.w = new Worker(url);\n\
         w.onmessage = (e) => __out.push(String(e.data));\n\
         w.onerror = (e) => __out.push('error ' + e.message);"
    );
    rt.eval(&script).expect("start worker");
}

#[test]
fn a_worker_from_an_untyped_blob_runs_its_source() {
    let mut rt = runtime();
    start_worker(&mut rt, "postMessage('hi from ' + typeof self);");
    wait_for(&mut rt, "__out.join()", "hi from object");
}

#[test]
fn a_worker_has_text_encoder_and_subtle_crypto() {
    let mut rt = runtime();
    start_worker(
        &mut rt,
        "(async () => {\n\
           const d = await crypto.subtle.digest('SHA-256', new TextEncoder().encode('abc'));\n\
           postMessage(Array.from(new Uint8Array(d), (x) => x.toString(16).padStart(2, '0')).join(''));\n\
         })();",
    );
    wait_for(&mut rt, "__out.join()", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn a_worker_in_an_endless_await_loop_still_gets_messages() {
    let mut rt = runtime();
    start_worker(
        &mut rt,
        "let stop = false;\n\
         onmessage = async (e) => {\n\
           if (e.data === 'stop') { stop = true; return; }\n\
           let n = 0;\n\
           while (!stop) { await null; n++; }\n\
           postMessage('stopped after ' + (n > 0 ? 'some' : 'no') + ' turns');\n\
         };",
    );
    rt.eval("w.postMessage('go'); w.postMessage('stop');").expect("post");
    wait_for(&mut rt, "__out.join()", "stopped after some turns");
}
