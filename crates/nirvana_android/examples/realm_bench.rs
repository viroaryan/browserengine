//! Times creating a page script realm (warm, after one realm on this thread).
use std::cell::RefCell;
use std::rc::Rc;
fn main() {
    let n: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(20);
    let mk = || {
        let dom = Rc::new(RefCell::new(nirvana_html::parse_html("<!doctype html><html><head><title>t</title></head><body><p>x</p></body></html>")));
        nirvana_js::JsRuntime::with_full_context_and_hub(
            dom,
            Rc::new(RefCell::new(nirvana_js::StorageBackend::new())),
            "http://127.0.0.1:8765",
            Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
            "http://127.0.0.1:8765/news/index.html",
            None,
        )
    };
    drop(mk());
    let t = std::time::Instant::now();
    for _ in 0..n {
        let rt = mk();
        std::mem::forget(rt);
    }
    println!("realm: {:.2} ms each", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}
