//! Scripts that the fragment parser creates (`innerHTML`, `insertAdjacentHTML`) never
//! run; `document.write`, `createContextualFragment` and `createElement('script')` ones do.

use nirvana_engine::engine::NirvanaEngine;

fn eval(html: &str, expr: &str) -> String {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(html, None);
    e.render();
    e.evaluate_js(expr).unwrap_or_default()
}

#[test]
fn inner_html_scripts_do_not_run() {
    let out = eval(
        "<body><div id=d></div><script>window.n = 0;
         document.getElementById('d').innerHTML = '<script>window.n++<\\/script>';
         document.body.insertAdjacentHTML('beforeend', '<p><script>window.n++<\\/script></p>');
         </script></body>",
        "String(window.n) + ' ' + document.querySelectorAll('script').length",
    );
    assert_eq!(out, "0 3", "the inert scripts stay in the tree");
}

#[test]
fn rewriting_body_inner_html_does_not_rerun_the_page_scripts() {
    // `body.innerHTML += ...` re-creates every script in the body. Running the copies
    // made each pass re-run itself until the script budget ran out.
    let out = eval(
        "<body><script>window.runs = (window.runs || 0) + 1;
         document.body.innerHTML += '<p>x</p>';</script></body>",
        "String(window.runs)",
    );
    assert_eq!(out, "1");
}

#[test]
fn created_and_written_scripts_still_run() {
    let out = eval(
        "<body><script>window.log = [];
         var s = document.createElement('script'); s.textContent = 'log.push(\"created\")';
         document.body.appendChild(s);
         document.body.appendChild(document.createRange().createContextualFragment('<script>log.push(\"fragment\")<\\/script>'));
         </script><script>window.addEventListener('load', function () {
           document.write('<script>log.push(\"written\")<\\/script>');
         });</script></body>",
        "window.log.slice().sort().join(',')",
    );
    assert_eq!(out, "created,fragment,written");
}

#[test]
fn a_mutation_observer_does_not_slow_down_a_page_that_rewrites_its_body() {
    let mut body = String::new();
    for i in 0..150 {
        body.push_str(&format!("<div><span>{i}</span></div>"));
    }
    let html = format!(
        "<body>{body}<script>document.body.innerHTML += '<table><tr><td>x</td></tr></table>';</script>\
         <script>for (const e of document.querySelectorAll('*')) e.style.width = '10px';</script>\
         <script>new MutationObserver(() => {{}}).observe(document.body, {{subtree: true, childList: true}});</script></body>"
    );
    let start = std::time::Instant::now();
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(&html, None);
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(1), "load took {took:?}");
    assert_eq!(e.evaluate_js("String(document.querySelectorAll('table').length)").unwrap_or_default(), "1");
}
