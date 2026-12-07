//! Times the DOM bindings through the public `JsRuntime` API: realm startup and a set of
//! DOM-heavy page scripts. Prints one JSON line per workload (best of 5, milliseconds).
//!
//! usage: cargo run --release -p nirvana_js --example dom_bench
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use nirvana_js::JsRuntime;

const PAGE: &str = "<html><head><title>bench</title></head><body><div id='root'></div><ul id='list'></ul></body></html>";

const WORKLOADS: &[(&str, &str)] = &[
    (
        "create_append_2000",
        "var root = document.getElementById('root');
         for (var i = 0; i < 2000; i++) { var d = document.createElement('div'); d.className = 'item i' + i; d.textContent = 'row ' + i; root.appendChild(d); }
         root.children.length",
    ),
    (
        "query_selector_all_x200",
        "var list = document.getElementById('list');
         for (var i = 0; i < 300; i++) { var li = document.createElement('li'); li.setAttribute('data-k', String(i % 7)); list.appendChild(li); }
         var n = 0; for (var j = 0; j < 200; j++) { n += document.querySelectorAll('li').length; } n",
    ),
    (
        "attributes_and_classlist",
        "var el = document.createElement('section'); document.body.appendChild(el);
         for (var i = 0; i < 5000; i++) { el.setAttribute('data-x', String(i)); el.classList.toggle('on'); el.getAttribute('data-x'); }
         el.getAttribute('data-x')",
    ),
    (
        "inner_html_rebuild",
        "var root = document.getElementById('root'); var html = '';
         for (var i = 0; i < 400; i++) html += '<p class=\"c\">para <b>' + i + '</b></p>';
         for (var k = 0; k < 10; k++) root.innerHTML = html;
         root.childNodes.length",
    ),
    (
        "events_dispatch_2000",
        "var b = document.createElement('button'); document.body.appendChild(b); var hits = 0;
         b.addEventListener('click', function (e) { hits++; });
         for (var i = 0; i < 2000; i++) b.dispatchEvent(new Event('click'));
         hits",
    ),
    (
        "style_writes_3000",
        "var el = document.createElement('div'); document.body.appendChild(el);
         for (var i = 0; i < 3000; i++) { el.style.width = (i % 300) + 'px'; el.style.color = i % 2 ? 'red' : 'blue'; }
         el.style.width",
    ),
];

fn fresh() -> JsRuntime {
    let dom = Rc::new(RefCell::new(nirvana_html::parse_html(PAGE)));
    JsRuntime::with_dom(dom)
}

fn main() {
    let mut best = f64::INFINITY;
    for _ in 0..5 {
        let t = Instant::now();
        let rt = fresh();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
        drop(rt);
    }
    println!("{{\"name\":\"realm_startup\",\"ms\":{best:.2},\"result\":\"\"}}");

    for (name, src) in WORKLOADS {
        let mut best = f64::INFINITY;
        let mut out = String::new();
        for _ in 0..5 {
            let mut rt = fresh();
            let t = Instant::now();
            out = rt.eval(src).unwrap_or_else(|e| format!("ERROR {e}"));
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        println!("{{\"name\":\"{name}\",\"ms\":{best:.2},\"result\":\"{}\"}}", out.replace('"', "'"));
    }
}
