//! `SharedArrayBuffer` between a page and its Web Workers, on real threads.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_js::{JsRuntime, StorageBackend};

fn runtime(isolated: bool) -> JsRuntime {
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://shared.example",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://shared.example/app",
    );
    rt.set_cross_origin_isolated(isolated);
    rt
}

/// Pumps worker events until `expr` evaluates to `want`, for up to five seconds.
fn wait_for(rt: &mut JsRuntime, expr: &str, want: &str) {
    let mut got = String::new();
    for _ in 0..500 {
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
         const url = URL.createObjectURL(new Blob([{code:?}], {{ type: 'text/javascript' }}));\n\
         globalThis.w = new Worker(url);\n\
         w.onmessage = (e) => __out.push(String(e.data));"
    );
    rt.eval(&script).expect("start worker");
}

#[test]
fn page_and_worker_see_the_same_memory() {
    let mut rt = runtime(true);
    start_worker(
        &mut rt,
        "onmessage = (e) => { const a = new Int32Array(e.data); Atomics.store(a, 0, a[1] * 2); postMessage('done'); };",
    );
    rt.eval("globalThis.a = new Int32Array(new SharedArrayBuffer(8)); a[1] = 21; w.postMessage(a.buffer);").expect("post");
    wait_for(&mut rt, "__out.join()", "done");
    assert_eq!(rt.eval("Atomics.load(a, 0)").expect("load"), "42");
}

#[test]
fn a_worker_blocked_in_atomics_wait_is_woken_by_the_page() {
    let mut rt = runtime(true);
    start_worker(
        &mut rt,
        "onmessage = (e) => { const a = new Int32Array(e.data); postMessage('waiting'); \
         const r = Atomics.wait(a, 0, 0); postMessage(r + ' ' + Atomics.load(a, 1)); };",
    );
    rt.eval("globalThis.a = new Int32Array(new SharedArrayBuffer(8)); w.postMessage(a.buffer);").expect("post");
    wait_for(&mut rt, "__out.join()", "waiting");
    // Notify until the worker is on the wait list.
    wait_for(&mut rt, "Atomics.store(a, 1, 7); String(Atomics.notify(a, 0, 1))", "1");
    wait_for(&mut rt, "__out.join()", "waiting,ok 7");
}

#[test]
fn many_additions_from_two_workers_are_not_lost() {
    let mut rt = runtime(true);
    rt.eval(
        "globalThis.__out = [];\n\
         const code = 'onmessage = (e) => { const a = new Int32Array(e.data); for (let i = 0; i < 20000; i++) Atomics.add(a, 0, 1); postMessage(1); };';\n\
         const url = URL.createObjectURL(new Blob([code], { type: 'text/javascript' }));\n\
         globalThis.a = new Int32Array(new SharedArrayBuffer(4));\n\
         for (let n = 0; n < 2; n++) { const w = new Worker(url); w.onmessage = () => __out.push(n); w.postMessage(a.buffer); }",
    )
    .expect("start");
    wait_for(&mut rt, "String(__out.length)", "2");
    assert_eq!(rt.eval("Atomics.load(a, 0)").expect("load"), "40000");
}

#[test]
fn terminate_ends_a_blocked_wait_quickly() {
    let mut rt = runtime(true);
    start_worker(
        &mut rt,
        "onmessage = (e) => { const a = new Int32Array(e.data); postMessage('waiting'); Atomics.wait(a, 0, 0); };",
    );
    rt.eval("globalThis.a = new Int32Array(new SharedArrayBuffer(4)); w.postMessage(a.buffer);").expect("post");
    wait_for(&mut rt, "__out.join()", "waiting");
    std::thread::sleep(std::time::Duration::from_millis(50));
    let started = std::time::Instant::now();
    rt.eval("w.terminate()").expect("terminate");
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
}

#[test]
fn a_page_that_is_not_isolated_cannot_post_shared_memory() {
    let mut rt = runtime(false);
    start_worker(&mut rt, "onmessage = () => {};");
    let posted = rt
        .eval("try { w.postMessage(new SharedArrayBuffer(4)); 'posted' } catch (e) { String(e.message).split(':')[0] }")
        .expect("eval");
    assert_eq!(posted, "DataCloneError");
    assert_eq!(rt.eval("String(crossOriginIsolated)").expect("flag"), "false");
    // An ordinary buffer is still copied.
    assert_eq!(rt.eval("w.postMessage(new ArrayBuffer(4)); 'posted'").expect("eval"), "posted");
}

#[test]
fn structured_clone_keeps_shared_memory_shared() {
    let mut rt = runtime(false);
    let code = "const a = new Uint8Array(new SharedArrayBuffer(2)); const b = new Uint8Array(structuredClone(a.buffer)); \
                b[1] = 9; String(a[1]) + ' ' + (b.buffer instanceof SharedArrayBuffer)";
    assert_eq!(rt.eval(code).expect("eval"), "9 true");
}
